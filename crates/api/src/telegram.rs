//! Telegram in the service (NOT-1; Doc 10, 10.9): your alerts on your phone, and `/status` and `/halt` from your
//! chat.
//!
//! * **Connecting your chat.** Settings asks for your PIN and shows a code; you send `/start <code>` to your bot (the
//!   link does it in one tap). The first private chat to send the code within 10 minutes becomes the chat; it is
//!   saved in the GLOBAL settings with its audit row, and the change is a security alert.
//! * **Only you.** Commands count only from that chat; anything else is ignored and logged. `/halt` can only lower
//!   risk. `/status` shows states and counts, never account codes or dollar amounts, because messages leave your
//!   control.
//! * **Long polling.** One loop reads the bot's messages with `getUpdates`, always from the update after the last one
//!   handled, so a command is never handled twice. Two `409 Conflict` answers close together mean another program
//!   reads the same bot: a security alert.
//! * **At most one message a second.** Alerts wait in one queue and go out merged, as Telegram's FAQ asks. While
//!   Telegram is unreachable they wait, and go once it answers; each alert's `TelegramStatus` says what happened.

use crate::backend::{Backend, TelegramChat, TelegramStatus};
use crate::problem::ApiError;
use crate::routes::{Authed, Body, Watching, require_pin};
use crate::server::Api;
use crate::types::{PairingView, TelegramChatView, TelegramPin, TelegramView};
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use notify::Alert;
use notify::telegram::{API, Bot, MAX_TEXT, POLL_SECS, TgError, Update};
use ops::alerts::{Severity, TelegramKind};
use ops::audit::Actor;
use ops::backoff::{Backoff, Jitter};
use ops::halts::Scope;
use ops::health::Env as HealthEnv;
use ops::secrets::Secret;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{Notify, mpsc};
use tokio::time::Instant;
use uuid::Uuid;

/// The secret that holds the bot token.
pub const TOKEN: &str = "telegram_bot_token";
/// How long a code from Settings stays good.
pub const PAIRING_MINUTES: i64 = 10;
/// The code's letters: no 0, O, 1, I or L, which read alike.
pub const CODE_CHARS: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";
pub const CODE_LEN: usize = 8;
/// "In a single chat, avoid sending more than one message per second" (Telegram's Bots FAQ).
pub const SEND_GAP: Duration = Duration::from_secs(1);
/// A second 409 within this long of the first is another program polling, not this service's own restart, whose
/// last poll Telegram ends with a 409 once.
pub const CONFLICT_WINDOW: Duration = Duration::from_secs(120);
/// Without a token, the loop looks again this often, or at once when one is stored.
pub const IDLE: Duration = Duration::from_secs(30);
/// After Telegram refuses the token, the loop tries again this often, or at once when it is replaced.
pub const REFUSED_WAIT: Duration = Duration::from_secs(60);
/// The most alerts that wait while Telegram is unreachable; the oldest go first when there are more.
pub const MAX_WAITING: usize = 200;

/// The alert that a refused token raises, and the one a 409 raises.
pub const REFUSED_KEY: &str = "telegram";
pub const CONFLICT_KEY: &str = "security.telegram_conflict";
pub const CHAT_KEY: &str = "security.telegram_chat";

/// The service's Telegram: the chat, the connection waiting for its code, and the queue of what to send. Cloning it
/// is cheap.
#[derive(Clone)]
pub struct Telegram {
    base: Arc<str>,
    inner: Arc<Mutex<Inner>>,
    out: mpsc::UnboundedSender<Outgoing>,
    out_rx: Arc<Mutex<Option<mpsc::UnboundedReceiver<Outgoing>>>>,
    wake: Arc<Notify>,
}

#[derive(Default)]
struct Inner {
    bot: Option<Bot>,
    bot_name: Option<String>,
    chat: Option<TelegramChat>,
    /// Whether the chat has been read from the database. Until then alerts wait rather than count as skipped.
    chat_loaded: bool,
    token_stored: bool,
    pairing: Option<Pairing>,
    problem: Option<String>,
    /// The first 409 since the last poll that worked.
    conflict_since: Option<Instant>,
    conflict_raised: bool,
}

#[derive(Clone)]
struct Pairing {
    code: String,
    /// Who asked for it in Settings, for the audit row.
    by: String,
    expires_utc: DateTime<Utc>,
}

#[derive(Debug)]
enum Outgoing {
    Alert { id: Uuid, text: String },
    Reply { chat_id: i64, text: String },
}

impl Telegram {
    /// The real Bot API.
    pub fn new() -> Telegram {
        Telegram::at(API)
    }

    /// The Bot API at `base`, as the tests run their own.
    pub fn at(base: &str) -> Telegram {
        let (out, rx) = mpsc::unbounded_channel();
        Telegram {
            base: base.into(),
            inner: Arc::default(),
            out,
            out_rx: Arc::new(Mutex::new(Some(rx))),
            wake: Arc::new(Notify::new()),
        }
    }

    /// The token was stored, replaced or removed: the loop reads it again now.
    pub fn token_changed(&self) {
        self.wake.notify_waiters();
        self.wake.notify_one();
    }

    /// An alert Telegram should hear about now.
    pub fn queue_alert(&self, a: &Alert, kind: TelegramKind) {
        let _ = self.out.send(Outgoing::Alert {
            id: a.id,
            text: alert_text(a, kind),
        });
    }

    fn reply(&self, chat_id: i64, text: impl Into<String>) {
        let _ = self.out.send(Outgoing::Reply {
            chat_id,
            text: text.into(),
        });
    }

    fn with<T>(&self, f: impl FnOnce(&mut Inner) -> T) -> T {
        f(&mut self.inner.lock().unwrap())
    }

    pub fn chat(&self) -> Option<TelegramChat> {
        self.with(|g| g.chat.clone())
    }

    pub fn view(&self) -> TelegramView {
        self.with(|g| {
            let now = Utc::now();
            if g.pairing.as_ref().is_some_and(|p| p.expires_utc <= now) {
                g.pairing = None;
            }
            TelegramView {
                token_stored: g.token_stored,
                bot: g.bot_name.clone(),
                chat: g.chat.as_ref().map(|c| TelegramChatView {
                    name: c.name.clone(),
                    connected_utc: c.connected_utc,
                }),
                pairing: match (&g.pairing, &g.bot_name) {
                    (Some(p), Some(bot)) => Some(PairingView {
                        code: p.code.clone(),
                        link: format!(
                            "https://t.me/{}?start={}",
                            bot.trim_start_matches('@'),
                            p.code
                        ),
                        expires_utc: p.expires_utc,
                    }),
                    _ => None,
                },
                problem: g.problem.clone(),
            }
        })
    }
}

impl Default for Telegram {
    fn default() -> Self {
        Telegram::new()
    }
}

// ------------------------------------------------------------------ the words

fn severity_words(s: Severity) -> (&'static str, &'static str) {
    match s {
        Severity::Critical => ("🔴", "Critical"),
        Severity::Warning => ("🟠", "Warning"),
        Severity::Info => ("🔵", "Info"),
    }
}

pub fn env_words(e: Option<HealthEnv>) -> &'static str {
    match e {
        Some(HealthEnv::Virtual) => "Virtual",
        Some(HealthEnv::Paper) => "Paper",
        Some(HealthEnv::Live) => "Live",
        None => "All environments",
    }
}

/// IBKR account codes in a message, masked as the logs mask them: `DU1234567` becomes `DU****567`.
pub fn mask_accounts(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut String| {
        let letters = word.chars().take_while(char::is_ascii_uppercase).count();
        let digits = word.len() - letters;
        // U1234567, DU1234567, and DUR406999 as newer paper accounts are numbered.
        let is_code = (1..=3).contains(&letters)
            && word.starts_with(['U', 'D', 'F'])
            && (5..=9).contains(&digits)
            && word[letters..].chars().all(|c| c.is_ascii_digit());
        if is_code {
            out.push_str(&word[..letters]);
            out.push_str("****");
            out.push_str(&word[word.len() - 3..]);
        } else {
            out.push_str(word);
        }
        word.clear();
    };
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            word.push(c);
        } else {
            flush(&mut word, &mut out);
            out.push(c);
        }
    }
    flush(&mut word, &mut out);
    out
}

/// An alert as Telegram shows it.
pub fn alert_text(a: &Alert, kind: TelegramKind) -> String {
    let (dot, severity) = severity_words(a.severity);
    let message = mask_accounts(&a.message);
    let env = env_words(a.env);
    match kind {
        TelegramKind::Raised => format!("{dot} {severity} · {env}\n{message}"),
        TelegramKind::Reminder => format!("{dot} Still: {message} ({env})"),
        TelegramKind::Resolved => format!("✅ Resolved · {env}\n{message}"),
    }
}

/// `/halt@MyBot paper` as (`/halt`, `paper`): the command in lower case, without the bot's name.
pub fn command(text: &str) -> (String, Option<String>) {
    let mut parts = text.split_whitespace();
    let first = parts.next().unwrap_or("");
    let cmd = first.split('@').next().unwrap_or("").to_lowercase();
    let arg = parts.next().map(str::to_lowercase);
    (cmd, arg)
}

/// What `/halt` halts: everything, or the environment named after it.
pub fn halt_scope(arg: Option<&str>) -> Option<Scope> {
    match arg {
        None | Some("all") => Some(Scope::All),
        Some("virtual") => Some(Scope::Env(HealthEnv::Virtual)),
        Some("paper") => Some(Scope::Env(HealthEnv::Paper)),
        Some("live") => Some(Scope::Env(HealthEnv::Live)),
        Some(_) => None,
    }
}

/// A fresh code: 8 letters and digits from 122 random bits.
pub fn new_code() -> String {
    let bytes = Uuid::new_v4().into_bytes();
    bytes
        .iter()
        .take(CODE_LEN)
        .map(|b| CODE_CHARS[usize::from(*b) % CODE_CHARS.len()] as char)
        .collect()
}

/// The code in a message: `/start ABCD2345`, or the code alone, in any case.
fn code_in(text: &str) -> Option<String> {
    let (cmd, arg) = command(text);
    let raw = if cmd == "/start" {
        arg?
    } else {
        text.trim().to_string()
    };
    let code: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_uppercase();
    (code.len() == CODE_LEN).then_some(code)
}

pub const HELP: &str = "This bot answers two commands:\n/status: how each environment stands, and the alerts that need you.\n/halt: stops new entries in every environment at once. /halt virtual, /halt paper or /halt live stops one. Stops and targets stay at the broker. You resume from the dashboard with your PIN.";

fn duration_words(d: chrono::Duration) -> String {
    let mins = d.num_minutes().max(0);
    match (mins / (24 * 60), (mins / 60) % 24, mins % 60) {
        (0, 0, m) => format!("{m} min"),
        (0, h, m) => format!("{h} h {m} min"),
        (days, h, _) => format!("{days} d {h} h"),
    }
}

/// `/status`: each environment's state and counts, never an account code or an amount of money.
pub fn status_text<B>(st: &Api<B>) -> String {
    let report = st.monitor.status();
    let halts = st.halts.current();
    let mut lines = vec![format!(
        "{}, up {}",
        report.version,
        duration_words(Utc::now() - report.started_utc)
    )];
    for g in &report.environments {
        let e = crate::halts::scope_of(match g.env {
            crate::types::Env::Virtual => crate::types::HaltScope::Virtual,
            crate::types::Env::Paper => crate::types::HaltScope::Paper,
            crate::types::Env::Live => crate::types::HaltScope::Live,
        });
        let Scope::Env(env) = e else { continue };
        let name = env_words(Some(env));
        let line = match halts.why(env) {
            Some((scope, h)) => {
                let how = match h.actor {
                    Actor::Telegram => "with /halt on Telegram",
                    Actor::User => "from the dashboard",
                    Actor::System | Actor::Ai => "by the service",
                };
                if scope == Scope::All {
                    format!("{name}: halted, with every environment, {how}")
                } else {
                    format!("{name}: halted {how}")
                }
            }
            None if g.entries.open => format!("{name}: entries allowed"),
            None => {
                let n = g.entries.reasons.len();
                format!(
                    "{name}: entries blocked by {n} check{}",
                    if n == 1 { "" } else { "s" }
                )
            }
        };
        lines.push(line);
    }
    let down = report
        .checks
        .iter()
        .filter(|c| c.state == crate::types::CheckState::Down)
        .count();
    lines.push(format!("Checks down: {down} of {}", report.checks.len()));
    let active = st.alerts.active();
    lines.push(match active.first() {
        None => "Nothing needs you.".to_string(),
        Some(worst) => format!(
            "Needs you: {} alert{}, the worst {}",
            active.len(),
            if active.len() == 1 { "" } else { "s" },
            severity_words(worst.severity).1
        ),
    });
    lines.join("\n")
}

// ------------------------------------------------------------------ the loops

async fn read_token<B: Backend>(st: &Api<B>) -> Option<Secret> {
    let v = st.vault.clone()?;
    match tokio::task::spawn_blocking(move || v.get(TOKEN)).await {
        Ok(Ok(t)) => t,
        Ok(Err(e)) => {
            tracing::error!(event = "TELEGRAM_TOKEN_UNREADABLE", detail = %e, "the bot token couldn't be read");
            None
        }
        Err(_) => None,
    }
}

/// The service's Telegram: one loop reads the messages, one sends. Runs until the service stops; only the first call
/// gets the queue.
pub async fn run<B: Backend>(st: Api<B>) {
    let Some(rx) = st.telegram.out_rx.lock().unwrap().take() else {
        return;
    };
    tokio::join!(poll(st.clone()), send(st, rx));
}

fn jitter() -> Jitter {
    Jitter::new(u64::try_from(Utc::now().timestamp_micros()).unwrap_or(1))
}

async fn poll<B: Backend>(st: Api<B>) {
    let tg = st.telegram.clone();
    let mut offset: i64 = 0;
    let mut token: Option<String> = None;
    let mut backoff = Backoff::new(1_000, 30_000, 250, 60_000);
    let mut jitter = jitter();
    let started = Instant::now();
    let now_ms = || u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    loop {
        let Some(secret) = read_token(&st).await else {
            token = None;
            tg.with(|g| {
                g.bot = None;
                g.bot_name = None;
                g.token_stored = false;
                g.problem = None;
                g.pairing = None;
            });
            st.alerts.condition(REFUSED_KEY, None, false, "");
            let _ = tokio::time::timeout(IDLE, tg.wake.notified()).await;
            continue;
        };
        if token.as_deref() != Some(secret.expose()) {
            token = Some(secret.expose().to_string());
            offset = 0;
            let bot = match Bot::at(&tg.base, secret) {
                Ok(b) => b,
                Err(e) => {
                    tracing::error!(event = "TELEGRAM_CLIENT", detail = %e, "no Telegram client");
                    let _ = tokio::time::timeout(IDLE, tg.wake.notified()).await;
                    continue;
                }
            };
            tg.with(|g| {
                g.bot = Some(bot);
                g.bot_name = None;
                g.token_stored = true;
                g.conflict_since = None;
            });
        }
        if !tg.with(|g| g.chat_loaded) {
            match st.backend.telegram_chat().await {
                Ok(chat) => tg.with(|g| {
                    g.chat = chat;
                    g.chat_loaded = true;
                }),
                Err(_) => {
                    // Without the chat no command can be checked, so nothing is read until the database answers.
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    continue;
                }
            }
        }
        let Some(bot) = tg.with(|g| g.bot.clone()) else {
            continue;
        };
        if tg.with(|g| g.bot_name.is_none()) {
            match bot.me().await {
                Ok(me) => {
                    // Telegram took the token: what it said before no longer holds, without waiting for a message.
                    tg.with(|g| {
                        g.bot_name = me.username.map(|u| format!("@{u}"));
                        g.problem = None;
                    });
                    st.alerts.condition(REFUSED_KEY, None, false, "");
                }
                Err(e) => {
                    trouble(&st, &e, &mut backoff, &mut jitter).await;
                    continue;
                }
            }
        }
        let r = tokio::select! {
            r = bot.updates(offset, POLL_SECS) => r,
            () = tg.wake.notified() => continue,
        };
        match r {
            Ok(updates) => {
                backoff.connected(now_ms());
                tg.with(|g| {
                    g.problem = None;
                    g.conflict_since = None;
                    g.conflict_raised = false;
                });
                st.alerts.condition(REFUSED_KEY, None, false, "");
                for u in updates {
                    offset = offset.max(u.update_id + 1);
                    handle(&st, u).await;
                }
            }
            Err(e) => {
                backoff.disconnected(now_ms());
                trouble(&st, &e, &mut backoff, &mut jitter).await;
            }
        }
    }
}

/// What a failed call means, and the wait before the next.
async fn trouble<B: Backend>(st: &Api<B>, e: &TgError, backoff: &mut Backoff, jitter: &mut Jitter) {
    let tg = &st.telegram;
    let wait = match e {
        TgError::Unauthorized => {
            let m = "Telegram refused the bot token. Replace it in Settings → Secrets with the one BotFather gives you.";
            tg.with(|g| g.problem = Some(m.into()));
            st.alerts.condition(REFUSED_KEY, None, true, m);
            REFUSED_WAIT
        }
        TgError::Conflict(_) => {
            let raise = tg.with(|g| {
                g.problem = Some("Another program is reading this bot's messages (Telegram answered 409 Conflict).".into());
                match g.conflict_since {
                    Some(t) if t.elapsed() <= CONFLICT_WINDOW && !g.conflict_raised => {
                        g.conflict_raised = true;
                        true
                    }
                    Some(t) if t.elapsed() <= CONFLICT_WINDOW => false,
                    _ => {
                        g.conflict_since = Some(Instant::now());
                        false
                    }
                }
            });
            if raise {
                tracing::warn!(
                    event = "TELEGRAM_CONFLICT",
                    "another program polls with the bot token"
                );
                st.alerts.event(
                    CONFLICT_KEY,
                    None,
                    "Another program is reading your bot's messages with the same token (Telegram answered 409 Conflict). Only this service should. Replace the token in BotFather and in Settings → Secrets.",
                );
            }
            Duration::from_millis(backoff.next_delay(&mut |n| jitter.uniform(n)))
        }
        TgError::RetryAfter(s) => Duration::from_secs((*s).clamp(1, 300)),
        TgError::Network(_) | TgError::Api { .. } => {
            tg.with(|g| g.problem = Some(format!("{e}. Alerts wait and go once it answers.")));
            Duration::from_millis(backoff.next_delay(&mut |n| jitter.uniform(n)))
        }
    };
    tracing::info!(event = "TELEGRAM_RETRY", detail = %e, wait_ms = u64::try_from(wait.as_millis()).unwrap_or(0), "Telegram");
    let _ = tokio::time::timeout(wait, tg.wake.notified()).await;
}

/// One message to the bot.
async fn handle<B: Backend>(st: &Api<B>, u: Update) {
    let tg = &st.telegram;
    let Some(m) = u.message else { return };
    if m.from.as_ref().is_some_and(|f| f.is_bot) {
        return;
    }
    let Some(text) = m.text.as_deref() else {
        return;
    };
    let chat_id = m.chat.id;
    // A code from Settings connects the private chat that sends it.
    let pairing = tg.with(|g| {
        let now = Utc::now();
        if g.pairing.as_ref().is_some_and(|p| p.expires_utc <= now) {
            g.pairing = None;
        }
        g.pairing.clone()
    });
    if let Some(p) = pairing
        && m.chat.kind == "private"
        && code_in(text).as_deref() == Some(p.code.as_str())
    {
        let chat = TelegramChat {
            chat_id,
            name: m.chat.name(),
            connected_utc: Utc::now(),
        };
        match st.backend.set_telegram_chat(&p.by, Some(&chat)).await {
            Ok(()) => {
                tg.with(|g| {
                    g.chat = Some(chat.clone());
                    g.chat_loaded = true;
                    g.pairing = None;
                });
                tracing::warn!(event = "TELEGRAM_CONNECTED", chat = %chat.name, "a Telegram chat was connected");
                tg.reply(
                    chat_id,
                    format!("Connected. Alerts come to this chat now, and /status and /halt work from here.\n\n{HELP}"),
                );
                st.alerts.event(
                    CHAT_KEY,
                    None,
                    &format!(
                        "Telegram alerts now go to {}, and /status and /halt work from that chat.",
                        chat.name
                    ),
                );
            }
            Err(e) => {
                tracing::error!(event = "TELEGRAM_CONNECT_FAILED", detail = %e, "the chat couldn't be saved");
                tg.reply(
                    chat_id,
                    "This chat couldn't be connected: the service's database didn't answer. Try again from Settings in a minute.",
                );
            }
        }
        return;
    }
    if tg.with(|g| g.chat.as_ref().map(|c| c.chat_id)) != Some(chat_id) {
        tracing::warn!(
            event = "TELEGRAM_IGNORED",
            chat_id,
            "a message from a chat that isn't the connected one"
        );
        return;
    }
    let (cmd, arg) = command(text);
    match cmd.as_str() {
        "/halt" => {
            let Some(scope) = halt_scope(arg.as_deref()) else {
                tg.reply(chat_id, "/halt stops new entries everywhere. /halt virtual, /halt paper or /halt live stops one environment.");
                return;
            };
            let already = st.halts.current().get(scope).is_some();
            let by = m.chat.name();
            let saved = crate::halts::halt(
                st,
                scope,
                Actor::Telegram,
                "/halt from Telegram",
                &by,
                "telegram",
            )
            .await;
            let mut reply = if already {
                format!(
                    "{} was halted already. Resume from the dashboard with your PIN.",
                    capitalised(scope.words())
                )
            } else {
                format!(
                    "Halted {}: no new entries, and entries still working are cancelled. Stops and targets stay at the broker. Resume from the dashboard with your PIN.",
                    scope.words()
                )
            };
            if !saved {
                reply.push_str(" The database isn't answering, so the halt is saved once it does; it applies already.");
            }
            tg.reply(chat_id, reply);
        }
        "/status" => tg.reply(chat_id, status_text(st)),
        "/start" | "/help" => tg.reply(chat_id, HELP),
        _ => tg.reply(chat_id, format!("I only know /status and /halt.\n\n{HELP}")),
    }
}

fn capitalised(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// Whether a failed send is worth trying again.
fn transient(e: &TgError) -> bool {
    matches!(e, TgError::Network(_) | TgError::RetryAfter(_))
}

async fn mark<B: Backend>(st: &Api<B>, ids: &[Uuid], status: TelegramStatus) {
    for id in ids {
        if let Err(e) = st.backend.alert_telegram(*id, status).await {
            tracing::debug!(event = "TELEGRAM_STATUS_UNSAVED", detail = %e, "an alert's Telegram status wasn't saved");
        }
    }
}

async fn send<B: Backend>(st: Api<B>, mut rx: mpsc::UnboundedReceiver<Outgoing>) {
    let tg = st.telegram.clone();
    let mut queue: VecDeque<Outgoing> = VecDeque::new();
    let mut last: Option<Instant> = None;
    let mut backoff = Backoff::new(1_000, 30_000, 250, 60_000);
    let mut jitter = jitter();
    loop {
        if queue.is_empty() {
            match rx.recv().await {
                Some(o) => queue.push_back(o),
                None => return,
            }
        }
        if let Some(t) = last {
            tokio::time::sleep(SEND_GAP.saturating_sub(t.elapsed())).await;
        }
        while let Ok(o) = rx.try_recv() {
            queue.push_back(o);
        }
        while queue.len() > MAX_WAITING {
            if let Some(Outgoing::Alert { id, .. }) = queue.pop_front() {
                mark(&st, &[id], TelegramStatus::Failed).await;
            }
        }
        let (bot, chat, loaded) = tg.with(|g| {
            (
                g.bot.clone(),
                g.chat.as_ref().map(|c| c.chat_id),
                g.chat_loaded,
            )
        });
        let (to, text, ids) = match queue.front() {
            Some(Outgoing::Reply { chat_id, text }) => (*chat_id, text.clone(), Vec::new()),
            Some(Outgoing::Alert { .. }) => {
                let Some(chat_id) = chat else {
                    if loaded || bot.is_none() {
                        // No chat connected, or no token: these alerts stay on the dashboard only.
                        let mut ids = Vec::new();
                        while let Some(Outgoing::Alert { id, .. }) = queue.front() {
                            ids.push(*id);
                            queue.pop_front();
                        }
                        mark(&st, &ids, TelegramStatus::Skipped).await;
                    } else {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                    continue;
                };
                // Every alert waiting, in one message up to Telegram's longest.
                let mut text = String::new();
                let mut ids = Vec::new();
                for o in &queue {
                    let Outgoing::Alert { id, text: t } = o else {
                        break;
                    };
                    if !text.is_empty() && text.chars().count() + 2 + t.chars().count() > MAX_TEXT {
                        break;
                    }
                    if !text.is_empty() {
                        text.push_str("\n\n");
                    }
                    text.push_str(t);
                    ids.push(*id);
                }
                (chat_id, text, ids)
            }
            None => continue,
        };
        let Some(bot) = bot else {
            // A reply with no bot: the token went away meanwhile.
            queue.pop_front();
            continue;
        };
        let r = bot.send(to, &text).await;
        last = Some(Instant::now());
        let taken = ids.len().max(1);
        match r {
            Ok(()) => {
                queue.drain(..taken.min(queue.len()));
                mark(&st, &ids, TelegramStatus::Sent).await;
            }
            Err(e) if transient(&e) => {
                let wait = match e {
                    TgError::RetryAfter(s) => Duration::from_secs(s.clamp(1, 300)),
                    _ => Duration::from_millis(backoff.next_delay(&mut |n| jitter.uniform(n))),
                };
                tracing::info!(event = "TELEGRAM_SEND_RETRY", detail = %e, "a Telegram message waits");
                tokio::time::sleep(wait).await;
            }
            Err(e) => {
                tracing::error!(event = "TELEGRAM_SEND_FAILED", detail = %e, "a Telegram message was refused");
                queue.drain(..taken.min(queue.len()));
                mark(&st, &ids, TelegramStatus::Failed).await;
            }
        }
    }
}

// ------------------------------------------------------------------ the routes

/// `GET /api/v1/telegram`. Settings asks every few seconds while a code waits, so asking keeps no session alive.
pub async fn get<B: Backend>(State(st): State<Api<B>>, _w: Watching) -> Json<TelegramView> {
    Json(st.telegram.view())
}

/// `POST /api/v1/telegram/connect`: with the PIN, a code to send the bot within 10 minutes.
pub async fn connect<B: Backend>(
    State(st): State<Api<B>>,
    a: Authed,
    Body(req): Body<TelegramPin>,
) -> Result<Json<TelegramView>, ApiError> {
    let u = require_pin(&st, &a, req.pin).await?;
    let Some(token) = read_token(&st).await else {
        return Err(ApiError::validation(
            StatusCode::CONFLICT,
            "Store the Telegram bot token in Secrets first.",
        ));
    };
    let tg = &st.telegram;
    if tg.with(|g| g.bot_name.is_none()) {
        let bot = Bot::at(&tg.base, token).map_err(|e| ApiError::Telegram(e.to_string()))?;
        let me = bot
            .me()
            .await
            .map_err(|e| ApiError::Telegram(e.to_string()))?;
        let Some(name) = me.username else {
            return Err(ApiError::Telegram("the bot has no username".into()));
        };
        tg.with(|g| {
            g.bot_name = Some(format!("@{name}"));
            g.token_stored = true;
        });
    }
    tg.with(|g| {
        g.pairing = Some(Pairing {
            code: new_code(),
            by: u.username.clone(),
            expires_utc: Utc::now() + chrono::Duration::minutes(PAIRING_MINUTES),
        });
    });
    tracing::info!(
        event = "TELEGRAM_PAIRING",
        "a code waits for its message on Telegram"
    );
    tg.token_changed();
    Ok(Json(tg.view()))
}

/// `DELETE /api/v1/telegram`: with the PIN, forgets the chat. Alerts stay on the dashboard, and commands stop.
pub async fn disconnect<B: Backend>(
    State(st): State<Api<B>>,
    a: Authed,
    Body(req): Body<TelegramPin>,
) -> Result<Json<TelegramView>, ApiError> {
    let u = require_pin(&st, &a, req.pin).await?;
    let tg = &st.telegram;
    let Some(chat) = tg.chat() else {
        return Err(ApiError::NotFound("connected chat"));
    };
    st.backend.set_telegram_chat(&u.username, None).await?;
    tg.with(|g| {
        g.chat = None;
        g.chat_loaded = true;
        g.pairing = None;
    });
    tracing::warn!(event = "TELEGRAM_DISCONNECTED", chat = %chat.name, "the Telegram chat was disconnected");
    st.alerts.event(
        CHAT_KEY,
        None,
        &format!("Telegram was disconnected from {}: alerts stay on the dashboard, and /status and /halt stop answering.", chat.name),
    );
    Ok(Json(tg.view()))
}

/// `POST /api/v1/telegram/test`: one message to the chat, to see that it arrives.
pub async fn test<B: Backend>(
    State(st): State<Api<B>>,
    _a: Authed,
) -> Result<Json<TelegramView>, ApiError> {
    let tg = &st.telegram;
    let (bot, chat) = tg.with(|g| (g.bot.clone(), g.chat.as_ref().map(|c| c.chat_id)));
    let (Some(bot), Some(chat)) = (bot, chat) else {
        return Err(ApiError::validation(
            StatusCode::CONFLICT,
            "Connect a chat first.",
        ));
    };
    bot.send(
        chat,
        "A test from the trading service: alerts reach this chat.",
    )
    .await
    .map_err(|e| ApiError::Telegram(e.to_string()))?;
    Ok(Json(tg.view()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_codes_are_masked_and_nothing_else_is() {
        assert_eq!(
            mask_accounts("Gateway (Paper) logged in to DU1234567, not U7654321."),
            "Gateway (Paper) logged in to DU****567, not U****321."
        );
        assert_eq!(mask_accounts("USD 15% DU12 AAPL"), "USD 15% DU12 AAPL");
        // Newer paper accounts carry a letter after DU.
        assert_eq!(
            mask_accounts("logged in to DUR406999."),
            "logged in to DUR****999."
        );
    }

    #[test]
    fn a_command_is_read_without_the_bot_s_name_and_in_any_case() {
        assert_eq!(command("/halt"), ("/halt".into(), None));
        assert_eq!(
            command("/HALT@MyTradingBot Paper"),
            ("/halt".into(), Some("paper".into()))
        );
        assert_eq!(halt_scope(None), Some(Scope::All));
        assert_eq!(halt_scope(Some("live")), Some(Scope::Env(HealthEnv::Live)));
        assert_eq!(halt_scope(Some("everything")), None);
    }

    #[test]
    fn a_code_is_eight_unambiguous_characters_and_is_read_from_start_or_alone() {
        let c = new_code();
        assert_eq!(c.len(), CODE_LEN);
        assert!(c.bytes().all(|b| CODE_CHARS.contains(&b)), "{c}");
        assert_ne!(new_code(), new_code());
        assert_eq!(code_in("/start ABCD2345").as_deref(), Some("ABCD2345"));
        assert_eq!(code_in("abcd-2345").as_deref(), Some("ABCD2345"));
        assert_eq!(code_in("/start"), None);
        assert_eq!(code_in("hello there"), None);
    }

    fn start(code: &str) -> Update {
        serde_json::from_value(serde_json::json!({
            "update_id": 1,
            "message": {
                "chat": { "id": 5, "type": "private", "username": "trader" },
                "from": { "id": 5, "is_bot": false },
                "text": format!("/start {code}"),
            },
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn a_code_connects_for_10_minutes_and_not_after() {
        let b = crate::backend::MemoryBackend::default();
        let st = Api::new(
            b.clone(),
            crate::Config {
                allowed_hosts: vec![],
                ui_dir: None,
            },
        );
        let pairing = |left: chrono::Duration| {
            st.telegram.with(|g| {
                g.bot_name = Some("@Bot".into());
                g.pairing = Some(Pairing {
                    code: "ABCD2345".into(),
                    by: "ravni".into(),
                    expires_utc: Utc::now() + left,
                });
            });
        };
        pairing(chrono::Duration::seconds(-1));
        assert!(
            st.telegram.view().pairing.is_none(),
            "an expired code isn't shown"
        );
        pairing(chrono::Duration::seconds(-1));
        handle(&st, start("ABCD2345")).await;
        assert!(b.0.lock().unwrap().telegram_chat.is_none());
        assert!(st.telegram.chat().is_none());

        pairing(chrono::Duration::seconds(30));
        assert!(st.telegram.view().pairing.is_some());
        handle(&st, start("ABCD2345")).await;
        assert_eq!(
            b.0.lock()
                .unwrap()
                .telegram_chat
                .as_ref()
                .map(|c| c.chat_id),
            Some(5)
        );
        assert_eq!(st.telegram.chat().map(|c| c.name), Some("@trader".into()));
        assert!(st.telegram.view().pairing.is_none(), "a code works once");
    }

    #[test]
    fn an_alert_says_how_bad_where_and_what() {
        let a = Alert {
            id: Uuid::nil(),
            key: "gateway.paper".into(),
            severity: Severity::Critical,
            env: Some(HealthEnv::Paper),
            message: "Gateway (Paper) is down".into(),
            kind: notify::Kind::Condition,
            raised_utc: Utc::now(),
            cleared_utc: None,
            acknowledged_utc: None,
            earlier: false,
        };
        assert_eq!(
            alert_text(&a, TelegramKind::Raised),
            "🔴 Critical · Paper\nGateway (Paper) is down"
        );
        assert_eq!(
            alert_text(&a, TelegramKind::Reminder),
            "🔴 Still: Gateway (Paper) is down (Paper)"
        );
        assert_eq!(
            alert_text(&a, TelegramKind::Resolved),
            "✅ Resolved · Paper\nGateway (Paper) is down"
        );
    }
}
