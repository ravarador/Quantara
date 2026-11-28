//! Sign-in, sessions and the PIN (Doc 4, 4.2 and 4.3; Doc 10, 10.2): the sign-in limit, 12-hour and 2-hour-idle
//! sessions, sign-out, the PIN step-up with its lockout, password and PIN changes, and every session ending after
//! `tradingctl user reset`.

mod common;
use axum::http::{StatusCode, header};
use common::*;
use std::time::Duration;

const WRONG: &str = r#"{"username":"ravni","password":"not the password"}"#;

fn pin_change(new_pin: &str, pin: Option<&str>) -> String {
    match pin {
        Some(p) => format!(r#"{{"newPin":"{new_pin}","pin":"{p}"}}"#),
        None => format!(r#"{{"newPin":"{new_pin}"}}"#),
    }
}

#[tokio::test(start_paused = true)]
async fn five_wrong_sign_ins_in_a_minute_slow_sign_ins_down_even_for_the_right_password() {
    let (st, b) = setup();
    let app = app(&st);
    for _ in 0..5 {
        let a = send(&app, browser("POST", "/api/v1/auth/login", None, WRONG)).await;
        assert!(a.is(StatusCode::UNAUTHORIZED, "LOGIN_FAILED"), "{}", a.text);
    }
    let a = send(&app, browser("POST", "/api/v1/auth/login", None, LOGIN)).await;
    assert!(
        a.is(StatusCode::TOO_MANY_REQUESTS, "RATE_LIMITED"),
        "{}",
        a.text
    );
    assert_eq!(a.headers.get(header::RETRY_AFTER).unwrap(), "60");
    assert_eq!(st.sessions.count(), 0);
    let actions = b.actions();
    assert_eq!(actions.iter().filter(|a| *a == "SIGN_IN_FAILED").count(), 5);
    assert_eq!(
        actions.last().map(String::as_str),
        Some("SIGN_IN_SLOWED"),
        "{actions:?}"
    );

    tokio::time::advance(Duration::from_secs(59)).await;
    let a = send(&app, browser("POST", "/api/v1/auth/login", None, LOGIN)).await;
    assert_eq!(a.status, StatusCode::TOO_MANY_REQUESTS);
    tokio::time::advance(Duration::from_secs(1)).await;
    let a = send(&app, browser("POST", "/api/v1/auth/login", None, LOGIN)).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
}

#[tokio::test(start_paused = true)]
async fn a_session_ends_after_12_hours_or_2_idle_hours() {
    let (st, _) = setup();
    let app = app(&st);
    let c = signed_in(&app).await;
    let me = || browser("GET", "/api/v1/auth/me", Some(&c), "");
    for _ in 0..11 {
        tokio::time::advance(Duration::from_secs(3600)).await;
        assert_eq!(send(&app, me()).await.status, StatusCode::OK);
    }
    tokio::time::advance(Duration::from_secs(3600)).await;
    assert!(
        send(&app, me())
            .await
            .is(StatusCode::UNAUTHORIZED, "AUTH_REQUIRED"),
        "12 hours"
    );

    let c = signed_in(&app).await;
    tokio::time::advance(Duration::from_secs(2 * 3600)).await;
    let a = send(&app, browser("GET", "/api/v1/auth/me", Some(&c), "")).await;
    assert!(
        a.is(StatusCode::UNAUTHORIZED, "AUTH_REQUIRED"),
        "2 idle hours"
    );
}

#[tokio::test]
async fn signing_out_ends_the_session_and_clears_the_cookie() {
    let (st, _) = setup();
    let app = app(&st);
    let c = signed_in(&app).await;
    let other = signed_in(&app).await;
    let a = send(&app, browser("POST", "/api/v1/auth/logout", Some(&c), "")).await;
    assert_eq!(a.status, StatusCode::NO_CONTENT);
    let set = a.headers.get(header::SET_COOKIE).unwrap().to_str().unwrap();
    assert!(
        set.starts_with("tsid=;") && set.contains("Max-Age=0"),
        "{set}"
    );
    assert!(
        send(&app, browser("GET", "/api/v1/auth/me", Some(&c), ""))
            .await
            .is(StatusCode::UNAUTHORIZED, "AUTH_REQUIRED")
    );
    let a = send(&app, browser("GET", "/api/v1/auth/me", Some(&other), "")).await;
    assert_eq!(
        (a.status, a.json["username"].as_str()),
        (StatusCode::OK, Some(USER)),
        "the other session stays"
    );
    assert_eq!(a.json["pinLockedUntilUtc"], serde_json::Value::Null);
}

#[tokio::test]
async fn a_pin_action_needs_the_right_pin() {
    let (st, b) = setup();
    let app = app(&st);
    let c = signed_in(&app).await;
    let send_pin = |pin: Option<&str>| {
        browser(
            "POST",
            "/api/v1/auth/pin",
            Some(&c),
            &pin_change("135792", pin),
        )
    };
    assert!(
        send(&app, send_pin(None))
            .await
            .is(StatusCode::FORBIDDEN, "PIN_REQUIRED")
    );
    assert!(
        send(&app, send_pin(Some("000000")))
            .await
            .is(StatusCode::FORBIDDEN, "PIN_INVALID")
    );
    let a = send(&app, send_pin(Some(PIN))).await;
    assert_eq!(a.status, StatusCode::NO_CONTENT, "{}", a.text);
    assert_eq!(b.actions(), ["SIGN_IN", "PIN_WRONG", "PIN_CHANGED"]);
    // The old PIN no longer works, and the new one does.
    assert!(
        send(
            &app,
            browser(
                "POST",
                "/api/v1/auth/pin",
                Some(&c),
                &pin_change("246813", Some(PIN))
            )
        )
        .await
        .is(StatusCode::FORBIDDEN, "PIN_INVALID")
    );
    let a = send(
        &app,
        browser(
            "POST",
            "/api/v1/auth/pin",
            Some(&c),
            &pin_change("246813", Some("135792")),
        ),
    )
    .await;
    assert_eq!(a.status, StatusCode::NO_CONTENT, "{}", a.text);
}

#[tokio::test]
async fn five_wrong_pins_lock_pin_actions_for_15_minutes() {
    let (st, b) = setup();
    let t0 = chrono::Utc::now();
    b.0.lock().unwrap().now = Some(t0);
    let app = app(&st);
    let c = signed_in(&app).await;
    let wrong = || {
        browser(
            "POST",
            "/api/v1/auth/pin",
            Some(&c),
            &pin_change("135792", Some("111111")),
        )
    };
    let right = || {
        browser(
            "POST",
            "/api/v1/auth/pin",
            Some(&c),
            &pin_change("135792", Some(PIN)),
        )
    };
    for _ in 0..4 {
        assert!(
            send(&app, wrong())
                .await
                .is(StatusCode::FORBIDDEN, "PIN_INVALID")
        );
    }
    let a = send(&app, wrong()).await;
    assert!(
        a.is(StatusCode::LOCKED, "PIN_LOCKED"),
        "the fifth starts the lockout: {}",
        a.text
    );
    let until = t0 + chrono::Duration::minutes(15);
    assert_eq!(
        b.0.lock().unwrap().user.as_ref().unwrap().pin_locked_until,
        Some(until)
    );
    let me = send(&app, browser("GET", "/api/v1/auth/me", Some(&c), "")).await;
    assert_eq!(
        me.json["pinLockedUntilUtc"]
            .as_str()
            .unwrap()
            .parse::<chrono::DateTime<chrono::Utc>>()
            .unwrap(),
        until
    );

    // Locked: even the right PIN is refused, and isn't counted.
    let a = send(&app, right()).await;
    assert!(a.is(StatusCode::LOCKED, "PIN_LOCKED"), "{}", a.text);
    assert!(a.headers.get(header::RETRY_AFTER).is_some());
    let actions = b.actions();
    assert_eq!(
        actions.iter().filter(|a| *a == "PIN_WRONG").count(),
        5,
        "{actions:?}"
    );
    assert_eq!(
        actions.last().map(String::as_str),
        Some("PIN_LOCKED"),
        "{actions:?}"
    );

    b.0.lock().unwrap().now = Some(until - chrono::Duration::seconds(1));
    assert!(
        send(&app, right())
            .await
            .is(StatusCode::LOCKED, "PIN_LOCKED"),
        "a second before it ends"
    );
    b.0.lock().unwrap().now = Some(until);
    let a = send(&app, right()).await;
    assert_eq!(a.status, StatusCode::NO_CONTENT, "{}", a.text);
}

#[tokio::test]
async fn a_password_change_needs_the_right_pin() {
    let (st, b) = setup();
    let app = app(&st);
    let c = signed_in(&app).await;
    let change = |pin: &str| {
        let body = match pin {
            "" => r#"{"newPassword":"a much longer passphrase"}"#.to_string(),
            p => format!(r#"{{"newPassword":"a much longer passphrase","pin":"{p}"}}"#),
        };
        browser("POST", "/api/v1/auth/password", Some(&c), &body)
    };
    assert!(
        send(&app, change(""))
            .await
            .is(StatusCode::FORBIDDEN, "PIN_REQUIRED")
    );
    assert!(
        send(&app, change("111111"))
            .await
            .is(StatusCode::FORBIDDEN, "PIN_INVALID")
    );
    assert_eq!(b.actions(), ["SIGN_IN", "PIN_WRONG"], "nothing changed");
    assert_eq!(
        send(&app, browser("POST", "/api/v1/auth/login", None, LOGIN))
            .await
            .status,
        StatusCode::OK,
        "the old password still works"
    );
}

#[tokio::test]
async fn a_right_pin_for_any_action_starts_the_count_again() {
    // The password change doesn't touch the PIN's count itself, so only the right PIN can have cleared it.
    let (st, b) = setup();
    let app = app(&st);
    let c = signed_in(&app).await;
    let wrong = || {
        browser(
            "POST",
            "/api/v1/auth/pin",
            Some(&c),
            &pin_change("135792", Some("111111")),
        )
    };
    for _ in 0..4 {
        assert_eq!(send(&app, wrong()).await.code(), "PIN_INVALID");
    }
    let body = r#"{"newPassword":"a much longer passphrase","pin":"482913"}"#;
    assert_eq!(
        send(
            &app,
            browser("POST", "/api/v1/auth/password", Some(&c), body)
        )
        .await
        .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(b.0.lock().unwrap().user.as_ref().unwrap().failed_pins, 0);
    for _ in 0..4 {
        assert_eq!(
            send(&app, wrong()).await.code(),
            "PIN_INVALID",
            "four more before a lockout"
        );
    }
}

#[tokio::test]
async fn a_right_pin_starts_the_count_again() {
    let (st, b) = setup();
    let app = app(&st);
    let c = signed_in(&app).await;
    let wrong = || {
        browser(
            "POST",
            "/api/v1/auth/pin",
            Some(&c),
            &pin_change("135792", Some("111111")),
        )
    };
    for _ in 0..4 {
        assert_eq!(send(&app, wrong()).await.code(), "PIN_INVALID");
    }
    let a = send(
        &app,
        browser(
            "POST",
            "/api/v1/auth/pin",
            Some(&c),
            &pin_change("135792", Some(PIN)),
        ),
    )
    .await;
    assert_eq!(a.status, StatusCode::NO_CONTENT);
    for _ in 0..4 {
        assert_eq!(
            send(&app, wrong()).await.code(),
            "PIN_INVALID",
            "four more before a lockout"
        );
    }
    assert!(
        b.0.lock()
            .unwrap()
            .user
            .as_ref()
            .unwrap()
            .pin_locked_until
            .is_none()
    );
}

#[tokio::test]
async fn new_passwords_and_pins_follow_the_rules() {
    let (st, _) = setup();
    let app = app(&st);
    let c = signed_in(&app).await;
    for (path, body, needle) in [
        (
            "/api/v1/auth/password",
            r#"{"newPassword":"short","pin":"482913"}"#.to_string(),
            "at least 12",
        ),
        (
            "/api/v1/auth/password",
            r#"{"newPassword":"482913","pin":"482913"}"#.to_string(),
            "at least 12",
        ),
        (
            "/api/v1/auth/pin",
            pin_change("12ab56", Some(PIN)),
            "digits",
        ),
        ("/api/v1/auth/pin", pin_change("12345", Some(PIN)), "6"),
    ] {
        let a = send(&app, browser("POST", path, Some(&c), &body)).await;
        assert!(
            a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
            "{body}: {}",
            a.text
        );
        assert!(
            a.json["detail"].as_str().unwrap().contains(needle),
            "{body}: {}",
            a.text
        );
        assert!(!a.text.contains(PIN), "a refusal never shows a value");
    }
}

#[tokio::test]
async fn a_new_password_ends_every_other_session() {
    let (st, b) = setup();
    let app = app(&st);
    let (c, other) = (signed_in(&app).await, signed_in(&app).await);
    let body = r#"{"newPassword":"a much longer passphrase","pin":"482913"}"#;
    let a = send(
        &app,
        browser("POST", "/api/v1/auth/password", Some(&c), body),
    )
    .await;
    assert_eq!(a.status, StatusCode::NO_CONTENT, "{}", a.text);
    assert_eq!(
        send(&app, browser("GET", "/api/v1/auth/me", Some(&c), ""))
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        send(&app, browser("GET", "/api/v1/auth/me", Some(&other), ""))
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        b.actions().last().map(String::as_str),
        Some("PASSWORD_CHANGED")
    );
    assert_eq!(
        send(&app, browser("POST", "/api/v1/auth/login", None, LOGIN))
            .await
            .code(),
        "LOGIN_FAILED"
    );
    let a = send(
        &app,
        browser(
            "POST",
            "/api/v1/auth/login",
            None,
            r#"{"username":"ravni","password":"a much longer passphrase"}"#,
        ),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK);
}

#[tokio::test]
async fn tradingctl_user_reset_ends_every_session_and_open_websocket() {
    use futures_util::StreamExt;
    use tokio_tungstenite::tungstenite::{
        client::IntoClientRequest, http::HeaderValue, protocol::frame::coding::CloseCode,
    };
    let (st, b) = setup();
    let app = app(&st);
    let (c1, c2) = (signed_in(&app).await, signed_in(&app).await);
    tokio::spawn(api::watch_resets(st.clone(), Duration::from_millis(20)));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(axum::serve(listener, app.clone()).into_future());
    let mut r = format!("ws://{addr}/api/v1/ws")
        .into_client_request()
        .unwrap();
    r.headers_mut()
        .insert("host", HeaderValue::from_static(HOST));
    r.headers_mut()
        .insert("origin", HeaderValue::from_static(ORIGIN));
    r.headers_mut()
        .insert("cookie", HeaderValue::from_str(&c1).unwrap());
    let (mut ws, _) = tokio_tungstenite::connect_async(r).await.unwrap();
    let hello = ws.next().await.unwrap().unwrap();
    assert!(hello.to_text().unwrap().contains("\"hello\""));

    // A few polls with nothing new end nothing.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(st.sessions.count(), 2);
    let (p, n) = hashes();
    b.reset_user(p, n);
    let closed = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .expect("the socket closes");
    match closed {
        Some(Ok(tokio_tungstenite::tungstenite::Message::Close(Some(f)))) => {
            assert_eq!(f.code, CloseCode::Policy)
        }
        other => panic!("expected a 1008 close, got {other:?}"),
    }
    for c in [&c1, &c2] {
        assert!(
            send(&app, browser("GET", "/api/v1/auth/me", Some(c), ""))
                .await
                .is(StatusCode::UNAUTHORIZED, "AUTH_REQUIRED")
        );
    }
    assert_eq!(
        send(&app, browser("POST", "/api/v1/auth/login", None, LOGIN))
            .await
            .status,
        StatusCode::OK,
        "sign in again"
    );
}

#[tokio::test]
async fn the_pin_and_the_password_must_differ() {
    let (st, _) = setup();
    let app = app(&st);
    let c = signed_in(&app).await;
    // A 12-digit password is allowed, so a PIN could match it.
    let a = send(
        &app,
        browser(
            "POST",
            "/api/v1/auth/password",
            Some(&c),
            r#"{"newPassword":"123456789012","pin":"482913"}"#,
        ),
    )
    .await;
    assert_eq!(a.status, StatusCode::NO_CONTENT, "{}", a.text);
    let a = send(
        &app,
        browser(
            "POST",
            "/api/v1/auth/pin",
            Some(&c),
            &pin_change("123456789012", Some(PIN)),
        ),
    )
    .await;
    assert!(
        a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
        "{}",
        a.text
    );
    assert!(
        a.json["detail"].as_str().unwrap().contains("different"),
        "{}",
        a.text
    );
    let a = send(
        &app,
        browser(
            "POST",
            "/api/v1/auth/pin",
            Some(&c),
            &pin_change("210987654321", Some(PIN)),
        ),
    )
    .await;
    assert_eq!(a.status, StatusCode::NO_CONTENT, "{}", a.text);
    let a = send(
        &app,
        browser(
            "POST",
            "/api/v1/auth/password",
            Some(&c),
            r#"{"newPassword":"210987654321","pin":"210987654321"}"#,
        ),
    )
    .await;
    assert!(
        a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
        "{}",
        a.text
    );
    assert!(
        a.json["detail"].as_str().unwrap().contains("different"),
        "{}",
        a.text
    );
}
