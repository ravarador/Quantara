//! The cash plan's Settings amount on the API (Paper desk stage, part 6; Doc 8, 8.10): Paper and Live each have
//! one and Virtual has none; it is 0 until set; a change takes the PIN, is whole dollars from 0 to ten million,
//! and writes one settings version and one audit row; the same amount again writes nothing.
mod common;

use api::backend::MemoryBackend;
use axum::http::StatusCode;
use common::*;
use serde_json::{Value, json};

async fn call(app: &axum::Router, cookie: Option<&str>, m: &str, env: &str, body: Value) -> Answer {
    let uri = format!("/api/v1/env/{env}/cash-plan");
    let body = if body.is_null() {
        String::new()
    } else {
        body.to_string()
    };
    send(app, browser(m, &uri, cookie, &body)).await
}

fn changes(b: &MemoryBackend) -> Vec<Value> {
    b.0.lock()
        .unwrap()
        .chain
        .iter()
        .filter(|r| r.event.action == "CASH_PLAN_CHANGED")
        .map(|r| {
            assert_eq!(r.event.entity_type.as_deref(), Some("SettingsVersion"));
            serde_json::from_str(r.event.details_json.as_deref().unwrap()).unwrap()
        })
        .collect()
}

#[tokio::test]
async fn paper_and_live_have_an_amount_that_starts_at_zero_and_virtual_has_none() {
    let (st, _b) = setup();
    let app = app(&st);
    for m in ["GET", "PUT"] {
        assert!(
            call(&app, None, m, "paper", json!({ "usdAmount": "1" }))
                .await
                .is(StatusCode::UNAUTHORIZED, "AUTH_REQUIRED")
        );
    }
    let c = signed_in(&app).await;
    for env in ["paper", "live"] {
        let a = call(&app, Some(&c), "GET", env, Value::Null).await;
        assert_eq!(a.status, StatusCode::OK, "{}", a.text);
        assert_eq!(a.json, json!({ "env": env, "usdAmount": "0" }));
    }
    for m in ["GET", "PUT"] {
        let a = call(
            &app,
            Some(&c),
            m,
            "virtual",
            json!({ "usdAmount": "1", "pin": PIN }),
        )
        .await;
        assert!(a.is(StatusCode::BAD_REQUEST, "VALIDATION"), "{}", a.text);
        assert!(a.text.contains("Virtual has no cash plan"), "{}", a.text);
    }
    assert!(
        call(&app, Some(&c), "GET", "demo", Value::Null)
            .await
            .is(StatusCode::BAD_REQUEST, "VALIDATION")
    );
}

#[tokio::test]
async fn a_change_takes_the_pin_and_is_audited_once() {
    let (st, b) = setup();
    let app = app(&st);
    let c = signed_in(&app).await;
    // No PIN, a wrong PIN: nothing changes.
    let a = call(
        &app,
        Some(&c),
        "PUT",
        "paper",
        json!({ "usdAmount": "30000" }),
    )
    .await;
    assert_eq!(a.status, StatusCode::FORBIDDEN, "{}", a.text);
    let a = call(
        &app,
        Some(&c),
        "PUT",
        "paper",
        json!({ "usdAmount": "30000", "pin": "000000" }),
    )
    .await;
    assert_eq!(a.status, StatusCode::FORBIDDEN, "{}", a.text);
    assert!(changes(&b).is_empty());
    assert_eq!(
        call(&app, Some(&c), "GET", "paper", Value::Null).await.json["usdAmount"],
        "0"
    );

    let a = call(
        &app,
        Some(&c),
        "PUT",
        "paper",
        json!({ "usdAmount": "30000.00", "pin": PIN }),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json, json!({ "env": "paper", "usdAmount": "30000" }));
    assert_eq!(
        call(&app, Some(&c), "GET", "paper", Value::Null).await.json["usdAmount"],
        "30000"
    );
    // Live's is its own.
    assert_eq!(
        call(&app, Some(&c), "GET", "live", Value::Null).await.json["usdAmount"],
        "0"
    );
    let ch = changes(&b);
    assert_eq!(ch.len(), 1);
    assert_eq!(ch[0]["path"], "$.cash");
    assert_eq!(ch[0]["from"], Value::Null);
    assert_eq!(ch[0]["to"], json!({ "usdAmount": "30000" }));
    assert_eq!(ch[0]["username"], USER);

    // The same amount again writes nothing; another one writes one more row, from the old one.
    call(
        &app,
        Some(&c),
        "PUT",
        "paper",
        json!({ "usdAmount": "30000", "pin": PIN }),
    )
    .await;
    assert_eq!(changes(&b).len(), 1);
    let a = call(
        &app,
        Some(&c),
        "PUT",
        "paper",
        json!({ "usdAmount": "0", "pin": PIN }),
    )
    .await;
    assert_eq!(a.json["usdAmount"], "0");
    let ch = changes(&b);
    assert_eq!(ch.len(), 2);
    assert_eq!(ch[1]["from"], json!({ "usdAmount": "30000" }));
    assert_eq!(ch[1]["to"], json!({ "usdAmount": "0" }));
}

#[tokio::test]
async fn an_amount_settings_cant_use_is_refused_before_the_pin_is_asked() {
    let (st, b) = setup();
    let app = app(&st);
    let c = signed_in(&app).await;
    for bad in ["-1", "30000.5", "10000001"] {
        // No PIN given: the amount is refused first, so a typo costs no PIN try.
        let a = call(&app, Some(&c), "PUT", "paper", json!({ "usdAmount": bad })).await;
        assert!(
            a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
            "{bad}: {}",
            a.text
        );
        assert!(a.text.contains("usdAmount"), "{}", a.text);
    }
    for bad in [
        json!({ "usdAmount": "lots", "pin": PIN }),
        json!({ "usdAmount": 30000, "pin": PIN }),
        json!({ "pin": PIN }),
        json!({ "usdAmount": "1", "pin": PIN, "extra": 1 }),
    ] {
        let a = call(&app, Some(&c), "PUT", "paper", bad.clone()).await;
        assert!(a.status.is_client_error(), "{bad}: {}", a.text);
    }
    assert!(changes(&b).is_empty());
    assert_eq!(
        call(&app, Some(&c), "GET", "paper", Value::Null).await.json["usdAmount"],
        "0"
    );
}
