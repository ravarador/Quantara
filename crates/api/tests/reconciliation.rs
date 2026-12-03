//! The reconciliation screen on the API (Paper desk stage, part 5; Doc 5, 5.3; Doc 8, 8.8): Paper and Live each
//! have one and Virtual has none; it shows the account's checks, open differences and your shares from the
//! database beside what the trading day says; asking for a check needs no PIN, and everything that lets the bot
//! trade again or changes what it believes it owns takes it; what you do reaches the day that is running, and is
//! refused plainly when none is.
mod common;

use api::backend::{BackendError, MemoryBackend, ReconSnapshot, StoredStock};
use api::recon::{Ask, DeskState};
use api::types::{Env, Stock};
use axum::http::StatusCode;
use chrono::{TimeZone, Utc};
use common::*;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use store::recon::{Holding, OpenDiff, RunSummary, ScreenAccount};
use uuid::Uuid;

const BASE: &str = "/api/v1/env/paper/reconciliation";

fn at(min: u32) -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 3, 15, min, 0).unwrap()
}

fn diff(id: u128, kind: &str, symbol: Option<&str>) -> OpenDiff {
    OpenDiff {
        diff_id: id,
        run_id: 0xA2,
        trigger: "PERIODIC".into(),
        found_utc: at(5),
        kind: kind.into(),
        symbol: symbol.map(str::to_string),
        expected: "10 shares".into(),
        actual: "8 shares".into(),
    }
}

/// A Paper account with 25 checks, two open differences and 5 shares of MSFT of yours; AAPL and MSFT on file.
fn seeded(b: &MemoryBackend) {
    let mut m = b.0.lock().unwrap();
    for (n, symbol, currency) in [(1, "AAPL", "USD"), (2, "MSFT", "USD"), (3, "SHOP", "CAD")] {
        m.stocks.push(StoredStock {
            stock: Stock {
                instrument_id: Uuid::from_u128(n),
                symbol: symbol.into(),
                exchange: "NASDAQ".into(),
                currency: currency.into(),
                name: None,
            },
            sec_type: "STK".into(),
            active: true,
        });
    }
    m.recon.push((
        Env::Paper,
        ReconSnapshot {
            account: ScreenAccount {
                account_id: 0x22,
                name: "Paper".into(),
                broker_code: Some("DU4200002".into()),
            },
            runs: (0..25u32)
                .rev()
                .map(|i| RunSummary {
                    run_id: 0xA00 + u128::from(i),
                    trigger: "PERIODIC".into(),
                    started_utc: at(i),
                    finished_utc: Some(at(i)),
                    result: Some(if i == 5 { "MISMATCH" } else { "OK" }.into()),
                    diff_count: if i == 5 { 2 } else { 0 },
                })
                .collect(),
            open: vec![
                diff(0xD1, "POSITION", Some("AAPL")),
                diff(0xD2, "CASH", None),
            ],
            holdings: vec![Holding {
                symbol: "MSFT".into(),
                qty: Decimal::from(5),
                marked_by: USER.into(),
                note: Some("bought by hand".into()),
                marked_utc: at(1),
            }],
        },
    ));
}

fn running(blocked: &[&str], unexpected: bool) -> DeskState {
    DeskState {
        running: true,
        blocked_by_your_orders: blocked.iter().map(|s| s.to_string()).collect(),
        mismatch: !unexpected,
        unexpected,
        holds: vec![],
    }
}

async fn post(app: &axum::Router, cookie: &str, path: &str, body: Value) -> Answer {
    send(
        app,
        browser(
            "POST",
            &format!("{BASE}{path}"),
            Some(cookie),
            &body.to_string(),
        ),
    )
    .await
}

fn audits(b: &MemoryBackend, action: &str) -> usize {
    b.0.lock()
        .unwrap()
        .audit
        .iter()
        .filter(|(a, _)| a == action)
        .count()
}

const D1: &str = "00000000-0000-0000-0000-0000000000d1";

#[tokio::test]
async fn paper_and_live_have_a_screen_and_virtual_has_none() {
    let (st, b) = setup();
    let app = app(&st);
    for (m, path) in [
        ("GET", ""),
        ("POST", "/check"),
        ("POST", "/cash"),
        ("POST", "/resume"),
        ("POST", "/holdings"),
        ("POST", "/order-block/clear"),
    ] {
        let uri = format!("{BASE}{path}");
        assert!(
            send(&app, browser(m, &uri, None, "{}"))
                .await
                .is(StatusCode::UNAUTHORIZED, "AUTH_REQUIRED"),
            "{m} {uri}"
        );
    }
    let cookie = signed_in(&app).await;
    let get = |env: &'static str| {
        let (app, cookie) = (app.clone(), cookie.clone());
        async move {
            let uri = format!("/api/v1/env/{env}/reconciliation");
            send(&app, browser("GET", &uri, Some(&cookie), "")).await
        }
    };
    let a = get("virtual").await;
    assert!(a.is(StatusCode::BAD_REQUEST, "VALIDATION"), "{}", a.text);
    assert!(a.text.contains("Virtual has no broker"), "{}", a.text);
    assert!(get("demo").await.is(StatusCode::BAD_REQUEST, "VALIDATION"));
    // Virtual's actions are refused the same way, before anything is asked of a day.
    let a = send(
        &app,
        browser(
            "POST",
            "/api/v1/env/virtual/reconciliation/check",
            Some(&cookie),
            "",
        ),
    )
    .await;
    assert!(a.is(StatusCode::BAD_REQUEST, "VALIDATION"), "{}", a.text);

    // No account yet: an empty screen, not an error.
    let a = get("paper").await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(
        a.json,
        json!({
            "env": "paper", "account": null, "running": false, "mismatch": false, "unexpected": false,
            "blockedByYourOrders": [], "differences": [], "holdings": [], "checks": []
        })
    );

    seeded(&b);
    let a = get("paper").await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(
        a.json["account"],
        json!({
            "accountId": "00000000-0000-0000-0000-000000000022", "name": "Paper", "brokerCode": "DU4200002"
        })
    );
    assert_eq!(
        a.json["differences"],
        json!([
            {
                "diffId": D1, "runId": "00000000-0000-0000-0000-0000000000a2", "trigger": "PERIODIC",
                "foundUtc": "2026-12-03T15:05:00Z", "kind": "POSITION", "symbol": "AAPL",
                "expected": "10 shares", "actual": "8 shares"
            },
            {
                "diffId": "00000000-0000-0000-0000-0000000000d2",
                "runId": "00000000-0000-0000-0000-0000000000a2", "trigger": "PERIODIC",
                "foundUtc": "2026-12-03T15:05:00Z", "kind": "CASH", "symbol": null,
                "expected": "10 shares", "actual": "8 shares"
            }
        ])
    );
    assert_eq!(
        a.json["holdings"],
        json!([{
            "symbol": "MSFT", "qty": "5", "markedBy": USER, "note": "bought by hand",
            "markedUtc": "2026-12-03T15:01:00Z"
        }])
    );
    let checks = a.json["checks"].as_array().unwrap();
    assert_eq!(checks.len(), 20, "the last 20 of the 25");
    assert_eq!(
        checks[0],
        json!({
            "runId": "00000000-0000-0000-0000-000000000a18", "trigger": "PERIODIC",
            "startedUtc": "2026-12-03T15:24:00Z", "finishedUtc": "2026-12-03T15:24:00Z",
            "result": "OK", "diffCount": 0
        })
    );
    assert_eq!(checks[19]["result"], "MISMATCH");
    assert_eq!(checks[19]["diffCount"], 2);
    // Live is its own: nothing of Paper's shows there.
    let a = get("live").await;
    assert_eq!(a.json["account"], Value::Null);
    assert_eq!(a.json["differences"], json!([]));

    // What the day says shows beside it, and only its own environment's.
    let _day = st.desks.paper.listen();
    st.desks.paper.publish(running(&["AAPL", "NVDA"], true));
    let a = get("paper").await;
    assert_eq!(a.json["running"], true);
    assert_eq!(a.json["unexpected"], true);
    assert_eq!(a.json["mismatch"], false);
    assert_eq!(a.json["blockedByYourOrders"], json!(["AAPL", "NVDA"]));
    let a = get("live").await;
    assert_eq!(a.json["running"], false);
    assert_eq!(a.json["blockedByYourOrders"], json!([]));

    b.0.lock().unwrap().down = Some(BackendError::Unavailable("gone".into()));
    assert!(
        get("paper")
            .await
            .is(StatusCode::SERVICE_UNAVAILABLE, "DB_UNAVAILABLE")
    );
}

#[tokio::test]
async fn a_check_needs_no_pin_but_a_day_that_runs() {
    let (st, b) = setup();
    seeded(&b);
    let app = app(&st);
    let cookie = signed_in(&app).await;
    let a = post(&app, &cookie, "/check", json!({})).await;
    assert!(a.is(StatusCode::CONFLICT, "VALIDATION"), "{}", a.text);
    assert!(
        a.text.contains("Paper's trading day isn't running"),
        "{}",
        a.text
    );
    let mut day = st.desks.paper.listen();
    let mut live = st.desks.live.listen();
    st.desks.paper.publish(running(&[], false));
    let a = send(
        &app,
        browser("POST", &format!("{BASE}/check"), Some(&cookie), ""),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json["running"], true);
    assert_eq!(a.json["differences"].as_array().unwrap().len(), 2);
    assert_eq!(day.try_recv().unwrap(), Ask::Check);
    assert!(day.try_recv().is_err(), "once");
    assert!(live.try_recv().is_err(), "Live's day wasn't asked");
    // Live's day isn't running.
    let a = send(
        &app,
        browser(
            "POST",
            "/api/v1/env/live/reconciliation/check",
            Some(&cookie),
            "",
        ),
    )
    .await;
    assert!(a.is(StatusCode::CONFLICT, "VALIDATION"), "{}", a.text);
    assert!(a.text.contains("Live's trading day"), "{}", a.text);
}

#[tokio::test]
async fn resolving_a_difference_takes_the_pin_and_a_note_and_tells_the_day() {
    let (st, b) = setup();
    seeded(&b);
    let app = app(&st);
    let cookie = signed_in(&app).await;
    let path = format!("/differences/{D1}/resolve");
    let note = json!("IBKR sold 2 shares for a fee; books corrected");

    // The note is checked first, so a body that can't be saved never costs a PIN try.
    for bad in [json!(""), json!("   "), json!("x".repeat(401))] {
        let a = post(
            &app,
            &cookie,
            &path,
            json!({ "pin": "000000", "note": bad }),
        )
        .await;
        assert!(
            a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
            "{}",
            a.text
        );
        assert_eq!(a.json["fields"], json!(["note"]));
    }
    let a = post(&app, &cookie, &path, json!({ "pin": PIN })).await;
    assert_eq!(a.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", a.text);
    let a = post(
        &app,
        &cookie,
        "/differences/nope/resolve",
        json!({ "pin": PIN, "note": note }),
    )
    .await;
    assert!(a.is(StatusCode::BAD_REQUEST, "VALIDATION"), "{}", a.text);
    assert_eq!(
        b.0.lock().unwrap().user.as_ref().unwrap().failed_pins,
        0,
        "none of those looked at the PIN"
    );

    let a = post(&app, &cookie, &path, json!({ "note": note })).await;
    assert!(a.is(StatusCode::FORBIDDEN, "PIN_REQUIRED"), "{}", a.text);
    let a = post(
        &app,
        &cookie,
        &path,
        json!({ "pin": "000000", "note": note }),
    )
    .await;
    assert!(a.is(StatusCode::FORBIDDEN, "PIN_INVALID"), "{}", a.text);
    assert_eq!(audits(&b, "RECON_DIFF_RESOLVED"), 0);
    assert_eq!(b.0.lock().unwrap().recon[0].1.open.len(), 2);

    // Another environment's difference, and one that doesn't exist, are not found.
    let a = send(
        &app,
        browser(
            "POST",
            &format!("/api/v1/env/live/reconciliation/differences/{D1}/resolve"),
            Some(&cookie),
            &json!({ "pin": PIN, "note": note }).to_string(),
        ),
    )
    .await;
    assert!(a.is(StatusCode::NOT_FOUND, "NOT_FOUND"), "{}", a.text);
    let a = post(
        &app,
        &cookie,
        "/differences/00000000-0000-0000-0000-0000000000dd/resolve",
        json!({ "pin": PIN, "note": note }),
    )
    .await;
    assert!(a.is(StatusCode::NOT_FOUND, "NOT_FOUND"), "{}", a.text);
    assert_eq!(audits(&b, "RECON_DIFF_RESOLVED"), 0);

    // With no day running it is still resolved: the day reads the open ones when it starts.
    let a = post(
        &app,
        &cookie,
        &path,
        json!({ "pin": PIN, "note": "  seen  " }),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json["differences"].as_array().unwrap().len(), 1);
    assert_eq!(a.json["differences"][0]["kind"], "CASH");
    assert_eq!(
        b.0.lock().unwrap().audit.last().unwrap(),
        &("RECON_DIFF_RESOLVED".to_string(), Some(USER.to_string()))
    );
    {
        let m = b.0.lock().unwrap();
        let e = &m.chain.last().unwrap().event;
        assert_eq!(e.entity_id, Some(0xD1));
        let d: Value = serde_json::from_str(e.details_json.as_deref().unwrap()).unwrap();
        assert_eq!(d["resolution"], "seen", "trimmed");
    }
    // Once: it is no longer open.
    let a = post(&app, &cookie, &path, json!({ "pin": PIN, "note": note })).await;
    assert!(a.is(StatusCode::NOT_FOUND, "NOT_FOUND"), "{}", a.text);
    assert_eq!(audits(&b, "RECON_DIFF_RESOLVED"), 1);

    // A day that runs is told to read them again, so one IBKR still shows comes back as new.
    let mut day = st.desks.paper.listen();
    st.desks.paper.publish(running(&[], false));
    let a = post(
        &app,
        &cookie,
        "/differences/00000000-0000-0000-0000-0000000000d2/resolve",
        json!({ "pin": PIN, "note": note }),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json["differences"], json!([]));
    assert_eq!(day.try_recv().unwrap(), Ask::Reload);
    assert!(day.try_recv().is_err());
    // A refused one tells it nothing.
    let a = post(&app, &cookie, &path, json!({ "pin": PIN, "note": note })).await;
    assert_eq!(a.status, StatusCode::NOT_FOUND);
    assert!(day.try_recv().is_err());
}

#[tokio::test]
async fn marking_shares_as_yours_takes_the_pin_and_a_stock_on_file() {
    let (st, b) = setup();
    seeded(&b);
    let app = app(&st);
    let cookie = signed_in(&app).await;
    let mut day = st.desks.paper.listen();
    st.desks.paper.publish(running(&[], false));

    for (body, field) in [
        (
            json!({ "pin": "000000", "symbol": " ", "qty": "5" }),
            "symbol",
        ),
        (
            json!({ "pin": "000000", "symbol": "X".repeat(33), "qty": "5" }),
            "symbol",
        ),
        (
            json!({ "pin": "000000", "symbol": "AAPL", "qty": "-1" }),
            "qty",
        ),
        (
            json!({ "pin": "000000", "symbol": "AAPL", "qty": "1.00001" }),
            "qty",
        ),
        (
            json!({ "pin": "000000", "symbol": "AAPL", "qty": "1000000000" }),
            "qty",
        ),
        (
            json!({ "pin": "000000", "symbol": "AAPL", "qty": "5", "note": "x".repeat(401) }),
            "note",
        ),
    ] {
        let a = post(&app, &cookie, "/holdings", body.clone()).await;
        assert!(
            a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
            "{body}: {}",
            a.text
        );
        assert_eq!(a.json["fields"], json!([field]), "{body}");
    }
    // Not a number, a missing field, an unknown field.
    for body in [
        json!({ "pin": PIN, "symbol": "AAPL", "qty": "five" }),
        json!({ "pin": PIN, "symbol": "AAPL" }),
        json!({ "pin": PIN, "symbol": "AAPL", "qty": "5", "account": "x" }),
    ] {
        let a = post(&app, &cookie, "/holdings", body.clone()).await;
        assert_eq!(a.status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    }
    assert_eq!(b.0.lock().unwrap().user.as_ref().unwrap().failed_pins, 0);
    let good = json!({ "symbol": "aapl ", "qty": "12.50", "note": " mine " });
    let a = post(&app, &cookie, "/holdings", good.clone()).await;
    assert!(a.is(StatusCode::FORBIDDEN, "PIN_REQUIRED"), "{}", a.text);
    let with = |pin: &str, mut v: Value| {
        v["pin"] = json!(pin);
        v
    };
    let a = post(&app, &cookie, "/holdings", with("000000", good.clone())).await;
    assert!(a.is(StatusCode::FORBIDDEN, "PIN_INVALID"), "{}", a.text);
    assert_eq!(audits(&b, "SHARES_MARKED_YOURS"), 0);
    assert!(day.try_recv().is_err());

    // A stock not on file, or one that isn't a US stock, can't be marked.
    for symbol in ["ZZZZ", "SHOP"] {
        let a = post(
            &app,
            &cookie,
            "/holdings",
            json!({ "pin": PIN, "symbol": symbol, "qty": "1" }),
        )
        .await;
        assert!(
            a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
            "{}",
            a.text
        );
        assert_eq!(a.json["fields"], json!(["symbol"]));
        assert!(
            a.text.contains(&format!("no US stock {symbol}")),
            "{}",
            a.text
        );
    }
    // Live has no account here.
    let a = send(
        &app,
        browser(
            "POST",
            "/api/v1/env/live/reconciliation/holdings",
            Some(&cookie),
            &json!({ "pin": PIN, "symbol": "AAPL", "qty": "1" }).to_string(),
        ),
    )
    .await;
    assert!(a.is(StatusCode::NOT_FOUND, "NOT_FOUND"), "{}", a.text);
    assert_eq!(audits(&b, "SHARES_MARKED_YOURS"), 0);
    assert!(day.try_recv().is_err());

    let a = post(&app, &cookie, "/holdings", with(PIN, good)).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    let held = a.json["holdings"].as_array().unwrap();
    assert_eq!(held.len(), 2);
    assert_eq!(held[0]["symbol"], "AAPL", "spelled as the database does");
    assert_eq!(held[0]["qty"], "12.5");
    assert_eq!(held[0]["note"], "mine");
    assert_eq!(held[0]["markedBy"], USER);
    assert_eq!(day.try_recv().unwrap(), Ask::Reload);
    {
        let m = b.0.lock().unwrap();
        assert_eq!(
            m.audit.last().unwrap(),
            &("SHARES_MARKED_YOURS".to_string(), Some(USER.to_string()))
        );
        let d: Value = serde_json::from_str(
            m.chain
                .last()
                .unwrap()
                .event
                .details_json
                .as_deref()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            d,
            json!({ "username": USER, "symbol": "AAPL", "qty": "12.5", "note": "mine" })
        );
    }

    // Zero says none any more, with no note needed.
    let a = post(
        &app,
        &cookie,
        "/holdings",
        json!({ "pin": PIN, "symbol": "MSFT", "qty": "0", "note": "  " }),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    let held = a.json["holdings"].as_array().unwrap();
    assert_eq!(held.len(), 1);
    assert_eq!(held[0]["symbol"], "AAPL");
    assert_eq!(day.try_recv().unwrap(), Ask::Reload);
    assert_eq!(audits(&b, "SHARES_MARKED_YOURS"), 2);
}

#[tokio::test]
async fn cash_an_order_block_and_resuming_take_the_pin_and_a_day_that_runs() {
    let (st, b) = setup();
    seeded(&b);
    let app = app(&st);
    let cookie = signed_in(&app).await;
    let clear = |symbol: &str, pin: Option<&str>| json!({ "symbol": symbol, "pin": pin });

    // No day: refused, whatever the PIN, and the PIN is still looked at first.
    for (path, body) in [
        ("/cash", json!({ "pin": PIN })),
        ("/resume", json!({ "pin": PIN })),
        ("/order-block/clear", clear("AAPL", Some(PIN))),
    ] {
        let a = post(&app, &cookie, path, body).await;
        assert!(
            a.is(StatusCode::CONFLICT, "VALIDATION"),
            "{path}: {}",
            a.text
        );
        assert!(a.text.contains("isn't running"), "{path}: {}", a.text);
    }

    let mut day = st.desks.paper.listen();
    st.desks.paper.publish(running(&["AAPL"], true));
    for (path, none, wrong) in [
        ("/cash", json!({}), json!({ "pin": "000000" })),
        ("/resume", json!({}), json!({ "pin": "000000" })),
        (
            "/order-block/clear",
            clear("AAPL", None),
            clear("AAPL", Some("000000")),
        ),
    ] {
        let a = post(&app, &cookie, path, none).await;
        assert!(
            a.is(StatusCode::FORBIDDEN, "PIN_REQUIRED"),
            "{path}: {}",
            a.text
        );
        let a = post(&app, &cookie, path, wrong).await;
        assert!(
            a.is(StatusCode::FORBIDDEN, "PIN_INVALID"),
            "{path}: {}",
            a.text
        );
    }
    assert!(day.try_recv().is_err(), "nothing reached the day");

    let a = post(&app, &cookie, "/cash", json!({ "pin": PIN })).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json["running"], true);
    assert_eq!(day.try_recv().unwrap(), Ask::TakeCash { by: USER.into() });

    let a = post(&app, &cookie, "/resume", json!({ "pin": PIN })).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(day.try_recv().unwrap(), Ask::Resume { by: USER.into() });

    // Only a stock that is blocked can be cleared, spelled as the day spells it.
    let a = post(
        &app,
        &cookie,
        "/order-block/clear",
        clear("MSFT", Some(PIN)),
    )
    .await;
    assert!(a.is(StatusCode::NOT_FOUND, "NOT_FOUND"), "{}", a.text);
    let a = post(&app, &cookie, "/order-block/clear", clear(" ", Some(PIN))).await;
    assert!(
        a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
        "{}",
        a.text
    );
    assert!(day.try_recv().is_err());
    let a = post(
        &app,
        &cookie,
        "/order-block/clear",
        clear(" aapl", Some(PIN)),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(
        day.try_recv().unwrap(),
        Ask::ClearOrderBlock {
            symbol: "AAPL".into(),
            by: USER.into()
        }
    );
    assert!(day.try_recv().is_err());

    // Each is audited here, where you did it, once; a refused one isn't.
    {
        let m = b.0.lock().unwrap();
        let ours: Vec<(&str, Value)> = m
            .chain
            .iter()
            .filter(|r| r.event.entity_type.as_deref() == Some("Reconciliation"))
            .map(|r| {
                (
                    r.event.action.as_str(),
                    serde_json::from_str(r.event.details_json.as_deref().unwrap()).unwrap(),
                )
            })
            .collect();
        assert_eq!(
            ours,
            vec![
                (
                    "RECON_CASH_TAKEN",
                    json!({ "username": USER, "via": "dashboard" })
                ),
                (
                    "RECON_RESUMED",
                    json!({ "username": USER, "via": "dashboard" })
                ),
                (
                    "ORDER_BLOCK_CLEARED",
                    json!({ "username": USER, "via": "dashboard", "symbol": "AAPL" })
                ),
            ]
        );
        assert!(
            m.chain
                .iter()
                .filter(|r| r.event.entity_type.as_deref() == Some("Reconciliation"))
                .all(|r| r.event.actor == ops::audit::Actor::User
                    && r.event.env == Some(ops::health::Env::Paper))
        );
    }

    // With the database away it is refused whole: nothing is asked of the day.
    b.0.lock().unwrap().down = Some(BackendError::Unavailable("gone".into()));
    let a = post(&app, &cookie, "/cash", json!({ "pin": PIN })).await;
    assert!(
        a.is(StatusCode::SERVICE_UNAVAILABLE, "DB_UNAVAILABLE"),
        "{}",
        a.text
    );
    assert!(day.try_recv().is_err());
    b.0.lock().unwrap().down = None;

    // Five wrong PINs lock these like every PIN action.
    for _ in 0..5 {
        post(&app, &cookie, "/cash", json!({ "pin": "000000" })).await;
    }
    let a = post(&app, &cookie, "/cash", json!({ "pin": PIN })).await;
    assert!(a.is(StatusCode::LOCKED, "PIN_LOCKED"), "{}", a.text);
    assert!(day.try_recv().is_err());
}
