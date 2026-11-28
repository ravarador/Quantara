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
use domain::{AccountId, Bar, BotId, Clock, MarketEvent, PriceLabel, Symbol};
use engine::bot::{State, Trigger};
use engine::desk::Note;
use engine::engine::{Answer, Call, Engine, Settings};
use engine::snapshot::fx_from_rates;
use engine::supervisor::{Supervisor, WATCHDOG_LIMIT};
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
type Ai = Box<dyn FnMut(&Call) -> Result<Answer, String> + Send>;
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
fn advisor(log: CallLog) -> impl FnMut(&Call) -> Result<Answer, String> + Send {
    move |call: &Call| {
        let user: Value = serde_json::from_str(&call.user).unwrap();
        let list = |key: &str| -> Vec<String> {
            user[key]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|s| s["symbol"].as_str().unwrap().to_string())
                        .collect()
                })
                .unwrap_or_default()
        };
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
        Ok(Answer {
            text: answer.to_string(),
            cost_usd: d("0.02"),
        })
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
        if let Some(s) = &self.supervisor {
            s.beat(mono);
        }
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
    let settings = Settings {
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
    };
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
            .any(|c| c.outcome == "ERROR" && c.purpose == ai::Purpose::HoldExit)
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
