//! Doc 4, 4.2's pipeline, as the apicheck spike tested it, now against the API itself: the cookie, wrong passwords,
//! cross-site and foreign-Origin posts, DNS rebinding, a request without browser headers, unknown fields and
//! environments, the WebSocket's Origin check over a real socket, and the generated TypeScript. Then the parts the
//! spike left as recommendations: the headers, the body limit, and problem details for every refusal.

mod common;
use axum::http::{StatusCode, header};
use common::*;

#[tokio::test]
async fn login_sets_a_strict_httponly_cookie() {
    let (st, b) = setup();
    let a = send(
        &app(&st),
        browser("POST", "/api/v1/auth/login", None, LOGIN),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    let set = a.headers.get(header::SET_COOKIE).unwrap().to_str().unwrap();
    assert!(
        set.starts_with("tsid=")
            && set.contains("HttpOnly")
            && set.contains("SameSite=Strict")
            && set.contains("Path=/"),
        "{set}"
    );
    assert!(!set.contains("Secure"), "plain HTTP on loopback: {set}");
    let value = set.split(';').next().unwrap().trim_start_matches("tsid=");
    assert_eq!(value.len(), 64, "{value}");
    assert_eq!(a.json["username"], USER);
    assert_eq!(b.actions(), ["SIGN_IN"]);
}

#[tokio::test]
async fn wrong_password_and_wrong_username_are_refused_alike() {
    let (st, b) = setup();
    let app = app(&st);
    let a = send(
        &app,
        browser(
            "POST",
            "/api/v1/auth/login",
            None,
            r#"{"username":"ravni","password":"nope"}"#,
        ),
    )
    .await;
    assert!(a.is(StatusCode::UNAUTHORIZED, "LOGIN_FAILED"), "{}", a.text);
    assert!(a.headers.get(header::SET_COOKIE).is_none());
    let a = send(
        &app,
        browser(
            "POST",
            "/api/v1/auth/login",
            None,
            r#"{"username":"someone","password":"correct horse battery"}"#,
        ),
    )
    .await;
    assert!(a.is(StatusCode::UNAUTHORIZED, "LOGIN_FAILED"), "{}", a.text);
    assert_eq!(
        b.audit(),
        [
            ("SIGN_IN_FAILED".to_string(), Some(USER.to_string())),
            ("SIGN_IN_FAILED".to_string(), None)
        ],
        "a wrong username keeps nothing of what was typed"
    );
}

#[tokio::test]
async fn cross_site_post_is_refused_by_the_csrf_layer() {
    let (st, _) = setup();
    let a = send(
        &app(&st),
        req(
            "POST",
            "/api/v1/auth/login",
            HOST,
            Some("https://evil.example"),
            Some("cross-site"),
            None,
            LOGIN,
        ),
    )
    .await;
    assert_eq!(a.status, StatusCode::FORBIDDEN);
    assert_eq!(st.sessions.count(), 0);
}

#[tokio::test]
async fn foreign_origin_without_fetch_metadata_is_refused() {
    let (st, _) = setup();
    let a = send(
        &app(&st),
        req(
            "POST",
            "/api/v1/auth/login",
            HOST,
            Some("https://evil.example"),
            None,
            None,
            LOGIN,
        ),
    )
    .await;
    assert_eq!(a.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn dns_rebinding_passes_csrf_but_not_the_host_allowlist() {
    // The attacker's page at http://evil.example:8740 now resolves to 127.0.0.1: to the browser it is same-origin.
    let (st, _) = setup();
    let rebound = || {
        req(
            "POST",
            "/api/v1/auth/login",
            "evil.example:8740",
            Some("http://evil.example:8740"),
            Some("same-origin"),
            None,
            LOGIN,
        )
    };
    let without = send(&api::router(st.clone(), false), rebound()).await;
    assert_eq!(
        without.status,
        StatusCode::OK,
        "the CSRF layer alone lets a rebound page through"
    );
    let with = send(&app(&st), rebound()).await;
    assert!(
        with.is(StatusCode::MISDIRECTED_REQUEST, "HOST_REJECTED"),
        "{}",
        with.text
    );
    // The files and the health check are behind it too.
    for path in ["/", "/api/v1/health"] {
        let a = send(
            &app(&st),
            req("GET", path, "evil.example:8740", None, None, None, ""),
        )
        .await;
        assert!(
            a.is(StatusCode::MISDIRECTED_REQUEST, "HOST_REJECTED"),
            "{path}"
        );
    }
    let a = send(
        &app(&st),
        req(
            "GET",
            "/api/v1/health",
            "127.0.0.1:8741",
            None,
            None,
            None,
            "",
        ),
    )
    .await;
    assert!(
        a.is(StatusCode::MISDIRECTED_REQUEST, "HOST_REJECTED"),
        "another port"
    );
}

#[tokio::test]
async fn cli_request_without_browser_headers_still_needs_a_session() {
    let (st, _) = setup();
    let app = app(&st);
    for (m, p, body) in [
        ("GET", "/api/v1/auth/me", ""),
        (
            "POST",
            "/api/v1/auth/pin",
            r#"{"newPin":"135792","pin":"482913"}"#,
        ),
        ("GET", "/api/v1/env/paper/accounts", ""),
        ("GET", "/api/v1/ws", ""),
    ] {
        let a = send(&app, req(m, p, HOST, None, None, None, body)).await;
        assert!(
            a.is(StatusCode::UNAUTHORIZED, "AUTH_REQUIRED"),
            "{m} {p}: {}",
            a.text
        );
    }
    let a = send(
        &app,
        req(
            "GET",
            "/api/v1/auth/me",
            HOST,
            None,
            None,
            Some("tsid=0123456789abcdef"),
            "",
        ),
    )
    .await;
    assert!(
        a.is(StatusCode::UNAUTHORIZED, "AUTH_REQUIRED"),
        "a made-up cookie"
    );
}

#[tokio::test]
async fn health_needs_no_login_and_says_only_up() {
    let (st, _) = setup();
    let a = send(
        &app(&st),
        req("GET", "/api/v1/health", HOST, None, None, None, ""),
    )
    .await;
    assert_eq!(
        (a.status, a.json.clone()),
        (StatusCode::OK, serde_json::json!({ "status": "up" }))
    );
}

#[tokio::test]
async fn unknown_fields_and_unknown_environments_are_rejected() {
    let (st, _) = setup();
    let app = app(&st);
    let c = signed_in(&app).await;
    let a = send(
        &app,
        browser(
            "POST",
            "/api/v1/auth/pin",
            Some(&c),
            r#"{"newPin":"135792","pin":"482913","bypass":true}"#,
        ),
    )
    .await;
    assert!(
        a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
        "{}",
        a.text
    );
    assert!(
        a.json["detail"].as_str().unwrap().contains("bypass"),
        "{}",
        a.text
    );
    for env in ["demo", "LIVE", "Paper", "virtual2", "%20paper"] {
        let a = send(
            &app,
            browser("GET", &format!("/api/v1/env/{env}/accounts"), Some(&c), ""),
        )
        .await;
        assert!(
            a.is(StatusCode::BAD_REQUEST, "VALIDATION"),
            "{env}: {}",
            a.text
        );
    }
}

#[tokio::test]
async fn bodies_are_json_only_and_at_most_64_kb() {
    let (st, _) = setup();
    let app = app(&st);
    let mut r = browser(
        "POST",
        "/api/v1/auth/login",
        None,
        "username=ravni&password=x",
    );
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        "application/x-www-form-urlencoded".parse().unwrap(),
    );
    let a = send(&app, r).await;
    assert!(
        a.is(StatusCode::UNSUPPORTED_MEDIA_TYPE, "VALIDATION"),
        "{}",
        a.text
    );
    let a = send(
        &app,
        browser("POST", "/api/v1/auth/login", None, "{not json"),
    )
    .await;
    assert!(a.is(StatusCode::BAD_REQUEST, "VALIDATION"), "{}", a.text);
    let big = format!(
        r#"{{"username":"ravni","password":"{}"}}"#,
        "x".repeat(64 * 1024)
    );
    let a = send(&app, browser("POST", "/api/v1/auth/login", None, &big)).await;
    assert_eq!(a.status, StatusCode::PAYLOAD_TOO_LARGE, "{}", a.text);
}

#[tokio::test]
async fn every_answer_carries_the_security_headers_and_api_answers_are_not_cached() {
    let (st, _) = setup();
    let app = app(&st);
    for (host, path, status) in [
        (HOST, "/api/v1/health", StatusCode::OK),
        (HOST, "/api/v1/auth/me", StatusCode::UNAUTHORIZED),
        (
            "evil.example",
            "/api/v1/health",
            StatusCode::MISDIRECTED_REQUEST,
        ),
        (HOST, "/", StatusCode::NOT_FOUND),
    ] {
        let a = send(&app, req("GET", path, host, None, None, None, "")).await;
        assert_eq!(a.status, status, "{path}");
        let h = |n: header::HeaderName| a.headers.get(n).map(|v| v.to_str().unwrap().to_string());
        assert_eq!(
            h(header::CONTENT_SECURITY_POLICY).as_deref(),
            Some("default-src 'self'; frame-ancestors 'none'"),
            "{path}"
        );
        assert_eq!(
            h(header::X_CONTENT_TYPE_OPTIONS).as_deref(),
            Some("nosniff")
        );
        assert_eq!(h(header::REFERRER_POLICY).as_deref(), Some("no-referrer"));
        assert!(
            h(header::ACCESS_CONTROL_ALLOW_ORIGIN).is_none(),
            "no CORS headers"
        );
        if path.starts_with("/api") && host == HOST {
            assert_eq!(
                h(header::CACHE_CONTROL).as_deref(),
                Some("no-store"),
                "{path}"
            );
        }
    }
}

#[tokio::test]
async fn refusals_are_problem_details() {
    let (st, _) = setup();
    let app = app(&st);
    let a = send(
        &app,
        req("GET", "/api/v1/auth/me", HOST, None, None, None, ""),
    )
    .await;
    assert_eq!(
        a.headers.get(header::CONTENT_TYPE).unwrap(),
        "application/problem+json"
    );
    assert_eq!(
        a.json,
        serde_json::json!({ "type": "about:blank", "title": "Sign in first", "status": 401, "code": "AUTH_REQUIRED", "detail": null })
    );
    let a = send(&app, req("GET", "/api/v1/nope", HOST, None, None, None, "")).await;
    assert!(a.is(StatusCode::NOT_FOUND, "NOT_FOUND"), "{}", a.text);
}

#[tokio::test]
async fn the_database_being_away_is_a_503_with_retry_after() {
    let (st, b) = setup();
    b.0.lock().unwrap().down = Some(api::backend::BackendError::Unavailable(
        "connection refused".into(),
    ));
    let a = send(
        &app(&st),
        browser("POST", "/api/v1/auth/login", None, LOGIN),
    )
    .await;
    assert!(
        a.is(StatusCode::SERVICE_UNAVAILABLE, "DB_UNAVAILABLE"),
        "{}",
        a.text
    );
    assert_eq!(a.headers.get(header::RETRY_AFTER).unwrap(), "5");
    b.0.lock().unwrap().down = Some(api::backend::BackendError::Failed("error 547".into()));
    let a = send(
        &app(&st),
        browser("POST", "/api/v1/auth/login", None, LOGIN),
    )
    .await;
    assert!(
        a.is(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL"),
        "{}",
        a.text
    );
    assert!(
        a.json["detail"]
            .as_str()
            .unwrap()
            .starts_with("Request id "),
        "{}",
        a.text
    );
    // "error 547", not "547": the random request id in the answer can hold those three digits.
    assert!(!a.text.contains("error 547"), "the cause stays in the log");
}

#[tokio::test]
async fn too_many_requests_are_refused_with_retry_after() {
    let (st, _) = setup();
    let app = app(&st);
    let mut statuses = Vec::new();
    for _ in 0..60 {
        statuses.push(
            send(
                &app,
                req("GET", "/api/v1/health", HOST, None, None, None, ""),
            )
            .await
            .status,
        );
    }
    let ok = statuses.iter().filter(|s| **s == StatusCode::OK).count();
    assert!(
        (50..=52).contains(&ok),
        "a burst of 50, plus the refill while the test ran: {ok}"
    );
    let a = send(
        &app,
        req("GET", "/api/v1/health", HOST, None, None, None, ""),
    )
    .await;
    assert!(
        a.is(StatusCode::TOO_MANY_REQUESTS, "RATE_LIMITED"),
        "{}",
        a.text
    );
    assert_eq!(a.headers.get(header::RETRY_AFTER).unwrap(), "1");
}

#[tokio::test]
async fn websocket_checks_origin_over_a_real_socket() {
    use futures_util::StreamExt;
    use tokio_tungstenite::tungstenite::{client::IntoClientRequest, http::HeaderValue};
    let (st, _) = setup();
    let c = signed_in(&app(&st)).await;
    // Listen on an ephemeral port but present the production Host and Origin, as a browser on 8740 would.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(axum::serve(listener, app(&st)).into_future());
    let mk = |origin: Option<&str>, cookie: &str| {
        let mut r = format!("ws://{addr}/api/v1/ws")
            .into_client_request()
            .unwrap();
        r.headers_mut()
            .insert("host", HeaderValue::from_static(HOST));
        if let Some(o) = origin {
            r.headers_mut()
                .insert("origin", HeaderValue::from_str(o).unwrap());
        }
        r.headers_mut()
            .insert("cookie", HeaderValue::from_str(cookie).unwrap());
        r
    };
    for (origin, cookie, status) in [
        (Some("https://evil.example"), c.as_str(), 403),
        (Some("http://127.0.0.1:8741"), c.as_str(), 403),
        (None, c.as_str(), 403),
        (Some(ORIGIN), "tsid=nope", 401),
    ] {
        match tokio_tungstenite::connect_async(mk(origin, cookie)).await {
            Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => {
                assert_eq!(resp.status(), status, "{origin:?}")
            }
            other => panic!("expected {status} for {origin:?}, got {other:?}"),
        }
    }
    let (mut ws, resp) = tokio_tungstenite::connect_async(mk(Some(ORIGIN), &c))
        .await
        .expect("same-origin upgrade");
    assert_eq!(resp.status(), 101);
    let first: serde_json::Value =
        serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
    assert_eq!(
        (
            first["type"].as_str(),
            first["seq"].as_u64(),
            first["env"].is_null()
        ),
        (Some("hello"), Some(0), true),
        "{first}"
    );
    assert!(
        first["data"]["serverTime"].as_str().unwrap().ends_with('Z'),
        "{first}"
    );
}

#[test]
fn typescript_types_are_generated_from_the_rust_types() {
    use ts_rs::TS;
    let cfg = ts_rs::Config::default();
    let decl = api::types::ChangePin::decl(&cfg);
    assert!(
        decl.contains("newPin: string") && decl.contains("pin?: string"),
        "{decl}"
    );
    let env = api::types::Env::decl(&cfg);
    assert!(env.contains("\"virtual\" | \"paper\" | \"live\""), "{env}");
    let order = api::types::Order::decl(&cfg);
    assert!(
        order.contains("qty: string") && order.contains("limitPrice: string | null"),
        "decimals travel as strings: {order}"
    );
}
