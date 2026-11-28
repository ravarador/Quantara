//! The health page's and the audit page's routes (Doc 4, 4.4; Doc 10, 10.4, 10.5 and 10.9), on the in-memory
//! backend: both need a session, the status still answers with the database away, the audit log comes a page at a
//! time with a cursor, and the chain check finds the first changed row.
mod common;

use api::backend::BackendError;
use axum::http::StatusCode;
use common::*;
use ops::health::{Check, Status};

#[tokio::test]
async fn both_pages_need_a_session() {
    let (st, _) = setup();
    let app = app(&st);
    for (m, uri) in [
        ("GET", "/api/v1/status"),
        ("GET", "/api/v1/audit"),
        ("POST", "/api/v1/audit/verify"),
    ] {
        let a = send(&app, browser(m, uri, None, "")).await;
        assert!(
            a.is(StatusCode::UNAUTHORIZED, "AUTH_REQUIRED"),
            "{m} {uri}: {}",
            a.text
        );
    }
}

#[tokio::test]
async fn the_status_shows_what_was_reported_and_what_is_missing() {
    let (st, _) = setup();
    st.monitor.report(Check::Database, Status::Healthy);
    st.monitor.report(
        Check::Account(ops::health::Env::Virtual),
        Status::Down("no answer to its ping".into()),
    );
    let app = app(&st);
    let cookie = signed_in(&app).await;
    let a = send(&app, browser("GET", "/api/v1/status", Some(&cookie), "")).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.headers["cache-control"], "no-store");
    let checks = a.json["checks"].as_array().unwrap();
    assert_eq!(checks.len(), 12);
    let state = |key: &str| {
        checks
            .iter()
            .find(|c| c["key"] == key)
            .unwrap_or_else(|| panic!("no {key}"))["state"]
            .clone()
    };
    assert_eq!(state("database"), "healthy");
    assert_eq!(state("account.virtual"), "down");
    assert_eq!(state("marketData"), "missing");
    assert_eq!(state("gateway.live"), "missing");
    let db = checks.iter().find(|c| c["key"] == "database").unwrap();
    assert_eq!(db["ttlMs"], 30_000);
    assert!(db["ageMs"].as_u64().unwrap() < 5_000, "{db}");

    let envs = a.json["environments"].as_array().unwrap();
    assert_eq!(
        envs.iter().map(|e| e["env"].clone()).collect::<Vec<_>>(),
        ["virtual", "paper", "live"]
    );
    let virt = &envs[0];
    assert_eq!(virt["sending"]["open"], false);
    assert_eq!(
        virt["sending"]["reasons"],
        serde_json::json!(["Account (Virtual) is down: no answer to its ping"])
    );
    // Every reason, not only the first.
    let reasons = virt["entries"]["reasons"].as_array().unwrap();
    assert_eq!(reasons.len(), 5, "{reasons:?}");
    assert!(reasons.contains(&serde_json::json!(
        "Market data: nothing has reported it yet"
    )));
}

#[tokio::test]
async fn the_status_answers_while_the_database_is_away() {
    let (st, b) = setup();
    let app = app(&st);
    let cookie = signed_in(&app).await;
    b.0.lock().unwrap().down = Some(BackendError::Unavailable("connection refused".into()));
    st.monitor
        .report(Check::Database, Status::Down("connection refused".into()));
    let a = send(&app, browser("GET", "/api/v1/status", Some(&cookie), "")).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    let db = &a.json["checks"][0];
    assert_eq!(
        (db["key"].clone(), db["state"].clone()),
        ("database".into(), "down".into())
    );
    assert_eq!(db["detail"], "connection refused");
    // The audit log is in the database, so it waits.
    let a = send(&app, browser("GET", "/api/v1/audit", Some(&cookie), "")).await;
    assert!(
        a.is(StatusCode::SERVICE_UNAVAILABLE, "DB_UNAVAILABLE"),
        "{}",
        a.text
    );
}

/// Signs in, then fails and passes enough sign-ins to leave `n` audit rows in all.
async fn with_rows(
    n: usize,
) -> (
    api::Api<api::MemoryBackend>,
    api::MemoryBackend,
    axum::Router,
    String,
) {
    let (st, b) = setup();
    let app = app(&st);
    let cookie = signed_in(&app).await;
    while b.audit().len() < n {
        // A wrong username writes one row and doesn't slow anything this soon.
        let a = send(
            &app,
            browser(
                "POST",
                "/api/v1/auth/login",
                None,
                r#"{"username":"nobody","password":"x"}"#,
            ),
        )
        .await;
        assert!(a.is(StatusCode::UNAUTHORIZED, "LOGIN_FAILED"), "{}", a.text);
        let a = send(&app, browser("POST", "/api/v1/auth/login", None, LOGIN)).await;
        assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    }
    (st, b, app, cookie)
}

#[tokio::test]
async fn the_audit_log_comes_newest_first_a_page_at_a_time() {
    let (_st, b, app, cookie) = with_rows(7).await;
    let total = b.audit().len();
    let a = send(
        &app,
        browser("GET", "/api/v1/audit?limit=3", Some(&cookie), ""),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    let seqs = |j: &serde_json::Value| {
        j["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["seq"].as_i64().unwrap())
            .collect::<Vec<_>>()
    };
    let t = i64::try_from(total).unwrap();
    assert_eq!(seqs(&a.json), [t, t - 1, t - 2]);
    assert_eq!(a.json["nextCursor"], (t - 2).to_string());
    let first = &a.json["rows"][0];
    assert_eq!(first["actor"], "USER");
    assert_eq!(first["rowHash"].as_str().unwrap().len(), 64);
    assert!(
        first["details"]
            .as_str()
            .unwrap()
            .contains("\"via\":\"dashboard\"")
    );

    // Following the cursor to the end: every row once, and no cursor on the last page.
    let mut all = seqs(&a.json);
    let mut cursor = a.json["nextCursor"].as_str().map(str::to_string);
    while let Some(c) = cursor {
        let a = send(
            &app,
            browser(
                "GET",
                &format!("/api/v1/audit?limit=3&before={c}"),
                Some(&cookie),
                "",
            ),
        )
        .await;
        assert_eq!(a.status, StatusCode::OK, "{}", a.text);
        all.extend(seqs(&a.json));
        cursor = a.json["nextCursor"].as_str().map(str::to_string);
    }
    assert_eq!(all, (1..=t).rev().collect::<Vec<_>>());

    // Exactly a page left: the page is full and has no cursor after it.
    let a = send(
        &app,
        browser("GET", "/api/v1/audit?limit=3&before=4", Some(&cookie), ""),
    )
    .await;
    assert_eq!(seqs(&a.json), [3, 2, 1]);
    assert_eq!(a.json["nextCursor"], serde_json::Value::Null);
}

#[tokio::test]
async fn a_bad_limit_or_cursor_is_refused() {
    let (_st, _b, app, cookie) = with_rows(2).await;
    for q in [
        "limit=0",
        "limit=501",
        "limit=ten",
        "before=0",
        "before=-3",
        "before=x",
    ] {
        let a = send(
            &app,
            browser("GET", &format!("/api/v1/audit?{q}"), Some(&cookie), ""),
        )
        .await;
        assert!(
            a.is(StatusCode::BAD_REQUEST, "VALIDATION"),
            "{q}: {}",
            a.text
        );
    }
    // At the limits, and with a parameter the route doesn't know, which it ignores.
    for q in ["limit=1", "limit=500", "before=1", "t=marker"] {
        let a = send(
            &app,
            browser("GET", &format!("/api/v1/audit?{q}"), Some(&cookie), ""),
        )
        .await;
        assert_eq!(a.status, StatusCode::OK, "{q}: {}", a.text);
    }
}

#[tokio::test]
async fn the_chain_check_finds_the_first_changed_row() {
    let (_st, b, app, cookie) = with_rows(5).await;
    let a = send(
        &app,
        browser("POST", "/api/v1/audit/verify", Some(&cookie), ""),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    let rows = i64::try_from(b.audit().len()).unwrap();
    assert_eq!(a.json["firstBadSeq"], serde_json::Value::Null);
    assert_eq!(a.json["rowsChecked"], rows);
    let newest = send(
        &app,
        browser("GET", "/api/v1/audit?limit=1", Some(&cookie), ""),
    )
    .await;
    assert_eq!(a.json["lastHash"], newest.json["rows"][0]["rowHash"]);

    b.tamper_audit(3);
    let a = send(
        &app,
        browser("POST", "/api/v1/audit/verify", Some(&cookie), ""),
    )
    .await;
    assert_eq!(a.json["firstBadSeq"], 3, "{}", a.text);
}

#[tokio::test]
async fn the_chain_check_is_a_post_so_other_sites_cant_start_it() {
    let (st, _) = setup();
    let app = app(&st);
    let cookie = signed_in(&app).await;
    let a = send(
        &app,
        req(
            "POST",
            "/api/v1/audit/verify",
            HOST,
            Some("http://attacker.test"),
            Some("cross-site"),
            Some(&cookie),
            "",
        ),
    )
    .await;
    assert_eq!(a.status, StatusCode::FORBIDDEN, "{}", a.text);
    let a = send(
        &app,
        browser("GET", "/api/v1/audit/verify", Some(&cookie), ""),
    )
    .await;
    assert_eq!(a.status, StatusCode::METHOD_NOT_ALLOWED, "{}", a.text);
}
