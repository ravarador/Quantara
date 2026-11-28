//! Doc 14, 14.6: tradingd serves the built dashboard from the `ui` folder next to tradingd.exe, with the API under
//! /api. The page and its assets are served with the right types, client-side routes get the page, an unknown API
//! route is a 404 (never the page), files outside the folder can't be reached, and writes are refused. The spike's
//! test, now against the API's own router behind the whole pipeline.

mod common;
use api::Config;
use axum::http::StatusCode;
use common::*;

#[tokio::test]
async fn the_dashboard_is_served_from_the_ui_folder() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("secret.txt"), "SECRET").unwrap();
    let ui = root.path().join("ui");
    std::fs::create_dir_all(ui.join("assets")).unwrap();
    std::fs::write(ui.join("index.html"), "<!doctype html><title>PAGE</title>").unwrap();
    std::fs::write(ui.join("assets/app-1a2b3c.js"), "console.log('APP')").unwrap();
    let (p, n) = hashes();
    let st = api::Api::new(
        api::MemoryBackend::with_user(USER, p, n),
        Config {
            ui_dir: Some(ui.clone()),
            ..config()
        },
    );
    let app = api::router(st, true);
    let get = |path: &str| req("GET", path, HOST, None, None, None, "");
    let ctype = |a: &Answer| {
        a.headers
            .get("content-type")
            .map(|v| v.to_str().unwrap().to_string())
            .unwrap_or_default()
    };

    let a = send(&app, get("/")).await;
    assert_eq!(
        (a.status, a.text.contains("PAGE")),
        (StatusCode::OK, true),
        "/ serves index.html"
    );
    assert!(ctype(&a).starts_with("text/html"), "{}", ctype(&a));

    let a = send(&app, get("/assets/app-1a2b3c.js")).await;
    assert_eq!((a.status, a.text.contains("APP")), (StatusCode::OK, true));
    assert!(ctype(&a).contains("javascript"), "{}", ctype(&a));

    let a = send(&app, get("/journal/2026-11-26")).await;
    assert_eq!(
        (a.status, a.text.contains("PAGE")),
        (StatusCode::OK, true),
        "a client-side route gets the page"
    );

    let a = send(&app, get("/api/v1/health")).await;
    assert_eq!(
        (a.status, a.json["status"].as_str()),
        (StatusCode::OK, Some("up"))
    );
    for path in ["/api/nope", "/api/v1/journal/2026-11-26", "/api/", "/api"] {
        let a = send(&app, get(path)).await;
        assert!(
            a.is(StatusCode::NOT_FOUND, "NOT_FOUND"),
            "an unknown API route is not the page: {path} {}",
            a.text
        );
        assert!(!a.text.contains("PAGE"));
    }

    // A path that tries to leave the folder never reaches a file: it gets the page, like any unknown path.
    for p in [
        "/secret.txt",
        "/../secret.txt",
        "/%2e%2e/secret.txt",
        "/assets/..%2f..%2fsecret.txt",
        "/%2fetc%2fpasswd",
    ] {
        let a = send(&app, get(p)).await;
        assert!(
            !a.text.contains("SECRET") && !a.text.contains("root:"),
            "{p} leaked a file outside ui"
        );
        assert_eq!(
            (a.status, a.text.contains("PAGE")),
            (StatusCode::OK, true),
            "{p}"
        );
    }

    let a = send(
        &app,
        req("POST", "/assets/app-1a2b3c.js", HOST, None, None, None, ""),
    )
    .await;
    assert_eq!(
        a.status,
        StatusCode::METHOD_NOT_ALLOWED,
        "files are read-only: {}",
        a.text
    );
}

#[tokio::test]
async fn without_a_ui_folder_every_page_is_a_plain_404() {
    let (st, _) = setup();
    let a = send(
        &app(&st),
        req("GET", "/journal", HOST, None, None, None, ""),
    )
    .await;
    assert_eq!(a.status, StatusCode::NOT_FOUND);
    assert!(a.text.contains("ui folder"), "{}", a.text);
}
