//! The simulator's settings on the API (Doc 9, 9.10): the defaults are `sim-2` until you save any; a change takes
//! the PIN, is checked before the PIN is asked, writes one settings version and one audit row, and gives a new
//! version; the same values again write nothing; the calibration report starts from the settings saved now.
mod common;

use api::backend::{MemoryBackend, StoredShadow};
use api::types::Env;
use axum::http::StatusCode;
use chrono::{TimeZone, Utc};
use common::*;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use sim::calibration::{Fill, Sample};
use sim::engine::Basis;

async fn call(app: &axum::Router, cookie: Option<&str>, m: &str, body: Value) -> Answer {
    let body = if body.is_null() {
        String::new()
    } else {
        body.to_string()
    };
    send(app, browser(m, "/api/v1/simulator", cookie, &body)).await
}

fn changes(b: &MemoryBackend) -> Vec<Value> {
    b.0.lock()
        .unwrap()
        .chain
        .iter()
        .filter(|r| r.event.action == "SIM_SETTINGS_CHANGED")
        .map(|r| {
            assert_eq!(r.event.entity_type.as_deref(), Some("SettingsVersion"));
            serde_json::from_str(r.event.details_json.as_deref().unwrap()).unwrap()
        })
        .collect()
}

fn defaults() -> Value {
    json!({
        "version": "sim-2", "isDefault": true,
        "arrivalMs": 300, "stopMs": 250, "impactTicks": 1, "queueFraction": "1",
        "secRate": "0.0000206", "tafPerShare": "0", "tafMax": null, "catPerShare": "0.000003", "plan": "TIERED",
    })
}

/// The settings of IBKR's paper fills, from the top of the book, and the TAF back from its fee holiday.
fn top_of_book() -> Value {
    json!({
        "arrivalMs": 300, "stopMs": 250, "impactTicks": 0, "queueFraction": "0",
        "secRate": "0.0000206", "tafPerShare": "0.000195", "tafMax": "9.79", "catPerShare": "0.000003",
        "plan": "TIERED",
    })
}

fn with_pin(mut v: Value, pin: &str) -> Value {
    v["pin"] = json!(pin);
    v
}

#[tokio::test]
async fn the_defaults_are_sim_1_until_you_save_any_and_reading_needs_a_session() {
    let (st, _b) = setup();
    let app = app(&st);
    for m in ["GET", "PUT"] {
        assert!(
            call(&app, None, m, with_pin(top_of_book(), PIN))
                .await
                .is(StatusCode::UNAUTHORIZED, "AUTH_REQUIRED")
        );
    }
    let c = signed_in(&app).await;
    let a = call(&app, Some(&c), "GET", Value::Null).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json, defaults());
}

#[tokio::test]
async fn a_change_takes_the_pin_gives_a_new_version_and_is_audited_once() {
    let (st, b) = setup();
    let app = app(&st);
    let c = signed_in(&app).await;
    for bad_pin in [None, Some("000000")] {
        let body = match bad_pin {
            Some(p) => with_pin(top_of_book(), p),
            None => top_of_book(),
        };
        let a = call(&app, Some(&c), "PUT", body).await;
        assert_eq!(a.status, StatusCode::FORBIDDEN, "{}", a.text);
    }
    assert!(changes(&b).is_empty());

    let a = call(&app, Some(&c), "PUT", with_pin(top_of_book(), PIN)).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    let v = a.json["version"].as_str().unwrap().to_string();
    assert!(
        v.starts_with("sim-") && v.len() == 12 && v != "sim-2",
        "{v}"
    );
    assert_eq!(a.json["isDefault"], false);
    assert_eq!(a.json["impactTicks"], 0);
    assert_eq!(a.json["tafMax"], "9.79");
    assert_eq!(call(&app, Some(&c), "GET", Value::Null).await.json, a.json);
    let ch = changes(&b);
    assert_eq!(ch.len(), 1);
    assert_eq!(ch[0]["path"], "$.sim");
    assert_eq!(ch[0]["from"], Value::Null);
    assert_eq!(ch[0]["to"]["impactTicks"], 0);
    assert_eq!(ch[0]["to"]["tafPerShare"], "0.000195");
    assert_eq!(ch[0]["username"], USER);

    // The same values again, written another way, write nothing and keep the version.
    let mut same = top_of_book();
    same["queueFraction"] = json!("0.00");
    let a = call(&app, Some(&c), "PUT", with_pin(same, PIN)).await;
    assert_eq!(a.json["version"], v.as_str());
    assert_eq!(changes(&b).len(), 1);

    // Back to the defaults: version sim-2 again, so the Virtual sessions on it count again.
    let mut back = defaults();
    back.as_object_mut().unwrap().remove("version");
    back.as_object_mut().unwrap().remove("isDefault");
    let a = call(&app, Some(&c), "PUT", with_pin(back, PIN)).await;
    assert_eq!(a.json, defaults());
    assert_eq!(changes(&b).len(), 2);

    // The same on IBKR's Fixed plan is sim-1, the version every fill had before the plan could be picked.
    let mut fixed = defaults();
    fixed.as_object_mut().unwrap().remove("version");
    fixed.as_object_mut().unwrap().remove("isDefault");
    fixed["plan"] = json!("FIXED");
    let a = call(&app, Some(&c), "PUT", with_pin(fixed, PIN)).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json["version"], "sim-1");
    assert_eq!(a.json["isDefault"], false);
    assert_eq!(a.json["plan"], "FIXED");
    let ch = changes(&b);
    assert_eq!(ch.len(), 3);
    assert_eq!(ch[2]["from"]["plan"], "TIERED");
    assert_eq!(ch[2]["to"]["plan"], "FIXED");
}

#[tokio::test]
async fn a_setting_out_of_range_is_refused_before_the_pin_is_asked() {
    let (st, b) = setup();
    let app = app(&st);
    let c = signed_in(&app).await;
    for (field, bad) in [
        ("arrivalMs", json!(-1)),
        ("arrivalMs", json!(10_001)),
        ("stopMs", json!(20_000)),
        ("impactTicks", json!(21)),
        ("queueFraction", json!("1.5")),
        ("secRate", json!("0.01")),
        ("tafPerShare", json!("-0.1")),
        ("tafMax", json!("101")),
        ("catPerShare", json!("0.02")),
    ] {
        let mut body = top_of_book();
        body[field] = bad.clone();
        let a = call(&app, Some(&c), "PUT", body).await;
        assert!(
            a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
            "{field} {bad}: {}",
            a.text
        );
        assert!(a.text.contains(field), "{}", a.text);
    }
    let mut missing = top_of_book();
    missing.as_object_mut().unwrap().remove("stopMs");
    let mut extra = with_pin(top_of_book(), PIN);
    extra["tick"] = json!("0.01");
    let mut number = with_pin(top_of_book(), PIN);
    number["secRate"] = json!(0.00002);
    let mut no_plan = with_pin(top_of_book(), PIN);
    no_plan.as_object_mut().unwrap().remove("plan");
    let mut other_plan = with_pin(top_of_book(), PIN);
    other_plan["plan"] = json!("LITE");
    for bad in [with_pin(missing, PIN), extra, number, no_plan, other_plan] {
        let a = call(&app, Some(&c), "PUT", bad.clone()).await;
        assert!(a.status.is_client_error(), "{bad}: {}", a.text);
    }
    assert!(changes(&b).is_empty());
    assert_eq!(
        call(&app, Some(&c), "GET", Value::Null).await.json,
        defaults()
    );
}

#[tokio::test]
async fn the_calibration_report_starts_from_the_settings_saved_now() {
    let (st, b) = setup();
    let wednesday = Utc.with_ymd_and_hms(2026, 12, 2, 15, 0, 0).unwrap();
    let fill = |ms: i64| Fill {
        first_fill_ms: wednesday.timestamp_millis() + ms,
        qty: Decimal::from(10),
        avg_price: Decimal::from(10),
    };
    {
        let mut m = b.0.lock().unwrap();
        m.now = Some(Utc.with_ymd_and_hms(2026, 12, 4, 22, 0, 0).unwrap());
        m.shadow = vec![StoredShadow {
            env: Env::Paper,
            ended_utc: wednesday,
            sample: Sample {
                version: "sim-1".into(),
                buy: true,
                predicted: Some((fill(0), Basis::Marketable)),
                actual: Some(fill(100)),
            },
        }];
    }
    let app = app(&st);
    let c = signed_in(&app).await;
    let get = |app: axum::Router, c: String| async move {
        send(
            &app,
            browser("GET", "/api/v1/env/paper/calibration", Some(&c), ""),
        )
        .await
    };
    let a = get(app.clone(), c.clone()).await;
    assert_eq!(a.json["simModelVersion"], "sim-2");
    assert_eq!(a.json["arrival"]["nowMs"], 300);

    let mut body = with_pin(top_of_book(), PIN);
    body["arrivalMs"] = json!(120);
    body["stopMs"] = json!(90);
    let saved = call(&app, Some(&c), "PUT", body).await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.text);
    let a = get(app.clone(), c.clone()).await;
    assert_eq!(a.json["simModelVersion"], saved.json["version"]);
    assert_eq!(a.json["arrival"]["nowMs"], 120);
    assert_eq!(a.json["stop"]["nowMs"], 90);
    // The week's rows are of sim-1, which is no longer the current version.
    let versions = a.json["versions"].as_array().unwrap();
    assert_eq!(versions.len(), 1, "{}", a.text);
    assert_eq!(versions[0]["version"], "sim-1");
    assert_eq!(versions[0]["current"], false);
}
