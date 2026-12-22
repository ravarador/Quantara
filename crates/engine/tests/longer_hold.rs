//! Trend Pullback's second version through the whole engine, over seven synthetic Virtual sessions from Tuesday
//! 1 December 2026: it buys the pullback, is held without the AI being asked, trails its stop under the highest
//! daily close once that is 1R up, and is sold by that stop.
//!
//! * The stop is the same after a start in the middle of the hold as if there had been none.
//! * The AI sees the position, isn't asked about it, and still decides on one that the first version opened.
//! * When only some positions fit under the overnight limit, it goes before those the AI ranks.
//! * An account whose longest hold is too short for it says so each morning.

use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use chrono_tz::America::New_York;
use domain::{AccountId, Bar, BotId, Env, PriceLabel, Quote, Symbol};
use engine::engine::{Answer, Call, Engine, Failure, Restored, Settings};
use execution::ledger::{ExitReason, Ledger, Past};
use ops::Millis;
use ops::health::{Check, Status};
use risk::Limits;
use rust_decimal::{Decimal, RoundingStrategy};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

type Ai = Box<dyn FnMut(&Call) -> Result<Answer, Failure> + Send>;
type Asked = Arc<Mutex<Vec<Call>>>;

fn d(x: &str) -> Decimal {
    x.parse().unwrap()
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

fn sessions() -> [NaiveDate; 7] {
    [1, 2, 3, 4, 7, 8, 9].map(|day| NaiveDate::from_ymd_opt(2026, 12, day).unwrap())
}

fn t0() -> DateTime<Utc> {
    et(sessions()[0], 7, 0)
}

fn cents_down(x: Decimal) -> Decimal {
    x.round_dp_with_strategy(2, RoundingStrategy::ToZero)
}

/// What NVDA costs through each session. It buys at the first close above VWAP after 10:00 on the first day, at 96
/// with its stop at 90. It closes 3 up on the second day and 7 up on the third, over the 6.05 it risked, so its
/// stop trails from the fourth. The fifth day's higher close raises it again, and the sixth day falls through it.
fn price(day: usize, minute: i64) -> Decimal {
    d(match (day, minute) {
        (0, ..35) => "95",
        (0, _) => "96",
        (1, _) => "99",
        (2, _) => "103",
        // A higher price in the day that its close doesn't keep moves nothing.
        (3, 100..200) => "110",
        (3, _) => "102",
        (4, _) => "110",
        (5, ..90) => "108",
        _ => "99",
    })
}

fn daily_bar(s: &str, start: DateTime<Utc>, close: Decimal) -> Bar {
    Bar {
        symbol: sym(s),
        start,
        seconds: 23_400,
        open: close,
        high: close + Decimal::ONE,
        low: close - Decimal::ONE,
        close,
        volume: Decimal::from(3_900_000),
        label: PriceLabel::Simulated,
    }
}

/// The funds that the market's direction is read from. They stay where they were at the last close.
const FUNDS: [&str; 2] = ["SPY", "QQQ"];

/// The sessions before the first day: months of a rise and three days down for a stock, and the funds above their
/// 200-day averages.
fn history(s: &str) -> Vec<Bar> {
    let closes: Vec<Decimal> = match s {
        "SPY" | "QQQ" => (400..605).map(Decimal::from).collect(),
        _ => (140..197)
            .map(|half| Decimal::new(half * 5, 1))
            .chain([97, 96, 95].map(Decimal::from))
            .collect(),
    };
    // Each on a day of its own, the last on Monday 30 November.
    let n = closes.len() as i64;
    let open = et(sessions()[0], 9, 30);
    closes
        .into_iter()
        .zip(0..)
        .map(|(c, i)| daily_bar(s, open - Duration::days(n - i), c))
        .collect()
}

/// The AI: `plan` for the stocks it names, NO_TRADE for the others, and HOLD for each position it is asked about.
fn advisor(plan: BTreeMap<&'static str, &'static str>, asked: Asked) -> Ai {
    Box::new(move |call: &Call| {
        asked.lock().unwrap().push(call.clone());
        let stocks = engine::prompt::symbols_in(&call.user, "stocks");
        let held = engine::prompt::positions_to_decide(&call.user);
        let hold: Vec<Value> = held
            .iter()
            .map(|s| json!({"symbol": s, "action": "HOLD", "confidence": 0.6, "explanation": "trend intact"}))
            .collect();
        let mut answer = json!({ "summary": "Scripted." });
        match call.purpose.db_name() {
            "MORNING" => {
                answer["assignments"] = stocks
                    .iter()
                    .map(|s| {
                        let strategy = plan.get(s.as_str()).copied().unwrap_or("NO_TRADE");
                        json!({"symbol": s, "strategy": strategy, "params": [], "confidence": 0.7,
                               "explanation": "a pullback in an uptrend"})
                    })
                    .collect();
                if !held.is_empty() {
                    answer["positions"] = hold.into();
                }
            }
            "HOLD_EXIT" => answer["positions"] = hold.into(),
            "DAILY_REVIEW" => {
                answer = json!({"summary": "Reviewed.", "strategy_notes": [], "suggestions": []});
            }
            _ => {
                if !stocks.is_empty() {
                    answer["assignments"] = json!([]);
                }
                if !held.is_empty() {
                    answer["positions"] = json!([]);
                }
            }
        }
        Ok(Answer::new(answer.to_string(), Decimal::ZERO))
    })
}

fn settings(limits: Limits, strategies: ai::catalogue::Catalogue) -> Settings {
    Settings {
        account: AccountId::from_u128(0xA1),
        bot: BotId::from_u128(0xB1),
        starting_cad: Decimal::from(100_000),
        limits,
        times: calendar::Schedule::default(),
        budget: ai::budget::BudgetPolicy::new(d("50"), 50, 80).unwrap(),
        call: ai::request::CallSettings::doc6(),
        spent_this_month_usd: Decimal::ZERO,
        strategies,
    }
}

fn limits() -> Limits {
    Limits::virtual_defaults(Decimal::from(100_000))
}

struct World {
    engine: Engine<Ai>,
    settings: Settings,
    plan: BTreeMap<&'static str, &'static str>,
    asked: Asked,
}

impl World {
    /// The engine at 7:00 on the first day, with the plan's stocks approved.
    fn new(settings: Settings, plan: &[(&'static str, &'static str)]) -> World {
        let plan: BTreeMap<_, _> = plan.iter().copied().collect();
        let asked = Asked::default();
        let ai = advisor(plan.clone(), asked.clone());
        let mut engine = Engine::new(settings.clone(), ai, t0(), 0).unwrap();
        engine.set_fx(d("1.3950"), d("1.3955"));
        for s in plan.keys().copied().chain(FUNDS) {
            engine.seed_history(
                &sym(s),
                history(s),
                vec![vec![Decimal::from(10_000); 390]; 20],
            );
        }
        let stocks: Vec<Symbol> = plan.keys().map(|s| sym(s)).collect();
        engine.approve(&stocks, t0());
        World {
            engine,
            settings,
            plan,
            asked,
        }
    }

    /// One session from `from` to `until` minutes after the open, its wide search done before.
    async fn day(&mut self, day: usize, from: i64, until: i64) {
        self.search_done(day);
        self.minutes(day, from, until).await;
    }

    /// The day's wide search ranks each stock 93rd in a hundred.
    fn search_done(&mut self, day: usize) {
        let ranks = self.plan.keys().map(|s| (sym(s), d("93"))).collect();
        self.engine.set_strengths(sessions()[day], ranks);
    }

    /// The minutes of a session, every check healthy.
    async fn minutes(&mut self, day: usize, from: i64, until: i64) {
        let open = et(sessions()[day], 9, 30);
        for minute in from..=until {
            let t = open + Duration::minutes(minute);
            let mono = (t - t0()).num_milliseconds() as Millis;
            let e = &mut self.engine;
            e.report(Check::Database, Status::Healthy, mono);
            e.report(Check::MarketData, Status::Healthy, mono);
            e.report_skew(15, mono);
            e.report_disk(d("48"), mono);
            if (1..=390).contains(&minute) {
                for s in self.plan.keys().copied().chain(FUNDS) {
                    let p = if FUNDS.contains(&s) {
                        d("604")
                    } else {
                        price(day, minute - 1)
                    };
                    let cent = d("0.01");
                    let bar = Bar {
                        start: t - Duration::minutes(1),
                        seconds: 60,
                        volume: Decimal::from(10_000),
                        ..daily_bar(s, t, p)
                    };
                    let quote = Quote {
                        symbol: sym(s),
                        bid: p - cent,
                        ask: p + cent,
                        bid_size: Decimal::from(500),
                        ask_size: Decimal::from(500),
                        last: None,
                        at: t,
                        label: PriceLabel::Simulated,
                    };
                    e.bar(&bar, t, mono).await;
                    e.quote(&quote, t, mono).await;
                }
            }
            e.tick(t, mono).await;
        }
    }

    async fn whole_day(&mut self, day: usize) {
        self.day(day, -90, 460).await;
    }

    /// What a start does: a new engine from the old one's ledger and what it kept, with the same history.
    async fn taken_back(self, now: DateTime<Utc>) -> World {
        let old = self.engine;
        let past = old
            .desk()
            .ledger()
            .past()
            .unwrap()
            .into_iter()
            .map(|p| match p {
                // The simulator numbers its fills from 1 at every start: the books name each with its run.
                Past::Fill(mut f) => {
                    f.exec_id = f.exec_id.replace("SIM-", "SIM-run1-");
                    Past::Fill(f)
                }
                other => other,
            });
        let ledger = Ledger::replay(past).unwrap();
        let restored = Restored::read(&self.settings, now, ledger, &old.kept())
            .await
            .unwrap();
        let ai = advisor(self.plan.clone(), self.asked.clone());
        let mono = (now - t0()).num_milliseconds() as Millis;
        let mut engine = Engine::restore(self.settings.clone(), ai, now, mono, restored).unwrap();
        engine.set_fx(d("1.3950"), d("1.3955"));
        for s in self.plan.keys().copied().chain(FUNDS) {
            let h = old.desk().history(&sym(s)).unwrap();
            engine.seed_history(&sym(s), h.daily.to_vec(), h.volumes.to_vec());
        }
        let stocks: Vec<Symbol> = self.plan.keys().map(|s| sym(s)).collect();
        engine.approve(&stocks, now);
        World { engine, ..self }
    }

    fn stop(&self, s: &str) -> Option<Decimal> {
        self.engine.desk().held().get(&sym(s)).map(|h| h.stop)
    }

    /// The calls so far of one purpose.
    fn calls(&self, purpose: &str) -> Vec<Call> {
        let all = self.asked.lock().unwrap();
        all.iter()
            .filter(|c| c.purpose.db_name() == purpose)
            .cloned()
            .collect()
    }

    fn hold_or_exit_rows(&self) -> Vec<Value> {
        self.engine
            .audit()
            .rows()
            .iter()
            .filter(|r| r.event.action == "HOLD_OR_EXIT")
            .map(|r| serde_json::from_str(r.event.details_json.as_deref().unwrap()).unwrap())
            .collect()
    }
}

/// The rows of a block in a message, without its header.
fn rows(message: &str, block: &str) -> Vec<String> {
    message
        .split(&format!("<{block}>\n"))
        .nth(1)
        .and_then(|rest| rest.split(&format!("</{block}>")).next())
        .map(|b| b.lines().skip(1).map(str::to_string).collect())
        .unwrap_or_default()
}

fn offered() -> ai::catalogue::Catalogue {
    ai::catalogue::Catalogue::offered(Env::Virtual)
}

#[tokio::test]
async fn it_is_held_without_the_ai_and_sold_by_its_trailing_stop() {
    let mut w = World::new(
        settings(limits(), offered()),
        &[("NVDA", "TREND_PULLBACK_V2")],
    );
    let nvda = sym("NVDA");
    w.whole_day(0).await;
    let held = w.engine.desk().held();
    let h = &held[&nvda];
    assert_eq!(
        (h.strategy, h.version, h.stop, h.target, h.one_r),
        ("TREND_PULLBACK", 2, d("90"), None, d("6.05"))
    );
    // Its close 3 up doesn't move the stop, nor does the third day's 7 up while that day lasts.
    w.whole_day(1).await;
    assert_eq!(w.stop("NVDA"), Some(d("90")));
    w.day(2, -90, 385).await;
    assert_eq!(w.stop("NVDA"), Some(d("90")));
    w.day(2, 386, 460).await;
    // From the fourth morning the stop is three days' usual moves under the highest close, 103, whatever the price
    // does in between. It takes a minute to move: the old stop is cancelled first.
    let trail = |w: &World, highest: &str| {
        let daily = w.engine.desk().history(&nvda).unwrap().daily;
        let atr = strategy::indicators::atr(daily, 14).unwrap();
        Some(cents_down(d(highest) - d("3") * atr))
    };
    w.day(3, -90, 2).await;
    let trailed = w.stop("NVDA");
    assert_eq!(trailed, trail(&w, "103"));
    assert!(trailed > Some(d("95")), "{trailed:?}");
    w.day(3, 3, 460).await;
    assert_eq!(w.stop("NVDA"), trailed);
    // The fourth day's wide range alone would lower it, and its close is no new high: it stays.
    w.day(4, -90, 385).await;
    assert!(trail(&w, "103") < trailed);
    assert_eq!(w.stop("NVDA"), trailed);
    w.day(4, 386, 460).await;
    // The fifth day's close of 110 raises it again, and the sixth day falls through it.
    w.day(5, -90, 80).await;
    assert_eq!(w.stop("NVDA"), trail(&w, "110"));
    assert!(w.stop("NVDA") > trailed);
    assert!(w.engine.desk().ledger().trades()[0].closed.is_none());
    w.day(5, 81, 460).await;
    let trades = w.engine.desk().ledger().trades();
    let [trade] = trades else {
        panic!("one trade: {trades:?}");
    };
    let closed = trade.closed.as_ref().unwrap();
    assert_eq!(closed.reason, ExitReason::Stop);
    assert!(closed.held_overnight);
    assert_eq!(closed.at.date_naive(), sessions()[5]);

    // The AI was never asked about it, not even when it moved 8 in an hour. It saw it each morning, marked as code's
    // to sell.
    assert!(w.calls("HOLD_EXIT").is_empty() && w.calls("HOURLY").is_empty());
    let mornings = w.calls("MORNING");
    assert_eq!(mornings.len(), 6);
    for (n, call) in mornings.iter().enumerate() {
        let shown = rows(&call.user, "positions");
        if n == 0 {
            assert!(shown.is_empty());
        } else {
            assert_eq!(shown.len(), 1);
            assert!(
                shown[0].starts_with(&format!("NVDA,TREND_PULLBACK_V2,{n},"))
                    && shown[0].ends_with(",code"),
                "{shown:?}"
            );
            assert!(call.user.contains("open_positions 1,"), "{}", call.user);
        }
        assert!(
            call.schema["properties"]["positions"].is_null(),
            "nothing to decide: {}",
            call.schema
        );
        // Its strength is in the stock's row, before earn_days.
        let stock = &rows(&call.user, "stocks")[0];
        assert!(stock.contains(",93.0,-1,"), "{stock}");
    }
    let refused: Vec<_> = w
        .engine
        .calls()
        .iter()
        .filter(|c| c.outcome != "OK")
        .collect();
    assert!(refused.is_empty(), "{refused:?}");
    // Each evening it was held by its own rules, and the audit chain says so.
    let hold = json!({"symbol": "NVDA", "action": "HOLD", "rule": "OWN_EXITS"});
    assert_eq!(w.hold_or_exit_rows(), vec![hold; 5]);
    // A closed trade counts under the version that made it.
    w.day(6, -90, 0).await;
    let last = &w.calls("MORNING")[6].user;
    assert!(last.contains("\nTREND_PULLBACK_V2,1,100,"), "{last}");
    assert!(w.engine.alerts().is_empty(), "{:?}", w.engine.alerts());
}

#[tokio::test]
async fn its_stop_trails_the_same_after_a_start() {
    let plan = [("NVDA", "TREND_PULLBACK_V2")];
    let s = settings(limits(), offered());
    let mut whole = World::new(s.clone(), &plan);
    let mut w = World::new(s, &plan);
    for day in 0..3 {
        whole.whole_day(day).await;
        w.whole_day(day).await;
    }
    // One start overnight, before the stop has ever moved, and one in the middle of the fifth session.
    let mut w = w.taken_back(et(sessions()[3], 7, 0)).await;
    let h = &w.engine.desk().held()[&sym("NVDA")];
    assert_eq!((h.version, h.own_exits, h.stop), (2, true, d("90")));
    whole.whole_day(3).await;
    w.whole_day(3).await;
    assert!(w.stop("NVDA") > Some(d("95")));
    assert_eq!(w.stop("NVDA"), whole.stop("NVDA"));
    assert!(w.engine.alerts().is_empty(), "{:?}", w.engine.alerts());
    whole.whole_day(4).await;
    w.day(4, -90, 200).await;
    let mut w = w.taken_back(et(sessions()[4], 12, 51)).await;
    w.day(4, 202, 460).await;
    assert_eq!(w.stop("NVDA"), whole.stop("NVDA"));
    whole.whole_day(5).await;
    w.whole_day(5).await;
    let sold = |w: &World| {
        let t = &w.engine.desk().ledger().trades()[0];
        let c = t.closed.as_ref().unwrap();
        (
            t.context.strategy_version,
            c.at,
            c.avg_exit,
            c.net_usd,
            c.reason,
        )
    };
    assert_eq!(sold(&w), sold(&whole));
}

#[tokio::test]
async fn the_ai_decides_on_the_other_positions_and_it_goes_before_them_under_the_overnight_limit() {
    // Both buy the same pullback, one by each version.
    let plan = [("AAPL", "TREND_PULLBACK_V1"), ("NVDA", "TREND_PULLBACK_V2")];
    let every = ai::catalogue::Catalogue::every;
    let mut w = World::new(settings(limits(), every()), &plan);
    w.whole_day(0).await;
    let asked = w.calls("HOLD_EXIT");
    assert_eq!(asked.len(), 1);
    let shown = rows(&asked[0].user, "positions");
    assert_eq!(shown.len(), 2, "{shown:?}");
    assert!(shown[0].starts_with("AAPL,TREND_PULLBACK_V1,1,") && shown[0].ends_with(",you"));
    assert!(shown[1].starts_with("NVDA,TREND_PULLBACK_V2,1,") && shown[1].ends_with(",code"));
    assert_eq!(
        asked[0].schema["properties"]["positions"]["items"]["properties"]["symbol"]["enum"],
        json!(["AAPL"])
    );
    assert_eq!(
        w.engine.calls()[1].trigger,
        "the hold-or-exit decision: 1 to decide"
    );
    assert_eq!(w.engine.desk().held().len(), 2);

    // About 16% of the account and 25%: only the smaller fits, and it is the one kept, though the AI's list has the
    // other first.
    let mut tight = limits();
    tight.max_overnight_exposure_pct = d("20");
    let mut w = World::new(settings(tight, every()), &plan);
    w.whole_day(0).await;
    let left: Vec<String> = w
        .engine
        .desk()
        .held()
        .keys()
        .map(|s| s.to_string())
        .collect();
    assert_eq!(left, ["NVDA"]);
    let sold = json!({"symbol": "AAPL", "action": "EXIT", "rule": "OVERNIGHT_CAP"});
    assert!(w.hold_or_exit_rows().contains(&sold));
}

#[tokio::test]
async fn an_account_that_may_not_hold_that_long_says_so_each_morning_and_buys_nothing() {
    let mut short = limits();
    short.max_holding_days = 5;
    let mut w = World::new(settings(short, offered()), &[("NVDA", "TREND_PULLBACK_V2")]);
    w.whole_day(0).await;
    w.whole_day(1).await;
    assert_eq!(
        w.engine.alerts(),
        ["TREND_PULLBACK_V2 can't buy: it holds for 30 days or more, and this account's limit is 5. Raise \"Max holding days\" in Settings to let it trade.";
            2]
    );
    assert!(w.engine.desk().ledger().trades().is_empty());
    // At its shortest hold it can.
    let mut enough = limits();
    enough.max_holding_days = 30;
    let mut w = World::new(
        settings(enough, offered()),
        &[("NVDA", "TREND_PULLBACK_V2")],
    );
    w.day(0, -90, 1).await;
    assert!(w.engine.alerts().is_empty(), "{:?}", w.engine.alerts());
}

/// The service starts at 9:10, so the morning call goes out before the wide search is done. The AI is asked again as
/// soon as the strengths are in, once, and not at all on a day whose search was done in time.
#[tokio::test]
async fn after_a_late_start_the_ai_is_asked_again_once_the_strengths_are_in() {
    let plan = [("AAPL", "NO_TRADE"), ("NVDA", "TREND_PULLBACK_V2")];
    let mut w = World::new(settings(limits(), offered()), &plan);
    let strengths = |c: &Call| -> Vec<String> {
        (rows(&c.user, "stocks").iter())
            .map(|r| r.split(',').nth(12).unwrap().to_string())
            .collect()
    };
    w.minutes(0, -20, -14).await;
    let morning = w.calls("MORNING");
    assert_eq!(morning.len(), 1);
    assert_eq!(strengths(&morning[0]), ["", ""]);
    w.search_done(0);
    assert_eq!(w.calls("EVENT").len(), 0);
    w.minutes(0, -13, 120).await;
    let again = w.calls("EVENT");
    assert_eq!(again.len(), 1, "once");
    assert_eq!(strengths(&again[0]), ["93.0", "93.0"]);
    let made = w.engine.calls();
    assert_eq!(
        made[1].trigger,
        "ranked by strength after the morning call: AAPL, NVDA"
    );
    assert_eq!(made[1].at, et(sessions()[0], 9, 17));
    // The next morning's search is done at 8:06, before the call.
    w.minutes(0, 121, 460).await;
    w.minutes(1, -90, -84).await;
    w.search_done(1);
    w.minutes(1, -83, 120).await;
    assert_eq!(w.calls("MORNING").len(), 2);
    assert_eq!(w.calls("EVENT").len(), 1);
}
