//! The alerts and the secrets (Stage 5, B43 part 1; Doc 4, 4.4; Doc 10, 10.2, 10.3 and 10.9): the list a person
//! sees, acknowledging, saving in ops.AlertLog while the database comes and goes, the health board's alerts, the
//! security alerts, and the secrets stored with the PIN and never shown again.
mod common;

use api::alerts::{self, Vault};
use api::backend::BackendError;
use axum::http::StatusCode;
use common::*;
use ops::health::{Check, Status};
use ops::secrets::SecretStore;
use serde_json::Value;
use std::time::Duration;

fn keys(v: &Value, list: &str) -> Vec<String> {
    v[list]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["key"].as_str().unwrap().to_string())
        .collect()
}

/// Waits, on Tokio's clock, until `done` holds: the alert loop saves on its own task.
async fn until(mut done: impl FnMut() -> bool) {
    for _ in 0..200 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out");
}

#[tokio::test]
async fn the_list_needs_a_session_and_puts_what_needs_you_first() {
    let (st, _b) = setup();
    let app = app(&st);
    assert!(
        send(&app, browser("GET", "/api/v1/alerts", None, ""))
            .await
            .is(StatusCode::UNAUTHORIZED, "AUTH_REQUIRED")
    );
    let cookie = signed_in(&app).await;
    st.alerts.event("security.secret", None, "a secret stored");
    st.alerts
        .condition("database", None, true, "The database is down.");
    st.alerts.condition(
        "gateway.paper",
        Some(ops::health::Env::Paper),
        true,
        "Paper's Gateway is down.",
    );
    st.alerts
        .condition("gateway.paper", Some(ops::health::Env::Paper), false, "");

    let a = send(&app, browser("GET", "/api/v1/alerts", Some(&cookie), "")).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(keys(&a.json, "active"), ["database", "security.secret"]);
    assert_eq!(
        keys(&a.json, "recent"),
        ["gateway.paper", "database", "security.secret"]
    );
    let db = &a.json["active"][0];
    assert_eq!(db["severity"], "critical");
    assert_eq!(db["kind"], "condition");
    assert_eq!(db["category"], "database");
    assert_eq!(db["active"], true);
    let gw = &a.json["recent"][0];
    assert_eq!(gw["env"], "paper");
    assert_eq!(gw["active"], false);
    assert!(gw["clearedUtc"].is_string());
    let secret = &a.json["active"][1];
    assert_eq!(secret["severity"], "warning");
    assert_eq!(secret["kind"], "event");
}

#[tokio::test(start_paused = true)]
async fn asking_for_the_alerts_doesnt_keep_a_dashboard_left_open_signed_in() {
    let (st, _b) = setup();
    let app = app(&st);
    let cookie = signed_in(&app).await;
    let alerts = || browser("GET", "/api/v1/alerts", Some(&cookie), "");
    // The header asks every 5 s; an hour of it is 720 asks, and none of them is activity.
    for _ in 0..720 {
        tokio::time::advance(Duration::from_secs(5)).await;
        assert_eq!(send(&app, alerts()).await.status, StatusCode::OK);
    }
    tokio::time::advance(Duration::from_secs(3599)).await;
    assert_eq!(
        send(&app, alerts()).await.status,
        StatusCode::OK,
        "1 s before the 2 idle hours"
    );
    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(
        send(&app, alerts())
            .await
            .is(StatusCode::UNAUTHORIZED, "AUTH_REQUIRED"),
        "2 idle hours, however often the header asked"
    );

    // Anything you do is activity, as before.
    let cookie = signed_in(&app).await;
    tokio::time::advance(Duration::from_secs(7000)).await;
    let me = send(&app, browser("GET", "/api/v1/auth/me", Some(&cookie), "")).await;
    assert_eq!(me.status, StatusCode::OK);
    tokio::time::advance(Duration::from_secs(7000)).await;
    let a = send(&app, browser("GET", "/api/v1/alerts", Some(&cookie), "")).await;
    assert_eq!(
        a.status,
        StatusCode::OK,
        "the sign-in was 14,000 s ago, the last request 7,000 s"
    );
}

#[tokio::test]
async fn acknowledging_an_event_takes_it_off_the_list_and_is_saved() {
    let (st, b) = setup();
    tokio::spawn(alerts::run(st.clone()));
    let app = app(&st);
    let cookie = signed_in(&app).await;
    let raised = st.alerts.event("security.pin_locked", None, "5 wrong PINs");
    until(|| b.alerts().len() == 1).await;
    let saved = &b.alerts()[0];
    assert_eq!(saved.id, raised.id);
    assert_eq!(saved.message, "5 wrong PINs");
    assert!(saved.acknowledged_utc.is_none());

    let uri = format!("/api/v1/alerts/{}/ack", raised.id);
    let a = send(&app, browser("POST", &uri, Some(&cookie), "")).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json["active"], false);
    assert!(a.json["acknowledgedUtc"].is_string());
    until(|| b.alerts()[0].acknowledged_utc.is_some()).await;
    let first = b.alerts()[0].acknowledged_utc;

    // A second time keeps the first time.
    let again = send(&app, browser("POST", &uri, Some(&cookie), "")).await;
    assert_eq!(again.status, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(b.alerts()[0].acknowledged_utc, first);

    let list = send(&app, browser("GET", "/api/v1/alerts", Some(&cookie), "")).await;
    assert!(keys(&list.json, "active").is_empty());
    assert_eq!(keys(&list.json, "recent"), ["security.pin_locked"]);

    let unknown = format!("/api/v1/alerts/{}/ack", uuid::Uuid::new_v4());
    assert!(
        send(&app, browser("POST", &unknown, Some(&cookie), ""))
            .await
            .is(StatusCode::NOT_FOUND, "NOT_FOUND")
    );
    assert!(
        send(
            &app,
            browser("POST", "/api/v1/alerts/nope/ack", Some(&cookie), "")
        )
        .await
        .is(StatusCode::BAD_REQUEST, "VALIDATION")
    );
    assert!(
        send(&app, browser("POST", &uri, None, ""))
            .await
            .is(StatusCode::UNAUTHORIZED, "AUTH_REQUIRED")
    );
}

#[tokio::test(start_paused = true)]
async fn alerts_raised_while_the_database_is_away_are_saved_in_order_once_it_answers() {
    let (st, b) = setup();
    b.0.lock().unwrap().down = Some(BackendError::Unavailable("gone".into()));
    tokio::spawn(alerts::run(st.clone()));
    let first = st.alerts.event("security.secret", None, "first");
    let second = st.alerts.event("security.pin_locked", None, "second");
    st.alerts.acknowledge(first.id);
    tokio::time::sleep(alerts::TICK * 2).await;
    assert!(b.0.lock().unwrap().alerts.is_empty());
    // The list still answers from memory.
    assert_eq!(st.alerts.active().len(), 1);

    b.0.lock().unwrap().down = None;
    tokio::time::sleep(alerts::TICK + Duration::from_millis(10)).await;
    let saved = b.alerts();
    assert_eq!(
        saved.iter().map(|a| a.id).collect::<Vec<_>>(),
        [first.id, second.id]
    );
    assert!(saved[0].acknowledged_utc.is_some());
    assert!(saved[1].acknowledged_utc.is_none());
}

#[tokio::test(start_paused = true)]
async fn after_a_restart_the_list_has_the_saved_history() {
    let (st, b) = setup();
    {
        let (before, _) = setup();
        let old = before
            .alerts
            .event("security.user_reset", None, "a reset before the restart");
        let gw = {
            before.alerts.condition(
                "gateway.live",
                Some(ops::health::Env::Live),
                true,
                "Live's Gateway is down.",
            );
            before.alerts.active()[0].clone()
        };
        let mut m = b.0.lock().unwrap();
        m.alerts.push(gw);
        m.alerts.push(old);
    }
    tokio::spawn(alerts::run(st.clone()));
    tokio::time::sleep(Duration::from_millis(10)).await;
    let app = app(&st);
    let cookie = signed_in(&app).await;
    let a = send(&app, browser("GET", "/api/v1/alerts", Some(&cookie), "")).await;
    assert_eq!(keys(&a.json, "active"), ["security.user_reset"]);
    assert_eq!(
        keys(&a.json, "recent"),
        ["security.user_reset", "gateway.live"]
    );
    assert_eq!(a.json["recent"][1]["earlier"], true);
    assert_eq!(a.json["recent"][1]["active"], false);
}

#[tokio::test(start_paused = true)]
async fn a_health_check_that_is_down_or_quiet_raises_its_alert_and_a_missing_one_raises_none() {
    let (st, _b) = setup();
    alerts::check_health(&st);
    assert!(
        st.alerts.active().is_empty(),
        "nothing reported yet raises nothing"
    );

    st.monitor
        .report(Check::Database, Status::Down("login failed".into()));
    st.monitor.report(
        Check::Gateway(ops::health::Env::Paper),
        Status::Degraded("slow".into()),
    );
    alerts::check_health(&st);
    let active = st.alerts.active();
    let db = active.iter().find(|a| a.key == "database").unwrap();
    assert_eq!(db.message, "Database is down: login failed");
    assert_eq!(db.severity, ops::alerts::Severity::Critical);
    let slow = active
        .iter()
        .find(|a| a.key == "degraded.gateway.paper")
        .unwrap();
    assert_eq!(slow.severity, ops::alerts::Severity::Warning);
    assert_eq!(slow.env, Some(ops::health::Env::Paper));
    assert_eq!(slow.message, "Gateway (Paper) is degraded: slow");
    assert_eq!(active.len(), 2);

    st.monitor.report(Check::Database, Status::Healthy);
    st.monitor
        .report(Check::Gateway(ops::health::Env::Paper), Status::Healthy);
    alerts::check_health(&st);
    assert!(st.alerts.active().is_empty());

    // A check that stops reporting holds too, once its report is older than its time to live.
    tokio::time::advance(Duration::from_secs(120)).await;
    alerts::check_health(&st);
    let quiet = st.alerts.active();
    assert_eq!(quiet.len(), 2, "{quiet:?}");
    let db = quiet.iter().find(|a| a.key == "database").unwrap();
    assert!(
        db.message.starts_with("Database hasn't reported for "),
        "{}",
        db.message
    );
}

#[tokio::test]
async fn a_disk_under_15_percent_free_raises_disk_low_and_under_5_it_also_blocks_entries() {
    let (st, _b) = setup();
    let space = |free: u64| ops::disk::Space {
        free: free * 1_000_000_000,
        total: 500 * 1_000_000_000,
    };
    st.monitor.report(Check::Disk, ops::disk::status(space(60)));
    alerts::check_health(&st);
    let a = st.alerts.active();
    assert_eq!(a.len(), 1, "{a:?}");
    assert_eq!(a[0].key, "disk_low", "not a dashboard-only warning");
    assert_eq!(
        a[0].message,
        "Free space is low, under 15%: 12.0% free (60.0 GB of 500.0 GB)"
    );
    assert_eq!(a[0].severity, ops::alerts::Severity::Warning);
    assert_eq!(ops::alerts::rule_for(&a[0].key).telegram_after_ms, Some(0));
    assert!(
        st.monitor
            .failing_for_entries(ops::health::Env::Virtual)
            .is_empty(),
        "degraded doesn't block"
    );

    st.monitor.report(Check::Disk, ops::disk::status(space(20)));
    alerts::check_health(&st);
    let a = st.alerts.active();
    assert_eq!(a.len(), 1, "{a:?}");
    assert_eq!(
        a[0].message,
        "Disk is down: 4.0% free (20.0 GB of 500.0 GB)"
    );
    assert_eq!(
        st.monitor.failing_for_entries(ops::health::Env::Virtual),
        ["Disk is down: 4.0% free (20.0 GB of 500.0 GB)"]
    );

    st.monitor
        .report(Check::Disk, ops::disk::status(space(100)));
    alerts::check_health(&st);
    assert!(st.alerts.active().is_empty());
}

#[test]
fn each_check_has_the_alert_key_doc_10_names() {
    let row = |key: &str| api::types::CheckRow {
        key: key.into(),
        name: "x".into(),
        env: None,
        state: api::types::CheckState::Down,
        detail: None,
        age_ms: Some(1),
        ttl_ms: 1,
    };
    let key = |k: &str| alerts::health_condition(&row(k)).0;
    assert_eq!(key("database"), "database");
    assert_eq!(key("marketData"), "feed");
    assert_eq!(key("clock"), "clock");
    assert_eq!(key("disk"), "disk_low");
    assert_eq!(key("gateway.live"), "gateway.live");
    assert_eq!(key("reconciled.paper"), "reconcile.paper");
    assert_eq!(key("account.virtual"), "account.virtual");
    assert_eq!(alerts::health_condition(&row("database")).2, "x is down.");
}

#[tokio::test]
async fn five_wrong_pins_and_slowed_sign_ins_raise_the_security_alert() {
    let (st, _b) = setup();
    let app = app(&st);
    let cookie = signed_in(&app).await;
    for _ in 0..5 {
        send(
            &app,
            browser(
                "POST",
                "/api/v1/auth/pin",
                Some(&cookie),
                r#"{"newPin":"135792","pin":"000000"}"#,
            ),
        )
        .await;
    }
    let active = st.alerts.active();
    assert_eq!(active.len(), 1, "{active:?}");
    assert_eq!(active[0].key, "security.pin_locked");
    assert_eq!(
        active[0].message,
        "5 wrong PINs in a row, so PIN actions are locked for 15 minutes."
    );

    let bad = r#"{"username":"ravni","password":"wrong wrong wrong"}"#;
    for _ in 0..5 {
        send(&app, browser("POST", "/api/v1/auth/login", None, bad)).await;
    }
    let keys: Vec<String> = st.alerts.active().into_iter().map(|a| a.key).collect();
    assert_eq!(keys, ["security.sign_in_slowed", "security.pin_locked"]);
}

#[tokio::test(start_paused = true)]
async fn tradingctl_reset_and_set_pin_raise_the_security_alert_and_a_reset_ends_every_session() {
    let (st, b) = setup();
    // Rows from before the service started raise nothing.
    b.reset_user(&hashes().0, &hashes().1);
    b.set_pin(&hashes().1);
    let app = app(&st);
    let cookie = signed_in(&app).await;
    tokio::spawn(api::watch_resets(st.clone(), Duration::from_secs(2)));
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(st.alerts.active().is_empty());

    b.set_pin(&hashes().1);
    tokio::time::sleep(Duration::from_secs(3)).await;
    let active = st.alerts.active();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].key, "security.pin_set");
    assert_eq!(
        active[0].message,
        "tradingctl user set-pin set a new PIN on the PC."
    );
    // A new PIN alone leaves the sessions.
    assert_eq!(
        send(&app, browser("GET", "/api/v1/auth/me", Some(&cookie), ""))
            .await
            .status,
        StatusCode::OK
    );

    b.reset_user(&hashes().0, &hashes().1);
    tokio::time::sleep(Duration::from_secs(3)).await;
    let keys: Vec<String> = st.alerts.active().into_iter().map(|a| a.key).collect();
    assert!(
        keys.contains(&"security.user_reset".to_string()),
        "{keys:?}"
    );
    assert!(
        send(&app, browser("GET", "/api/v1/auth/me", Some(&cookie), ""))
            .await
            .is(StatusCode::UNAUTHORIZED, "AUTH_REQUIRED")
    );
}

fn put(token: &str, pin: Option<&str>) -> String {
    match pin {
        Some(p) => serde_json::json!({ "value": token, "pin": p }).to_string(),
        None => serde_json::json!({ "value": token }).to_string(),
    }
}

#[tokio::test]
async fn a_secret_is_stored_with_the_pin_and_never_shown_again() {
    let (st, b, dir) = with_vault();
    let app = app(&st);
    let cookie = signed_in(&app).await;

    let list = send(&app, browser("GET", "/api/v1/secrets", Some(&cookie), "")).await;
    assert_eq!(list.status, StatusCode::OK);
    assert_eq!(list.json["available"], true);
    let names: Vec<&str> = list.json["secrets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "anthropic_api_key",
            "telegram_bot_token",
            "healthchecks_ping_url",
            "alphavantage_api_key"
        ]
    );
    assert!(list.json["secrets"][1]["setUtc"].is_null());
    assert!(list.json["secrets"][1]["readable"].is_null());
    assert_eq!(list.json["secrets"][1]["label"], "Telegram bot token");

    let uri = "/api/v1/secrets/telegram_bot_token";
    let a = send(
        &app,
        browser(
            "PUT",
            uri,
            Some(&cookie),
            &put(&format!("  {TOKEN}\n"), Some(PIN)),
        ),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert!(a.json["secrets"][1]["setUtc"].is_string());
    assert_eq!(a.json["secrets"][1]["readable"], true);
    assert!(!a.text.contains(TOKEN));
    // Stored as typed, trimmed, and only scrambled in the file.
    let store = SecretStore::new(dir.path().join("secrets.dpapi"), Scramble);
    assert_eq!(
        Vault::get(&store, "telegram_bot_token")
            .unwrap()
            .unwrap()
            .expose(),
        TOKEN
    );
    let file = std::fs::read_to_string(dir.path().join("secrets.dpapi")).unwrap();
    assert!(!file.contains(TOKEN) && !file.contains("AAH-d1zZ9x"));

    let again = send(&app, browser("GET", "/api/v1/secrets", Some(&cookie), "")).await;
    assert!(!again.text.contains(TOKEN));
    assert!(again.json["secrets"][1]["setUtc"].is_string());

    // Its audit row names it, never its value.
    let chain = b.0.lock().unwrap().chain.clone();
    let row = chain.last().unwrap();
    assert_eq!(row.event.action, "SECRET_STORED");
    assert_eq!(row.event.entity_type.as_deref(), Some("Secret"));
    let details: Value = serde_json::from_str(row.event.details_json.as_deref().unwrap()).unwrap();
    assert_eq!(
        details,
        serde_json::json!({ "username": USER, "via": "dashboard", "name": "telegram_bot_token" })
    );
    // And it raises the security alert, without the value.
    let active = st.alerts.active();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].key, "security.secret");
    assert_eq!(
        active[0].message,
        "The Telegram bot token was stored from Settings."
    );

    // Removing it takes the PIN too.
    let none = send(&app, browser("DELETE", uri, Some(&cookie), "{}")).await;
    assert!(
        none.is(StatusCode::FORBIDDEN, "PIN_REQUIRED"),
        "{}",
        none.text
    );
    let gone = send(
        &app,
        browser(
            "DELETE",
            uri,
            Some(&cookie),
            &format!(r#"{{"pin":"{PIN}"}}"#),
        ),
    )
    .await;
    assert_eq!(gone.status, StatusCode::OK, "{}", gone.text);
    assert!(gone.json["secrets"][1]["setUtc"].is_null());
    assert!(gone.json["secrets"][1]["readable"].is_null());
    assert!(Vault::get(&store, "telegram_bot_token").unwrap().is_none());
    assert_eq!(
        b.actions().last().map(String::as_str),
        Some("SECRET_REMOVED")
    );
    assert_eq!(
        st.alerts.active()[0].message,
        "The Telegram bot token was removed from Settings."
    );
    // Twice is a secret that isn't there.
    assert!(
        send(
            &app,
            browser(
                "DELETE",
                uri,
                Some(&cookie),
                &format!(r#"{{"pin":"{PIN}"}}"#)
            )
        )
        .await
        .is(StatusCode::NOT_FOUND, "NOT_FOUND")
    );
}

#[tokio::test]
async fn a_secret_without_the_right_pin_or_that_isnt_one_is_refused_and_nothing_is_stored() {
    let (st, b, dir) = with_vault();
    let app = app(&st);
    let cookie = signed_in(&app).await;
    let uri = "/api/v1/secrets/telegram_bot_token";
    let before = b.actions().len();

    let a = send(&app, browser("PUT", uri, Some(&cookie), &put(TOKEN, None))).await;
    assert!(a.is(StatusCode::FORBIDDEN, "PIN_REQUIRED"), "{}", a.text);
    let a = send(
        &app,
        browser("PUT", uri, Some(&cookie), &put(TOKEN, Some("111111"))),
    )
    .await;
    assert!(a.is(StatusCode::FORBIDDEN, "PIN_INVALID"), "{}", a.text);

    for (name, value, says) in [
        ("telegram_bot_token", "", "Paste the value first."),
        ("telegram_bot_token", "123:short", "That isn't a bot token"),
        (
            "telegram_bot_token",
            "12 3456789:AAH-d1zZ9x_EXAMPLE-only-for-tests_00",
            "spaces or line breaks",
        ),
        (
            "healthchecks_ping_url",
            "http://hc-ping.com/plain-http",
            "That isn't a ping URL",
        ),
        (
            "anthropic_api_key",
            "not-a-key-at-all",
            "They start with sk-ant-",
        ),
        (
            "alphavantage_api_key",
            "ABC-DEF-GHI-123",
            "That isn't an Alpha Vantage key",
        ),
        (
            "alphavantage_api_key",
            "ABC12",
            "That isn't an Alpha Vantage key",
        ),
    ] {
        let a = send(
            &app,
            browser(
                "PUT",
                &format!("/api/v1/secrets/{name}"),
                Some(&cookie),
                &put(value, Some(PIN)),
            ),
        )
        .await;
        assert!(
            a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
            "{name} {value:?}: {}",
            a.text
        );
        assert!(
            a.json["detail"].as_str().unwrap().contains(says),
            "{}",
            a.text
        );
        assert_eq!(a.json["fields"], serde_json::json!(["value"]));
        if !value.is_empty() {
            assert!(
                !a.text.contains(value),
                "the refusal repeats the value: {}",
                a.text
            );
        }
    }
    let long = format!("https://hc-ping.com/{}", "a".repeat(1000));
    let a = send(
        &app,
        browser(
            "PUT",
            "/api/v1/secrets/healthchecks_ping_url",
            Some(&cookie),
            &put(&long, Some(PIN)),
        ),
    )
    .await;
    assert!(
        a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
        "{}",
        a.text
    );

    let a = send(
        &app,
        browser(
            "PUT",
            "/api/v1/secrets/ibkr_password",
            Some(&cookie),
            &put(TOKEN, Some(PIN)),
        ),
    )
    .await;
    assert!(a.is(StatusCode::NOT_FOUND, "NOT_FOUND"), "{}", a.text);
    let a = send(
        &app,
        browser(
            "PUT",
            uri,
            Some(&cookie),
            r#"{"value":"x","pin":"482913","extra":1}"#,
        ),
    )
    .await;
    assert_eq!(a.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", a.text);
    assert!(
        send(&app, browser("PUT", uri, None, &put(TOKEN, Some(PIN))))
            .await
            .is(StatusCode::UNAUTHORIZED, "AUTH_REQUIRED")
    );

    assert!(
        !dir.path().join("secrets.dpapi").exists(),
        "nothing was written"
    );
    let added: Vec<String> = b.actions().split_off(before);
    assert_eq!(added, ["PIN_WRONG"], "only the wrong PIN left a row");
    assert!(st.alerts.active().is_empty());
}

#[tokio::test]
async fn a_change_whose_audit_row_fails_puts_the_file_back() {
    let (st, b, dir) = with_vault();
    let app = app(&st);
    let cookie = signed_in(&app).await;
    let uri = "/api/v1/secrets/healthchecks_ping_url";
    assert_eq!(
        send(
            &app,
            browser("PUT", uri, Some(&cookie), &put(URL, Some(PIN)))
        )
        .await
        .status,
        StatusCode::OK
    );
    b.0.lock().unwrap().fail_secret_audit = true;
    let other = "https://hc-ping.com/another-check-tests-only";
    let a = send(
        &app,
        browser("PUT", uri, Some(&cookie), &put(other, Some(PIN))),
    )
    .await;
    assert!(
        a.is(StatusCode::SERVICE_UNAVAILABLE, "DB_UNAVAILABLE"),
        "{}",
        a.text
    );
    let store = SecretStore::new(dir.path().join("secrets.dpapi"), Scramble);
    assert_eq!(
        Vault::get(&store, "healthchecks_ping_url")
            .unwrap()
            .unwrap()
            .expose(),
        URL
    );

    let a = send(
        &app,
        browser(
            "DELETE",
            uri,
            Some(&cookie),
            &format!(r#"{{"pin":"{PIN}"}}"#),
        ),
    )
    .await;
    assert!(
        a.is(StatusCode::SERVICE_UNAVAILABLE, "DB_UNAVAILABLE"),
        "{}",
        a.text
    );
    assert_eq!(
        Vault::get(&store, "healthchecks_ping_url")
            .unwrap()
            .unwrap()
            .expose(),
        URL
    );

    // A secret that wasn't there before is gone again.
    let key = "sk-ant-api03-tests-only-0000";
    let a = send(
        &app,
        browser(
            "PUT",
            "/api/v1/secrets/anthropic_api_key",
            Some(&cookie),
            &put(key, Some(PIN)),
        ),
    )
    .await;
    assert_eq!(a.status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(Vault::get(&store, "anthropic_api_key").unwrap().is_none());
    // One alert, for the change that went through.
    assert_eq!(st.alerts.active().len(), 1);
}

#[tokio::test]
async fn without_a_secrets_file_the_list_says_so_and_nothing_can_be_stored() {
    let (st, _b) = setup();
    let app = app(&st);
    let cookie = signed_in(&app).await;
    let list = send(&app, browser("GET", "/api/v1/secrets", Some(&cookie), "")).await;
    assert_eq!(list.json["available"], false);
    let a = send(
        &app,
        browser(
            "PUT",
            "/api/v1/secrets/telegram_bot_token",
            Some(&cookie),
            &put(TOKEN, Some(PIN)),
        ),
    )
    .await;
    assert!(a.is(StatusCode::CONFLICT, "VALIDATION"), "{}", a.text);
}

#[test]
fn secret_values_never_print() {
    let body: api::types::StoreSecret = serde_json::from_str(&put(TOKEN, Some(PIN))).unwrap();
    let shown = format!("{body:?}");
    assert!(!shown.contains(TOKEN) && !shown.contains(PIN), "{shown}");
    let body: api::types::RemoveSecret = serde_json::from_str(r#"{"pin":"482913"}"#).unwrap();
    assert!(!format!("{body:?}").contains(PIN));
}

/// DPAPI under another account: what the service would see if the secrets file were encrypted for someone else.
struct OtherAccount;

impl ops::secrets::Protector for OtherAccount {
    fn protect(&self, _plain: &[u8]) -> Result<Vec<u8>, ops::secrets::SecretError> {
        Err(ops::secrets::SecretError::Protect(
            "not this account".into(),
        ))
    }
    fn unprotect(
        &self,
        _blob: &[u8],
    ) -> Result<zeroize::Zeroizing<Vec<u8>>, ops::secrets::SecretError> {
        Err(ops::secrets::SecretError::Protect(
            "Key not valid for use in specified state.".into(),
        ))
    }
}

/// Doc 11, 11.12's check 1 through the Settings page: a stored secret shows as readable after a restart of the
/// service that can still decrypt it, and as not readable (never its value) to one that can't.
#[tokio::test]
async fn settings_says_whether_the_service_can_still_read_each_secret_after_a_restart() {
    let (st, _b, dir) = with_vault();
    let first = app(&st);
    let cookie = signed_in(&first).await;
    let uri = "/api/v1/secrets/healthchecks_ping_url";
    let a = send(
        &first,
        browser("PUT", uri, Some(&cookie), &put(URL, Some(PIN))),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    let path = dir.path().join("secrets.dpapi");
    let readable = |v: &Value| {
        v["secrets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["readable"].clone())
            .collect::<Vec<_>>()
    };

    // The service again, with the same file: the same account reads it.
    let (st2, _b2) = setup();
    let st2 = st2.with_vault(std::sync::Arc::new(SecretStore::new(
        path.clone(),
        Scramble,
    )));
    let app2 = app(&st2);
    let cookie2 = signed_in(&app2).await;
    let r = send(&app2, browser("GET", "/api/v1/secrets", Some(&cookie2), "")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(
        readable(&r.json),
        [Value::Null, Value::Null, Value::Bool(true), Value::Null]
    );
    assert!(r.json["secrets"][2]["setUtc"].is_string());

    // Under an account that can't decrypt it: stored, but not readable, and the page still answers.
    let (st3, _b3) = setup();
    let st3 = st3.with_vault(std::sync::Arc::new(SecretStore::new(path, OtherAccount)));
    let app3 = app(&st3);
    let cookie3 = signed_in(&app3).await;
    let r = send(&app3, browser("GET", "/api/v1/secrets", Some(&cookie3), "")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(
        readable(&r.json),
        [Value::Null, Value::Null, Value::Bool(false), Value::Null]
    );
    assert!(r.json["secrets"][2]["setUtc"].is_string());
    assert!(!r.text.contains(URL));
}

#[test]
fn an_alpha_vantage_key_is_letters_and_digits() {
    assert_eq!(
        api::alerts::check_secret("alphavantage_api_key", "DEMO1234ABCD5678"),
        Ok(())
    );
    assert!(api::alerts::check_secret("alphavantage_api_key", "demo").is_err());
    assert!(api::alerts::check_secret("alphavantage_api_key", "DEMO_1234_ABCD").is_err());
}
