//! B64's calibration report through the API, on the in-memory backend (Doc 9, 9.10): on scripted Paper fills the
//! report's figures match a hand calculation, the week is seven New York days, an environment reads its own rows
//! only, and Virtual has no report.

mod common;
use api::backend::{StoredAck, StoredShadow};
use api::types::Env;
use axum::http::StatusCode;
use chrono::{DateTime, Duration, TimeZone, Utc};
use common::*;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use sim::calibration::{Fill, Sample};
use sim::engine::Basis;

/// Friday 4 December 2026, 5 PM in New York. The week is Saturday 28 November to Friday 4 December.
fn clock() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 4, 22, 0, 0).unwrap()
}

/// Wednesday 2 December 2026, 10 AM in New York.
fn wednesday() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 2, 15, 0, 0).unwrap()
}

fn fill(at_ms: i64, qty: i64, price: &str) -> Fill {
    Fill {
        first_fill_ms: wednesday().timestamp_millis() + at_ms,
        qty: Decimal::from(qty),
        avg_price: price.parse().unwrap(),
    }
}

fn row(
    env: Env,
    ended: DateTime<Utc>,
    version: &str,
    buy: bool,
    predicted: Option<(Fill, Basis)>,
    actual: Option<Fill>,
) -> StoredShadow {
    StoredShadow {
        env,
        ended_utc: ended,
        sample: Sample {
            version: version.into(),
            buy,
            predicted,
            actual,
        },
    }
}

/// The scripted Paper week: seven orders on Wednesday, worked out by hand in the test below.
fn scripted() -> Vec<StoredShadow> {
    let p = |buy, predicted, actual| row(Env::Paper, wednesday(), "sim-1", buy, predicted, actual);
    vec![
        // 1. Buy 100: predicted 10.00 at 300 ms, IBKR 10.02 at 450 ms. 150 ms late, 0.02 worse, 2.00 USD.
        p(
            true,
            Some((fill(300, 100, "10.00"), Basis::Marketable)),
            Some(fill(450, 100, "10.02")),
        ),
        // 2. Buy 50: predicted 20.00 at 5,300 ms, IBKR 19.99 at 5,200 ms. -100 ms, -0.01, -0.50 USD.
        p(
            true,
            Some((fill(5_300, 50, "20.00"), Basis::Marketable)),
            Some(fill(5_200, 50, "19.99")),
        ),
        // 3. A stop selling 100: predicted 9.50 at 9,250 ms, IBKR 9.45 at 9,650 ms. 400 ms late, 0.05 worse, 5.00.
        p(
            false,
            Some((fill(9_250, 100, "9.50"), Basis::Stop)),
            Some(fill(9_650, 100, "9.45")),
        ),
        // 4. A stop selling 200: predicted 30.00, IBKR 30.00 but 200 ms late and only 150 shares. 0 USD.
        p(
            false,
            Some((fill(20_250, 200, "30.00"), Basis::Stop)),
            Some(fill(20_450, 150, "30.00")),
        ),
        // 5. A resting sell only the simulator filled.
        p(false, Some((fill(30_000, 80, "11.00"), Basis::Queue)), None),
        // 6. A resting buy only IBKR filled.
        p(true, None, Some(fill(40_000, 60, "12.00"))),
        // 7. Neither filled.
        p(true, None, None),
    ]
}

async fn world(rows: Vec<StoredShadow>, acks: Vec<StoredAck>) -> (axum::Router, String) {
    let (st, b) = setup();
    {
        let mut m = b.0.lock().unwrap();
        m.now = Some(clock());
        m.shadow = rows;
        m.acks = acks;
    }
    let app = app(&st);
    let cookie = signed_in(&app).await;
    (app, cookie)
}

async fn get(app: &axum::Router, cookie: &str, uri: &str) -> Answer {
    send(app, browser("GET", uri, Some(cookie), "")).await
}

fn spread(count: u32, median: &str, min: &str, max: &str) -> Value {
    json!({ "count": count, "median": median, "min": min, "max": max })
}

#[tokio::test]
async fn on_scripted_paper_fills_the_reports_figures_match_a_hand_calculation() {
    // Twenty orders acknowledged after 101, 102, ... 120 ms: the middle two are 110 and 111, so the median is
    // 110.5, and the suggested arrival_ms is that rounded: 111.
    let acks = (0..20)
        .map(|i| StoredAck {
            env: Env::Paper,
            sent_utc: wednesday() + Duration::minutes(i),
            ms: 101 + i,
        })
        .collect();
    let (app, cookie) = world(scripted(), acks).await;
    let a = get(&app, &cookie, "/api/v1/env/paper/calibration").await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(
        a.json,
        json!({
            "env": "paper",
            "from": "2026-11-28",
            "to": "2026-12-04",
            "today": "2026-12-04",
            "simModelVersion": "sim-1",
            "versions": [{
                "version": "sim-1",
                "current": true,
                // Seven orders: 1 to 4 both filled, 5 the simulator only, 6 IBKR only, 7 neither.
                "orders": 7, "both": 4, "simOnly": 1, "brokerOnly": 1, "neither": 1,
                // Late by -100, 150, 200 and 400: the median is (150 + 200) / 2 = 175.
                "lateMs": spread(4, "175", "-100", "400"),
                // Worse by -0.01, 0.00, 0.02 and 0.05: the median is (0.00 + 0.02) / 2 = 0.01.
                "worsePerShare": spread(4, "0.01", "-0.01", "0.05"),
                // 0.02 x 100 - 0.01 x 50 + 0.05 x 100 + 0 x 150 = 2.00 - 0.50 + 5.00 = 6.50.
                "worseUsd": "6.50",
                // 100 + 50 + 100 + 200 + 80 = 530 predicted; 100 + 50 + 100 + 150 + 60 = 460 at IBKR.
                "predictedShares": "530",
                "actualShares": "460",
                "byBasis": [
                    // Orders 1 and 2: late 150 and -100, median 25; worse 0.02 and -0.01, median 0.005.
                    { "basis": "Marketable", "predicted": 2, "both": 2,
                      "lateMs": spread(2, "25", "-100", "150"),
                      "worsePerShare": spread(2, "0.005", "-0.01", "0.02") },
                    // Order 5.
                    { "basis": "Queue", "predicted": 1, "both": 0, "lateMs": null, "worsePerShare": null },
                    // Orders 3 and 4: late 400 and 200, median 300; worse 0.05 and 0.00, median 0.025.
                    { "basis": "Stop", "predicted": 2, "both": 2,
                      "lateMs": spread(2, "300", "200", "400"),
                      "worsePerShare": spread(2, "0.025", "0", "0.05") },
                ],
            }],
            "arrival": {
                "setting": "arrival_ms", "nowMs": 300,
                "measured": spread(20, "110.5", "101", "120"),
                "suggestedMs": 111, "needed": 20,
            },
            // Two stops are too few to suggest anything.
            "stop": {
                "setting": "stop_ms", "nowMs": 250,
                "measured": spread(2, "300", "200", "400"),
                "suggestedMs": null, "needed": 20,
            },
        })
    );
}

#[tokio::test]
async fn twenty_stops_suggest_a_stop_ms() {
    // Twenty stops, each filled 80, 81, ... 99 ms later than predicted: the median is (89 + 90) / 2 = 89.5, and
    // 250 + 89.5 = 339.5, which rounds to 340.
    let rows = (0..20)
        .map(|i| {
            row(
                Env::Paper,
                wednesday(),
                "sim-1",
                false,
                Some((fill(i * 60_000, 10, "10"), Basis::Stop)),
                Some(fill(i * 60_000 + 80 + i, 10, "10")),
            )
        })
        .collect();
    let (app, cookie) = world(rows, vec![]).await;
    let a = get(&app, &cookie, "/api/v1/env/paper/calibration").await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(
        a.json["stop"],
        json!({
            "setting": "stop_ms", "nowMs": 250,
            "measured": spread(20, "89.5", "80", "99"),
            "suggestedMs": 340, "needed": 20,
        })
    );
    assert_eq!(
        a.json["arrival"],
        json!({
            "setting": "arrival_ms", "nowMs": 300, "measured": null, "suggestedMs": null, "needed": 20,
        })
    );
}

#[tokio::test]
async fn the_week_is_seven_new_york_days_and_each_environment_reads_its_own_rows() {
    let one = |env, ended, version: &str| {
        row(
            env,
            ended,
            version,
            true,
            Some((fill(0, 10, "10"), Basis::Marketable)),
            Some(fill(100, 10, "10")),
        )
    };
    // New York is 5 hours behind UTC all of these days, so its Saturday 28 November starts at 05:00 UTC.
    let week_start = Utc.with_ymd_and_hms(2026, 11, 28, 5, 0, 0).unwrap();
    let week_end = Utc.with_ymd_and_hms(2026, 12, 5, 5, 0, 0).unwrap();
    let ms = Duration::milliseconds(1);
    let rows = vec![
        one(Env::Paper, week_start - ms, "sim-0"), // Friday 27 November, the last moment
        one(Env::Paper, week_start, "sim-1"),      // the week's first moment
        one(Env::Paper, week_end - ms, "sim-1"),   // the week's last moment
        one(Env::Paper, week_end, "sim-1"),        // Saturday 5 December
        one(Env::Live, wednesday(), "sim-1"),
        one(Env::Live, wednesday(), "sim-1"),
        one(Env::Live, wednesday(), "sim-1"),
    ];
    let ack = |env, sent, ms| StoredAck {
        env,
        sent_utc: sent,
        ms,
    };
    let acks = vec![
        ack(Env::Paper, week_start - ms, 9_000),
        ack(Env::Paper, week_start, 200),
        ack(Env::Paper, week_end - ms, 400),
        ack(Env::Paper, week_end, 9_000),
        ack(Env::Live, wednesday(), 50),
    ];
    let (app, cookie) = world(rows, acks).await;

    let a = get(&app, &cookie, "/api/v1/env/paper/calibration").await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json["versions"].as_array().unwrap().len(), 1);
    assert_eq!(a.json["versions"][0]["orders"], 2);
    assert_eq!(
        a.json["arrival"]["measured"],
        spread(2, "300", "200", "400")
    );

    // The week before, asked for by its last day: the one older row, of an older simulator version.
    let a = get(&app, &cookie, "/api/v1/env/paper/calibration?to=2026-11-27").await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(
        (&a.json["from"], &a.json["to"], &a.json["today"]),
        (
            &json!("2026-11-21"),
            &json!("2026-11-27"),
            &json!("2026-12-04")
        )
    );
    assert_eq!(a.json["versions"].as_array().unwrap().len(), 1);
    assert_eq!(
        (
            &a.json["versions"][0]["version"],
            &a.json["versions"][0]["current"]
        ),
        (&json!("sim-0"), &json!(false))
    );
    assert_eq!(
        a.json["arrival"]["measured"],
        spread(1, "9000", "9000", "9000")
    );
    // An older version's rows tune nothing.
    assert_eq!(a.json["stop"]["measured"], Value::Null);

    // Live's own three rows and its own acknowledgement.
    let a = get(&app, &cookie, "/api/v1/env/live/calibration").await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json["env"], "live");
    assert_eq!(a.json["versions"][0]["orders"], 3);
    assert_eq!(a.json["arrival"]["measured"], spread(1, "50", "50", "50"));

    // A week with nothing in it is an empty report, not an error.
    let a = get(&app, &cookie, "/api/v1/env/live/calibration?to=2026-01-09").await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json["versions"], json!([]));
    assert_eq!(a.json["arrival"]["measured"], Value::Null);
}

#[tokio::test]
async fn virtual_has_no_report_and_a_bad_request_is_refused() {
    let (app, cookie) = world(scripted(), vec![]).await;
    let a = get(&app, &cookie, "/api/v1/env/virtual/calibration").await;
    assert!(a.is(StatusCode::BAD_REQUEST, "VALIDATION"), "{}", a.text);
    assert!(
        a.text.contains("Virtual has no calibration report"),
        "{}",
        a.text
    );

    for bad in ["?to=yesterday", "?to=2026-13-01", "?to=2026-12-4"] {
        let a = get(
            &app,
            &cookie,
            &format!("/api/v1/env/paper/calibration{bad}"),
        )
        .await;
        assert!(
            a.is(StatusCode::BAD_REQUEST, "VALIDATION"),
            "{bad}: {}",
            a.text
        );
    }
    let a = get(&app, &cookie, "/api/v1/env/moon/calibration").await;
    assert!(a.is(StatusCode::BAD_REQUEST, "VALIDATION"), "{}", a.text);

    // Not signed in: nothing.
    let a = send(
        &app,
        browser("GET", "/api/v1/env/paper/calibration", None, ""),
    )
    .await;
    assert!(
        a.is(StatusCode::UNAUTHORIZED, "AUTH_REQUIRED"),
        "{}",
        a.text
    );
    // The report is read only.
    let a = send(
        &app,
        browser("POST", "/api/v1/env/paper/calibration", Some(&cookie), "{}"),
    )
    .await;
    assert_eq!(a.status, StatusCode::METHOD_NOT_ALLOWED, "{}", a.text);
}

#[tokio::test]
async fn a_database_that_is_away_is_a_503() {
    let (st, b) = setup();
    let app = app(&st);
    let cookie = signed_in(&app).await;
    b.0.lock().unwrap().down = Some(api::backend::BackendError::Unavailable("gone".into()));
    let a = get(&app, &cookie, "/api/v1/env/paper/calibration").await;
    assert!(
        a.is(StatusCode::SERVICE_UNAVAILABLE, "DB_UNAVAILABLE"),
        "{}",
        a.text
    );
}
