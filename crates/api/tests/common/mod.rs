//! Shared by the API tests: a signed-up user in the in-memory backend, and requests with the headers a browser or
//! a command-line tool would send.
#![allow(dead_code)]

pub mod healthchecks;
pub mod market;
pub mod service;
pub mod telegram;

use api::backend::MemoryBackend;
use api::{Api, Config};
use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use http_body_util::BodyExt;
use ops::secrets::{Protector, Secret, SecretError, SecretStore};
use std::sync::{Arc, OnceLock};
use tower::ServiceExt;
use zeroize::Zeroizing;

pub const USER: &str = "ravni";
pub const PASSWORD: &str = "correct horse battery";
pub const PIN: &str = "482913";
pub const HOST: &str = "127.0.0.1:8740";
pub const ORIGIN: &str = "http://127.0.0.1:8740";
pub const LOGIN: &str = r#"{"username":"ravni","password":"correct horse battery"}"#;
/// A bot token and a ping URL shaped like the real ones, for these tests alone.
pub const TOKEN: &str = "123456789:AAH-d1zZ9x_EXAMPLE-only-for-tests_00";
pub const URL: &str = "https://hc-ping.com/5f1c7c2e-tests-only";

/// DPAPI's stand-in: the bytes turned round and flipped, so the file never holds a value as it was typed.
pub struct Scramble;

impl Protector for Scramble {
    fn protect(&self, plain: &[u8]) -> Result<Vec<u8>, SecretError> {
        Ok(plain.iter().rev().map(|b| b ^ 0x5a).collect())
    }
    fn unprotect(&self, blob: &[u8]) -> Result<Zeroizing<Vec<u8>>, SecretError> {
        Ok(Zeroizing::new(
            blob.iter().rev().map(|b| b ^ 0x5a).collect(),
        ))
    }
}

/// [`setup`] with a secrets file in a folder of its own, gone when the test ends.
pub fn with_vault() -> (Api<MemoryBackend>, MemoryBackend, tempfile::TempDir) {
    let (st, b) = setup();
    let dir = tempfile::tempdir().unwrap();
    let store = SecretStore::new(dir.path().join("secrets.dpapi"), Scramble);
    (st.with_vault(Arc::new(store)), b, dir)
}

/// Argon2id is slow on purpose, so the two hashes are made once per test binary.
pub fn hashes() -> &'static (String, String) {
    static H: OnceLock<(String, String)> = OnceLock::new();
    H.get_or_init(|| {
        (
            ops::passwords::hash(&Secret::new(PASSWORD.into())).unwrap(),
            ops::passwords::hash(&Secret::new(PIN.into())).unwrap(),
        )
    })
}

pub fn config() -> Config {
    Config {
        allowed_hosts: vec![HOST.into(), "localhost:8740".into()],
        ui_dir: None,
    }
}

pub fn setup() -> (Api<MemoryBackend>, MemoryBackend) {
    let (p, n) = hashes();
    let b = MemoryBackend::with_user(USER, p, n);
    (Api::new(b.clone(), config()), b)
}

pub fn app(st: &Api<MemoryBackend>) -> Router {
    api::router(st.clone(), true)
}

/// A request as a browser on the dashboard's own page sends it.
pub fn browser(method: &str, uri: &str, cookie: Option<&str>, body: &str) -> Request<Body> {
    req(
        method,
        uri,
        HOST,
        Some(ORIGIN),
        Some("same-origin"),
        cookie,
        body,
    )
}

pub fn req(
    method: &str,
    uri: &str,
    host: &str,
    origin: Option<&str>,
    site: Option<&str>,
    cookie: Option<&str>,
    body: &str,
) -> Request<Body> {
    let mut b = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, host);
    if !body.is_empty() {
        b = b.header(header::CONTENT_TYPE, "application/json");
    }
    if let Some(o) = origin {
        b = b.header(header::ORIGIN, o);
    }
    if let Some(s) = site {
        b = b.header("sec-fetch-site", s);
    }
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
    }
    b.body(Body::from(body.to_string())).unwrap()
}

pub struct Answer {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub json: serde_json::Value,
    pub text: String,
}

impl Answer {
    pub fn code(&self) -> &str {
        self.json.get("code").and_then(|c| c.as_str()).unwrap_or("")
    }
    pub fn is(&self, status: StatusCode, code: &str) -> bool {
        self.status == status && self.code() == code
    }
}

pub async fn send(app: &Router, r: Request<Body>) -> Answer {
    let resp = app.clone().oneshot(r).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8_lossy(&bytes).to_string();
    let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    Answer {
        status,
        headers,
        json,
        text,
    }
}

/// Signs in and returns the `tsid=...` pair to send back.
pub async fn signed_in(app: &Router) -> String {
    let a = send(app, browser("POST", "/api/v1/auth/login", None, LOGIN)).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    let set = a.headers.get(header::SET_COOKIE).unwrap().to_str().unwrap();
    set.split(';').next().unwrap().to_string()
}
