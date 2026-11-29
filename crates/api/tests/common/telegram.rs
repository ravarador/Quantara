//! A stand-in for the Telegram Bot API on 127.0.0.1, for the tests and the browser tests' server: `getMe`,
//! `getUpdates` with long polling and offsets as Telegram confirms them, and `sendMessage`. The service's real
//! HTTP client talks to it, so what is tested is what runs on the PC, apart from Telegram itself.
//!
//! A test plays the person: [`FakeTelegram::says`] is a message typed in a chat, and [`FakeTelegram::sent`] is
//! what the bot sent back. [`FakeTelegram::refuse_token`] and [`FakeTelegram::conflict`] make every call answer
//! 401 or 409, as Telegram does for a revoked token or a second program polling.
#![allow(dead_code)]

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::Instant;

pub const BOT_USERNAME: &str = "QuantaraTestBot";

#[derive(Default)]
struct Inner {
    token: String,
    next_id: i64,
    /// Updates not yet confirmed, oldest first.
    updates: Vec<Value>,
    /// What the bot sent, and when.
    sent: Vec<(i64, String, Instant)>,
    refuse: bool,
    conflict: bool,
    /// How many 409s were answered.
    conflicts: usize,
    /// sendMessage answers 400, as for a chat that blocked the bot.
    chat_gone: bool,
    /// How many getUpdates calls came, and the offsets they asked from.
    polls: Vec<i64>,
}

#[derive(Clone)]
pub struct FakeTelegram {
    pub base: String,
    inner: Arc<Mutex<Inner>>,
    news: Arc<Notify>,
}

impl FakeTelegram {
    /// Starts on a free port, for bots with `token`.
    pub async fn start(token: &str) -> FakeTelegram {
        FakeTelegram::start_on(token, 0).await
    }

    pub async fn start_on(token: &str, port: u16) -> FakeTelegram {
        let inner = Arc::new(Mutex::new(Inner {
            token: token.to_string(),
            next_id: 1000,
            ..Inner::default()
        }));
        let news = Arc::new(Notify::new());
        let fake = FakeTelegram {
            base: String::new(),
            inner,
            news,
        };
        let app = axum::Router::new()
            .route("/{bot}/{method}", post(call))
            .with_state(fake.clone());
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
            .await
            .expect("a port for the fake Telegram");
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        FakeTelegram {
            base: format!("http://{addr}"),
            ..fake
        }
    }

    /// Someone types `text` in a private chat with the bot.
    pub fn says(&self, chat_id: i64, username: &str, text: &str) {
        self.push(json!({
            "message_id": 1,
            "from": { "id": chat_id, "is_bot": false, "first_name": "Test", "username": username },
            "chat": { "id": chat_id, "type": "private", "first_name": "Test", "username": username },
            "date": 1_764_000_000,
            "text": text,
        }));
    }

    /// A message in a group, which can never be the chat.
    pub fn says_in_group(&self, chat_id: i64, text: &str) {
        self.push(json!({
            "message_id": 1,
            "from": { "id": 7, "is_bot": false, "first_name": "Someone" },
            "chat": { "id": chat_id, "type": "group", "title": "A group" },
            "date": 1_764_000_000,
            "text": text,
        }));
    }

    fn push(&self, message: Value) {
        let mut g = self.inner.lock().unwrap();
        g.next_id += 1;
        let id = g.next_id;
        g.updates
            .push(json!({ "update_id": id, "message": message }));
        drop(g);
        self.news.notify_waiters();
    }

    /// What the bot sent, oldest first.
    pub fn sent(&self) -> Vec<(i64, String)> {
        self.inner
            .lock()
            .unwrap()
            .sent
            .iter()
            .map(|(c, t, _)| (*c, t.clone()))
            .collect()
    }

    /// When each message was sent, oldest first.
    pub fn sent_at(&self) -> Vec<Instant> {
        self.inner
            .lock()
            .unwrap()
            .sent
            .iter()
            .map(|s| s.2)
            .collect()
    }

    /// The offsets getUpdates was called with, oldest first.
    pub fn polls(&self) -> Vec<i64> {
        self.inner.lock().unwrap().polls.clone()
    }

    /// Updates sent but not yet confirmed by a later offset.
    pub fn unconfirmed(&self) -> usize {
        self.inner.lock().unwrap().updates.len()
    }

    pub fn refuse_token(&self, refuse: bool) {
        self.inner.lock().unwrap().refuse = refuse;
        self.news.notify_waiters();
    }

    pub fn conflict(&self, conflict: bool) {
        self.inner.lock().unwrap().conflict = conflict;
        self.news.notify_waiters();
    }

    /// How many getUpdates calls were answered 409.
    pub fn conflicts(&self) -> usize {
        self.inner.lock().unwrap().conflicts
    }

    /// sendMessage answers `400 Bad Request: chat not found` while set.
    pub fn chat_gone(&self, gone: bool) {
        self.inner.lock().unwrap().chat_gone = gone;
    }

    /// Waits up to `secs` until getUpdates was called with an offset past every update so far: the bot has handled
    /// them all, and confirmed them.
    pub async fn wait_confirmed(&self, secs: u64) {
        let end = tokio::time::Instant::now() + Duration::from_secs(secs);
        loop {
            {
                let g = self.inner.lock().unwrap();
                if g.polls.last().is_some_and(|o| *o > g.next_id) {
                    return;
                }
            }
            if tokio::time::Instant::now() > end {
                panic!(
                    "updates not confirmed in {secs} s; polls: {:?}",
                    self.polls()
                );
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Waits up to `secs` for a message to `chat_id` containing `part`, and returns it.
    pub async fn wait_sent(&self, chat_id: i64, part: &str, secs: u64) -> String {
        let end = tokio::time::Instant::now() + Duration::from_secs(secs);
        loop {
            if let Some((_, t)) = self
                .sent()
                .into_iter()
                .find(|(c, t)| *c == chat_id && t.contains(part))
            {
                return t;
            }
            if tokio::time::Instant::now() > end {
                panic!(
                    "no message with {part:?} to {chat_id} in {secs} s; sent: {:?}",
                    self.sent()
                );
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

fn error(code: u16, description: &str) -> Response {
    (
        StatusCode::from_u16(code).unwrap(),
        Json(json!({ "ok": false, "error_code": code, "description": description })),
    )
        .into_response()
}

async fn call(
    State(fake): State<FakeTelegram>,
    Path((bot, method)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Response {
    {
        let mut g = fake.inner.lock().unwrap();
        if g.refuse || bot != format!("bot{}", g.token) {
            return error(401, "Unauthorized");
        }
        if g.conflict && method == "getUpdates" {
            g.conflicts += 1;
            return error(
                409,
                "Conflict: terminated by other getUpdates request; make sure that only one bot instance is running",
            );
        }
    }
    match method.as_str() {
        "getMe" => Json(json!({ "ok": true, "result": {
            "id": 555, "is_bot": true, "first_name": "Quantara", "username": BOT_USERNAME,
        }}))
        .into_response(),
        "sendMessage" => {
            if fake.inner.lock().unwrap().chat_gone {
                return error(400, "Bad Request: chat not found");
            }
            let chat = body["chat_id"].as_i64().unwrap_or_default();
            let text = body["text"].as_str().unwrap_or_default().to_string();
            fake.inner
                .lock()
                .unwrap()
                .sent
                .push((chat, text, Instant::now()));
            Json(json!({ "ok": true, "result": { "message_id": 9, "chat": { "id": chat, "type": "private" } } }))
                .into_response()
        }
        "getUpdates" => {
            let offset = body["offset"].as_i64().unwrap_or(0);
            let wait = body["timeout"].as_u64().unwrap_or(0);
            fake.inner.lock().unwrap().polls.push(offset);
            let end = tokio::time::Instant::now() + Duration::from_secs(wait);
            loop {
                let notified = fake.news.notified();
                {
                    let mut g = fake.inner.lock().unwrap();
                    if g.refuse {
                        return error(401, "Unauthorized");
                    }
                    if g.conflict {
                        g.conflicts += 1;
                        return error(409, "Conflict: terminated by other getUpdates request");
                    }
                    // An offset confirms every update before it, as Telegram does.
                    g.updates
                        .retain(|u| u["update_id"].as_i64().unwrap_or_default() >= offset);
                    if !g.updates.is_empty() || wait == 0 {
                        return Json(json!({ "ok": true, "result": g.updates.clone() }))
                            .into_response();
                    }
                }
                if tokio::time::timeout_at(end, notified).await.is_err() {
                    return Json(json!({ "ok": true, "result": [] })).into_response();
                }
            }
        }
        _ => error(404, "Not Found"),
    }
}
