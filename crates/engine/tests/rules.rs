//! The engine's own rules, one at a time, without market data: how a start waits for its checks, the emergency stop
//! and its way back, which triggers you may resolve, and what the AI spend cap stops (Doc 5, 5.2 and 5.3; Doc 6).

use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use chrono_tz::America::New_York;
use domain::{AccountId, BotId, Symbol};
use engine::bot::{State, Trigger};
use engine::engine::{Answer, Call, Engine, Failure, Settings};
use ops::Millis;
use ops::audit::Actor;
use ops::health::{Check, Status};
use risk::Limits;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::str::FromStr;
use std::sync::{Arc, Mutex};

type Ai = Box<dyn FnMut(&Call) -> Result<Answer, Failure> + Send>;

fn d(x: &str) -> Decimal {
    Decimal::from_str(x).unwrap()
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

fn settings(spent: &str) -> Settings {
    Settings {
        account: AccountId::from_u128(0xA1),
        bot: BotId::from_u128(0xB1),
        starting_cad: Decimal::from(100_000),
        limits: Limits::virtual_defaults(Decimal::from(100_000)),
        times: calendar::Schedule::default(),
        budget: ai::budget::BudgetPolicy::new(d("50"), 50, 80).unwrap(),
        call: ai::request::CallSettings {
            model: "claude-opus-5-5".into(),
            effort: "medium".into(),
            max_tokens: 4_000,
            cache_ttl: None,
            fallback: false,
        },
        spent_this_month_usd: d(spent),
        strategies: ai::catalogue::Catalogue::every(),
    }
}

/// An AI that is never meant to be asked.
fn silent() -> Ai {
    Box::new(|c: &Call| panic!("no call expected, got {}", c.purpose.db_name()))
}

/// Every check the service reports, healthy, at `mono`.
fn healthy<A: engine::engine::Advisor>(e: &mut Engine<A>, mono: Millis) {
    e.report(Check::Database, Status::Healthy, mono);
    e.report(Check::MarketData, Status::Healthy, mono);
    e.report_skew(15, mono);
    e.report_disk(d("48"), mono);
}

fn actions<A: engine::engine::Advisor>(e: &Engine<A>) -> Vec<String> {
    e.audit()
        .rows()
        .iter()
        .map(|r| r.event.action.clone())
        .collect()
}

fn details(row: &ops::audit::Row) -> Value {
    serde_json::from_str(row.event.details_json.as_deref().unwrap_or("null")).unwrap()
}

/// An engine started at 8:00 ET on a session day, its checks reported and the bot Running.
async fn running() -> Engine<Ai> {
    let t0 = et(day1(), 8, 0);
    let mut e = Engine::new(settings("0"), silent(), t0, 0).unwrap();
    healthy(&mut e, 0);
    e.tick(t0, 0).await;
    assert_eq!(e.bot().state(), State::Running);
    assert!(e.entries_open());
    e
}

#[tokio::test]
async fn a_start_waits_in_starting_until_its_checks_report_and_latches_nothing_meanwhile() {
    let t0 = et(day1(), 8, 0);
    let mut e = Engine::new(settings("0"), silent(), t0, 0).unwrap();
    for m in 0..10u32 {
        let mono = Millis::from(m) * 60_000;
        e.tick(t0 + Duration::minutes(i64::from(m)), mono).await;
    }
    // Ten minutes with no database, market data, clock or disk report: still starting, and no trigger that would
    // need you, because nothing has been up yet to fail.
    assert_eq!(e.bot().state(), State::Starting);
    assert!(e.bot().triggers().is_empty(), "{:?}", e.bot().triggers());
    assert!(!e.entries_open());
    assert_eq!(actions(&e), ["START"]);

    // The checks report: it becomes Running, and entries open with one row.
    healthy(&mut e, 600_000);
    e.tick(t0 + Duration::minutes(10), 600_000).await;
    assert_eq!(e.bot().state(), State::Running);
    assert!(e.entries_open());
    assert_eq!(actions(&e), ["START", "ENTRIES_RESUMED"]);
    assert!(e.held_by().is_empty());

    // From now on a failed check is a trigger, with its rows.
    healthy(&mut e, 660_000);
    e.report(
        Check::Database,
        Status::Down("write failed".into()),
        660_000,
    );
    e.tick(t0 + Duration::minutes(11), 660_000).await;
    assert!(e.bot().triggers().contains(&Trigger::Database));
    assert_eq!(e.bot().state(), State::Suspended);
    assert!(!e.entries_open());
    let rows = e.audit().rows();
    let raised = rows
        .iter()
        .find(|r| r.event.action == "TRIGGER_RAISED")
        .unwrap();
    assert_eq!(details(raised)["trigger"], "DATABASE");
    // The log's line names the trigger and the check behind it.
    assert_eq!(e.held_by(), ["DATABASE (Database: down: write failed)"]);
    let suspended = rows
        .iter()
        .find(|r| r.event.action == "ENTRIES_SUSPENDED")
        .unwrap();
    assert_eq!(details(suspended)["triggers"], json!(["DATABASE"]));
    assert!(e.audit().verify().is_whole());
}

#[tokio::test]
async fn the_emergency_stop_needs_you_to_resolve_it_and_comes_back_paused() {
    let mut e = running().await;
    let t = et(day1(), 8, 5);
    e.halt(Actor::Telegram, t, 300_000).await;
    assert!(e.bot().triggers().contains(&Trigger::Halt));
    assert_eq!(e.bot().state(), State::Suspended);
    assert!(!e.entries_open());

    // Healthy checks don't lift it: it needs you.
    for m in 1..=5i64 {
        let mono = 300_000 + m as Millis * 60_000;
        healthy(&mut e, mono);
        e.tick(t + Duration::minutes(m), mono).await;
    }
    assert!(e.bot().triggers().contains(&Trigger::Halt));
    assert!(!e.entries_open());

    // Resolved, it comes back Paused, with entries still closed until you resume.
    let t2 = t + Duration::minutes(6);
    healthy(&mut e, 660_000);
    e.resolve(Trigger::Halt, t2, 660_000).await.unwrap();
    assert!(e.bot().triggers().is_empty());
    assert_eq!(e.bot().state(), State::Paused);
    assert!(!e.entries_open());
    e.resume(t2).unwrap();
    assert_eq!(e.bot().state(), State::Running);
    assert!(e.entries_open());
    assert!(e.resume(t2).is_err(), "Running can't resume again");

    let rows = e.audit().rows();
    let from_halt: Vec<&str> = rows
        .iter()
        .skip_while(|r| r.event.action != "HALT")
        .map(|r| r.event.action.as_str())
        .collect();
    assert_eq!(
        from_halt,
        [
            "HALT",
            "ENTRIES_SUSPENDED",
            "TRIGGER_RESOLVED",
            "RESUME",
            "ENTRIES_RESUMED"
        ]
    );
    let halt = rows.iter().find(|r| r.event.action == "HALT").unwrap();
    assert_eq!(halt.event.actor, Actor::Telegram);
    let resolved = rows
        .iter()
        .find(|r| r.event.action == "TRIGGER_RESOLVED")
        .unwrap();
    assert_eq!(
        (resolved.event.actor, details(resolved)["trigger"].clone()),
        (Actor::User, json!("HALT"))
    );
    assert!(e.audit().verify().is_whole());
}

#[tokio::test]
async fn a_trigger_that_clears_by_itself_cannot_be_resolved_nor_one_that_is_not_raised() {
    let mut e = running().await;
    let t = et(day1(), 8, 1);
    healthy(&mut e, 60_000);
    e.report(Check::Database, Status::Down("write failed".into()), 60_000);
    e.tick(t, 60_000).await;
    assert!(e.bot().triggers().contains(&Trigger::Database));
    let before = e.audit().len();

    let err = e.resolve(Trigger::Database, t, 60_000).await.unwrap_err();
    assert_eq!(err, "DATABASE clears by itself");
    assert!(e.bot().triggers().contains(&Trigger::Database));

    let err = e.resolve(Trigger::Halt, t, 60_000).await.unwrap_err();
    assert_eq!(err, "HALT is not raised");
    let err = e.resolve(Trigger::ActorFault, t, 60_000).await.unwrap_err();
    assert_eq!(err, "ACTOR_FAULT is not raised");
    assert_eq!(e.audit().len(), before, "a refused resolve leaves no row");
    assert_eq!(e.bot().state(), State::Suspended);
}

/// The first morning call's answer costs nearly the whole monthly cap, so every later call is skipped: you are
/// alerted once, the bot keeps running, and the stock keeps the morning's assignment through the next day.
#[tokio::test]
async fn the_spend_cap_skips_later_calls_and_keeps_the_assignments() {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let log = asked.clone();
    let ai: Ai = Box::new(move |c: &Call| {
        log.lock().unwrap().push(c.purpose.db_name());
        let answer = json!({
            "summary": "Scripted.",
            "assignments": [{"symbol": "AAPL", "strategy": "ORB_V1", "params": [
                {"name": "range_minutes", "value": 5}, {"name": "rel_volume", "value": 1.0},
                {"name": "deadline_minute", "value": 270}, {"name": "max_stop_pct", "value": 3.0}],
                "confidence": 0.7, "explanation": "opening range"}],
        });
        Ok(Answer::new(answer.to_string(), d("49.99")))
    });
    let t0 = et(day1(), 8, 0);
    let mut e = Engine::new(settings("0"), ai, t0, 0).unwrap();
    let aapl = Symbol::new("AAPL").unwrap();
    e.approve(std::slice::from_ref(&aapl), t0);
    let day2 = NaiveDate::from_ymd_opt(2026, 12, 2).unwrap();
    let mut t = t0;
    while t <= et(day2, 9, 15) {
        let mono = (t - t0).num_milliseconds() as Millis;
        healthy(&mut e, mono);
        e.tick(t, mono).await;
        t += Duration::minutes(1);
    }
    assert_eq!(
        *asked.lock().unwrap(),
        ["MORNING"],
        "only the first call went"
    );
    let calls: Vec<(&str, &str)> = e
        .calls()
        .iter()
        .map(|c| (c.purpose.db_name(), c.outcome))
        .collect();
    assert_eq!(
        calls,
        [
            ("MORNING", "OK"),
            ("DAILY_REVIEW", "SKIPPED_BUDGET"),
            ("MORNING", "SKIPPED_BUDGET")
        ]
    );
    let alerts: Vec<&String> = e
        .alerts()
        .iter()
        .filter(|a| a.starts_with("ai_budget"))
        .collect();
    assert_eq!(alerts.len(), 3, "{alerts:?}");
    assert!(alerts[0].contains("50% of the cap"), "{}", alerts[0]);
    assert!(alerts[1].contains("80% of the cap"), "{}", alerts[1]);
    assert!(
        alerts[2].contains("cap of USD 50 is reached"),
        "{}",
        alerts[2]
    );
    assert_eq!(e.desk().assignment(&aapl), Some(("ORB", 1)));
    assert_eq!(
        actions(&e)
            .iter()
            .filter(|a| a.as_str() == "ASSIGNMENT")
            .count(),
        1
    );
    assert_eq!(e.bot().state(), State::Running);
    assert!(e.entries_open());
    assert!(e.audit().verify().is_whole());
}

/// The database fails at 8:01 and is back at 8:03. Its trigger needs a minute of healthy reports and a
/// reconciliation after the outage (Doc 10, 10.5): the engine reconciles at once while the trigger waits, so it
/// clears at 8:04, not at the 8:05 reconciliation.
#[tokio::test]
async fn the_database_trigger_clears_a_minute_after_it_recovers() {
    let mut e = running().await;
    let t0 = et(day1(), 8, 0);
    for m in 1..=6i64 {
        let mono = m as Millis * 60_000;
        healthy(&mut e, mono);
        if m < 3 {
            e.report(Check::Database, Status::Down("write failed".into()), mono);
        }
        e.tick(t0 + Duration::minutes(m), mono).await;
    }
    let at = |action: &str| -> Vec<DateTime<Utc>> {
        e.audit()
            .rows()
            .iter()
            .filter(|r| r.event.action == action && details(r)["trigger"] == "DATABASE")
            .map(|r| r.at)
            .collect()
    };
    assert_eq!(at("TRIGGER_RAISED"), [et(day1(), 8, 1)]);
    assert_eq!(at("TRIGGER_CLEARED"), [et(day1(), 8, 4)]);
    assert_eq!(e.bot().state(), State::Running);
    assert!(e.entries_open());
}
