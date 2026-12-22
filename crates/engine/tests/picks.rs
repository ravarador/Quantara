//! Claude's picks from the scanner's list (V004), through the engine with a scripted AI: the call goes once, at the
//! approvals time, only where Settings turn it on; its answer is checked like any other; and the engine hands the
//! verdicts on without approving anything itself.

use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use chrono_tz::America::New_York;
use domain::{AccountId, Bar, BotId, PriceLabel, Symbol};
use engine::engine::{Advisor, Answer, Call, Engine, Failure, Settings};
use engine::picks::{Candidate, Candidates};
use ops::Millis;
use ops::health::{Check, Status};
use risk::Limits;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::str::FromStr;
use std::sync::{Arc, Mutex};

fn d(x: &str) -> Decimal {
    Decimal::from_str(x).unwrap()
}

fn sym(s: &str) -> Symbol {
    Symbol::new(s).unwrap()
}

fn day1() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, 1).unwrap()
}

fn et(date: NaiveDate, h: u32, m: u32) -> DateTime<Utc> {
    New_York
        .from_local_datetime(&date.and_hms_opt(h, m, 0).unwrap())
        .unwrap()
        .with_timezone(&Utc)
}

fn settings(cap: &str) -> Settings {
    Settings {
        account: AccountId::from_u128(0xA1),
        bot: BotId::from_u128(0xB1),
        starting_cad: Decimal::from(100_000),
        limits: Limits::virtual_defaults(Decimal::from(100_000)),
        times: calendar::Schedule::default(),
        budget: ai::budget::BudgetPolicy::new(d(cap), 50, 80).unwrap(),
        call: ai::request::CallSettings {
            model: "claude-opus-5-5".into(),
            effort: "medium".into(),
            max_tokens: 16_000,
            cache_ttl: Some(ai::cost::Ttl::OneHour),
            fallback: true,
        },
        spent_this_month_usd: Decimal::ZERO,
        strategies: ai::catalogue::Catalogue::every(),
    }
}

/// Thirty sessions of a steady climb to `last`.
fn daily(s: &str, last: &str) -> Vec<Bar> {
    (0..30)
        .map(|i| {
            let close = d(last) - Decimal::from(29 - i);
            Bar {
                symbol: sym(s),
                start: et(day1() - Duration::days(45 - i), 9, 30),
                seconds: 23_400,
                open: close - d("0.20"),
                high: close + d("0.50"),
                low: close - d("1.00"),
                close,
                volume: Decimal::from(3_900_000),
                label: PriceLabel::Simulated,
            }
        })
        .collect()
}

fn candidates(enabled: bool, max_picks: u32) -> Candidates {
    let c = |n: u128, s: &str, last: &str| Candidate {
        suggestion_id: n,
        symbol: sym(s),
        why: format!("Hot by volume #{n}"),
        daily: daily(s, last),
    };
    Candidates {
        day: Some(day1()),
        enabled,
        max_picks,
        judged: false,
        list: vec![c(1, "NVDA", "140"), c(2, "SHOP", "110"), c(3, "XYZ", "60")],
    }
}

type Log = Arc<Mutex<Vec<Call>>>;

/// A scripted AI: the picks answers in turn, and a morning answer that assigns nothing new.
fn advisor(
    log: Log,
    mut picks: Vec<Result<String, Failure>>,
) -> impl FnMut(&Call) -> Result<Answer, Failure> + Send {
    picks.reverse();
    move |call: &Call| {
        log.lock().unwrap().push(call.clone());
        let stocks = engine::prompt::symbols_in(&call.user, "stocks");
        let text = match call.purpose.db_name() {
            "PICKS" => picks.pop().expect("a scripted picks answer")?,
            _ => {
                let mut a = json!({ "summary": "Scripted." });
                if !stocks.is_empty() {
                    a["assignments"] = stocks
                        .iter()
                        .map(|s| json!({"symbol": s, "strategy": "NO_TRADE", "params": [], "confidence": 0.5, "explanation": "scripted"}))
                        .collect();
                }
                a.to_string()
            }
        };
        Ok(Answer::new(text, d("0.02")))
    }
}

fn good() -> String {
    json!({"summary": "Two leaders in an uptrend.", "picks": [
        {"symbol": "SHOP", "verdict": "PICK", "explanation": "above both averages, near the 20-day high"},
        {"symbol": "NVDA", "verdict": "PICK", "explanation": "steady trend, RSI not stretched"},
        {"symbol": "XYZ", "verdict": "PASS", "explanation": "thin data"}]})
    .to_string()
}

fn healthy<A: Advisor>(e: &mut Engine<A>, mono: Millis) {
    e.report(Check::Database, Status::Healthy, mono);
    e.report(Check::MarketData, Status::Healthy, mono);
    e.report_skew(15, mono);
    e.report_disk(d("48"), mono);
}

async fn run<A: Advisor>(
    e: &mut Engine<A>,
    t0: DateTime<Utc>,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) {
    let mut t = from;
    while t <= to {
        let mono = (t - t0).num_milliseconds() as Millis;
        healthy(e, mono);
        e.tick(t, mono).await;
        t += Duration::minutes(1);
    }
}

fn purposes(log: &Log) -> Vec<&'static str> {
    log.lock()
        .unwrap()
        .iter()
        .map(|c| c.purpose.db_name())
        .collect()
}

#[tokio::test]
async fn the_picks_call_goes_once_at_the_approvals_time_and_hands_on_every_verdict() {
    let log: Log = Arc::default();
    let t0 = et(day1(), 8, 0);
    let mut e = Engine::new(
        settings("30"),
        advisor(log.clone(), vec![Ok(good())]),
        t0,
        0,
    )
    .unwrap();
    e.approve(&[sym("AAPL")], t0);
    e.set_candidates(candidates(true, 2));
    // Nothing before 8:45.
    run(&mut e, t0, t0, et(day1(), 8, 44)).await;
    assert!(purposes(&log).is_empty());
    assert!(e.picked().is_empty());
    run(&mut e, t0, et(day1(), 8, 45), et(day1(), 9, 1)).await;
    assert_eq!(
        purposes(&log),
        ["PICKS", "MORNING"],
        "once, then the morning call"
    );
    let call = log.lock().unwrap()[0].clone();
    assert!(
        call.user
            .starts_with("<context>\npurpose: PICKS\ntime_et: 2026-12-01 08:45\n"),
        "{}",
        call.user
    );
    assert_eq!(
        engine::prompt::symbols_in(&call.user, "stocks"),
        ["NVDA", "SHOP", "XYZ"]
    );
    assert!(
        call.user.contains("NVDA,\"Hot by volume #1\""),
        "{}",
        call.user
    );
    assert!(
        call.user.contains("approved: AAPL\nheld: none"),
        "{}",
        call.user
    );
    assert!(call.user.contains("at most 2."), "{}", call.user);
    // The features come from the candidates' own daily bars: NVDA's last close.
    assert!(call.user.contains("\nNVDA,140.00,"), "{}", call.user);
    // They come with the market, unknown here, and with what the account's size leaves for each: 178 shares at the
    // order limit of CAD 25,000, USD 1.19 each way, and a risk of CAD 1,000 a trade, both at par.
    assert!(call.user.contains("\nregime: UNKNOWN\n"), "{}", call.user);
    assert!(
        call.user
            .lines()
            .any(|l| l.starts_with("NVDA,140.00,") && l.ends_with(",0.1,714.2,NO_TRADE")),
        "{}",
        call.user
    );
    let schema: Value = call.schema.clone();
    assert_eq!(
        schema["properties"]["picks"]["items"]["properties"]["symbol"]["enum"],
        json!(["NVDA", "SHOP", "XYZ"])
    );
    // The record, and what the service gets.
    let c = &e.calls()[0];
    assert_eq!(
        (c.purpose.db_name(), c.outcome, c.attempt),
        ("PICKS", "OK", 1)
    );
    assert_eq!(c.trigger, "Claude's picks: 3 candidates, at most 2");
    let p = &e.picked()[0];
    assert_eq!(e.picked().len(), 1);
    assert_eq!(p.day, day1());
    let v: Vec<(u128, &str, bool, Option<i32>)> = p
        .verdicts
        .iter()
        .map(|v| (v.suggestion_id, v.symbol.as_str(), v.pick, v.rank))
        .collect();
    assert_eq!(
        v,
        [
            (2, "SHOP", true, Some(1)),
            (1, "NVDA", true, Some(2)),
            (3, "XYZ", false, None)
        ]
    );
    // The engine approved nothing itself: the morning call still saw only AAPL.
    let morning = log.lock().unwrap()[1].clone();
    assert_eq!(
        engine::prompt::symbols_in(&morning.user, "stocks"),
        ["AAPL"]
    );
    assert!(e.approved().contains(&sym("AAPL")) && e.approved().len() == 1);
    // An AI audit row names the picks.
    let row = e
        .audit()
        .rows()
        .iter()
        .find(|r| r.event.action == "PICKS")
        .expect("a PICKS audit row");
    let details = row.event.details_json.clone().unwrap_or_default();
    assert!(
        details.contains("\"picked\":[\"SHOP\",\"NVDA\"]"),
        "{details}"
    );
    // Not asked again the same day, whatever arrives.
    e.set_candidates(candidates(true, 2));
    run(&mut e, t0, et(day1(), 9, 2), et(day1(), 9, 20)).await;
    assert_eq!(purposes(&log).iter().filter(|p| **p == "PICKS").count(), 1);
}

#[tokio::test]
async fn picks_due_at_a_start_wait_for_the_markets_history() {
    let log: Log = Arc::default();
    let t0 = et(day1(), 8, 50);
    let ai = advisor(log.clone(), vec![Ok(good())]);
    let mut e = Engine::new(settings("30"), ai, t0, 0).unwrap();
    e.wait_for_prices();
    e.set_candidates(candidates(true, 2));
    run(&mut e, t0, t0, t0 + Duration::minutes(1)).await;
    assert!(purposes(&log).is_empty());
    for s in engine::regime::FUNDS {
        let mut days = daily(s, "600");
        // The label wants the last session's bar too.
        days.last_mut().unwrap().start = et(day1() - Duration::days(1), 9, 30);
        e.seed_history(&sym(s), days, Vec::new());
    }
    e.history_read();
    // Inside the two minutes: what it waited for is in.
    let t = t0 + Duration::seconds(90);
    healthy(&mut e, 90_000);
    e.tick(t, 90_000).await;
    assert_eq!(purposes(&log), ["PICKS"]);
    assert!(log.lock().unwrap()[0].user.contains("\nregime: TREND_UP\n"));
}

#[tokio::test]
async fn nothing_is_asked_where_settings_leave_it_off_or_the_day_is_judged_or_empty() {
    for c in [
        candidates(false, 5),
        Candidates {
            judged: true,
            ..candidates(true, 5)
        },
        Candidates {
            list: vec![],
            ..candidates(true, 5)
        },
        Candidates {
            day: Some(day1() - Duration::days(1)),
            ..candidates(true, 5)
        },
        Candidates::default(),
    ] {
        let log: Log = Arc::default();
        let t0 = et(day1(), 8, 0);
        let mut e = Engine::new(settings("30"), advisor(log.clone(), vec![]), t0, 0).unwrap();
        e.set_candidates(c.clone());
        run(&mut e, t0, t0, et(day1(), 9, 30)).await;
        assert!(!purposes(&log).contains(&"PICKS"), "{c:?}");
        assert!(e.picked().is_empty());
    }
}

#[tokio::test]
async fn a_refused_answer_gets_one_retry_and_a_second_refusal_leaves_the_list_to_you() {
    // Three picks where two are allowed, then a good answer.
    let too_many = json!({"summary": "s", "picks": [
        {"symbol": "SHOP", "verdict": "PICK", "explanation": "a"},
        {"symbol": "NVDA", "verdict": "PICK", "explanation": "b"},
        {"symbol": "XYZ", "verdict": "PICK", "explanation": "c"}]})
    .to_string();
    let log: Log = Arc::default();
    let t0 = et(day1(), 8, 0);
    let script = vec![Ok(too_many.clone()), Ok(good())];
    let mut e = Engine::new(settings("30"), advisor(log.clone(), script), t0, 0).unwrap();
    e.set_candidates(candidates(true, 2));
    run(&mut e, t0, t0, et(day1(), 8, 46)).await;
    let outcomes: Vec<(&str, u8)> = e.calls().iter().map(|c| (c.outcome, c.attempt)).collect();
    assert_eq!(outcomes, [("INVALID_ENVELOPE", 1), ("OK", 2)]);
    assert!(
        log.lock().unwrap()[1]
            .correction
            .as_deref()
            .unwrap()
            .contains("at most 2")
    );
    assert_eq!(e.picked().len(), 1);

    // Refused twice: no verdicts, an alert, and no third try.
    let log: Log = Arc::default();
    let script = vec![Ok(too_many.clone()), Ok(too_many)];
    let mut e = Engine::new(settings("30"), advisor(log.clone(), script), t0, 0).unwrap();
    e.set_candidates(candidates(true, 2));
    run(&mut e, t0, t0, et(day1(), 9, 30)).await;
    assert_eq!(purposes(&log).iter().filter(|p| **p == "PICKS").count(), 2);
    assert!(e.picked().is_empty());
    assert!(
        e.alerts()
            .iter()
            .any(|a| a.contains("Claude's picks weren't made today")),
        "{:?}",
        e.alerts()
    );

    // A failed call: the same, after one try.
    let log: Log = Arc::default();
    let mut e = Engine::new(
        settings("30"),
        advisor(log.clone(), vec![Err("timed out".into())]),
        t0,
        0,
    )
    .unwrap();
    e.set_candidates(candidates(true, 2));
    run(&mut e, t0, t0, et(day1(), 9, 30)).await;
    assert_eq!(purposes(&log).iter().filter(|p| **p == "PICKS").count(), 1);
    assert!(e.picked().is_empty());
}

#[tokio::test]
async fn a_list_that_comes_late_is_judged_when_it_comes_and_the_cap_stops_the_call() {
    let log: Log = Arc::default();
    let t0 = et(day1(), 8, 0);
    let mut e = Engine::new(
        settings("30"),
        advisor(log.clone(), vec![Ok(good())]),
        t0,
        0,
    )
    .unwrap();
    run(&mut e, t0, t0, et(day1(), 9, 40)).await;
    assert!(!purposes(&log).contains(&"PICKS"));
    e.set_candidates(candidates(true, 2));
    run(&mut e, t0, et(day1(), 9, 41), et(day1(), 9, 42)).await;
    assert_eq!(purposes(&log).iter().filter(|p| **p == "PICKS").count(), 1);
    assert_eq!(e.picked().len(), 1);

    // Under a cap too small for the call's worst case, it never reaches the AI.
    let log: Log = Arc::default();
    let mut e = Engine::new(settings("0.01"), advisor(log.clone(), vec![]), t0, 0).unwrap();
    e.set_candidates(candidates(true, 2));
    run(&mut e, t0, t0, et(day1(), 8, 46)).await;
    assert!(purposes(&log).is_empty());
    assert_eq!(e.calls()[0].outcome, "SKIPPED_BUDGET");
    assert!(e.picked().is_empty());
}
