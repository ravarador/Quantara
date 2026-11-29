//! The service with its alert and Telegram loops running against [`FakeTelegram`], for the Telegram tests.
#![allow(dead_code)]

use super::telegram::FakeTelegram;
use super::*;
use api::Api;
use api::alerts;
use api::backend::{MemoryBackend, TelegramChat};
use api::telegram::{self, Telegram};
use axum::Router;
use axum::http::StatusCode;
use ops::secrets::Secret;
use serde_json::{Value, json};
use std::time::Duration;

pub const ME: i64 = 4242;
pub const SOMEONE: i64 = 777;
pub const GROUP: i64 = -100_123;

pub struct Service {
    pub st: Api<MemoryBackend>,
    pub b: MemoryBackend,
    pub tg: FakeTelegram,
    pub app: Router,
    /// The secrets file's folder, kept while the test runs.
    pub dir: tempfile::TempDir,
}

/// The service with its alert and Telegram loops running against a fake Telegram, and the token stored if `token`.
pub async fn service(token: bool, chat: bool) -> Service {
    let tg = FakeTelegram::start(TOKEN).await;
    let (st, b, dir) = with_vault();
    if token {
        let v = st.vault.clone().unwrap();
        v.set(
            telegram::TOKEN,
            &Secret::new(TOKEN.into()),
            "2026-11-29T12:00:00Z",
        )
        .unwrap();
    }
    if chat {
        b.0.lock().unwrap().telegram_chat = Some(TelegramChat {
            chat_id: ME,
            name: "@trader".into(),
            connected_utc: chrono::Utc::now(),
        });
    }
    let st = st.with_telegram(Telegram::at(&tg.base));
    tokio::spawn(alerts::run(st.clone()));
    tokio::spawn(telegram::run(st.clone()));
    let app = app(&st);
    Service {
        st,
        b,
        tg,
        app,
        dir,
    }
}

/// Waits up to `secs` of real time until `done` holds.
pub async fn eventually(secs: u64, what: &str, mut done: impl FnMut() -> bool) {
    let end = tokio::time::Instant::now() + Duration::from_secs(secs);
    while !done() {
        assert!(tokio::time::Instant::now() < end, "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The Telegram card in Settings, once the bot's name is known.
pub async fn ready(s: &Service, cookie: &str) -> Value {
    for _ in 0..250 {
        let a = send(&s.app, browser("GET", "/api/v1/telegram", Some(cookie), "")).await;
        assert_eq!(a.status, StatusCode::OK, "{}", a.text);
        if a.json["bot"].is_string() {
            return a.json;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the bot's name never came");
}

pub fn pin(p: Option<&str>) -> String {
    json!({ "pin": p }).to_string()
}
