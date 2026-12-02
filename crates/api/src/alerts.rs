//! Alerts and secrets on the API (Doc 4, 4.4; Doc 10, 10.3 and 10.9).
//!
//! * `GET /api/v1/alerts` and `POST /api/v1/alerts/{id}/ack`: the service's alert list, from memory, so it still
//!   answers while the database is down.
//! * `GET /api/v1/secrets`, `PUT` and `DELETE /api/v1/secrets/{name}`: the four secrets, stored with your PIN and
//!   encrypted at once. A value is never returned, logged, put in the database or in an alert.
//! * [`run`]: the service's alert loop. It saves each alert in `ops.AlertLog` (retrying while the database is away),
//!   tells the open dashboards, raises a condition for every health check that is down or has gone quiet, and sends
//!   what has become due. It also reads the halts from before the start and saves the halts that waited for the
//!   database ([`crate::halts`]).

use crate::backend::Backend;
use crate::problem::ApiError;
use crate::routes::{Authed, Body, Watching, id_of, require_pin};
use crate::server::Api;
use crate::types::{
    AlertKind, AlertSeverity, AlertView, AlertsView, CheckRow, CheckState, Env, RemoveSecret,
    SecretView, SecretsView, StoreSecret, WsType,
};
use crate::ws::Event;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use notify::{Alert, Change, Kind};
use ops::secrets::{KNOWN, Protector, Secret, SecretStore};
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

/// How often the loop checks the health board, retries what it couldn't save and sends what is due.
pub const TICK: Duration = Duration::from_secs(5);
/// The longest secret accepted. The three real ones are well under 200 characters.
pub const MAX_SECRET: usize = 1000;

/// Where the secrets are kept: [`SecretStore`] with DPAPI in the service, a stand-in in the tests.
pub trait Vault: Send + Sync {
    fn list(&self) -> Result<Vec<(String, String)>, String>;
    fn get(&self, name: &str) -> Result<Option<Secret>, String>;
    fn set(&self, name: &str, value: &Secret, set_utc: &str) -> Result<(), String>;
    fn remove(&self, name: &str) -> Result<bool, String>;
}

impl<P: Protector + Send + Sync> Vault for SecretStore<P> {
    fn list(&self) -> Result<Vec<(String, String)>, String> {
        SecretStore::list(self).map_err(|e| e.to_string())
    }
    fn get(&self, name: &str) -> Result<Option<Secret>, String> {
        SecretStore::get(self, name).map_err(|e| e.to_string())
    }
    fn set(&self, name: &str, value: &Secret, set_utc: &str) -> Result<(), String> {
        SecretStore::set(self, name, value, set_utc).map_err(|e| e.to_string())
    }
    fn remove(&self, name: &str) -> Result<bool, String> {
        SecretStore::remove(self, name).map_err(|e| e.to_string())
    }
}

pub fn severity(s: ops::alerts::Severity) -> AlertSeverity {
    match s {
        ops::alerts::Severity::Info => AlertSeverity::Info,
        ops::alerts::Severity::Warning => AlertSeverity::Warning,
        ops::alerts::Severity::Critical => AlertSeverity::Critical,
    }
}

fn api_env(e: ops::health::Env) -> Env {
    match e {
        ops::health::Env::Virtual => Env::Virtual,
        ops::health::Env::Paper => Env::Paper,
        ops::health::Env::Live => Env::Live,
    }
}

fn health_env(e: Env) -> ops::health::Env {
    match e {
        Env::Virtual => ops::health::Env::Virtual,
        Env::Paper => ops::health::Env::Paper,
        Env::Live => ops::health::Env::Live,
    }
}

pub fn view(a: &Alert) -> AlertView {
    AlertView {
        alert_id: a.id,
        key: a.key.clone(),
        category: a.category().to_string(),
        severity: severity(a.severity),
        kind: match a.kind {
            Kind::Condition => AlertKind::Condition,
            Kind::Event => AlertKind::Event,
        },
        env: a.env.map(api_env),
        message: a.message.clone(),
        raised_utc: a.raised_utc,
        cleared_utc: a.cleared_utc,
        acknowledged_utc: a.acknowledged_utc,
        earlier: a.earlier,
        active: a.is_active(),
    }
}

/// The alerts. Asking isn't activity: the header asks every few seconds on every page (see [`Watching`]).
pub async fn list<B: Backend>(State(st): State<Api<B>>, _w: Watching) -> Json<AlertsView> {
    Json(AlertsView {
        active: st.alerts.active().iter().map(view).collect(),
        recent: st.alerts.recent().iter().map(view).collect(),
    })
}

pub async fn acknowledge<B: Backend>(
    State(st): State<Api<B>>,
    _a: Authed,
    Path(id): Path<String>,
) -> Result<Json<AlertView>, ApiError> {
    let id = id_of(&id)?;
    st.alerts
        .acknowledge(id)
        .map(|a| Json(view(&a)))
        .ok_or(ApiError::NotFound("alert"))
}

/// The label and purpose the Settings page shows for each secret (Doc 10, 10.3).
pub fn describe_secret(name: &str) -> (&'static str, &'static str) {
    match name {
        "telegram_bot_token" => (
            "Telegram bot token",
            "Alerts on your phone, and /status and /halt. Without it, alerts stay on the dashboard.",
        ),
        "healthchecks_ping_url" => (
            "healthchecks.io ping URL",
            "The heartbeat that emails you when the service goes quiet. Without it, there is no heartbeat.",
        ),
        "alphavantage_api_key" => (
            "Alpha Vantage API key",
            "The earnings calendar each morning (Doc 8, 8.11). Without it, no new earnings dates are fetched.",
        ),
        _ => (
            "Anthropic API key",
            "The AI's calls (Doc 6). Without it, the AI stays off.",
        ),
    }
}

fn known(name: &str) -> Result<&'static str, ApiError> {
    KNOWN
        .iter()
        .copied()
        .find(|k| *k == name)
        .ok_or(ApiError::NotFound("secret"))
}

fn vault<B>(st: &Api<B>) -> Result<Arc<dyn Vault>, ApiError> {
    st.vault.clone().ok_or_else(|| {
        ApiError::validation(
            StatusCode::CONFLICT,
            "This service has no secrets file, so nothing can be stored.",
        )
    })
}

/// The secrets file is small and DPAPI is quick, but both block, so they run on Tokio's blocking pool.
async fn in_vault<T: Send + 'static>(
    v: Arc<dyn Vault>,
    f: impl FnOnce(&dyn Vault) -> Result<T, String> + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(move || f(v.as_ref()))
        .await
        .map_err(ApiError::internal)?
        .map_err(ApiError::internal)
}

async fn secrets_view<B: Backend>(st: &Api<B>) -> Result<SecretsView, ApiError> {
    // Each stored value is decrypted here and dropped at once, so the page shows whether the service can still read
    // it (DPAPI under the service's own account), never the value.
    let stored = match st.vault.clone() {
        Some(v) => {
            in_vault(v, |v| {
                Ok(v.list()?
                    .into_iter()
                    .map(|(name, at)| {
                        let readable = match v.get(&name) {
                            Ok(found) => found.is_some(),
                            Err(e) => {
                                tracing::error!(event = "SECRET_UNREADABLE", name = %name, detail = %e, "a stored secret can't be decrypted");
                                false
                            }
                        };
                        (name, at, readable)
                    })
                    .collect::<Vec<_>>())
            })
            .await?
        }
        None => Vec::new(),
    };
    let secrets = KNOWN
        .iter()
        .map(|&name| {
            let (label, purpose) = describe_secret(name);
            let found = stored.iter().find(|(n, _, _)| n == name);
            let set_utc = found
                .and_then(|(_, at, _)| DateTime::parse_from_rfc3339(at).ok())
                .map(|t| t.with_timezone(&Utc));
            SecretView {
                name: name.to_string(),
                label: label.to_string(),
                purpose: purpose.to_string(),
                set_utc,
                readable: found.map(|(_, _, r)| *r),
            }
        })
        .collect();
    Ok(SecretsView {
        secrets,
        available: st.vault.is_some(),
    })
}

pub async fn secrets<B: Backend>(
    State(st): State<Api<B>>,
    _a: Authed,
) -> Result<Json<SecretsView>, ApiError> {
    Ok(Json(secrets_view(&st).await?))
}

/// Why a value can't be the secret it is stored as, in words that never repeat the value.
pub fn check_secret(name: &str, value: &str) -> Result<(), String> {
    if value.is_empty() {
        return Err("Paste the value first.".into());
    }
    if value.chars().count() > MAX_SECRET {
        return Err(format!("That is longer than {MAX_SECRET} characters."));
    }
    if value.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("It can't contain spaces or line breaks.".into());
    }
    let ok = match name {
        "telegram_bot_token" => value.split_once(':').is_some_and(|(id, rest)| {
            !id.is_empty()
                && id.bytes().all(|b| b.is_ascii_digit())
                && rest.len() >= 30
                && rest
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        }),
        "healthchecks_ping_url" => value.starts_with("https://") && value.len() > "https://".len(),
        "alphavantage_api_key" => {
            (8..=64).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_alphanumeric())
        }
        _ => value.starts_with("sk-ant-"),
    };
    if ok {
        Ok(())
    } else {
        Err(match name {
            "telegram_bot_token" => {
                "That isn't a bot token. BotFather's look like 123456789:AA… with 30 or more characters after the colon."
            }
            "healthchecks_ping_url" => {
                "That isn't a ping URL. healthchecks.io's start with https://, such as https://hc-ping.com/…"
            }
            "alphavantage_api_key" => {
                "That isn't an Alpha Vantage key. Theirs are letters and digits only, usually 16 of them."
            }
            _ => "That isn't an Anthropic API key. They start with sk-ant-.",
        }
        .into())
    }
}

fn changed_message(name: &str, stored: bool) -> String {
    let (label, _) = describe_secret(name);
    if stored {
        format!("The {label} was stored from Settings.")
    } else {
        format!("The {label} was removed from Settings.")
    }
}

/// Stores or replaces a secret, with the PIN. Its audit row is written after the file; if the database refuses it,
/// the file goes back to what it held, so no change is left without its row.
pub async fn store_secret<B: Backend>(
    State(st): State<Api<B>>,
    a: Authed,
    Path(name): Path<String>,
    Body(req): Body<StoreSecret>,
) -> Result<Json<SecretsView>, ApiError> {
    let name = known(&name)?;
    let v = vault(&st)?;
    let value = Secret::new(req.value.trim().to_string());
    check_secret(name, value.expose()).map_err(|m| ApiError::Validation {
        status: StatusCode::UNPROCESSABLE_ENTITY,
        detail: m,
        fields: vec!["value".into()],
    })?;
    let u = require_pin(&st, &a, req.pin).await?;
    let before = in_vault(v.clone(), move |v| v.get(name)).await?;
    let at = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    in_vault(v.clone(), move |v| v.set(name, &value, &at)).await?;
    if let Err(e) = st.backend.secret_changed(&u.username, name, true).await {
        restore(v, name, before).await;
        return Err(e.into());
    }
    tracing::warn!(
        event = "SECRET_STORED",
        name,
        "a secret was stored from Settings"
    );
    st.alerts
        .event("security.secret", None, &changed_message(name, true));
    if name == crate::telegram::TOKEN {
        st.telegram.token_changed();
    }
    if name == crate::heartbeat::URL {
        st.heartbeat.url_changed();
    }
    Ok(Json(secrets_view(&st).await?))
}

pub async fn remove_secret<B: Backend>(
    State(st): State<Api<B>>,
    a: Authed,
    Path(name): Path<String>,
    Body(req): Body<RemoveSecret>,
) -> Result<Json<SecretsView>, ApiError> {
    let name = known(&name)?;
    let v = vault(&st)?;
    let u = require_pin(&st, &a, req.pin).await?;
    let before = in_vault(v.clone(), move |v| v.get(name)).await?;
    if before.is_none() {
        return Err(ApiError::NotFound("stored secret"));
    }
    in_vault(v.clone(), move |v| v.remove(name)).await?;
    if let Err(e) = st.backend.secret_changed(&u.username, name, false).await {
        restore(v, name, before).await;
        return Err(e.into());
    }
    tracing::warn!(
        event = "SECRET_REMOVED",
        name,
        "a secret was removed from Settings"
    );
    st.alerts
        .event("security.secret", None, &changed_message(name, false));
    if name == crate::telegram::TOKEN {
        st.telegram.token_changed();
    }
    if name == crate::heartbeat::URL {
        st.heartbeat.url_changed();
    }
    Ok(Json(secrets_view(&st).await?))
}

/// Puts back what the file held before a change whose audit row couldn't be written.
async fn restore(v: Arc<dyn Vault>, name: &'static str, before: Option<Secret>) {
    let at = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let undone = tokio::task::spawn_blocking(move || match before {
        Some(old) => v.set(name, &old, &at),
        None => v.remove(name).map(drop),
    })
    .await;
    if !matches!(undone, Ok(Ok(()))) {
        tracing::error!(
            event = "SECRET_RESTORE_FAILED",
            name,
            "a secret changed without its audit row, and couldn't be put back"
        );
    }
}

/// The alert a health check raises: its key and whether it holds, with the message. A check nobody has reported
/// yet raises nothing, because the part that reports it may not exist yet; one that stopped reporting does.
pub fn health_condition(row: &CheckRow) -> (String, bool, String) {
    let key = match row.key.as_str() {
        "marketData" => "feed".to_string(),
        "disk" => "disk_low".to_string(),
        k if k.starts_with("reconciled.") => k.replacen("reconciled.", "reconcile.", 1),
        k => k.to_string(),
    };
    let detail = row.detail.clone().unwrap_or_default();
    match row.state {
        CheckState::Down => (
            key,
            true,
            with_detail(&format!("{} is down", row.name), &detail),
        ),
        // Doc 10, 10.9: disk_low is free space under 15%, the Disk check's degraded state, on Telegram at once.
        CheckState::Degraded if row.key == "disk" => (
            key,
            true,
            with_detail("Free space is low, under 15%", &detail),
        ),
        CheckState::Stale => (
            key,
            true,
            format!(
                "{} hasn't reported for {} s",
                row.name,
                row.age_ms.unwrap_or(0).div_ceil(1000)
            ),
        ),
        CheckState::FromTheFuture => (
            key,
            true,
            format!("{}'s last report is dated in the future", row.name),
        ),
        _ => (key, false, String::new()),
    }
}

/// A degraded check: a warning on the dashboard only (Doc 10, 10.5). The Disk check is the exception: under 15% free
/// is `disk_low`, which [`health_condition`] raises.
pub fn degraded_condition(row: &CheckRow) -> (String, bool, String) {
    let key = format!("degraded.{}", row.key);
    let holds = row.state == CheckState::Degraded && row.key != "disk";
    let detail = row.detail.clone().unwrap_or_default();
    (
        key,
        holds,
        with_detail(&format!("{} is degraded", row.name), &detail),
    )
}

fn with_detail(what: &str, detail: &str) -> String {
    if detail.is_empty() {
        format!("{what}.")
    } else {
        format!("{what}: {detail}")
    }
}

/// Every health check's alert, as the board stands now.
pub fn check_health<B>(st: &Api<B>) {
    for row in st.monitor.status().checks {
        let env = row.env.map(health_env);
        for (key, holds, message) in [health_condition(&row), degraded_condition(&row)] {
            st.alerts.condition(&key, env, holds, &message);
        }
    }
}

/// A write to `ops.AlertLog` that is still to do.
enum Write {
    Save(Alert),
    Ack(Uuid, DateTime<Utc>),
}

/// The service's alert loop: runs until the service stops. Only the first call gets the changes; a second returns at
/// once.
pub async fn run<B: Backend>(st: Api<B>) {
    let Some(mut rx) = st.take_alert_changes() else {
        return;
    };
    let mut pending: VecDeque<Write> = VecDeque::new();
    let mut seeded = false;
    let mut halts_loaded = false;
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            change = rx.recv() => {
                let Some(change) = change else { return };
                handle(&st, change, &mut pending);
            }
            _ = tick.tick() => {
                if !seeded {
                    seeded = seed(&st).await;
                }
                if !halts_loaded {
                    halts_loaded = crate::halts::load(&st).await;
                }
                crate::halts::flush(&st).await;
                check_health(&st);
                st.alerts.tick();
            }
        }
        flush(&st, &mut pending).await;
    }
}

fn handle<B>(st: &Api<B>, change: Change, pending: &mut VecDeque<Write>) {
    let (a, write) = match change {
        Change::Raised(a) => {
            tracing::warn!(event = "ALERT_RAISED", key = %a.key, message = %a.message, "alert");
            let w = Write::Save(a.clone());
            (a, Some(w))
        }
        Change::Cleared(a) => {
            tracing::info!(event = "ALERT_CLEARED", key = %a.key, "alert cleared");
            (a, None)
        }
        Change::Acknowledged(a) => {
            let w = a.acknowledged_utc.map(|at| Write::Ack(a.id, at));
            (a, w)
        }
        Change::Telegram { alert, kind } => {
            tracing::info!(event = "ALERT_TELEGRAM_DUE", key = %alert.key, kind = ?kind, "to Telegram");
            st.telegram.queue_alert(&alert, kind);
            return;
        }
    };
    pending.extend(write);
    st.hub.publish(Event {
        kind: WsType::Alert,
        env: a.env.map(api_env),
        symbol: None,
        data: serde_json::to_value(view(&a)).unwrap_or_default(),
    });
}

/// Saves what is pending, in order. A database that is away keeps the rest for the next tick; a refusal is a bug,
/// logged, and that write is dropped so it can't block the others.
async fn flush<B: Backend>(st: &Api<B>, pending: &mut VecDeque<Write>) {
    while let Some(w) = pending.front() {
        let r = match w {
            Write::Save(a) => st.backend.save_alert(a).await,
            Write::Ack(id, at) => st.backend.acknowledge_alert(*id, *at).await,
        };
        match r {
            Ok(()) => {
                pending.pop_front();
            }
            Err(crate::backend::BackendError::Unavailable(_)) => return,
            Err(e) => {
                tracing::error!(event = "ALERT_SAVE_FAILED", detail = %e, "an alert couldn't be saved");
                pending.pop_front();
            }
        }
    }
}

/// The history from before this start, once the database answers. True once done.
async fn seed<B: Backend>(st: &Api<B>) -> bool {
    match st
        .backend
        .recent_alerts(i64::try_from(notify::RECENT).unwrap_or(100))
        .await
    {
        Ok(rows) => {
            st.alerts.seed(rows);
            true
        }
        Err(_) => false,
    }
}
