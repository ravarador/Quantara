//! B42's limits (Doc 7, 7.7; RISK-5) through the API, on the in-memory backend with its clock moved by hand: lowering
//! a limit applies at once without the PIN, even while PIN actions are locked; raising one in Paper or Live takes the
//! PIN and starts 15 minutes and 5 seconds later; a mixed change is two sets; a newer change replaces a waiting one;
//! Virtual never waits; and every change has its audit row.

mod common;
use api::backend::{COOLING_OFF, LimitsWrite, MemoryBackend, StoredSet};
use api::limits::Value as LimitValue;
use api::types::{Account, Env, Looser};
use api::{Api, Backend};
use axum::Router;
use axum::http::StatusCode;
use chrono::{DateTime, Duration, Utc};
use common::*;
use risk::Limits;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use uuid::Uuid;

const V: u128 = 0x1111_1111_1111_4111_8111_1111_1111_1111;
const P: u128 = 0x2222_2222_2222_4222_8222_2222_2222_2222;
const L: u128 = 0x3333_3333_3333_4333_8333_3333_3333_3333;
/// A Paper account with no limits yet and no starting capital.
const NEW_PAPER: u128 = 0x4444_4444_4444_4444_8444_4444_4444_4444;
/// A Virtual account with no limits yet.
const NEW_VIRTUAL: u128 = 0x5555_5555_5555_4555_8555_5555_5555_5555;

fn t0() -> DateTime<Utc> {
    "2026-11-30T15:00:00Z".parse().unwrap()
}

fn account(n: u128, env: Env, name: &str) -> Account {
    Account {
        account_id: Uuid::from_u128(n),
        env,
        name: name.into(),
        base_currency: "CAD".into(),
        broker_account_code: None,
        starting_capital: (env == Env::Virtual).then(|| Decimal::from(25_000)),
        status: "ACTIVE".into(),
        created_utc: "2026-11-27T14:30:00Z".parse().unwrap(),
    }
}

fn paper_limits() -> Limits {
    Limits::broker_defaults(Decimal::from(100_000))
}

fn stored(seq: i64, account: u128, env: Env, limits: Limits, from: DateTime<Utc>) -> StoredSet {
    StoredSet {
        seq,
        limit_set_id: Uuid::new_v4(),
        account_id: Uuid::from_u128(account),
        env,
        limits,
        effective_from_utc: from,
        created_utc: from,
        created_by: "setup".into(),
        reason: None,
    }
}

struct World {
    b: MemoryBackend,
    app: Router,
    cookie: String,
}

impl World {
    async fn new() -> World {
        let (st, b) = setup();
        {
            let mut m = b.0.lock().unwrap();
            m.now = Some(t0());
            for (n, env, name) in [
                (V, Env::Virtual, "Virtual"),
                (P, Env::Paper, "Paper"),
                (L, Env::Live, "Live"),
                (NEW_PAPER, Env::Paper, "Second paper"),
                (NEW_VIRTUAL, Env::Virtual, "Second virtual"),
            ] {
                m.accounts.insert(Uuid::from_u128(n), account(n, env, name));
            }
            let day_before = t0() - Duration::days(1);
            m.limit_sets = vec![
                stored(
                    1,
                    V,
                    Env::Virtual,
                    Limits::virtual_defaults(Decimal::from(25_000)),
                    day_before,
                ),
                stored(2, P, Env::Paper, paper_limits(), day_before),
                stored(3, L, Env::Live, paper_limits(), day_before),
            ];
        }
        let app = app(&st);
        let cookie = signed_in(&app).await;
        World { b, app, cookie }
    }

    fn at(&self, t: DateTime<Utc>) {
        self.b.0.lock().unwrap().now = Some(t);
    }

    async fn get(&self, env: &str) -> Answer {
        send(
            &self.app,
            browser(
                "GET",
                &format!("/api/v1/env/{env}/limits"),
                Some(&self.cookie),
                "",
            ),
        )
        .await
    }

    /// The account's entry in `GET /limits`.
    async fn of(&self, env: &str, account: u128) -> Value {
        let a = self.get(env).await;
        assert_eq!(a.status, StatusCode::OK, "{}", a.text);
        a.json["accounts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["accountId"] == Uuid::from_u128(account).to_string())
            .cloned()
            .unwrap_or_else(|| panic!("no account {account:x} in {}", a.text))
    }

    async fn change(&self, env: &str, account: u128, changes: Value, pin: Option<&str>) -> Answer {
        let mut body = json!({ "accountId": Uuid::from_u128(account), "changes": changes });
        if let Some(p) = pin {
            body["pin"] = json!(p);
        }
        send(
            &self.app,
            browser(
                "POST",
                &format!("/api/v1/env/{env}/limits"),
                Some(&self.cookie),
                &body.to_string(),
            ),
        )
        .await
    }

    fn sets(&self) -> usize {
        self.b.0.lock().unwrap().limit_sets.len()
    }

    /// The last audit row's (action, env, entity type, details).
    fn last_audit(&self) -> (String, Option<String>, Option<String>, Value) {
        let m = self.b.0.lock().unwrap();
        let r = m.chain.last().expect("an audit row");
        (
            r.event.action.clone(),
            r.event.env.map(|e| e.db_name().to_string()),
            r.event.entity_type.clone(),
            serde_json::from_str(r.event.details_json.as_deref().unwrap_or("null")).unwrap(),
        )
    }
}

fn time(v: &Value) -> DateTime<Utc> {
    v.as_str()
        .unwrap_or_else(|| panic!("not a time: {v}"))
        .parse()
        .unwrap()
}

#[tokio::test]
async fn the_page_gets_each_accounts_limits_the_fields_and_how_long_a_raise_waits() {
    let w = World::new().await;
    let a = w.get("paper").await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json["env"], "paper");
    assert_eq!(a.json["coolingOffMs"], 905_000);
    assert_eq!(time(&a.json["dbNowUtc"]), t0());
    let fields = a.json["fields"].as_array().unwrap();
    assert_eq!(fields.len(), 17);
    assert_eq!(fields[0]["key"], "riskPerTradePct");
    assert_eq!(fields[0]["min"], "0");
    assert_eq!(fields[0]["minExclusive"], true);
    assert_eq!(fields[0]["max"], "5");
    let min_price = fields.iter().find(|f| f["key"] == "minPriceUsd").unwrap();
    assert_eq!(min_price["looser"], "lower");
    let accounts = a.json["accounts"].as_array().unwrap();
    assert_eq!(accounts.len(), 2, "Paper's accounts only: {}", a.text);
    let p = w.of("paper", P).await;
    assert_eq!(p["accountName"], "Paper");
    assert_eq!(p["effective"]["values"]["riskPerTradePct"], "0.5");
    assert_eq!(p["effective"]["values"]["maxOpenPositions"], 5);
    assert_eq!(p["effective"]["values"]["maxOrderValueCad"], "20000");
    assert_eq!(p["effective"]["values"]["allowWeekendHolds"], true);
    assert_eq!(p["pending"], json!([]));
    assert_eq!(p["defaults"], Value::Null);
    // No limits yet: Paper's defaults need an equity from IBKR; Virtual's come from its starting capital.
    let n = w.of("paper", NEW_PAPER).await;
    assert_eq!(
        (n["effective"].clone(), n["defaults"].clone()),
        (Value::Null, Value::Null)
    );
    let n = w.of("virtual", NEW_VIRTUAL).await;
    assert_eq!(n["effective"], Value::Null);
    assert_eq!(n["defaults"]["riskPerTradePct"], "1");
    assert_eq!(n["defaults"]["maxOrderValueCad"], "6200");
    assert_eq!(w.get("virtual").await.json["coolingOffMs"], 0);
}

#[tokio::test]
async fn lowering_a_paper_or_live_limit_applies_at_once_without_the_pin() {
    let w = World::new().await;
    for (env, id) in [("paper", P), ("live", L)] {
        let a = w
            .change(
                env,
                id,
                json!({"maxOpenPositions": 3, "minPriceUsd": "7.5"}),
                None,
            )
            .await;
        assert_eq!(a.status, StatusCode::OK, "{}", a.text);
        assert_eq!(a.json["coolingOff"], false);
        assert_eq!(
            a.json["tightened"],
            json!(["maxOpenPositions", "minPriceUsd"])
        );
        assert_eq!(a.json["loosened"], json!([]));
        assert_eq!(a.json["sets"].as_array().unwrap().len(), 1);
        assert_eq!(time(&a.json["effectiveFromUtc"]), t0());
        let e = &w.of(env, id).await["effective"];
        assert_eq!(e["values"]["maxOpenPositions"], 3);
        assert_eq!(e["values"]["minPriceUsd"], "7.5");
        assert_eq!(e["values"]["maxTradesPerDay"], 10, "the rest is as it was");
        assert_eq!(e["createdBy"], USER);
        let (action, aenv, entity, d) = w.last_audit();
        assert_eq!(action, "LIMITS_CHANGED");
        assert_eq!(aenv.as_deref(), Some(env.to_uppercase().as_str()));
        assert_eq!(entity.as_deref(), Some("RiskLimitSet"));
        assert_eq!(d["username"], USER);
        assert_eq!(
            d["changes"]["maxOpenPositions"],
            json!({"from": 5, "to": 3})
        );
        assert_eq!(
            d["changes"]["minPriceUsd"],
            json!({"from": "5", "to": "7.5"})
        );
        assert_eq!(d["coolingOff"], false);
        assert_eq!(d["effectiveFromUtc"], "2026-11-30T15:00:00Z");
    }
}

#[tokio::test]
async fn raising_a_paper_limit_takes_the_pin_and_starts_15_minutes_and_5_seconds_later() {
    let w = World::new().await;
    let raise = json!({"maxTradesPerDay": 20});
    let before = w.sets();
    let a = w.change("paper", P, raise.clone(), None).await;
    assert!(a.is(StatusCode::FORBIDDEN, "PIN_REQUIRED"), "{}", a.text);
    let a = w.change("paper", P, raise.clone(), Some("000000")).await;
    assert!(a.is(StatusCode::FORBIDDEN, "PIN_INVALID"), "{}", a.text);
    assert_eq!(w.sets(), before, "nothing saved without the right PIN");
    let a = w.change("paper", P, raise, Some(PIN)).await;
    assert_eq!(a.status, StatusCode::ACCEPTED, "{}", a.text);
    assert_eq!(a.json["coolingOff"], true);
    assert_eq!(a.json["loosened"], json!(["maxTradesPerDay"]));
    let starts = time(&a.json["effectiveFromUtc"]);
    assert_eq!(starts, t0() + Duration::seconds(905));
    let p = w.of("paper", P).await;
    assert_eq!(p["effective"]["values"]["maxTradesPerDay"], 10, "not yet");
    assert_eq!(p["pending"][0]["values"]["maxTradesPerDay"], 20);
    assert_eq!(time(&p["pending"][0]["effectiveFromUtc"]), starts);
    w.at(starts - Duration::milliseconds(1));
    assert_eq!(
        w.of("paper", P).await["effective"]["values"]["maxTradesPerDay"],
        10
    );
    w.at(starts);
    let p = w.of("paper", P).await;
    assert_eq!(p["effective"]["values"]["maxTradesPerDay"], 20);
    assert_eq!(p["pending"], json!([]));
    let (_, _, _, d) = w.last_audit();
    assert_eq!(d["loosened"], json!(["maxTradesPerDay"]));
    assert_eq!(d["coolingOff"], true);
    assert_eq!(d["effectiveFromUtc"], "2026-11-30T15:15:05Z");
}

/// One step looser or tighter than `v`, as the database's columns keep it.
fn step(s: &api::limits::Spec, v: LimitValue, looser: bool) -> Option<LimitValue> {
    let up = looser == (s.looser == Looser::Higher);
    Some(match v {
        LimitValue::Dec(d) => {
            let one = Decimal::new(1, s.decimals.min(1));
            LimitValue::Dec(if up { d + one } else { d - one })
        }
        LimitValue::Count(n) => LimitValue::Count(if up { n + 1 } else { n - 1 }),
        LimitValue::Flag(b) if b != looser => LimitValue::Flag(looser),
        LimitValue::Flag(_) => return None,
    })
}

#[tokio::test]
async fn every_limit_applies_at_once_when_lowered_and_waits_when_raised_in_live() {
    let w = World::new().await;
    let mut cur = paper_limits();
    let mut t = t0();
    for s in &api::limits::SPECS {
        if let Some(down) = step(s, (s.get)(&cur), false) {
            let a = w
                .change("live", L, json!({ s.key: down.json() }), None)
                .await;
            assert_eq!(a.status, StatusCode::OK, "{}: {}", s.key, a.text);
            assert_eq!(a.json["tightened"], json!([s.key]), "{}", s.key);
            (s.set)(&mut cur, down);
            assert_eq!(
                w.of("live", L).await["effective"]["values"][s.key],
                down.json(),
                "{}",
                s.key
            );
        }
        let up = step(s, (s.get)(&cur), true).expect("every limit can be raised from here");
        let a = w
            .change("live", L, json!({ s.key: up.json() }), Some(PIN))
            .await;
        assert_eq!(a.status, StatusCode::ACCEPTED, "{}: {}", s.key, a.text);
        assert_eq!(a.json["loosened"], json!([s.key]), "{}", s.key);
        let e = w.of("live", L).await;
        assert_eq!(
            e["effective"]["values"][s.key],
            (s.get)(&cur).json(),
            "{} waits",
            s.key
        );
        assert_eq!(e["pending"][0]["values"][s.key], up.json(), "{}", s.key);
        t += Duration::seconds(905);
        w.at(t);
        (s.set)(&mut cur, up);
        assert_eq!(
            w.of("live", L).await["effective"]["values"][s.key],
            up.json(),
            "{} after the wait",
            s.key
        );
    }
}

#[tokio::test]
async fn a_mixed_change_lowers_now_and_applies_the_whole_change_when_the_wait_ends() {
    let w = World::new().await;
    let a = w
        .change(
            "paper",
            P,
            json!({"maxOpenPositions": 3, "maxTradesPerDay": 20, "holdThroughEarnings": true}),
            Some(PIN),
        )
        .await;
    assert_eq!(a.status, StatusCode::ACCEPTED, "{}", a.text);
    assert_eq!(a.json["tightened"], json!(["maxOpenPositions"]));
    assert_eq!(
        a.json["loosened"],
        json!(["maxTradesPerDay", "holdThroughEarnings"])
    );
    let sets = a.json["sets"].as_array().unwrap();
    assert_eq!(sets.len(), 2, "{}", a.text);
    assert_eq!(time(&sets[0]["effectiveFromUtc"]), t0());
    assert_eq!(sets[0]["values"]["maxOpenPositions"], 3);
    assert_eq!(sets[0]["values"]["maxTradesPerDay"], 10);
    assert_eq!(time(&sets[1]["effectiveFromUtc"]), t0() + COOLING_OFF);
    assert_eq!(sets[1]["values"]["maxTradesPerDay"], 20);
    let p = w.of("paper", P).await;
    assert_eq!(
        p["effective"]["values"]["maxOpenPositions"], 3,
        "the lowering applies at once"
    );
    assert_eq!(p["effective"]["values"]["maxTradesPerDay"], 10);
    assert_eq!(p["effective"]["values"]["holdThroughEarnings"], false);
    assert_eq!(p["pending"].as_array().unwrap().len(), 1);
    w.at(t0() + COOLING_OFF);
    let e = &w.of("paper", P).await["effective"]["values"];
    assert_eq!(
        (
            e["maxOpenPositions"].clone(),
            e["maxTradesPerDay"].clone(),
            e["holdThroughEarnings"].clone()
        ),
        (json!(3), json!(20), json!(true))
    );
    // One audit row for the one change.
    let actions = w.b.actions();
    assert_eq!(
        actions.iter().filter(|a| *a == "LIMITS_CHANGED").count(),
        1,
        "{actions:?}"
    );
}

#[tokio::test]
async fn virtual_raises_apply_at_once_and_take_no_pin() {
    let w = World::new().await;
    let a = w
        .change(
            "virtual",
            V,
            json!({"maxTradesPerDay": 60, "riskPerTradePct": "2"}),
            None,
        )
        .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json["coolingOff"], false);
    assert_eq!(
        a.json["loosened"],
        json!(["riskPerTradePct", "maxTradesPerDay"])
    );
    let e = &w.of("virtual", V).await["effective"]["values"];
    assert_eq!(
        (e["maxTradesPerDay"].clone(), e["riskPerTradePct"].clone()),
        (json!(60), json!("2"))
    );
}

#[tokio::test]
async fn lowering_still_works_while_pin_actions_are_locked_and_raising_does_not() {
    let w = World::new().await;
    for i in 0..5 {
        let a = w
            .change("live", L, json!({"maxTradesPerDay": 20}), Some("000000"))
            .await;
        let want = if i < 4 { "PIN_INVALID" } else { "PIN_LOCKED" };
        assert_eq!(a.code(), want, "wrong PIN {}: {}", i + 1, a.text);
    }
    let a = w
        .change("live", L, json!({"maxTradesPerDay": 20}), Some(PIN))
        .await;
    assert!(
        a.is(StatusCode::LOCKED, "PIN_LOCKED"),
        "even the right PIN: {}",
        a.text
    );
    let a = w
        .change(
            "live",
            L,
            json!({"maxTradesPerDay": 8, "maxOpenPositions": 4}),
            None,
        )
        .await;
    assert_eq!(
        a.status,
        StatusCode::OK,
        "lowering while locked: {}",
        a.text
    );
    assert_eq!(
        w.of("live", L).await["effective"]["values"]["maxTradesPerDay"],
        8
    );
    // A mixed change raises something, so it waits for the lockout to end.
    let a = w
        .change(
            "live",
            L,
            json!({"maxTradesPerDay": 7, "maxOpenPositions": 6}),
            Some(PIN),
        )
        .await;
    assert!(a.is(StatusCode::LOCKED, "PIN_LOCKED"), "{}", a.text);
    assert_eq!(
        w.of("live", L).await["effective"]["values"]["maxTradesPerDay"],
        8,
        "none of it saved"
    );
}

#[tokio::test]
async fn a_newer_change_replaces_a_waiting_raise() {
    let w = World::new().await;
    let a = w
        .change("paper", P, json!({"maxTradesPerDay": 20}), Some(PIN))
        .await;
    assert_eq!(a.status, StatusCode::ACCEPTED, "{}", a.text);
    w.at(t0() + Duration::minutes(5));
    let a = w
        .change("paper", P, json!({"maxOpenPositions": 4}), None)
        .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json["replacedPending"], true);
    let p = w.of("paper", P).await;
    assert_eq!(p["pending"], json!([]), "the raise no longer waits");
    w.at(t0() + Duration::minutes(30));
    let e = &w.of("paper", P).await["effective"]["values"];
    assert_eq!(
        (e["maxTradesPerDay"].clone(), e["maxOpenPositions"].clone()),
        (json!(10), json!(4))
    );
}

#[tokio::test]
async fn a_raise_saved_while_another_waits_replaces_it_and_waits_its_own_15_minutes() {
    let w = World::new().await;
    w.change("paper", P, json!({"maxTradesPerDay": 20}), Some(PIN))
        .await;
    w.at(t0() + Duration::minutes(10));
    let a = w
        .change("paper", P, json!({"maxOpenPositions": 6}), Some(PIN))
        .await;
    assert_eq!(a.status, StatusCode::ACCEPTED, "{}", a.text);
    assert_eq!(a.json["replacedPending"], true);
    // A set that starts now replaces the first raise, which would otherwise start in 5 minutes.
    assert_eq!(a.json["sets"].as_array().unwrap().len(), 2, "{}", a.text);
    w.at(t0() + Duration::minutes(20));
    let e = &w.of("paper", P).await["effective"]["values"];
    assert_eq!(
        (e["maxTradesPerDay"].clone(), e["maxOpenPositions"].clone()),
        (json!(10), json!(5))
    );
    w.at(t0() + Duration::minutes(10) + COOLING_OFF);
    let e = &w.of("paper", P).await["effective"]["values"];
    assert_eq!(
        (e["maxTradesPerDay"].clone(), e["maxOpenPositions"].clone()),
        (json!(10), json!(6))
    );
}

#[tokio::test]
async fn saving_the_limits_in_effect_cancels_a_waiting_raise_and_is_refused_when_nothing_waits() {
    let w = World::new().await;
    let a = w.change("paper", P, json!({}), None).await;
    assert!(
        a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
        "{}",
        a.text
    );
    let a = w
        .change("paper", P, json!({"maxTradesPerDay": 10}), None)
        .await;
    assert!(
        a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
        "the same value: {}",
        a.text
    );
    w.change("paper", P, json!({"maxTradesPerDay": 20}), Some(PIN))
        .await;
    let a = w.change("paper", P, json!({}), None).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json["replacedPending"], true);
    w.at(t0() + Duration::hours(1));
    assert_eq!(
        w.of("paper", P).await["effective"]["values"]["maxTradesPerDay"],
        10
    );
}

#[tokio::test]
async fn an_accounts_first_set_needs_every_limit_and_in_paper_the_pin() {
    let w = World::new().await;
    let a = w
        .change(
            "paper",
            NEW_PAPER,
            json!({"maxOpenPositions": 3}),
            Some(PIN),
        )
        .await;
    assert!(
        a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
        "{}",
        a.text
    );
    assert_eq!(a.json["fields"].as_array().unwrap().len(), 16, "{}", a.text);
    assert!(
        a.json["detail"].as_str().unwrap().contains("needs all 17"),
        "{}",
        a.text
    );
    let all = serde_json::to_value(api::types::LimitValues::from(&paper_limits())).unwrap();
    let a = w.change("paper", NEW_PAPER, all.clone(), None).await;
    assert!(a.is(StatusCode::FORBIDDEN, "PIN_REQUIRED"), "{}", a.text);
    let a = w.change("paper", NEW_PAPER, all.clone(), Some(PIN)).await;
    assert_eq!(a.status, StatusCode::OK, "it applies at once: {}", a.text);
    assert_eq!(w.of("paper", NEW_PAPER).await["effective"]["values"], all);
    let (_, _, _, d) = w.last_audit();
    assert_eq!(d["first"], true);
    // Virtual's first set takes no PIN.
    let defaults = w.of("virtual", NEW_VIRTUAL).await["defaults"].clone();
    let a = w.change("virtual", NEW_VIRTUAL, defaults, None).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
}

#[tokio::test]
async fn bad_changes_are_refused_by_field_and_save_nothing() {
    let w = World::new().await;
    let before = w.sets();
    let cases = [
        (
            json!({"riskPerTradePct": "6"}),
            "riskPerTradePct",
            "Risk per trade must be more than 0 and at most 5",
        ),
        (
            json!({"riskPerTradePct": "0"}),
            "riskPerTradePct",
            "more than 0",
        ),
        (
            json!({"riskPerTradePct": "0.505"}),
            "riskPerTradePct",
            "at most 2 decimal places",
        ),
        (
            json!({"riskPerTradePct": 0.5}),
            "riskPerTradePct",
            "written as a string",
        ),
        (
            json!({"maxOpenPositions": 101}),
            "maxOpenPositions",
            "whole number from 1 to 100",
        ),
        (
            json!({"maxHoldingDays": 0}),
            "maxHoldingDays",
            "from 1 to 60",
        ),
        (
            json!({"entryCutoffMinutes": 121}),
            "entryCutoffMinutes",
            "from 0 to 120",
        ),
        (
            json!({"maxOrderValueCad": "100.00001"}),
            "maxOrderValueCad",
            "at most 4 decimal places",
        ),
        (
            json!({"allowWeekendHolds": "yes"}),
            "allowWeekendHolds",
            "true or false",
        ),
        (json!({"maxLeverage": "2"}), "maxLeverage", "isn't a limit"),
    ];
    for (changes, field, says) in cases {
        let a = w.change("paper", P, changes.clone(), Some(PIN)).await;
        assert!(
            a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
            "{changes}: {}",
            a.text
        );
        assert_eq!(a.json["fields"], json!([field]), "{changes}");
        assert!(
            a.json["detail"].as_str().unwrap().contains(says),
            "{changes}: {}",
            a.text
        );
    }
    let long = "x".repeat(401);
    let body = json!({"accountId": Uuid::from_u128(P), "changes": {"maxOpenPositions": 3}, "reason": long});
    let a = send(
        &w.app,
        browser(
            "POST",
            "/api/v1/env/paper/limits",
            Some(&w.cookie),
            &body.to_string(),
        ),
    )
    .await;
    assert!(
        a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
        "{}",
        a.text
    );
    assert_eq!(a.json["fields"], json!(["reason"]));
    let body = json!({"accountId": Uuid::from_u128(P), "changes": {}, "extra": 1});
    let a = send(
        &w.app,
        browser(
            "POST",
            "/api/v1/env/paper/limits",
            Some(&w.cookie),
            &body.to_string(),
        ),
    )
    .await;
    assert!(
        a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
        "unknown field: {}",
        a.text
    );
    assert_eq!(w.sets(), before);
}

#[tokio::test]
async fn another_environments_account_is_refused_and_the_route_needs_a_session() {
    let w = World::new().await;
    let a = w
        .change("paper", L, json!({"maxOpenPositions": 3}), None)
        .await;
    assert!(a.is(StatusCode::CONFLICT, "ENV_MISMATCH"), "{}", a.text);
    assert_eq!(a.json["detail"], "It belongs to live");
    let a = w
        .change("paper", 0x9999, json!({"maxOpenPositions": 3}), None)
        .await;
    assert!(a.is(StatusCode::NOT_FOUND, "NOT_FOUND"), "{}", a.text);
    let a = w
        .change("LIVE", L, json!({"maxOpenPositions": 3}), None)
        .await;
    assert!(a.is(StatusCode::BAD_REQUEST, "VALIDATION"), "{}", a.text);
    assert_eq!(
        w.of("live", L).await["effective"]["values"]["maxOpenPositions"],
        5
    );
    for (method, body) in [
        ("GET", String::new()),
        (
            "POST",
            json!({"accountId": Uuid::from_u128(P), "changes": {}}).to_string(),
        ),
    ] {
        let a = send(
            &w.app,
            browser(method, "/api/v1/env/paper/limits", None, &body),
        )
        .await;
        assert!(
            a.is(StatusCode::UNAUTHORIZED, "AUTH_REQUIRED"),
            "{method}: {}",
            a.text
        );
    }
}

#[tokio::test]
async fn a_change_that_races_another_is_worked_out_again_on_the_new_limits() {
    let w = World::new().await;
    // Another tab saves a raise between this change's read and its save.
    let mut other = paper_limits();
    other.max_trades_per_day = 20;
    w.b.0.lock().unwrap().racing = vec![stored(0, P, Env::Paper, other, t0() + COOLING_OFF)];
    let a = w
        .change("paper", P, json!({"maxOpenPositions": 4}), None)
        .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(
        a.json["replacedPending"], true,
        "worked out again, it saw the other tab's raise"
    );
    w.at(t0() + Duration::hours(1));
    let e = &w.of("paper", P).await["effective"]["values"];
    assert_eq!(
        (e["maxTradesPerDay"].clone(), e["maxOpenPositions"].clone()),
        (json!(10), json!(4))
    );
    // A change that loses the race every time gives up instead of looping.
    let racers: Vec<StoredSet> = (0..3)
        .map(|_| stored(0, P, Env::Paper, paper_limits(), t0()))
        .collect();
    w.b.0.lock().unwrap().racing = racers;
    let a = w
        .change("paper", P, json!({"maxOpenPositions": 3}), None)
        .await;
    assert!(
        a.is(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL"),
        "{}",
        a.text
    );
}

/// The backend refuses what the database's trigger refuses, so a planner bug that asks for a raise now fails in the
/// tests as it would in SQL Server (error 51010).
#[tokio::test]
async fn the_backend_refuses_a_paper_raise_that_starts_now_as_the_trigger_does() {
    let w = World::new().await;
    let mut up = paper_limits();
    up.max_trades_per_day = 20;
    let write = |env: Env, account: u128, now: Option<Limits>, later: Option<Limits>, seq: i64| {
        LimitsWrite {
            username: USER.into(),
            env,
            account_id: Uuid::from_u128(account),
            expected_effective: Some(seq),
            expected_latest: Some(seq),
            now,
            later,
            reason: None,
            details: serde_json::Map::new(),
        }
    };
    let e =
        w.b.save_limits(&write(Env::Paper, P, Some(up.clone()), None, 2))
            .await
            .unwrap_err();
    assert!(e.to_string().contains("51010"), "{e}");
    assert_eq!(w.sets(), 3, "nothing written");
    let mut down = paper_limits();
    down.max_open_positions = 4;
    // The whole change later, after a set that only lowers: allowed, as in SQL Server.
    let ok =
        w.b.save_limits(&write(Env::Paper, P, Some(down), Some(up.clone()), 2))
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        ok.iter().map(|s| s.waits).collect::<Vec<_>>(),
        [false, true]
    );
    // Virtual never waits.
    let mut v = Limits::virtual_defaults(Decimal::from(25_000));
    v.max_trades_per_day = 100;
    assert!(
        w.b.save_limits(&write(Env::Virtual, V, Some(v), None, 1))
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        w.b.audit_check().await.unwrap().first_bad.is_none(),
        "the chain is whole"
    );
}

#[allow(dead_code)]
fn unused(_: Api<MemoryBackend>) {}
