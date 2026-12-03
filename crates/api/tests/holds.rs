//! The hold panel on the API (Doc 5, 5.3): every environment has one; it lists the holds its trading day says are
//! raised that only you can clear and have no screen of their own; clearing one takes the PIN, a day that runs and
//! a hold that is raised, is audited where you did it, and reaches only that environment's day. The holds with a
//! screen of their own are refused and pointed there.
mod common;

use api::backend::BackendError;
use api::recon::{Ask, DeskState};
use axum::http::StatusCode;
use common::*;
use serde_json::{Value, json};

fn holding(holds: &[&str]) -> DeskState {
    DeskState {
        running: true,
        holds: holds.iter().map(|s| s.to_string()).collect(),
        ..DeskState::default()
    }
}

async fn post(app: &axum::Router, cookie: &str, env: &str, body: Value) -> Answer {
    let uri = format!("/api/v1/env/{env}/holds/clear");
    send(app, browser("POST", &uri, Some(cookie), &body.to_string())).await
}

async fn get(app: &axum::Router, cookie: &str, env: &str) -> Answer {
    let uri = format!("/api/v1/env/{env}/holds");
    send(app, browser("GET", &uri, Some(cookie), "")).await
}

#[tokio::test]
async fn each_environment_shows_its_own_days_holds() {
    let (st, _b) = setup();
    let app = app(&st);
    for (m, uri) in [
        ("GET", "/api/v1/env/virtual/holds"),
        ("POST", "/api/v1/env/virtual/holds/clear"),
    ] {
        assert!(
            send(&app, browser(m, uri, None, "{}"))
                .await
                .is(StatusCode::UNAUTHORIZED, "AUTH_REQUIRED"),
            "{m} {uri}"
        );
    }
    let cookie = signed_in(&app).await;
    for env in ["virtual", "paper", "live"] {
        let a = get(&app, &cookie, env).await;
        assert_eq!(a.status, StatusCode::OK, "{}", a.text);
        assert_eq!(a.json, json!({ "env": env, "running": false, "holds": [] }));
    }
    assert!(
        get(&app, &cookie, "demo")
            .await
            .is(StatusCode::BAD_REQUEST, "VALIDATION")
    );
    let _v = st.desks.simulated.listen();
    st.desks.simulated.publish(holding(&["DRAWDOWN"]));
    let _l = st.desks.live.listen();
    st.desks.live.publish(holding(&["ACTOR_FAULT"]));
    let a = get(&app, &cookie, "virtual").await;
    assert_eq!(
        a.json,
        json!({ "env": "virtual", "running": true, "holds": ["DRAWDOWN"] })
    );
    let a = get(&app, &cookie, "live").await;
    assert_eq!(a.json["holds"], json!(["ACTOR_FAULT"]));
    let a = get(&app, &cookie, "paper").await;
    assert_eq!(
        a.json,
        json!({ "env": "paper", "running": false, "holds": [] })
    );
}

#[tokio::test]
async fn clearing_a_hold_takes_the_pin_a_running_day_and_a_hold_that_is_raised() {
    let (st, b) = setup();
    let app = app(&st);
    let cookie = signed_in(&app).await;
    let clear = |hold: &str, pin: Option<&str>| json!({ "hold": hold, "pin": pin });

    // No day: refused, after the PIN.
    let a = post(&app, &cookie, "virtual", clear("DRAWDOWN", None)).await;
    assert!(a.is(StatusCode::FORBIDDEN, "PIN_REQUIRED"), "{}", a.text);
    let a = post(&app, &cookie, "virtual", clear("DRAWDOWN", Some(PIN))).await;
    assert!(a.is(StatusCode::CONFLICT, "VALIDATION"), "{}", a.text);
    assert!(
        a.text.contains("Virtual's trading day isn't running"),
        "{}",
        a.text
    );

    let mut virt = st.desks.simulated.listen();
    let mut paper = st.desks.paper.listen();
    st.desks.simulated.publish(holding(&["DRAWDOWN"]));
    st.desks.paper.publish(holding(&["STOP_UNCONFIRMED"]));

    // What has a screen of its own, or isn't a hold, is refused before the PIN is looked at.
    for (hold, says) in [
        ("RECON_MISMATCH", "reconciliation"),
        ("UNEXPECTED_ORDER", "reconciliation"),
        ("HALT", "halt bar"),
        ("LIVE_DISARMED", "armed"),
        ("DAILY_LOSS", "isn't cleared here"),
        ("drawdown", "isn't a hold"),
        ("", "isn't a hold"),
    ] {
        let a = post(&app, &cookie, "virtual", clear(hold, None)).await;
        assert!(
            a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
            "{hold}: {}",
            a.text
        );
        assert!(a.text.contains(says), "{hold}: {}", a.text);
    }
    let a = post(&app, &cookie, "virtual", clear("DRAWDOWN", Some("000000"))).await;
    assert!(a.is(StatusCode::FORBIDDEN, "PIN_INVALID"), "{}", a.text);
    // One the panel owns but that isn't raised in this environment.
    let a = post(&app, &cookie, "virtual", clear("ACTOR_FAULT", Some(PIN))).await;
    assert!(a.is(StatusCode::CONFLICT, "VALIDATION"), "{}", a.text);
    assert!(a.text.contains("isn't holding Virtual's bot"), "{}", a.text);
    let a = post(&app, &cookie, "paper", clear("DRAWDOWN", Some(PIN))).await;
    assert!(a.is(StatusCode::CONFLICT, "VALIDATION"), "{}", a.text);
    assert!(
        virt.try_recv().is_err() && paper.try_recv().is_err(),
        "nothing reached a day"
    );

    let a = post(&app, &cookie, "virtual", clear(" DRAWDOWN", Some(PIN))).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json["env"], "virtual");
    assert_eq!(
        virt.try_recv().unwrap(),
        Ask::ClearHold {
            trigger: "DRAWDOWN".into(),
            by: USER.into()
        }
    );
    assert!(paper.try_recv().is_err(), "only Virtual's day heard it");
    let a = post(&app, &cookie, "paper", clear("STOP_UNCONFIRMED", Some(PIN))).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(
        paper.try_recv().unwrap(),
        Ask::ClearHold {
            trigger: "STOP_UNCONFIRMED".into(),
            by: USER.into()
        }
    );
    assert!(virt.try_recv().is_err());

    // Each is audited here, once, as yours and in its environment; a refused one isn't.
    {
        let m = b.0.lock().unwrap();
        let ours: Vec<(Option<ops::health::Env>, Value)> = m
            .chain
            .iter()
            .filter(|r| r.event.action == "HOLD_CLEARED")
            .map(|r| {
                assert_eq!(r.event.actor, ops::audit::Actor::User);
                assert_eq!(r.event.entity_type.as_deref(), Some("Bot"));
                (
                    r.event.env,
                    serde_json::from_str(r.event.details_json.as_deref().unwrap()).unwrap(),
                )
            })
            .collect();
        assert_eq!(
            ours,
            vec![
                (
                    Some(ops::health::Env::Virtual),
                    json!({ "username": USER, "via": "dashboard", "hold": "DRAWDOWN" })
                ),
                (
                    Some(ops::health::Env::Paper),
                    json!({ "username": USER, "via": "dashboard", "hold": "STOP_UNCONFIRMED" })
                ),
            ]
        );
    }

    // With the database away it is refused whole: nothing is asked of the day.
    b.0.lock().unwrap().down = Some(BackendError::Unavailable("gone".into()));
    let a = post(&app, &cookie, "virtual", clear("DRAWDOWN", Some(PIN))).await;
    assert!(
        a.is(StatusCode::SERVICE_UNAVAILABLE, "DB_UNAVAILABLE"),
        "{}",
        a.text
    );
    assert!(virt.try_recv().is_err());
}
