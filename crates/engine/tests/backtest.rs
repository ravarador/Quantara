//! B65's acceptance (Doc 12): a backtest of a built day gives the same trades as its Virtual replay.
//!
//! The same synthetic sessions go two ways. The backtest is [`engine::backtest::run`]. The Virtual replay is the
//! service's own loop, [`engine::driver::run`], fed through its channel as the service feeds it, with an AI scripted
//! here, apart from the backtest's, to give the same assignments. Trades, session snapshots and alerts must match.

use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use chrono_tz::America::New_York;
use domain::{Bar, MarketEvent, PriceLabel, Symbol};
use engine::backtest::{self, Assignment, DayData, History, Plan};
use engine::driver::{self, Clock, Input, Shown};
use engine::engine::{Answer, Call, Engine, Failure};
use execution::ledger::Trade;
use ops::Millis;
use ops::halts::HaltSet;
use ops::health::{Check, Status};
use risk::Limits;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use testkit::{DaySpec, SymbolSpec};
use tokio::sync::{mpsc, watch};

const SYMBOLS: [&str; 3] = ["AAPL", "MSFT", "NVDA"];

type Ai = Box<dyn FnMut(&Call) -> Result<Answer, Failure> + Send>;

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

fn dates() -> Vec<NaiveDate> {
    [1, 2, 3, 4, 7]
        .map(|day| NaiveDate::from_ymd_opt(2026, 12, day).unwrap())
        .to_vec()
}

/// Sixty sessions of an orderly uptrend before the first day, as in five_days.rs.
fn history(first: NaiveDate) -> BTreeMap<Symbol, History> {
    SYMBOLS
        .iter()
        .map(|s| {
            let base = match *s {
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
            (
                sym(s),
                History {
                    daily,
                    volumes: vec![vec![Decimal::from(10_000); 390]; 60],
                },
            )
        })
        .collect()
}

/// Five built sessions, each stock opening where it closed the day before.
fn days() -> Vec<DayData> {
    let cal = calendar::Calendar::nyse();
    let mut opens = [14_940_i64, 39_840, 11_950];
    let rates = ["1.3950", "1.4010", "1.3980", "1.4050", "1.4000"];
    dates()
        .iter()
        .enumerate()
        .map(|(i, date)| {
            let s = cal.day(*date).unwrap().session().unwrap().clone();
            let symbols = SYMBOLS
                .iter()
                .zip(&opens)
                .map(|(name, open)| {
                    let mut spec = SymbolSpec::new(name, *open);
                    spec.volatility_bp = if *name == "NVDA" { 4 } else { 12 };
                    spec
                })
                .collect();
            let built = DaySpec {
                open: s.open,
                close: s.close,
                bar_seconds: 60,
                seed: 7 + i as u64,
                symbols,
            }
            .build();
            for (n, s) in SYMBOLS.iter().enumerate() {
                let last = built
                    .bars()
                    .filter(|b| b.symbol.as_str() == *s)
                    .last()
                    .unwrap();
                opens[n] = (last.close * Decimal::ONE_HUNDRED).try_into().unwrap();
            }
            let mid = d(rates[i]);
            DayData {
                history: BTreeMap::new(),
                date: *date,
                fx: (mid, mid + d("0.0005")),
                events: built.events,
            }
        })
        .collect()
}

/// (strategy, its parameters) for each stock: loose enough to trade on synthetic prices.
fn chosen(s: &str) -> (&'static str, Vec<(&'static str, &'static str)>) {
    match s {
        "AAPL" => (
            "ORB_V1",
            vec![
                ("range_minutes", "5"),
                ("rel_volume", "1.0"),
                ("deadline_minute", "270"),
                ("max_stop_pct", "3.0"),
            ],
        ),
        "MSFT" => (
            "VWAP_RECLAIM_V1",
            vec![
                ("min_minutes_below", "5"),
                ("rel_volume", "1.0"),
                ("max_stop_pct", "3.0"),
            ],
        ),
        _ => (
            "BREAKOUT_SWING_V1",
            vec![
                ("near_high_pct", "5"),
                ("rel_volume", "1.0"),
                ("atr_mult", "2.0"),
                ("max_days", "5"),
            ],
        ),
    }
}

fn plan() -> Plan {
    let mut limits = Limits::virtual_defaults(Decimal::from(100_000));
    limits.max_holding_days = 5;
    Plan {
        starting_cad: Decimal::from(100_000),
        limits,
        times: calendar::Schedule::default(),
        assignments: SYMBOLS
            .iter()
            .map(|s| {
                let (strategy, params) = chosen(s);
                (
                    sym(s),
                    Assignment {
                        strategy: strategy.into(),
                        params: params
                            .into_iter()
                            .map(|(n, v)| (n.to_string(), d(v)))
                            .collect(),
                    },
                )
            })
            .collect(),
    }
}

/// The Virtual replay's AI: written apart from the backtest's script, with the same choices.
fn replay_ai() -> Ai {
    Box::new(move |call: &Call| {
        let list = |block: &str| engine::prompt::symbols_in(&call.user, block);
        let (stocks, held) = (list("stocks"), list("positions"));
        let positions: Value = held
            .iter()
            .map(|s| json!({"symbol": s, "action": "HOLD", "confidence": 0.6, "explanation": "trend intact"}))
            .collect();
        let mut answer = json!({ "summary": "The replay's answer." });
        match call.purpose.db_name() {
            "MORNING" => {
                let assignments: Vec<Value> = stocks
                    .iter()
                    .map(|s| {
                        let (strategy, params) = chosen(s);
                        let params: Vec<Value> = params
                            .into_iter()
                            .map(|(n, v)| json!({"name": n, "value": v.parse::<f64>().unwrap()}))
                            .collect();
                        json!({"symbol": s, "strategy": strategy, "params": params, "confidence": 0.7, "explanation": "as planned"})
                    })
                    .collect();
                if !stocks.is_empty() {
                    answer["assignments"] = Value::Array(assignments);
                }
                if !held.is_empty() {
                    answer["positions"] = positions;
                }
            }
            "HOLD_EXIT" => answer["positions"] = positions,
            "HOURLY" | "EVENT" => {
                if !stocks.is_empty() {
                    answer["assignments"] = json!([]);
                }
                if !held.is_empty() {
                    answer["positions"] = json!([]);
                }
            }
            _ => answer = json!({"summary": "A review.", "strategy_notes": [], "suggestions": []}),
        }
        Ok(Answer::new(answer.to_string(), Decimal::ZERO))
    })
}

/// The service's clocks, set by the test.
#[derive(Clone)]
struct Set {
    t0: DateTime<Utc>,
    ms: Arc<AtomicU64>,
}

impl Clock for Set {
    fn now(&self) -> DateTime<Utc> {
        self.t0 + Duration::milliseconds(i64::try_from(self.mono()).unwrap())
    }
    fn mono(&self) -> Millis {
        self.ms.load(Ordering::SeqCst)
    }
}

fn healthy_inputs() -> Vec<Input> {
    vec![
        Input::Report(Check::Database, Status::Healthy),
        Input::Report(Check::MarketData, Status::Healthy),
        Input::Skew(15),
        Input::Disk(d("48")),
    ]
}

/// The days through the service's loop: each minute's events go into its channel with the clock at that minute,
/// then the loop's own tick runs before the next minute is sent.
async fn virtual_replay(
    plan: &Plan,
    history: &BTreeMap<Symbol, History>,
    days: &[DayData],
) -> Engine<Ai> {
    let cal = calendar::Calendar::nyse();
    let t0 = backtest::start_of(days, &cal).unwrap();
    let mut engine = Engine::new(backtest::settings(plan).unwrap(), replay_ai(), t0, 0).unwrap();
    for (s, h) in history {
        engine.seed_history(s, h.daily.clone(), h.volumes.clone());
    }
    engine.approve(&plan.assignments.keys().cloned().collect::<Vec<_>>(), t0);
    let clock = Set {
        t0,
        ms: Arc::new(AtomicU64::new(0)),
    };
    let (_halts, line) = watch::channel(HaltSet::default());
    let (inputs, rx) = mpsc::channel(4_096);
    let (out, _shown) = watch::channel(Shown {
        entries_open: false,
        halted: false,
        state: engine.bot().state(),
    });
    let steps = Arc::new(AtomicUsize::new(0));
    let seen = steps.clone();
    let task = tokio::spawn(driver::run_observed(
        engine,
        line,
        rx,
        clock.clone(),
        out,
        move |_: &mut Engine<Ai>| {
            seen.fetch_add(1, Ordering::SeqCst);
        },
    ));
    // A little over the loop's tick and never a whole number of ticks over the run, so the loop ticks once or
    // twice in every wait, after the minute's inputs, and never between a minute's clock and its inputs.
    let wait = std::time::Duration::from_micros(1_371_700);
    tokio::time::sleep(wait).await;
    for day in days {
        inputs
            .try_send(Input::Fx {
                mid: day.fx.0,
                ask: day.fx.1,
            })
            .unwrap();
        let mut events = day.events.iter().peekable();
        for t in backtest::minutes(&cal, day.date).unwrap() {
            let before = steps.load(Ordering::SeqCst);
            clock.ms.store(
                u64::try_from((t - t0).num_milliseconds()).unwrap(),
                Ordering::SeqCst,
            );
            let mut sent = 0;
            while let Some(e) = events.peek() {
                let at = match e {
                    MarketEvent::Bar(b) => b.end(),
                    MarketEvent::Quote(q) => q.at,
                    _ => t,
                };
                if at > t {
                    break;
                }
                for i in healthy_inputs() {
                    inputs.try_send(i).unwrap();
                    sent += 1;
                }
                match events.next().unwrap() {
                    MarketEvent::Bar(b) => inputs.try_send(Input::Bar(b.clone())).unwrap(),
                    MarketEvent::Quote(q) => inputs.try_send(Input::Quote(q.clone())).unwrap(),
                    _ => continue,
                }
                sent += 1;
            }
            for i in healthy_inputs() {
                inputs.try_send(i).unwrap();
                sent += 1;
            }
            tokio::time::sleep(wait).await;
            let done = steps.load(Ordering::SeqCst) - before;
            assert!(
                done > sent,
                "at {t} the loop took {done} steps for {sent} inputs: it must take them all and tick"
            );
        }
    }
    drop(inputs);
    task.await.unwrap()
}

/// What makes two trades the same: everything the journal shows of one but the AI's wording.
fn facts(t: &Trade) -> String {
    format!(
        "{} {:?} opened {} max {} bought {} for {} sold {} for {} fees {} in {} fills; closed {:?}",
        t.symbol.as_str(),
        t.context.strategy,
        t.opened_at,
        t.max_qty,
        t.bought_qty,
        t.bought_usd,
        t.sold_qty,
        t.sold_usd,
        t.fees_usd,
        t.executions.len(),
        t.closed
    )
}

#[tokio::test(start_paused = true)]
async fn a_backtest_of_built_days_gives_the_same_trades_as_their_virtual_replay() {
    let (plan, days) = (plan(), days());
    let history = history(days[0].date);
    let bt = backtest::run(&plan, &history, &days).await.unwrap();
    let live = virtual_replay(&plan, &history, &days).await;

    let theirs = live.desk().ledger().trades();
    let closed = bt.trades.iter().filter(|t| t.closed.is_some()).count();
    for a in &bt.alerts {
        println!("alert: {a}");
    }
    for t in &bt.trades {
        println!("{}", facts(t));
    }
    println!(
        "{} trades, {closed} closed, {} sessions, {} scripted calls",
        bt.trades.len(),
        bt.snapshots.len(),
        bt.scripted_calls
    );
    // The comparison means something only if the days traded: each strategy, with exits of more than one kind.
    assert!(closed >= 4, "only {closed} closed trades");
    for s in SYMBOLS {
        assert!(
            bt.trades.iter().any(|t| t.symbol.as_str() == s),
            "{s} never traded"
        );
    }
    assert_eq!(
        bt.trades.iter().map(facts).collect::<Vec<_>>(),
        theirs.iter().map(facts).collect::<Vec<_>>()
    );
    assert_eq!(bt.snapshots, live.snapshots());
    assert_eq!(bt.snapshots.len(), 5);
    assert_eq!(bt.alerts, live.alerts());
    assert_eq!(bt.scripted_calls, live.calls().len());
    // AI off: nothing was spent.
    assert!(live.calls().iter().all(|c| c.cost_usd == Decimal::ZERO));
}

#[tokio::test]
async fn the_same_backtest_twice_gives_the_same_result_and_decides_only_on_what_it_has_seen() {
    let (plan, days) = (plan(), days());
    let history = history(days[0].date);
    let a = backtest::run(&plan, &history, &days).await.unwrap();
    let b = backtest::run(&plan, &history, &days).await.unwrap();
    assert_eq!(a, b);

    // No look-ahead (BT-2): what happens after a moment can't change the trades opened before it. The second day
    // cut off at noon, and the third dropped, leave every earlier trade's entry as it was.
    let noon = et(days[1].date, 12, 0);
    let mut cut = days[..2].to_vec();
    cut[1].events.retain(|e| match e {
        MarketEvent::Bar(b) => b.end() <= noon,
        MarketEvent::Quote(q) => q.at <= noon,
        _ => true,
    });
    let c = backtest::run(&plan, &history, &cut).await.unwrap();
    let entry = |t: &Trade| (t.symbol.clone(), t.opened_at, t.context.strategy.clone());
    let before: Vec<_> = a
        .trades
        .iter()
        .filter(|t| t.opened_at <= noon)
        .map(entry)
        .collect();
    assert!(!before.is_empty());
    assert_eq!(
        c.trades
            .iter()
            .filter(|t| t.opened_at <= noon)
            .map(entry)
            .collect::<Vec<_>>(),
        before
    );
    // And what closed before noon closed the same way, to the cent.
    let closed = |ts: &[Trade]| -> Vec<String> {
        ts.iter()
            .filter(|t| t.closed.as_ref().is_some_and(|c| c.at <= noon))
            .map(facts)
            .collect()
    };
    assert!(!closed(&a.trades).is_empty());
    assert_eq!(closed(&c.trades), closed(&a.trades));
}

#[tokio::test]
async fn a_stock_without_a_strategy_is_not_traded_and_bad_plans_are_refused() {
    let (mut plan, days) = (plan(), days());
    let history = history(days[0].date);
    plan.assignments.remove(&sym("MSFT"));
    let out = backtest::run(&plan, &history, &days[..1]).await.unwrap();
    assert!(out.trades.iter().all(|t| t.symbol.as_str() != "MSFT"));
    assert!(!out.trades.is_empty());

    // A parameter outside the strategy's envelope: the run says so instead of quietly trading nothing.
    let mut wild = plan.clone();
    wild.assignments.get_mut(&sym("AAPL")).unwrap().params = vec![("range_minutes".into(), d("7"))];
    let e = backtest::run(&wild, &history, &days[..1])
        .await
        .unwrap_err();
    assert!(
        e.contains("the plan was refused at the MORNING call of 2026-12-01"),
        "{e}"
    );
    let mut unknown = plan.clone();
    unknown.assignments.get_mut(&sym("AAPL")).unwrap().strategy = "MOMENTUM_V9".into();
    let e = backtest::run(&unknown, &history, &days[..1])
        .await
        .unwrap_err();
    assert!(e.contains("the plan was refused"), "{e}");

    let mut backwards = days[..2].to_vec();
    backwards.reverse();
    let e = backtest::run(&plan, &history, &backwards)
        .await
        .unwrap_err();
    assert!(e.contains("in order"), "{e}");
    assert!(backtest::run(&plan, &history, &[]).await.is_err());
}

/// The service reads a stock's earlier sessions again each morning, so a day can bring its own.
#[tokio::test]
async fn a_days_own_history_is_what_its_session_trades_on() {
    let all = days();
    let h = history(dates()[0]);
    let base = backtest::run(&plan(), &h, &all).await.unwrap();
    assert!(!base.trades.is_empty());
    // Given with the first day instead of with the run: the same thing.
    let mut with_day = all.clone();
    with_day[0].history = h.clone();
    let same = backtest::run(&plan(), &BTreeMap::new(), &with_day)
        .await
        .unwrap();
    assert_eq!(same, base);
    // From the third day on the stocks' earlier sessions are gone: the first two days trade as before, and the
    // strategies, with nothing to look back on, open nothing new after them.
    let mut cut = all.clone();
    let none: BTreeMap<Symbol, History> =
        h.keys().map(|s| (s.clone(), History::default())).collect();
    cut[2].history = none;
    let got = backtest::run(&plan(), &h, &cut).await.unwrap();
    let third = dates()[2];
    let early = |o: &backtest::Outcome| -> Vec<String> {
        o.trades
            .iter()
            .filter(|t| t.opened_session < third)
            .map(|t| format!("{} {}", t.symbol, t.opened_at))
            .collect()
    };
    assert_eq!(early(&got), early(&base));
    assert!(
        base.trades.iter().any(|t| t.opened_session >= third),
        "the base run must trade late for this to show"
    );
    assert!(
        got.trades.iter().all(|t| t.opened_session < third),
        "{:?}",
        got.trades
            .iter()
            .map(|t| t.opened_session)
            .collect::<Vec<_>>()
    );
}
