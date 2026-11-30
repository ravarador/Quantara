//! Halts on the API (Stage 5, B43 part 2; Doc 4, 4.3; RISK-4): halting needs a session and no PIN and applies at
//! once, even with the database away; resuming takes the PIN and the database; every change is saved with its audit
//! row, in order; a halted environment's entries gate is closed on the health page; and the halts from before a
//! restart come back.
mod common;

use api::backend::{BackendError, HaltRecord};
use axum::http::StatusCode;
use chrono::Utc;
use common::*;
use ops::audit::Actor;
use ops::halts::{Action, Scope};
use ops::health::Env;
use serde_json::{Value, json};

fn halt(scope: &str) -> String {
    json!({ "scope": scope }).to_string()
}

fn resume(scope: &str, pin: Option<&str>) -> String {
    json!({ "scope": scope, "pin": pin }).to_string()
}

/// Each environment's `(halted, by)`, in the order Virtual, Paper, Live.
fn envs(v: &Value) -> Vec<(bool, Value)> {
    v["environments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (e["halted"].as_bool().unwrap(), e["by"].clone()))
        .collect()
}

#[tokio::test]
async fn halting_needs_a_session_but_no_pin_and_applies_at_once() {
    let (st, b) = setup();
    let app = app(&st);
    for (m, uri, body) in [
        ("GET", "/api/v1/halts", String::new()),
        ("POST", "/api/v1/halts", halt("all")),
        ("POST", "/api/v1/halts/resume", resume("all", Some(PIN))),
    ] {
        assert!(
            send(&app, browser(m, uri, None, &body))
                .await
                .is(StatusCode::UNAUTHORIZED, "AUTH_REQUIRED"),
            "{m} {uri}"
        );
    }
    let cookie = signed_in(&app).await;
    let mut watch = st.halts.subscribe();
    let a = send(&app, browser("GET", "/api/v1/halts", Some(&cookie), "")).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json["halts"], json!([]));
    assert_eq!(envs(&a.json), vec![(false, Value::Null); 3]);
    assert_eq!(a.json["saved"], true);

    let a = send(
        &app,
        browser("POST", "/api/v1/halts", Some(&cookie), &halt("paper")),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert!(
        watch.has_changed().unwrap(),
        "whatever trades hears it at once"
    );
    assert!(watch.borrow_and_update().halted(Env::Paper));
    assert_eq!(
        envs(&a.json),
        [
            (false, Value::Null),
            (true, json!("paper")),
            (false, Value::Null)
        ]
    );
    let h = &a.json["halts"][0];
    assert_eq!(
        (h["scope"].as_str(), h["actor"].as_str()),
        (Some("paper"), Some("user"))
    );
    assert_eq!(h["reason"], "Halted from the dashboard");
    assert_eq!(a.json["saved"], true);
    // Saved with its audit row, by you.
    let rows = b.0.lock().unwrap().halts.clone();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (rows[0].scope, rows[0].action, rows[0].actor),
        (Scope::Env(Env::Paper), Action::Halt, Actor::User)
    );
    assert_eq!(b.actions().last().unwrap(), "HALT");
    let row = b.0.lock().unwrap().chain.last().cloned().unwrap();
    assert_eq!(
        (row.event.actor, row.event.env),
        (Actor::User, Some(Env::Paper))
    );
    assert_eq!(row.event.entity_type.as_deref(), Some("TradingHalt"));
    let d: Value = serde_json::from_str(row.event.details_json.as_deref().unwrap()).unwrap();
    assert_eq!(
        (d["username"].as_str(), d["via"].as_str()),
        (Some(USER), Some("dashboard"))
    );

    // Halting it again writes nothing; halting all covers every environment, with your reason.
    send(
        &app,
        browser("POST", "/api/v1/halts", Some(&cookie), &halt("paper")),
    )
    .await;
    assert_eq!(b.0.lock().unwrap().halts.len(), 1);
    let body = json!({ "scope": "all", "reason": "  Leaving for the day  " }).to_string();
    let a = send(&app, browser("POST", "/api/v1/halts", Some(&cookie), &body)).await;
    assert_eq!(
        envs(&a.json),
        [
            (true, json!("all")),
            (true, json!("all")),
            (true, json!("all"))
        ]
    );
    assert_eq!(a.json["halts"][0]["reason"], "Leaving for the day");
    assert_eq!(b.0.lock().unwrap().halts.len(), 2);

    // A body that isn't a halt is refused.
    for bad in [
        r#"{"scope":"everything"}"#,
        r#"{"scope":"all","pin":"482913"}"#,
        "{}",
    ] {
        assert!(
            send(&app, browser("POST", "/api/v1/halts", Some(&cookie), bad))
                .await
                .is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
            "{bad}"
        );
    }
}

#[tokio::test]
async fn resuming_takes_the_pin_and_lifts_that_scope_alone() {
    let (st, b) = setup();
    let app = app(&st);
    let cookie = signed_in(&app).await;
    send(
        &app,
        browser("POST", "/api/v1/halts", Some(&cookie), &halt("all")),
    )
    .await;
    send(
        &app,
        browser("POST", "/api/v1/halts", Some(&cookie), &halt("live")),
    )
    .await;
    let uri = "/api/v1/halts/resume";
    assert!(
        send(
            &app,
            browser("POST", uri, Some(&cookie), &resume("all", None))
        )
        .await
        .is(StatusCode::FORBIDDEN, "PIN_REQUIRED")
    );
    assert!(
        send(
            &app,
            browser("POST", uri, Some(&cookie), &resume("all", Some("111111")))
        )
        .await
        .is(StatusCode::FORBIDDEN, "PIN_INVALID")
    );
    assert!(st.halts.current().halted(Env::Virtual));

    let a = send(
        &app,
        browser("POST", uri, Some(&cookie), &resume("all", Some(PIN))),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    // Live stays halted by its own halt.
    assert_eq!(
        envs(&a.json),
        [
            (false, Value::Null),
            (false, Value::Null),
            (true, json!("live"))
        ]
    );
    let rows = b.0.lock().unwrap().halts.clone();
    assert_eq!(
        rows.iter().map(|r| (r.scope, r.action)).collect::<Vec<_>>(),
        [
            (Scope::All, Action::Halt),
            (Scope::Env(Env::Live), Action::Halt),
            (Scope::All, Action::Resume)
        ]
    );
    assert_eq!(b.actions().last().unwrap(), "RESUME");

    // A scope that isn't halted: nothing to resume, nothing written.
    let a = send(
        &app,
        browser("POST", uri, Some(&cookie), &resume("paper", Some(PIN))),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(b.0.lock().unwrap().halts.len(), 3);
}

#[tokio::test]
async fn a_halt_applies_with_the_database_away_and_is_saved_before_any_resume() {
    let (st, b) = setup();
    let app = app(&st);
    let cookie = signed_in(&app).await;
    b.0.lock().unwrap().down = Some(BackendError::Unavailable("gone".into()));
    let a = send(
        &app,
        browser("POST", "/api/v1/halts", Some(&cookie), &halt("virtual")),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json["saved"], false);
    assert!(st.halts.current().halted(Env::Virtual));
    // A second halt waits behind the first.
    send(
        &app,
        browser("POST", "/api/v1/halts", Some(&cookie), &halt("all")),
    )
    .await;
    assert!(b.0.lock().unwrap().halts.is_empty());
    let list = send(&app, browser("GET", "/api/v1/halts", Some(&cookie), "")).await;
    assert_eq!(list.json["saved"], false);

    // Resuming needs the database: the PIN can't be checked without it, and the halts must be saved first.
    let uri = "/api/v1/halts/resume";
    let r = send(
        &app,
        browser("POST", uri, Some(&cookie), &resume("all", Some(PIN))),
    )
    .await;
    assert!(
        r.is(StatusCode::SERVICE_UNAVAILABLE, "DB_UNAVAILABLE"),
        "{}",
        r.text
    );
    assert!(st.halts.current().halted(Env::Paper));

    b.0.lock().unwrap().down = None;
    let r = send(
        &app,
        browser("POST", uri, Some(&cookie), &resume("all", Some(PIN))),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.json["saved"], true);
    let rows = b.0.lock().unwrap().halts.clone();
    assert_eq!(
        rows.iter().map(|r| (r.scope, r.action)).collect::<Vec<_>>(),
        [
            (Scope::Env(Env::Virtual), Action::Halt),
            (Scope::All, Action::Halt),
            (Scope::All, Action::Resume)
        ],
        "in the order they happened"
    );
    assert!(st.halts.current().halted(Env::Virtual));
    assert!(!st.halts.current().halted(Env::Paper));
}

#[tokio::test]
async fn the_health_page_shows_a_halted_environment_s_entries_closed_and_why() {
    let (st, _b) = setup();
    let app = app(&st);
    let cookie = signed_in(&app).await;
    let gate = |v: &Value, env: &str| {
        v["environments"]
            .as_array()
            .unwrap()
            .iter()
            .find(|g| g["env"] == env)
            .unwrap()["entries"]
            .clone()
    };
    // Every check healthy, so nothing but the halt closes a gate (and, for Live, not being armed).
    for c in api::status::ALL_CHECKS {
        st.monitor.report(c, ops::health::Status::Healthy);
    }
    let a = send(&app, browser("GET", "/api/v1/status", Some(&cookie), "")).await;
    for env in ["virtual", "paper"] {
        assert_eq!(gate(&a.json, env)["open"], true, "{env}: {}", a.text);
    }
    assert_eq!(
        gate(&a.json, "live")["reasons"],
        serde_json::json!([api::arming::NOT_ARMED]),
        "{}",
        a.text
    );
    send(
        &app,
        browser("POST", "/api/v1/halts", Some(&cookie), &halt("paper")),
    )
    .await;
    let a = send(&app, browser("GET", "/api/v1/status", Some(&cookie), "")).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    let paper = gate(&a.json, "paper");
    assert_eq!(paper["open"], false);
    assert_eq!(
        paper["reasons"][0],
        "Halted from the dashboard: resume with your PIN"
    );
    assert_eq!(
        gate(&a.json, "virtual")["open"],
        true,
        "Paper's halt isn't Virtual's"
    );

    api::halts::halt(
        &st,
        Scope::All,
        Actor::Telegram,
        "/halt from Telegram",
        "@trader",
        "telegram",
    )
    .await;
    let a = send(&app, browser("GET", "/api/v1/status", Some(&cookie), "")).await;
    for env in ["virtual", "paper", "live"] {
        let g = gate(&a.json, env);
        assert_eq!(g["open"], false, "{env}");
        assert_eq!(
            g["reasons"][0],
            "Halted, with every environment, with /halt on Telegram: resume with your PIN",
            "{env}"
        );
    }
}

#[tokio::test]
async fn the_halts_from_before_a_restart_load_and_what_happened_since_wins() {
    let (st, b) = setup();
    let at = Utc::now();
    let rec = |scope, action, actor| HaltRecord {
        scope,
        action,
        actor,
        reason: "before".into(),
        at,
    };
    b.0.lock().unwrap().halts = vec![
        rec(Scope::Env(Env::Paper), Action::Halt, Actor::Telegram),
        rec(Scope::Env(Env::Live), Action::Halt, Actor::User),
        rec(Scope::Env(Env::Live), Action::Resume, Actor::User),
        rec(Scope::All, Action::Resume, Actor::User),
    ];
    // Before the rows load, with the database away, someone halts everything: newer than the database's RESUME of
    // ALL, and not in its rows yet when they load.
    b.0.lock().unwrap().down = Some(BackendError::Unavailable("gone".into()));
    let saved = api::halts::halt(&st, Scope::All, Actor::User, "now", USER, "dashboard").await;
    assert!(!saved);
    b.0.lock().unwrap().down = None;
    assert!(!st.halts.loaded());
    assert!(api::halts::load(&st).await);
    assert!(st.halts.loaded());
    let h = st.halts.current();
    assert_eq!(
        h.get(Scope::Env(Env::Paper)).map(|x| x.actor),
        Some(Actor::Telegram)
    );
    assert!(h.get(Scope::Env(Env::Live)).is_none());
    assert_eq!(h.get(Scope::All).map(|x| x.reason.as_str()), Some("now"));

    // The database away at the start: nothing loads yet, and it is asked again.
    let (st2, b2) = setup();
    b2.0.lock().unwrap().down = Some(BackendError::Unavailable("gone".into()));
    assert!(!api::halts::load(&st2).await);
    assert!(!st2.halts.loaded());
}

#[tokio::test]
async fn telegram_can_halt_but_never_resume() {
    let (st, b) = setup();
    // The database refuses it as CK_Halt_TelegramHaltsOnly does; nothing in the service asks, but if it did:
    let w = api::backend::HaltWrite {
        scope: Scope::All,
        action: Action::Resume,
        actor: Actor::Telegram,
        reason: "no".into(),
        by: "@trader".into(),
        via: "telegram",
    };
    use api::backend::Backend;
    assert!(matches!(
        b.record_halt(&w).await,
        Err(BackendError::Failed(_))
    ));
    assert!(b.0.lock().unwrap().halts.is_empty());
    let saved = api::halts::halt(
        &st,
        Scope::All,
        Actor::Telegram,
        "/halt",
        "@trader",
        "telegram",
    )
    .await;
    assert!(saved);
    assert_eq!(b.0.lock().unwrap().halts.len(), 1);
}
