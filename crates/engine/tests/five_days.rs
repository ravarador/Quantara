//! Five synthetic Virtual sessions through the whole engine (Stage 5, B29): NYSE sessions from Tuesday 1 December
//! 2026, three stocks, a scripted AI, and the health checks reported minute by minute as the service would,
//! with failures on purpose.
//!
//! * The audit chain verifies, and has the rows the day should leave.
//! * With the database down, nothing is sent at all; with only market data stale, entries stop but exits go.
//! * Every after-close reconciliation is clean, and every snapshot's parts add up, its FX P&L matching what the
//!   currency move alone works out to.
//! * The AI's bad answer gets its one corrective retry; a failed call keeps the defaults.
//! * The supervisor's watchdog never fires while the loop beats, nor during the shutdown.
//! * The same run twice gives the same audit chain.

use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use chrono_tz::America::New_York;
use domain::Purpose;
use domain::{AccountId, Bar, BotId, Clock, MarketEvent, PriceLabel, Symbol};
use engine::bot::{State, Trigger};
use engine::desk::{Booked, Note};
use engine::engine::{Answer, Call, Engine, Failure, Restored, Settings};
use engine::snapshot::fx_from_rates;
use engine::supervisor::{Supervisor, WATCHDOG_LIMIT};
use execution::ledger::{Ledger, Past};
use ops::Millis;
use ops::audit::Actor;
use ops::health::{Check, Status};
use risk::Limits;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use testkit::{DaySpec, SymbolSpec, TestClock};

const SYMBOLS: [&str; 3] = ["AAPL", "MSFT", "NVDA"];

/// The scripted AI, boxed so a run can hold it.
type Ai = Box<dyn FnMut(&Call) -> Result<Answer, Failure> + Send>;
/// Each call the AI got: its purpose, and the correction on a retry.
type CallLog = Arc<Mutex<Vec<(Purpose2, Option<String>)>>>;

fn d(x: &str) -> Decimal {
    Decimal::from_str(x).unwrap()
}

fn sym(s: &str) -> Symbol {
    Symbol::new(s).unwrap()
}

fn et(date: NaiveDate, h: u32, m: u32) -> DateTime<Utc> {
    New_York
        .from_local_datetime(&date.and_hms_opt(h, m, 0).unwrap())
        .unwrap()
        .with_timezone(&Utc)
}

fn sessions() -> Vec<NaiveDate> {
    let cal = calendar::Calendar::nyse();
    let mut out = Vec::new();
    let mut s = cal
        .next_session(NaiveDate::from_ymd_opt(2026, 11, 30).unwrap())
        .unwrap()
        .clone();
    for _ in 0..5 {
        out.push(s.date);
        s = cal.next_session(s.date).unwrap().clone();
    }
    out
}

/// USD.CAD each day, mid and ask: it moves, so the snapshots have FX P&L to explain.
fn rate(day: usize) -> (Decimal, Decimal) {
    let mids = ["1.3950", "1.4010", "1.3980", "1.4050", "1.4000"];
    let mid = d(mids[day]);
    (mid, mid + d("0.0005"))
}

/// The AI, scripted: real strategies with parameters loose enough to trade on synthetic prices. On the third day
/// the first morning answer has a parameter off its step, so it gets the corrective retry; on the fourth day the
/// hold-or-exit call fails, so the defaults apply; on the fifth morning it exits every position.
fn advisor(log: CallLog) -> impl FnMut(&Call) -> Result<Answer, Failure> + Send {
    move |call: &Call| {
        let list = |block: &str| engine::prompt::symbols_in(&call.user, block);
        let (stocks, held) = (list("stocks"), list("positions"));
        let day = call.session.format("%d").to_string();
        log.lock()
            .unwrap()
            .push((Purpose2(call.purpose.db_name()), call.correction.clone()));
        let positions = |action: &str| -> Value {
            held.iter()
                .map(|s| json!({"symbol": s, "action": action, "confidence": 0.6, "explanation": "trend intact"}))
                .collect()
        };
        let mut answer = json!({ "summary": "Scripted answer." });
        match call.purpose.db_name() {
            "MORNING" => {
                let range = if day == "03" && call.correction.is_none() {
                    7
                } else {
                    5
                };
                let assignments: Vec<Value> = stocks
                    .iter()
                    .map(|s| match s.as_str() {
                        "AAPL" => json!({"symbol": s, "strategy": "ORB_V1", "params": [
                            {"name": "range_minutes", "value": range}, {"name": "rel_volume", "value": 1.0},
                            {"name": "deadline_minute", "value": 270}, {"name": "max_stop_pct", "value": 3.0}],
                            "confidence": 0.7, "explanation": "opening range on volume"}),
                        "MSFT" => json!({"symbol": s, "strategy": "VWAP_RECLAIM_V1", "params": [
                            {"name": "min_minutes_below", "value": 5}, {"name": "rel_volume", "value": 1.0},
                            {"name": "max_stop_pct", "value": 3.0}],
                            "confidence": 0.6, "explanation": "back above VWAP"}),
                        _ => json!({"symbol": s, "strategy": "BREAKOUT_SWING_V1", "params": [
                            {"name": "near_high_pct", "value": 5}, {"name": "rel_volume", "value": 1.0},
                            {"name": "atr_mult", "value": 2.0}, {"name": "max_days", "value": 5}],
                            "confidence": 0.65, "explanation": "at the 20-day high"}),
                    })
                    .collect();
                if !stocks.is_empty() {
                    answer["assignments"] = Value::Array(assignments);
                }
                // The last morning exits everything, which goes after the first bar, while the market data hub
                // is quiet.
                if !held.is_empty() {
                    answer["positions"] = positions(if day == "07" { "EXIT" } else { "HOLD" });
                }
            }
            "HOURLY" | "EVENT" => {
                if !stocks.is_empty() {
                    answer["assignments"] = json!([]);
                }
                if !held.is_empty() {
                    answer["positions"] = json!([]);
                }
            }
            "HOLD_EXIT" => {
                if day == "04" {
                    return Err("timed out".into());
                }
                answer["positions"] = positions("HOLD");
            }
            _ => {
                answer = json!({"summary": "A scripted review.", "strategy_notes": [], "suggestions": []});
            }
        }
        Ok(Answer::new(answer.to_string(), d("0.02")))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Purpose2(&'static str);

/// Sixty sessions of an orderly uptrend before the first day, so the swing strategy has its averages and its
/// 20-day high, and every minute's volume history is 10,000 shares.
fn history(s: &str, first: NaiveDate) -> (Vec<Bar>, Vec<Vec<Decimal>>) {
    let base = match s {
        "AAPL" => d("150"),
        "MSFT" => d("400"),
        _ => d("120"),
    };
    let daily = (0..60)
        .map(|i| {
            let close = base * (Decimal::ONE - Decimal::new(60 - i, 3));
            Bar {
                symbol: sym(s),
                start: et(first - Duration::days(90 - i), 9, 30),
                seconds: 23_400,
                open: close - d("0.20"),
                high: close + d("0.50"),
                low: close - d("1.00"),
                close,
                volume: Decimal::from(3_900_000),
                label: PriceLabel::Simulated,
            }
        })
        .collect();
    (daily, vec![vec![Decimal::from(10_000); 390]; 60])
}

fn day_spec(date: NaiveDate, opens: &[i64; 3], seed: u64) -> DaySpec {
    let cal = calendar::Calendar::nyse();
    let s = cal.day(date).unwrap().session().unwrap().clone();
    let symbols = SYMBOLS
        .iter()
        .zip(opens)
        .map(|(name, open)| {
            let mut spec = SymbolSpec::new(name, *open);
            spec.volatility_bp = if *name == "NVDA" { 4 } else { 12 };
            spec
        })
        .collect();
    DaySpec {
        open: s.open,
        close: s.close,
        bar_seconds: 60,
        seed,
        symbols,
    }
}

/// A failure the test puts in on purpose, in New York time.
struct Outage {
    day: usize,
    from: (u32, u32),
    to: (u32, u32),
    check: Check,
}

struct Run {
    engine: Engine<Ai>,
    clock: Arc<TestClock>,
    t0: DateTime<Utc>,
    mono: Arc<AtomicU64>,
    calls: CallLog,
    /// Orders sent, counted at each minute: (minute, sent so far, exits so far).
    sent_at: Vec<(DateTime<Utc>, usize, usize)>,
    entries_open_at: Vec<(DateTime<Utc>, bool, bool)>,
    stall: Arc<Mutex<Option<u64>>>,
    supervisor: Option<Supervisor>,
}

impl Run {
    fn mono(&self) -> Millis {
        (self.clock.now() - self.t0).num_milliseconds() as Millis
    }

    /// The service's own checks, as its supervisor reports them every pass, except those failing now.
    fn report(&mut self, outages: &[Outage], day: usize, date: NaiveDate) {
        let now = self.clock.now();
        let mono = self.mono();
        // The loop beats before the watchdog's clock moves on, as the service's loop beats at each pass: the other
        // way round, the watchdog could look in between and see the night's gap as a hang.
        if let Some(s) = &self.supervisor {
            s.beat(mono);
        }
        self.mono.store(mono, Ordering::SeqCst);
        let down = |c: Check| {
            outages.iter().any(|o| {
                o.day == day
                    && o.check == c
                    && now >= et(date, o.from.0, o.from.1)
                    && now < et(date, o.to.0, o.to.1)
            })
        };
        if down(Check::Database) {
            self.engine
                .report(Check::Database, Status::Down("write failed".into()), mono);
        } else {
            self.engine.report(Check::Database, Status::Healthy, mono);
        }
        // A stale feed sends nothing: the report just stops coming.
        if !down(Check::MarketData) {
            self.engine.report(Check::MarketData, Status::Healthy, mono);
        }
        self.engine.report_skew(15, mono);
        self.engine.report_disk(d("48"), mono);
    }

    fn sent(&self) -> (usize, usize) {
        let all = self.engine.desk().sent_symbols().len();
        let exits = self
            .engine
            .journal()
            .iter()
            .filter(|n| matches!(n, Note::ExitStarted { .. }))
            .count();
        (all, exits)
    }
}

fn settings(limits: Limits) -> Settings {
    Settings {
        account: AccountId::from_u128(0xA1),
        bot: BotId::from_u128(0xB1),
        starting_cad: Decimal::from(100_000),
        limits,
        times: calendar::Schedule::default(),
        budget: ai::budget::BudgetPolicy::new(d("50"), 50, 80).unwrap(),
        call: ai::request::CallSettings {
            model: "claude-opus-5-5".into(),
            effort: "medium".into(),
            max_tokens: 4_000,
            cache_ttl: None,
            fallback: false,
        },
        spent_this_month_usd: Decimal::ZERO,
        strategies: ai::catalogue::Catalogue::every(),
    }
}

async fn run(outages: Vec<Outage>) -> Run {
    run_with(outages, |_| {}).await
}

async fn run_with(outages: Vec<Outage>, tweak: impl FnOnce(&mut Limits)) -> Run {
    let dates = sessions();
    assert_eq!(
        dates,
        [(12, 1), (12, 2), (12, 3), (12, 4), (12, 7)]
            .map(|(m, d)| NaiveDate::from_ymd_opt(2026, m, d).unwrap())
    );
    let t0 = et(dates[0], 7, 0);
    let clock = Arc::new(TestClock::at(t0));
    let calls = Arc::new(Mutex::new(Vec::new()));
    let ai: Ai = Box::new(advisor(calls.clone()));
    let mut limits = Limits::virtual_defaults(Decimal::from(100_000));
    limits.max_holding_days = 5;
    tweak(&mut limits);
    let settings = settings(limits);
    let mut engine = Engine::new(settings, ai, t0, 0).unwrap();
    for s in SYMBOLS {
        let (daily, volumes) = history(s, dates[0]);
        engine.seed_history(&sym(s), daily, volumes);
    }
    let symbols: Vec<Symbol> = SYMBOLS.iter().map(|s| sym(s)).collect();
    engine.approve(&symbols, t0);
    let mono = Arc::new(AtomicU64::new(0));
    let stall = Arc::new(Mutex::new(None));
    let (m, st) = (mono.clone(), stall.clone());
    let supervisor = Supervisor::start(
        move || m.load(Ordering::SeqCst),
        WATCHDOG_LIMIT,
        std::time::Duration::from_millis(1),
        move |age| *st.lock().unwrap() = Some(age),
    );
    let mut r = Run {
        engine,
        clock,
        t0,
        mono,
        calls,
        sent_at: Vec::new(),
        entries_open_at: Vec::new(),
        stall,
        supervisor: Some(supervisor),
    };
    // Each stock opens where it closed the day before.
    let mut opens = [14_940_i64, 39_840, 11_950];
    for (day, date) in dates.iter().enumerate() {
        let (mid, ask) = rate(day);
        r.engine.set_fx(mid, ask);
        let built = day_spec(*date, &opens, 7 + day as u64).build();
        let mut events = built.events.iter().peekable();
        let mut t = et(*date, 8, 0);
        let end = et(*date, 17, 10);
        while t <= end {
            r.clock.advance_to(t);
            while let Some(e) = events.peek() {
                let at = match e {
                    MarketEvent::Bar(b) => b.end(),
                    MarketEvent::Quote(q) => q.at,
                    _ => t,
                };
                if at > t {
                    break;
                }
                r.report(&outages, day, *date);
                let mono = r.mono();
                match events.next().unwrap() {
                    MarketEvent::Bar(b) => r.engine.bar(b, t, mono).await,
                    MarketEvent::Quote(q) => r.engine.quote(q, t, mono).await,
                    _ => {}
                }
            }
            r.report(&outages, day, *date);
            let mono = r.mono();
            r.engine.tick(t, mono).await;
            let (sent, exits) = r.sent();
            r.sent_at.push((t, sent, exits));
            let cx_entries = r.engine.entries_open();
            let sending = r
                .engine
                .monitor()
                .sending(ops::health::Env::Virtual, mono)
                .is_open();
            r.entries_open_at.push((t, cx_entries, sending));
            t += Duration::minutes(1);
        }
        for (i, s) in SYMBOLS.iter().enumerate() {
            let last = built
                .bars()
                .filter(|b| b.symbol.as_str() == *s)
                .last()
                .unwrap();
            opens[i] = (last.close * Decimal::ONE_HUNDRED).try_into().unwrap();
        }
    }
    r
}

fn window(r: &Run, day: usize, from: (u32, u32), to: (u32, u32)) -> (usize, usize, usize, usize) {
    let date = sessions()[day];
    let (a, b) = (et(date, from.0, from.1), et(date, to.0, to.1));
    let first = r.sent_at.iter().find(|(t, _, _)| *t >= a).unwrap();
    let last = r.sent_at.iter().rev().find(|(t, _, _)| *t < b).unwrap();
    (first.1, last.1, first.2, last.2)
}

#[tokio::test]
async fn five_days_on_the_simulator() {
    let outages = vec![
        // Tuesday 2 December: the database fails for five minutes in the morning.
        Outage {
            day: 1,
            from: (10, 40),
            to: (10, 45),
            check: Check::Database,
        },
        // Monday 7 December: the market data hub goes quiet for twenty minutes over the first bar's close, when
        // the morning's exits go.
        Outage {
            day: 4,
            from: (9, 25),
            to: (9, 45),
            check: Check::MarketData,
        },
    ];
    let mut r = run(outages).await;
    let e = &r.engine;
    let dates = sessions();

    // Trading happened.
    let ledger = e.desk().ledger();
    let trades = ledger.trades();
    let closed = trades.iter().filter(|t| t.closed.is_some()).count();
    println!(
        "{} trades, {} closed, {} held overnight, {} audit rows, {} AI calls",
        trades.len(),
        closed,
        trades
            .iter()
            .filter(|t| t.closed.as_ref().is_some_and(|c| c.held_overnight))
            .count(),
        e.audit().len(),
        e.calls().len()
    );
    for rep in e.reports() {
        println!("{}", rep.summary);
    }
    if std::env::var("FIVE_DAYS_AUDIT").is_ok() {
        for t in trades {
            println!(
                "{} {} {} bought {} sold {} closed {:?}",
                t.symbol,
                t.context.strategy.as_deref().unwrap_or("-"),
                t.opened_at,
                t.bought_qty,
                t.sold_qty,
                t.closed.as_ref().map(|c| c.at)
            );
        }
        for a in e.alerts() {
            println!("alert: {a}");
        }
        for c in e.calls() {
            println!(
                "call: {} {} {} {} {}",
                c.at,
                c.purpose.db_name(),
                c.attempt,
                c.outcome,
                c.cost_usd
            );
        }
        for n in e.journal() {
            if !matches!(n, Note::Rejected { .. } | Note::Ignored { .. }) {
                println!("{n:?}");
            }
        }
        for row in e.audit().rows() {
            println!(
                "{} {} {:?} {}",
                row.seq, row.at, row.event.actor, row.event.action
            );
            println!("    {}", row.event.details_json.as_deref().unwrap_or(""));
        }
    }
    assert!(closed >= 5, "{closed} trades closed");

    // 1. The audit chain verifies, and holds the day's rows.
    let v = e.audit().verify();
    assert!(v.is_whole(), "{v:?}");
    assert_eq!(v.rows_checked as usize, e.audit().len());
    let actions: Vec<&str> = e
        .audit()
        .rows()
        .iter()
        .map(|r| r.event.action.as_str())
        .collect();
    let count = |a: &str| actions.iter().filter(|x| **x == a).count();
    assert_eq!(actions[0], "START");
    assert_eq!(count("APPROVE_STOCK"), 3);
    assert_eq!(count("SUMMARY"), 5);
    assert!(count("RECONCILED") >= 5);
    assert!(count("ASSIGNMENT") >= 3);
    // Each assignment keeps the model's own reason, which the overview shows beside it.
    assert!(
        e.audit()
            .rows()
            .iter()
            .filter(|r| r.event.action == "ASSIGNMENT")
            .all(|r| r
                .event
                .details_json
                .as_deref()
                .and_then(|d| serde_json::from_str::<serde_json::Value>(d).ok())
                .is_some_and(|d| d["explanation"].as_str().is_some_and(|e| !e.is_empty())))
    );
    assert!(e.audit().rows().iter().any(|r| r.event.actor == Actor::Ai));

    // 2. The database outage: the trigger, entries suspended with the check behind it, and nothing sent.
    let db_raised = e.audit().rows().iter().find(|r| {
        r.event.action == "TRIGGER_RAISED"
            && r.event
                .details_json
                .as_deref()
                .is_some_and(|j| j.contains("DATABASE"))
    });
    assert!(db_raised.is_some(), "the database trigger was raised");
    assert!(e.audit().rows().iter().any(|r| {
        r.event.action == "ENTRIES_SUSPENDED"
            && r.event
                .details_json
                .as_deref()
                .is_some_and(|j| j.contains("Database"))
    }));
    let (before, after, _, _) = window(&r, 1, (10, 40), (10, 45));
    assert_eq!(before, after, "nothing is sent while the database is down");
    for (t, entries, sending) in &r.entries_open_at {
        if *t >= et(dates[1], 10, 40) && *t < et(dates[1], 10, 45) {
            assert!(!entries && !sending, "at {t}");
        }
    }
    // It clears after 60 s of good writes and a clean reconciliation, and entries resume.
    let resumed = e.audit().rows().iter().any(|r| {
        r.event.action == "TRIGGER_CLEARED"
            && r.event
                .details_json
                .as_deref()
                .is_some_and(|j| j.contains("DATABASE"))
            && r.at >= et(dates[1], 10, 46)
            && r.at <= et(dates[1], 10, 52)
    });
    assert!(resumed, "the database trigger cleared");

    // 3. Market data stale over the first bar's close: entries stop, sending doesn't, and the exits go.
    for (t, entries, sending) in &r.entries_open_at {
        if *t >= et(dates[4], 9, 26) && *t < et(dates[4], 9, 45) {
            assert!(!entries && *sending, "at {t}");
        }
    }
    let (_, _, exits_before, exits_after) = window(&r, 4, (9, 26), (9, 45));
    assert!(
        exits_after > exits_before,
        "exits went while market data was stale"
    );

    // 4. The after-close reconciliation is clean every day, and the snapshots add up.
    assert_eq!(e.reports().len(), 5);
    let mut prev = None;
    for (rep, date) in e.reports().iter().zip(&dates) {
        assert_eq!(rep.session, *date);
        assert!(rep.differences.is_empty(), "{date}: {:?}", rep.differences);
        let s = &rep.snapshot;
        let e0 = prev
            .as_ref()
            .map_or(Decimal::ZERO, |p: &engine::snapshot::Snapshot| p.equity_cad);
        assert_eq!(
            s.equity_cad - e0,
            s.flows_cad + s.trading_pnl_cad + s.fx_pnl_cad,
            "{date}"
        );
        assert_eq!(
            s.fx_pnl_cad,
            fx_from_rates(ledger, prev.as_ref(), s),
            "{date}"
        );
        assert!(rep.review.is_some(), "{date}: the review");
        prev = Some(s.clone());
    }
    assert!(
        e.reports()
            .iter()
            .skip(1)
            .any(|r| !r.snapshot.fx_pnl_cad.is_zero()),
        "a currency move shows as FX"
    );

    // 5. The AI: one corrective retry on the third morning, and the defaults when the fourth day's call failed.
    let calls = r.calls.lock().unwrap().clone();
    let mornings: Vec<_> = calls.iter().filter(|(p, _)| p.0 == "MORNING").collect();
    assert_eq!(mornings.len(), 6, "five mornings, one retried");
    assert!(mornings.iter().filter(|(_, c)| c.is_some()).count() == 1);
    assert!(e.calls().iter().any(|c| c.outcome == "INVALID_ENVELOPE"));
    assert!(
        e.calls()
            .iter()
            .any(|c| c.outcome == "TIMEOUT" && c.purpose == ai::Purpose::HoldExit)
    );
    assert!(
        e.alerts()
            .iter()
            .any(|a| a.contains("HOLD_EXIT call failed"))
    );
    let spent: Decimal = e.calls().iter().map(|c| c.cost_usd).sum();
    assert!(spent < d("50"));

    // 6. Never sold more than was bought, and the bot ends Running with no trigger.
    for t in trades {
        assert!(t.sold_qty <= t.bought_qty);
    }
    assert_eq!(e.bot().state(), State::Running, "{:?}", e.bot().triggers());
    assert_eq!(e.bot().triggers(), &BTreeSet::<Trigger>::new());

    // 7. The watchdog stayed quiet while the loop beat, and the shutdown is not a hang.
    assert_eq!(*r.stall.lock().unwrap(), None);
    let sup = r.supervisor.take().unwrap();
    let mono = r.mono.clone();
    sup.shutdown(|| {
        mono.fetch_add(600_000, Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_millis(20));
    });
    assert_eq!(*r.stall.lock().unwrap(), None);
    let end = r.clock.now();
    r.engine.shutdown(end);
    assert_eq!(r.engine.bot().state(), State::Stopped);
    assert_eq!(r.engine.audit().rows().last().unwrap().event.action, "STOP");
    assert!(r.engine.audit().verify().is_whole());
}

#[tokio::test]
async fn the_same_run_twice_is_the_same() {
    let a = run(Vec::new()).await;
    let b = run(Vec::new()).await;
    assert_eq!(a.engine.audit().anchor(), b.engine.audit().anchor());
    assert_eq!(
        a.engine.desk().ledger().entries(),
        b.engine.desk().ledger().entries()
    );
    assert_eq!(a.engine.snapshots(), b.engine.snapshots());
}

/// The daily loss limit (Doc 7, RISK-1), set at 0.13% (CAD 130) so the first day's trade passes R05 (its planned
/// loss at the stop is about CAD 125) but its stop fills lower, so the day's loss reaches the limit: entries stop
/// for the rest of that day, and the limit lifts at the next session's open, not before.
#[tokio::test]
async fn the_daily_loss_limit_stops_entries_until_the_next_session() {
    let r = run_with(Vec::new(), |l| l.max_daily_loss_pct = d("0.13")).await;
    let e = &r.engine;
    let dates = sessions();
    let rows = e.audit().rows();
    let detail = |row: &ops::audit::Row| -> Value {
        serde_json::from_str(row.event.details_json.as_deref().unwrap_or("null")).unwrap()
    };
    let raised: Vec<&ops::audit::Row> = rows
        .iter()
        .filter(|row| {
            row.event.action == "TRIGGER_RAISED" && detail(row)["trigger"] == "DAILY_LOSS"
        })
        .collect();
    assert!(!raised.is_empty(), "the limit was never reached");
    let first = raised[0];
    let day_of = |t: DateTime<Utc>| t.with_timezone(&New_York).date_naive();
    let raised_on = day_of(first.at);
    let loss = d(detail(first)["trading_pnl_cad"].as_str().unwrap());
    assert!(loss <= d("-130"), "raised at {loss}, the limit is CAD 130");
    // No entry for the rest of that day.
    let late: Vec<&Note> = e
        .journal()
        .iter()
        .filter(
            |n| matches!(n, Note::Entered { at, .. } if *at > first.at && day_of(*at) == raised_on),
        )
        .collect();
    assert!(late.is_empty(), "entries after the limit: {late:?}");
    let closed_after = r
        .entries_open_at
        .iter()
        .filter(|(t, _, _)| *t > first.at && day_of(*t) == raised_on)
        .all(|(_, entries, _)| !entries);
    assert!(closed_after, "entries opened again the same day");
    // It lifts at the next session's open, with its own row.
    let next = dates.iter().find(|d| **d > raised_on).copied().unwrap();
    let cleared = rows
        .iter()
        .find(|row| {
            row.seq > first.seq
                && row.event.action == "TRIGGER_CLEARED"
                && detail(row)["trigger"] == "DAILY_LOSS"
        })
        .expect("the limit lifted");
    assert_eq!(cleared.at, et(next, 9, 30), "it lifts at the open");
    assert!(
        r.entries_open_at
            .iter()
            .any(|(t, entries, _)| *t >= et(next, 9, 30) && day_of(*t) == next && *entries),
        "entries open again on {next}"
    );
    assert!(e.audit().verify().is_whole());
    assert_eq!(e.bot().state(), State::Running);
}

/// One day of prices through the engine, minute by minute from `from` to `until` ET, with every check healthy.
/// Prices before `from` are left out, as an earlier call sent them.
async fn drive_day(
    e: &mut Engine<Ai>,
    t0: DateTime<Utc>,
    date: NaiveDate,
    spec: DaySpec,
    from: (u32, u32),
    until: (u32, u32),
) {
    let built = spec.build();
    let start = et(date, from.0, from.1);
    let mut events = built
        .events
        .iter()
        .filter(|ev| match ev {
            MarketEvent::Bar(b) => b.end() > start - Duration::minutes(1),
            MarketEvent::Quote(q) => q.at > start - Duration::minutes(1),
            _ => true,
        })
        .peekable();
    let mut t = start;
    while t <= et(date, until.0, until.1) {
        let mono = (t - t0).num_milliseconds() as Millis;
        e.report(Check::Database, Status::Healthy, mono);
        e.report(Check::MarketData, Status::Healthy, mono);
        e.report_skew(15, mono);
        e.report_disk(d("48"), mono);
        while let Some(ev) = events.peek() {
            let at = match ev {
                MarketEvent::Bar(b) => b.end(),
                MarketEvent::Quote(q) => q.at,
                _ => t,
            };
            if at > t {
                break;
            }
            match events.next().unwrap() {
                MarketEvent::Bar(b) => e.bar(b, t, mono).await,
                MarketEvent::Quote(q) => e.quote(q, t, mono).await,
                _ => {}
            }
        }
        e.tick(t, mono).await;
        t += Duration::minutes(1);
    }
}

/// A Virtual engine as the five-day run starts it, at 7:00 ET on `first`, its stocks approved.
fn started(limits: Limits, first: NaiveDate) -> Engine<Ai> {
    let t0 = et(first, 7, 0);
    let ai: Ai = Box::new(advisor(Arc::new(Mutex::new(Vec::new()))));
    let mut e = Engine::new(settings(limits), ai, t0, 0).unwrap();
    for s in SYMBOLS {
        let (daily, volumes) = history(s, first);
        e.seed_history(&sym(s), daily, volumes);
    }
    let symbols: Vec<Symbol> = SYMBOLS.iter().map(|s| sym(s)).collect();
    e.approve(&symbols, t0);
    e
}

/// Doc 7's drawdown limit, set at 0.1% so the first day's stop-out reaches it: it latches, survives the night, and
/// once you resolve it a new drawdown period starts from today's trading equity, so it doesn't block again at once.
#[tokio::test]
async fn resolving_the_drawdown_limit_starts_a_new_drawdown_period() {
    let dates = sessions();
    let t0 = et(dates[0], 7, 0);
    let mut limits = Limits::virtual_defaults(Decimal::from(100_000));
    limits.max_drawdown_pct = d("0.1");
    let mut e = started(limits, dates[0]);
    let (mid, ask) = rate(0);
    e.set_fx(mid, ask);
    let first = [14_940_i64, 39_840, 11_950];
    // The stop-out at 10:22 reaches the limit.
    drive_day(
        &mut e,
        t0,
        dates[0],
        day_spec(dates[0], &first, 7),
        (8, 0),
        (11, 0),
    )
    .await;
    let raised = |e: &Engine<Ai>| -> usize {
        e.audit()
            .rows()
            .iter()
            .filter(|r| {
                r.event.action == "TRIGGER_RAISED"
                    && r.event
                        .details_json
                        .as_deref()
                        .is_some_and(|j| j.contains("DRAWDOWN"))
            })
            .count()
    };
    assert_eq!(raised(&e), 1, "the limit was reached");
    assert!(e.bot().triggers().contains(&Trigger::Drawdown));
    assert_eq!(e.bot().state(), State::Suspended);
    let before = e.figures();
    assert!(before.drawdown_pct >= d("0.1"), "{}", before.drawdown_pct);

    // You review and resolve it at 11:00, then resume: a new period starts at today's trading equity.
    let t = et(dates[0], 11, 0);
    let mono = (t - t0).num_milliseconds() as Millis;
    e.resolve(Trigger::Drawdown, t, mono).await.unwrap();
    e.resume(t).unwrap();
    assert_eq!(e.bot().state(), State::Running);
    let after = e.figures();
    assert_eq!(after.drawdown_pct, Decimal::ZERO);
    assert_eq!(after.high_water_mark_cad, before.trading_equity_cad);
    let actions: Vec<&str> = e
        .audit()
        .rows()
        .iter()
        .map(|r| r.event.action.as_str())
        .collect();
    let i = actions
        .iter()
        .position(|a| *a == "TRIGGER_RESOLVED")
        .unwrap();
    assert_eq!(
        &actions[i..i + 3],
        ["TRIGGER_RESOLVED", "DRAWDOWN_PERIOD_RESET", "RESUME"]
    );

    // The day's snapshot carries the new period, and the next day doesn't block again at the open.
    drive_day(
        &mut e,
        t0,
        dates[0],
        day_spec(dates[0], &first, 7),
        (11, 1),
        (17, 10),
    )
    .await;
    let s1 = e.snapshots().last().unwrap().clone();
    assert_eq!(
        s1.high_water_mark_cad,
        before.trading_equity_cad.max(s1.trading_equity_cad)
    );
    let (mid, ask) = rate(1);
    e.set_fx(mid, ask);
    drive_day(
        &mut e,
        t0,
        dates[1],
        day_spec(dates[1], &first, 8),
        (8, 0),
        (10, 0),
    )
    .await;
    assert_eq!(raised(&e), 1, "not blocked again at once");
    assert!(e.bot().triggers().is_empty(), "{:?}", e.bot().triggers());
    assert!(e.entries_open());
    assert!(e.audit().verify().is_whole());
}

/// The dashboard's hold panel clears the drawdown limit in one step: resolved, a new period, Running. What has a
/// screen of its own, or isn't raised, is refused with an audit row and an alert, and a halt still raised keeps the
/// bot suspended.
#[tokio::test]
async fn the_hold_panel_clears_the_drawdown_limit_and_only_what_it_owns() {
    let dates = sessions();
    let t0 = et(dates[0], 7, 0);
    let mut limits = Limits::virtual_defaults(Decimal::from(100_000));
    limits.max_drawdown_pct = d("0.1");
    let mut e = started(limits, dates[0]);
    let (mid, ask) = rate(0);
    e.set_fx(mid, ask);
    let first = [14_940_i64, 39_840, 11_950];
    drive_day(
        &mut e,
        t0,
        dates[0],
        day_spec(dates[0], &first, 7),
        (8, 0),
        (11, 0),
    )
    .await;
    assert!(e.bot().triggers().contains(&Trigger::Drawdown));
    let t = et(dates[0], 11, 0);
    let mono = (t - t0).num_milliseconds() as Millis;
    let refused = |e: &Engine<Ai>| -> Vec<Value> {
        e.audit()
            .rows()
            .iter()
            .filter(|r| r.event.action == "HOLD_CLEAR_REFUSED")
            .map(|r| serde_json::from_str(r.event.details_json.as_deref().unwrap()).unwrap())
            .collect()
    };

    // Not the panel's to clear, and not raised.
    let alerts = e.alerts().len();
    assert!(
        e.clear_hold(Trigger::ReconMismatch, "ravni", t, mono)
            .await
            .is_err()
    );
    assert!(
        e.clear_hold(Trigger::ActorFault, "ravni", t, mono)
            .await
            .unwrap_err()
            .contains("not raised")
    );
    assert_eq!(e.bot().state(), State::Suspended);
    let r = refused(&e);
    assert_eq!(r.len(), 2);
    assert_eq!(r[0]["trigger"], "RECON_MISMATCH");
    assert_eq!(r[0]["by"], "ravni");
    assert_eq!(r[1]["trigger"], "ACTOR_FAULT");
    assert_eq!(e.alerts().len(), alerts + 2);

    // With a halt raised too, the drawdown is cleared but the bot waits for the halt's own resume.
    e.halt(Actor::User, t, mono).await;
    e.clear_hold(Trigger::Drawdown, "ravni", t, mono)
        .await
        .unwrap();
    assert!(!e.bot().triggers().contains(&Trigger::Drawdown));
    assert_eq!(e.bot().state(), State::Suspended);
    assert!(
        e.clear_hold(Trigger::Halt, "ravni", t, mono).await.is_err(),
        "a halt is resumed on the halt bar"
    );
    e.resolve(Trigger::Halt, t, mono).await.unwrap();
    e.resume(t).unwrap();
    assert_eq!(e.bot().state(), State::Running);
    assert_eq!(e.figures().drawdown_pct, Decimal::ZERO);
    assert!(e.audit().verify().is_whole());
}

/// The same, with nothing else raised: one press and the bot runs.
#[tokio::test]
async fn one_press_on_the_hold_panel_runs_the_bot_again() {
    let dates = sessions();
    let t0 = et(dates[0], 7, 0);
    let mut limits = Limits::virtual_defaults(Decimal::from(100_000));
    limits.max_drawdown_pct = d("0.1");
    let mut e = started(limits, dates[0]);
    let (mid, ask) = rate(0);
    e.set_fx(mid, ask);
    let first = [14_940_i64, 39_840, 11_950];
    drive_day(
        &mut e,
        t0,
        dates[0],
        day_spec(dates[0], &first, 7),
        (8, 0),
        (11, 0),
    )
    .await;
    assert_eq!(e.bot().state(), State::Suspended);
    let t = et(dates[0], 11, 0);
    let mono = (t - t0).num_milliseconds() as Millis;
    e.clear_hold(Trigger::Drawdown, "ravni", t, mono)
        .await
        .unwrap();
    assert_eq!(e.bot().state(), State::Running);
    let actions: Vec<&str> = e
        .audit()
        .rows()
        .iter()
        .map(|r| r.event.action.as_str())
        .collect();
    let i = actions
        .iter()
        .position(|a| *a == "TRIGGER_RESOLVED")
        .unwrap();
    assert_eq!(
        &actions[i..i + 3],
        ["TRIGGER_RESOLVED", "DRAWDOWN_PERIOD_RESET", "RESUME"]
    );
    assert_eq!(e.figures().drawdown_pct, Decimal::ZERO);
}

/// Doc 1's criterion 7 through the whole engine. Thanksgiving week 2026: the prices that trade on Wednesday
/// 25 November are sent again on Thursday, the holiday, as if a feed sent them, and trade nothing; on Friday's early
/// close (1:00 PM ET) the cutoff is 12:45, the hold-or-exit call 12:30 and the review 1:05.
#[tokio::test]
async fn no_entries_on_thanksgiving_and_the_early_close_the_day_after() {
    let wed = NaiveDate::from_ymd_opt(2026, 11, 25).unwrap();
    let (thu, fri) = (wed + Duration::days(1), wed + Duration::days(2));
    let cal = calendar::Calendar::nyse();
    assert!(
        cal.day(thu).unwrap().session().is_none(),
        "Thanksgiving is a holiday"
    );
    let t0 = et(wed, 7, 0);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let ai: Ai = Box::new(advisor(calls.clone()));
    let mut limits = Limits::virtual_defaults(Decimal::from(100_000));
    limits.max_holding_days = 5;
    let mut e = Engine::new(settings(limits), ai, t0, 0).unwrap();
    for s in SYMBOLS {
        let (daily, volumes) = history(s, wed);
        e.seed_history(&sym(s), daily, volumes);
    }
    let symbols: Vec<Symbol> = SYMBOLS.iter().map(|s| sym(s)).collect();
    e.approve(&symbols, t0);
    e.set_fx(d("1.3950"), d("1.3955"));

    // Wednesday has the five-day run's second day of prices, when NVDA breaks out and is held for days, so a
    // position is still open at Friday's hold-or-exit call.
    let first = [14_940_i64, 39_840, 11_950];
    let day1 = day_spec(wed, &first, 7).build();
    let opens: Vec<i64> = SYMBOLS
        .iter()
        .map(|s| {
            let last = day1
                .bars()
                .filter(|b| b.symbol.as_str() == *s)
                .last()
                .unwrap();
            (last.close * Decimal::ONE_HUNDRED).try_into().unwrap()
        })
        .collect();
    let opens: [i64; 3] = opens.try_into().unwrap();
    let mut holiday = day_spec(wed, &opens, 8);
    holiday.open += Duration::days(1);
    holiday.close += Duration::days(1);
    let days = [
        (wed, day_spec(wed, &opens, 8)),
        (thu, holiday),
        (fri, day_spec(fri, &opens, 9)),
    ];
    for (date, spec) in days {
        drive_day(&mut e, t0, date, spec, (8, 0), (17, 10)).await;
    }
    // Friday's session stays the engine's day until Monday's scanner.
    let friday_plan = e.day_plan().cloned();
    let day_of = |t: DateTime<Utc>| t.with_timezone(&New_York).date_naive();
    let entries_on = |date: NaiveDate| {
        e.journal()
            .iter()
            .filter(|n| matches!(n, Note::Entered { at, .. } if day_of(*at) == date))
            .count()
    };
    // The same prices trade on Wednesday, and nothing at all happens on Thursday.
    assert!(entries_on(wed) > 0, "Wednesday's prices trade");
    assert_eq!(entries_on(thu), 0, "no entries on Thanksgiving");
    assert!(
        e.calls().iter().all(|c| day_of(c.at) != thu),
        "no AI calls on Thanksgiving"
    );
    assert!(
        e.audit().rows().iter().all(|r| day_of(r.at) != thu),
        "nothing to record on Thanksgiving"
    );

    // Friday closes at 1:00 PM: the cutoff at 12:45 and the hold-or-exit call at 12:30.
    let plan = friday_plan.expect("Friday has a session");
    assert_eq!(plan.close, et(fri, 13, 0));
    assert_eq!(plan.entry_cutoff, et(fri, 12, 45));
    assert_eq!(plan.hold_or_exit, et(fri, 12, 30));
    assert_eq!(plan.after_close, et(fri, 13, 5));
    let late: Vec<&Note> = e
        .journal()
        .iter()
        .filter(|n| matches!(n, Note::Entered { at, .. } if day_of(*at) == fri && *at >= et(fri, 12, 45)))
        .collect();
    assert!(late.is_empty(), "entries after the cutoff: {late:?}");
    let review = e
        .calls()
        .iter()
        .find(|c| day_of(c.at) == fri && c.purpose.db_name() == "DAILY_REVIEW")
        .expect("Friday's review");
    assert_eq!(review.at, et(fri, 13, 5));
    // NVDA, bought on Wednesday, is still held on Friday: the hold-or-exit call goes at 12:30, and its decision
    // is recorded then.
    let hold_exit: Vec<DateTime<Utc>> = e
        .calls()
        .iter()
        .filter(|c| day_of(c.at) == fri && c.purpose.db_name() == "HOLD_EXIT")
        .map(|c| c.at)
        .collect();
    assert_eq!(hold_exit, [et(fri, 12, 30)]);
    let decided: Vec<DateTime<Utc>> = e
        .audit()
        .rows()
        .iter()
        .filter(|r| {
            day_of(r.at) == fri
                && r.event.action == "HOLD_OR_EXIT"
                && r.event
                    .details_json
                    .as_deref()
                    .is_some_and(|j| j.contains("\"call\":\"HOLD_EXIT\""))
        })
        .map(|r| r.at)
        .collect();
    assert!(
        !decided.is_empty() && decided.iter().all(|t| *t == et(fri, 12, 30)),
        "{decided:?}"
    );
    assert!(e.audit().verify().is_whole());
    assert!(
        e.reports().iter().all(|r| r.differences.is_empty()),
        "every reconciliation is clean"
    );
    if std::env::var("FIVE_DAYS_AUDIT").is_ok() {
        for n in e.journal() {
            if matches!(n, Note::Entered { .. } | Note::Closed { .. }) {
                println!("{n:?}");
            }
        }
        for r in e.audit().rows() {
            println!(
                "{} {} {}",
                r.at,
                r.event.action,
                r.event.details_json.as_deref().unwrap_or("")
            );
        }
    }
}

// ------------------------------------------------------------------ B52: the universe, earnings and corporate actions

/// The sessions in `days` (counted from the first), each stock opening where it closed unless `before(e, day,
/// dates)`, run at 7:00 ET each day, gives the day's opens. Earlier sessions only carry their closes on.
async fn drive_days(
    e: &mut Engine<Ai>,
    days: std::ops::Range<usize>,
    mut before: impl FnMut(&mut Engine<Ai>, usize, &[NaiveDate]) -> Option<[i64; 3]>,
) -> Vec<NaiveDate> {
    let dates = sessions();
    let t0 = et(dates[0], 7, 0);
    let mut opens = [14_940_i64, 39_840, 11_950];
    for (day, date) in dates.iter().enumerate().take(days.end) {
        let run = days.contains(&day);
        if run {
            let (mid, ask) = rate(day);
            e.set_fx(mid, ask);
            if let Some(o) = before(e, day, &dates) {
                opens = o;
            }
        }
        let spec = day_spec(*date, &opens, 7 + day as u64);
        let built = spec.clone().build();
        if run {
            drive_day(e, t0, *date, spec, (8, 0), (17, 10)).await;
        }
        for (i, s) in SYMBOLS.iter().enumerate() {
            let last = built
                .bars()
                .filter(|b| b.symbol.as_str() == *s)
                .last()
                .unwrap();
            opens[i] = (last.close * Decimal::ONE_HUNDRED).try_into().unwrap();
        }
    }
    dates
}

fn entered(e: &Engine<Ai>) -> Vec<(String, DateTime<Utc>)> {
    e.journal()
        .iter()
        .filter_map(|n| match n {
            Note::Entered { symbol, at, .. } => Some((symbol.as_str().to_string(), *at)),
            _ => None,
        })
        .collect()
}

fn universe_engine() -> Engine<Ai> {
    let dates = sessions();
    let t0 = et(dates[0], 7, 0);
    let ai: Ai = Box::new(advisor(Arc::new(Mutex::new(Vec::new()))));
    let mut e = Engine::new(
        settings(Limits::virtual_defaults(Decimal::from(100_000))),
        ai,
        t0,
        0,
    )
    .unwrap();
    for s in SYMBOLS {
        let (daily, volumes) = history(s, dates[0]);
        e.seed_history(&sym(s), daily, volumes);
    }
    e
}

fn hold_or_exit_rows(e: &Engine<Ai>) -> Vec<Value> {
    e.audit()
        .rows()
        .iter()
        .filter(|r| r.event.action == "HOLD_OR_EXIT")
        .map(|r| serde_json::from_str(r.event.details_json.as_deref().unwrap()).unwrap())
        .collect()
}

/// B52's done-when: the scanner's list waits for your approval, and an unapproved stock is never traded. AAPL is
/// watched but not tradeable for two days and MSFT not approved at all, while the same prices traded AAPL on both
/// days when it was approved; on the fourth day you approve AAPL for that day, and it trades.
#[tokio::test]
async fn a_stock_is_traded_only_on_an_approval_in_force_that_lets_it_trade() {
    use engine::universe::Approval;
    let mut e = universe_engine();
    let dates = drive_days(&mut e, 0..4, |e, day, dates| {
        let t = et(dates[day], 7, 0);
        let mut all = vec![Approval::standing(sym("NVDA"))];
        for d in &dates[..2] {
            all.push(Approval {
                symbol: sym("AAPL"),
                day: Some(*d),
                can_monitor: true,
                can_trade: false,
            });
        }
        if day == 3 {
            all.push(Approval {
                symbol: sym("AAPL"),
                day: Some(dates[3]),
                can_monitor: true,
                can_trade: true,
            });
        }
        e.set_universe(all, t);
        None
    })
    .await;
    let entries = entered(&e);
    let on = |s: &str, d: NaiveDate| {
        entries
            .iter()
            .any(|(x, at)| x == s && at.with_timezone(&New_York).date_naive() == d)
    };
    assert!(!entries.iter().any(|(s, _)| s == "MSFT"), "{entries:?}");
    assert!(
        !on("AAPL", dates[0]) && !on("AAPL", dates[1]),
        "{entries:?}"
    );
    assert!(
        on("NVDA", dates[1]),
        "the tradeable stock still trades: {entries:?}"
    );
    assert!(
        on("AAPL", dates[3]),
        "approved for the day, it trades: {entries:?}"
    );
    // The strategy wanted AAPL on the first days; the risk check refused it as not approved for trading.
    let refused = e
        .journal()
        .iter()
        .filter(|n| {
            matches!(n, Note::Rejected { symbol, rule, .. }
                if symbol.as_str() == "AAPL" && *rule == "R08_STOCK_ALLOWED")
        })
        .count();
    assert!(refused >= 2, "{refused}");
    // The engine audits what changes for the day it is on; approvals for other days have their own rows where you
    // make them (trd.UniverseEntry's).
    let acts: Vec<String> = e
        .audit()
        .rows()
        .iter()
        .filter(|r| r.event.action.ends_with("_STOCK"))
        .map(|r| {
            let v: Value = serde_json::from_str(r.event.details_json.as_deref().unwrap()).unwrap();
            format!("{} {}", r.event.action, v["symbol"].as_str().unwrap())
        })
        .collect();
    assert_eq!(acts, ["APPROVE_STOCK AAPL", "APPROVE_STOCK NVDA"]);
    assert!(e.audit().verify().is_whole());
}

/// Doc 8, 8.11 and Doc 7's hard exit: NVDA, bought on 2 December, reports before the 3 December open, so the 3:30
/// call closes it instead of asking the AI; a date you enter elsewhere moves the rule. The AI is told the days.
#[tokio::test]
async fn a_held_stock_reporting_before_the_next_open_is_closed_at_the_hold_or_exit_call() {
    use calendar::earnings::{Release, Source, Timing};
    let mut e = universe_engine();
    let symbols: Vec<Symbol> = SYMBOLS.iter().map(|s| sym(s)).collect();
    e.approve(&symbols, et(sessions()[0], 7, 0));
    let dates = sessions();
    let release = |d: NaiveDate, timing: Timing, source: Source| Release {
        date: d,
        timing,
        source,
    };
    e.set_earnings(
        &sym("NVDA"),
        vec![release(dates[2], Timing::Unknown, Source::AlphaVantage)],
    );
    assert_eq!(
        e.earn_days(&sym("NVDA")),
        2,
        "two sessions away on 1 December"
    );
    assert_eq!(e.earn_days(&sym("AAPL")), -1, "no date known");
    assert_eq!(e.earnings_before_next_open(&sym("AAPL")), None);
    drive_days(&mut e, 0..2, |_, _, _| None).await;
    let rows = hold_or_exit_rows(&e);
    assert!(
        rows.iter()
            .any(|v| v["symbol"] == "NVDA" && v["action"] == "EXIT" && v["rule"] == "EARNINGS"),
        "{rows:?}"
    );
    let closed = e.journal().iter().any(|n| {
        matches!(n, Note::Closed { symbol, at, .. }
            if symbol.as_str() == "NVDA" && at.with_timezone(&New_York).date_naive() == dates[1])
    });
    assert!(closed, "closed on 2 December");
    assert!(e.desk().ledger().position(&sym("NVDA")).is_none());

    // Your date says next week, after the close: the same prices hold NVDA overnight.
    let mut e = universe_engine();
    e.approve(&symbols, et(dates[0], 7, 0));
    e.set_earnings(
        &sym("NVDA"),
        vec![
            release(dates[2], Timing::Unknown, Source::AlphaVantage),
            release(dates[4], Timing::AfterClose, Source::Manual),
        ],
    );
    drive_days(&mut e, 0..2, |_, _, _| None).await;
    assert!(e.desk().ledger().position(&sym("NVDA")).is_some(), "held");
    assert!(
        !hold_or_exit_rows(&e)
            .iter()
            .any(|v| v["rule"] == "EARNINGS")
    );
}

/// Doc 9, 9.7: a dividend is credited on its pay date for the shares held at the close before its ex-date; a split
/// on the next session closes the position at the 3:30 call; and a held stock that opens more than 30% away with
/// nothing recorded alerts you and pauses its entries until you confirm, while its stop still works.
#[tokio::test]
async fn dividends_are_credited_splits_are_stepped_around_and_a_missed_split_pauses_the_stock() {
    use engine::universe::{ActionKind, CorporateAction};
    let symbols: Vec<Symbol> = SYMBOLS.iter().map(|s| sym(s)).collect();
    let dates = sessions();

    // NVDA, held from 2 December: 0.25 a share, ex 3 December, paid 4 December. AAPL's isn't held overnight.
    let mut e = universe_engine();
    e.approve(&symbols, et(dates[0], 7, 0));
    e.set_corporate_actions(vec![
        CorporateAction {
            id: 0xD1,
            symbol: sym("NVDA"),
            ex_date: dates[2],
            kind: ActionKind::Dividend {
                cash_per_share: d("0.25"),
                pay_date: dates[3],
            },
        },
        CorporateAction {
            id: 0xD2,
            symbol: sym("AAPL"),
            ex_date: dates[2],
            kind: ActionKind::Dividend {
                cash_per_share: d("0.26"),
                pay_date: dates[2],
            },
        },
    ]);
    drive_days(&mut e, 0..3, |_, _, _| None).await;
    let dividends = |e: &Engine<Ai>| -> Vec<Decimal> {
        e.desk()
            .ledger()
            .entries()
            .iter()
            .filter(|x| x.kind == execution::ledger::EntryKind::Dividend)
            .map(|x| x.amount)
            .collect()
    };
    assert!(dividends(&e).is_empty(), "not before the pay date");
    let qty = e.desk().ledger().position(&sym("NVDA")).unwrap().qty;
    drive_days(&mut e, 3..4, |_, _, _| None).await;
    assert_eq!(dividends(&e), [qty * d("0.25")], "{qty} shares");
    assert!(e.desk().ledger().check().is_ok());
    assert_eq!(
        e.audit()
            .rows()
            .iter()
            .filter(|r| r.event.action == "DIVIDEND_CREDITED")
            .count(),
        1
    );

    // A 4-for-1 split of NVDA on 3 December: closed at the 2 December call.
    let mut e = universe_engine();
    e.approve(&symbols, et(dates[0], 7, 0));
    e.set_corporate_actions(vec![CorporateAction {
        id: 0x51,
        symbol: sym("NVDA"),
        ex_date: dates[2],
        kind: ActionKind::Split { ratio: d("4") },
    }]);
    drive_days(&mut e, 0..2, |_, _, _| None).await;
    let rows = hold_or_exit_rows(&e);
    assert!(
        rows.iter().any(|v| v["symbol"] == "NVDA"
            && v["action"] == "EXIT"
            && v["rule"] == "SPLIT_BEFORE_NEXT_OPEN"),
        "{rows:?}"
    );
    assert!(e.desk().ledger().position(&sym("NVDA")).is_none());

    // The same split, not recorded: NVDA opens at a quarter of its close. An alert, and its entries pause.
    let mut e = universe_engine();
    e.approve(&symbols, et(dates[0], 7, 0));
    let mut last_close = Decimal::ZERO;
    drive_days(&mut e, 0..3, |e, day, _| {
        if day == 2 {
            last_close = e.desk().last_close(&sym("NVDA")).unwrap();
            let quarter: i64 = (last_close * Decimal::ONE_HUNDRED / d("4"))
                .round()
                .try_into()
                .unwrap();
            Some([14_940, 39_840, quarter])
        } else {
            None
        }
    })
    .await;
    assert!(
        e.alerts()
            .iter()
            .any(|a| a.starts_with("NVDA opened at") && a.contains("more than 30% away")),
        "{:?}",
        e.alerts()
    );
    assert!(
        e.desk()
            .blocks(&sym("NVDA"))
            .contains(&engine::desk::Block::Gap)
    );
    // AAPL and MSFT opened where the test put them, within 30%: nothing for them.
    assert!(e.desk().blocks(&sym("AAPL")).is_empty());
    assert!(e.confirm_gap(&sym("NVDA"), et(dates[2], 16, 0)));
    assert!(e.desk().blocks(&sym("NVDA")).is_empty());
    assert!(!e.confirm_gap(&sym("NVDA"), et(dates[2], 16, 1)), "once");
    let acts: Vec<&str> = e
        .audit()
        .rows()
        .iter()
        .map(|r| r.event.action.as_str())
        .filter(|a| a.contains("GAP") || a.contains("SPLIT"))
        .collect();
    assert_eq!(acts, ["MISSED_SPLIT_SUSPECTED", "GAP_CONFIRMED"]);
    assert!(e.audit().verify().is_whole());
}

// ------------------------------------------------------------------ B54: the account taken back at a start

/// Each session's prices, every stock opening where it closed the day before.
fn specs() -> Vec<DaySpec> {
    let mut opens = [14_940_i64, 39_840, 11_950];
    let mut out = Vec::new();
    for (day, date) in sessions().iter().enumerate() {
        let spec = day_spec(*date, &opens, 7 + day as u64);
        let built = spec.clone().build();
        for (i, s) in SYMBOLS.iter().enumerate() {
            let last = built
                .bars()
                .filter(|b| b.symbol.as_str() == *s)
                .last()
                .unwrap();
            opens[i] = (last.close * Decimal::ONE_HUNDRED).try_into().unwrap();
        }
        out.push(spec);
    }
    out
}

/// What a start does with an account that has books: a new engine from the old one's ledger and what it kept, as
/// the service reads them back from the database, with the history the old one had and the same approvals.
async fn taken_back(
    old: &Engine<Ai>,
    limits: Limits,
    t0: DateTime<Utc>,
    now: DateTime<Utc>,
    run: u32,
) -> Engine<Ai> {
    let ai: Ai = Box::new(advisor(Arc::new(Mutex::new(Vec::new()))));
    let mono = (now - t0).num_milliseconds() as Millis;
    // The simulator numbers its fills from 1 at every start, so the database's name for a fill carries its run.
    let past = old
        .desk()
        .ledger()
        .past()
        .unwrap()
        .into_iter()
        .map(|p| match p {
            Past::Fill(mut f) if f.exec_id.matches('-').count() == 1 => {
                f.exec_id = f.exec_id.replace("SIM-", &format!("SIM-run{run}-"));
                Past::Fill(f)
            }
            other => other,
        });
    let ledger = Ledger::replay(past).unwrap();
    let settings = settings(limits);
    let restored = Restored::read(&settings, now, ledger, &old.kept())
        .await
        .unwrap();
    let mut e = Engine::restore(settings, ai, now, mono, restored).unwrap();
    for s in SYMBOLS {
        let h = old.desk().history(&sym(s)).unwrap();
        e.seed_history(&sym(s), h.daily.to_vec(), h.volumes.to_vec());
    }
    let symbols: Vec<Symbol> = SYMBOLS.iter().map(|s| sym(s)).collect();
    e.approve(&symbols, now);
    e
}

/// The cash rows without the fills' names, which differ from run to run.
fn cash_rows(e: &Engine<Ai>) -> Vec<String> {
    e.desk()
        .ledger()
        .entries()
        .iter()
        .map(|c| {
            format!(
                "{} {} {} {} {}",
                c.seq,
                c.currency,
                c.amount,
                c.kind.db_name(),
                c.at
            )
        })
        .collect()
}

fn trades_of(e: &Engine<Ai>) -> Vec<String> {
    e.desk()
        .ledger()
        .trades()
        .iter()
        .map(|t| {
            format!(
                "{} {:?} {} {:?}",
                t.symbol,
                t.context.strategy,
                t.opened_at,
                t.closed
                    .as_ref()
                    .map(|c| (c.at, c.reason, c.net_usd, c.trading_pnl_cad))
            )
        })
        .collect()
}

#[tokio::test]
async fn an_account_taken_back_at_a_start_carries_on_as_if_it_had_never_stopped() {
    let mut limits = Limits::virtual_defaults(Decimal::from(100_000));
    limits.max_holding_days = 5;
    let dates = sessions();
    let specs = specs();
    let t0 = et(dates[0], 7, 0);
    let nvda = sym("NVDA");

    // The run that never stops.
    let mut whole = started(limits.clone(), dates[0]);
    for (day, date) in dates.iter().enumerate() {
        let (mid, ask) = rate(day);
        whole.set_fx(mid, ask);
        drive_day(&mut whole, t0, *date, specs[day].clone(), (8, 0), (17, 10)).await;
    }

    // The same days with two starts in them: one overnight with a position held, one in the middle of a session.
    let mut e = started(limits.clone(), dates[0]);
    for day in 0..2 {
        let (mid, ask) = rate(day);
        e.set_fx(mid, ask);
        drive_day(&mut e, t0, dates[day], specs[day].clone(), (8, 0), (17, 10)).await;
    }
    let before = e.desk().held();
    assert_eq!(before.len(), 1, "NVDA is held over the second night");
    let qty = e.desk().ledger().position(&nvda).unwrap().qty;

    let mut e2 = taken_back(&e, limits.clone(), t0, et(dates[2], 7, 0), 1).await;
    assert_eq!(format!("{:?}", e2.desk().held()), format!("{before:?}"));
    assert_eq!(cash_rows(&e2), cash_rows(&e));
    assert_eq!(e2.snapshots().len(), 1, "the last snapshot is kept");
    assert_eq!(e2.snapshots()[0].equity_cad, e.snapshots()[1].equity_cad);
    // Its target and its stop are placed again, the stop last, and nothing else is sent.
    let legs: Vec<(Purpose, Decimal, Option<Decimal>, Option<Decimal>)> = e2
        .desk()
        .booked()
        .iter()
        .filter_map(|b| match b {
            Booked::Intent(i) => Some((
                i.intent.spec.purpose(),
                i.intent.spec.qty(),
                i.intent.spec.order_type().limit_price(),
                i.intent.spec.order_type().stop_price(),
            )),
            Booked::Risk(_) | Booked::Event(_) => None,
        })
        .collect();
    assert_eq!(
        legs,
        [
            (Purpose::Target, qty, Some(d("129.64")), None),
            (Purpose::Stop, qty, None, Some(d("117.32"))),
        ]
    );
    assert!(
        e2.reconcile().await.is_empty(),
        "{:?}",
        e2.reconcile().await
    );
    assert!(e2.alerts().is_empty(), "{:?}", e2.alerts());

    let (mid, ask) = rate(2);
    e2.set_fx(mid, ask);
    drive_day(&mut e2, t0, dates[2], specs[2].clone(), (8, 0), (17, 10)).await;
    assert_eq!(e2.desk().held()[&nvda].sessions, 2);

    // Books and notes that don't fit are refused whole: here the notes of a moment with nothing held, and notes
    // of a version the engine doesn't read.
    let s = settings(limits.clone());
    let ledger = || Ledger::replay(e2.desk().ledger().past().unwrap()).unwrap();
    let flat = started(limits.clone(), dates[0]).kept();
    let refused = Restored::read(&s, et(dates[3], 7, 0), ledger(), &flat).await;
    assert!(refused.err().unwrap().contains("NVDA"));
    let other = e2.kept().replace("\"v\":1", "\"v\":2");
    let refused = Restored::read(&s, et(dates[3], 7, 0), ledger(), &other).await;
    assert!(refused.err().unwrap().contains("another version"));

    // The fourth day stops at 12:20, with an AAPL trade open too, and starts again a minute later.
    let (mid, ask) = rate(3);
    e2.set_fx(mid, ask);
    drive_day(&mut e2, t0, dates[3], specs[3].clone(), (8, 0), (12, 20)).await;
    assert_eq!(e2.desk().held().len(), 2, "AAPL and NVDA at 12:20");
    assert_eq!(e2.desk().entries_today(), 1);
    let mut e3 = taken_back(&e2, limits.clone(), t0, et(dates[3], 12, 21), 2).await;
    e3.set_fx(mid, ask);
    drive_day(&mut e3, t0, dates[3], specs[3].clone(), (12, 21), (17, 10)).await;
    assert_eq!(
        e3.desk().entries_today(),
        1,
        "the morning's entry still counts"
    );
    assert_eq!(
        e3.desk().held()[&nvda].sessions,
        3,
        "the session opened twice counts once"
    );
    let (mid, ask) = rate(4);
    e3.set_fx(mid, ask);
    drive_day(&mut e3, t0, dates[4], specs[4].clone(), (8, 0), (17, 10)).await;

    assert_eq!(trades_of(&e3), trades_of(&whole));
    let (a, b) = (e3.desk().ledger(), whole.desk().ledger());
    assert_eq!(
        (a.cash(domain::Currency::Cad), a.cash(domain::Currency::Usd)),
        (b.cash(domain::Currency::Cad), b.cash(domain::Currency::Usd))
    );
    assert_eq!(
        cash_rows(&e3),
        cash_rows(&whole),
        "every cash row, in order"
    );
    assert_eq!(e3.snapshots().last(), whole.snapshots().last());
    assert!(e3.desk().held().is_empty());
    assert!(a.check().is_ok());
    assert!(
        e3.reconcile().await.is_empty(),
        "{:?}",
        e3.reconcile().await
    );
}

fn rows_of(e: &Engine<Ai>, action: &str) -> Vec<Value> {
    e.audit()
        .rows()
        .iter()
        .filter(|r| r.event.action == action)
        .map(|r| serde_json::from_str(r.event.details_json.as_deref().unwrap()).unwrap())
        .collect()
}

/// A start in the evening finds the day's balance, review and summary done: it leaves them alone, and the account is
/// worth what it was at the close. One that finds the close missed saves the day at the last rate and prices the run
/// before it knew, never at a rate of 1 or at what the shares cost.
#[tokio::test]
async fn a_start_after_the_close_keeps_the_days_balance_and_its_rate() {
    let limits = Limits::virtual_defaults(Decimal::from(100_000));
    let dates = sessions();
    let specs = specs();
    let t0 = et(dates[0], 7, 0);
    let nvda = sym("NVDA");
    let mono = |t: DateTime<Utc>| (t - t0).num_milliseconds() as Millis;

    let mut e = started(limits.clone(), dates[0]);
    for day in 0..2 {
        let (mid, ask) = rate(day);
        e.set_fx(mid, ask);
        drive_day(&mut e, t0, dates[day], specs[day].clone(), (8, 0), (17, 10)).await;
    }
    let saved = e.snapshots()[1].clone();
    assert_eq!((saved.as_of, saved.usd_cad), (dates[1], rate(1).0));
    let close = e.desk().last_close(&nvda).unwrap();
    let qty = e.desk().ledger().position(&nvda).unwrap().qty;
    assert_eq!(saved.market_value_usd, qty * close, "valued at the close");

    // Seven in the evening. No price and no rate has come yet.
    let evening = et(dates[1], 19, 0);
    let mut e2 = taken_back(&e, limits.clone(), t0, evening, 1).await;
    for m in 0..3 {
        let t = evening + Duration::minutes(m);
        e2.tick(t, mono(t)).await;
    }
    assert_eq!(e2.snapshots().len(), 1);
    assert_eq!(e2.snapshots()[0].equity_cad, saved.equity_cad);
    assert!(e2.reports().is_empty(), "no second report of the day");
    assert!(e2.calls().is_empty(), "no second review is paid for");
    assert_eq!(rows_of(&e2, "SUMMARY"), Vec::<Value>::new());
    let now = e2.figures();
    assert_eq!(
        (now.equity_cad, now.trading_pnl_cad, now.fx_pnl_cad),
        (saved.equity_cad, Decimal::ZERO, Decimal::ZERO)
    );

    // The third day stops at two in the afternoon, and the next start is at nine in the evening.
    let (mid, ask) = rate(2);
    e2.set_fx(mid, ask);
    drive_day(&mut e2, t0, dates[2], specs[2].clone(), (8, 0), (14, 0)).await;
    let at_two = e2.figures();
    assert!(e2.desk().held().contains_key(&nvda));
    let night = et(dates[2], 21, 0);
    let mut e3 = taken_back(&e2, limits, t0, night, 2).await;
    e3.tick(night, mono(night)).await;
    let late = e3.snapshots().last().unwrap().clone();
    assert_eq!((late.as_of, late.usd_cad), (dates[2], mid));
    let gap = (late.equity_cad - at_two.equity_cad).abs();
    assert!(
        gap <= at_two.equity_cad * d("0.002"),
        "{} at two, {} saved",
        at_two.equity_cad,
        late.equity_cad
    );
    assert_ne!(late.unrealized_usd, Decimal::ZERO, "not valued at cost");
    assert_eq!(e3.reports().len(), 1);

    // Notes from before the rate was kept: the last fill's or conversion's rate stands in for it.
    let mut old: Value = serde_json::from_str(&e.kept()).unwrap();
    old.as_object_mut().unwrap().remove("values").unwrap();
    old.as_object_mut().unwrap().remove("refused").unwrap();
    let ledger = Ledger::replay(e.desk().ledger().past().unwrap()).unwrap();
    let last = ledger.executions().last().unwrap().usd_cad;
    let s = settings(Limits::virtual_defaults(Decimal::from(100_000)));
    let restored = Restored::read(&s, evening, ledger, &old.to_string())
        .await
        .unwrap();
    let ai: Ai = Box::new(advisor(Arc::new(Mutex::new(Vec::new()))));
    let e4 = Engine::restore(s, ai, evening, mono(evening), restored).unwrap();
    assert_eq!(e4.figures().usd_cad, last);
}

/// Each entry that is refused is written down with its reason and the trade it would have been, and the day's summary
/// counts them.
#[tokio::test]
async fn a_refused_entry_is_written_down_and_counted_in_the_summary() {
    let dates = sessions();
    let t0 = et(dates[0], 7, 0);
    // An order of 300 CAD is one share of AAPL, whose costs are too much of its planned profit.
    let mut limits = Limits::virtual_defaults(Decimal::from(100_000));
    limits.max_order_value_cad = d("300");
    let mut e = started(limits, dates[0]);
    let (mid, ask) = rate(0);
    e.set_fx(mid, ask);
    drive_day(&mut e, t0, dates[0], specs()[0].clone(), (8, 0), (17, 10)).await;
    let rows = rows_of(&e, "ENTRY_REFUSED");
    let aapl = rows
        .iter()
        .find(|r| r["symbol"] == "AAPL")
        .unwrap_or_else(|| panic!("{rows:?}"));
    assert_eq!(aapl["strategy"], "ORB");
    assert_eq!(aapl["rule"], "S03_COSTS_TOO_HIGH");
    assert!(
        aapl["why"]
            .as_str()
            .unwrap()
            .starts_with("getting in and out of 1 costs USD 0.7"),
        "{aapl}"
    );
    let price = |k: &str| d(aapl[k].as_str().unwrap());
    assert!(price("stop_usd") < price("limit_usd") && price("limit_usd") < price("target_usd"));
    let costs = rows
        .iter()
        .filter(|r| r["rule"] == "S03_COSTS_TOO_HIGH")
        .count();
    let words = format!(
        ", {} {} refused ({costs} for costs), drawdown ",
        rows.len(),
        if rows.len() == 1 { "entry" } else { "entries" }
    );
    let summary = &e.reports()[0].summary;
    assert!(summary.contains(&words), "{summary}");

    // A day with none says nothing of them.
    let mut e = started(Limits::virtual_defaults(Decimal::from(100_000)), dates[0]);
    e.set_fx(mid, ask);
    drive_day(&mut e, t0, dates[0], specs()[0].clone(), (8, 0), (17, 10)).await;
    assert_eq!(rows_of(&e, "ENTRY_REFUSED"), Vec::<Value>::new());
    assert!(!e.reports()[0].summary.contains("refused"));
}

/// Stage 5, B54: every order's history, as `trd.OrderEvent` will hold it. Each order is requested, then accepted
/// or refused; nothing follows its end; and its fills are the ledger's.
#[tokio::test]
async fn every_order_has_a_whole_history_that_agrees_with_the_ledger() {
    use engine::desk::OrderEventKind as K;
    use std::collections::BTreeMap;
    let r = run(Vec::new()).await;
    let desk = r.engine.desk();
    let mut sent = Vec::new();
    let mut history: BTreeMap<u128, Vec<&engine::desk::OrderEventRow>> = BTreeMap::new();
    for b in desk.booked() {
        match b {
            Booked::Intent(i) => {
                sent.push((i.intent.id.as_u128(), i.intent.spec.qty()));
                history.insert(i.intent.id.as_u128(), Vec::new());
            }
            Booked::Event(e) => history
                .get_mut(&e.intent.as_u128())
                .expect("an event comes after its intent")
                .push(e),
            Booked::Risk(_) => {}
        }
    }
    assert!(sent.len() >= 15, "{} orders", sent.len());
    let mut filled_by_order: BTreeMap<u128, Decimal> = BTreeMap::new();
    for x in desk.ledger().executions() {
        *filled_by_order
            .entry(x.intent.unwrap().as_u128())
            .or_default() += x.qty;
    }
    let (mut cancelled, mut filled) = (0, 0);
    for (id, qty) in &sent {
        let h = &history[id];
        let kinds: Vec<K> = h.iter().map(|e| e.kind).collect();
        assert_eq!(kinds[0], K::SubmitRequested, "{kinds:?}");
        assert!(
            matches!(kinds[1], K::Acknowledged | K::Rejected),
            "{kinds:?}"
        );
        let ends = |k: &K| matches!(k, K::Filled | K::Cancelled | K::Rejected);
        assert!(
            kinds[..kinds.len() - 1].iter().all(|k| !ends(k)),
            "{kinds:?}"
        );
        assert!(
            h.windows(2)
                .all(|w| w[0].at <= w[1].at && w[0].filled <= w[1].filled)
        );
        let last = h.last().unwrap();
        assert_eq!(last.filled + last.remaining, *qty);
        assert_eq!(
            last.filled,
            filled_by_order.get(id).copied().unwrap_or_default(),
            "{kinds:?}"
        );
        match last.kind {
            K::Filled => {
                filled += 1;
                assert!(last.remaining.is_zero() && last.avg_fill_price.is_some());
            }
            K::Cancelled => cancelled += 1,
            // After the last close nothing is left working but a held position's legs, and nothing is held.
            other => panic!("order {id} was left at {other:?}: {kinds:?}"),
        }
    }
    assert!(
        filled >= 8 && cancelled >= 4,
        "{filled} filled, {cancelled} cancelled"
    );
}

/// The simulator's settings (Doc 9, 9.10): outside a session they are used at once; once a session has booked
/// orders, new ones wait for the next open, so one session's fills are all of one version. Saving the settings
/// in force again while new ones wait drops the waiting ones.
#[tokio::test]
async fn new_simulator_settings_wait_for_the_next_open_once_a_session_has_booked_orders() {
    use sim::model::Model;
    let dates = sessions();
    let t0 = et(dates[0], 7, 0);
    let mut e = started(Limits::virtual_defaults(Decimal::from(100_000)), dates[0]);
    let (mid, ask) = rate(0);
    e.set_fx(mid, ask);
    assert_eq!(e.sim_version(), "sim-2");
    let rows = |e: &Engine<Ai>| -> Vec<(String, Value)> {
        e.audit()
            .rows()
            .iter()
            .filter(|r| r.event.action.starts_with("SIM_MODEL_"))
            .map(|r| {
                (
                    r.event.action.clone(),
                    serde_json::from_str(r.event.details_json.as_deref().unwrap()).unwrap(),
                )
            })
            .collect()
    };

    // 7:00, before the session: at once.
    let a = Model {
        params: sim::engine::Params::top_of_book(),
        ..Default::default()
    };
    e.set_sim_model(a.clone());
    assert_eq!(e.sim_version(), a.version());
    assert_eq!(e.sim_model(), &a);
    assert_eq!(
        e.desk().venue().model(),
        a,
        "the simulator itself uses them"
    );
    e.set_sim_model(a.clone());
    assert_eq!(rows(&e).len(), 1, "the same settings again write nothing");

    let first = [14_940_i64, 39_840, 11_950];
    drive_day(
        &mut e,
        t0,
        dates[0],
        day_spec(dates[0], &first, 7),
        (8, 0),
        (11, 0),
    )
    .await;
    assert!(!e.desk().booked().is_empty(), "the session booked orders");

    // 11:00, in the session: they wait, once.
    let mut b = a.clone();
    b.reg.taf_per_share = d("0.000195");
    b.reg.taf_max = Some(d("9.79"));
    e.set_sim_model(b.clone());
    e.set_sim_model(b.clone());
    assert_eq!(e.sim_version(), a.version());
    drive_day(
        &mut e,
        t0,
        dates[0],
        day_spec(dates[0], &first, 7),
        (11, 1),
        (17, 10),
    )
    .await;
    assert_eq!(
        e.sim_version(),
        a.version(),
        "still waiting after the close"
    );

    // The next open uses them.
    let (mid, ask) = rate(1);
    e.set_fx(mid, ask);
    drive_day(
        &mut e,
        t0,
        dates[1],
        day_spec(dates[1], &first, 8),
        (8, 0),
        (10, 0),
    )
    .await;
    assert_eq!(e.sim_version(), b.version());
    assert_eq!(e.desk().venue().model(), b);

    // New ones wait during this session too, and saving b again drops them.
    let mut c = b.clone();
    c.params.arrival_ms = 120;
    e.set_sim_model(c.clone());
    e.set_sim_model(b.clone());
    drive_day(
        &mut e,
        t0,
        dates[1],
        day_spec(dates[1], &first, 8),
        (10, 1),
        (17, 10),
    )
    .await;
    let (mid, ask) = rate(2);
    e.set_fx(mid, ask);
    drive_day(
        &mut e,
        t0,
        dates[2],
        day_spec(dates[2], &first, 9),
        (8, 0),
        (10, 0),
    )
    .await;
    assert_eq!(e.sim_version(), b.version(), "c was dropped");

    // After the close, with the day's orders booked, new settings are used at once.
    drive_day(
        &mut e,
        t0,
        dates[2],
        day_spec(dates[2], &first, 9),
        (10, 1),
        (17, 10),
    )
    .await;
    let mut late = b.clone();
    late.params.stop_ms = 400;
    e.set_sim_model(late.clone());
    assert_eq!(e.sim_version(), late.version());

    let r = rows(&e);
    let actions: Vec<&str> = r.iter().map(|(a, _)| a.as_str()).collect();
    assert_eq!(
        actions,
        [
            "SIM_MODEL_IN_FORCE",
            "SIM_MODEL_WAITING",
            "SIM_MODEL_IN_FORCE",
            "SIM_MODEL_WAITING",
            "SIM_MODEL_WAIT_DROPPED",
            "SIM_MODEL_IN_FORCE"
        ]
    );
    assert_eq!(
        r[0].1,
        json!({ "version": a.version(), "was": "sim-2", "when": "outside a session" })
    );
    assert_eq!(
        r[1].1,
        json!({ "version": b.version(), "in_force": a.version() })
    );
    assert_eq!(
        r[2].1,
        json!({ "version": b.version(), "was": a.version(), "when": "the session opened" })
    );
    assert_eq!(
        r[3].1,
        json!({ "version": c.version(), "in_force": b.version() })
    );
    assert_eq!(r[4].1, r[3].1);
    assert_eq!(
        r[5].1,
        json!({ "version": late.version(), "was": b.version(), "when": "outside a session" })
    );
    assert!(e.audit().verify().is_whole());
}
