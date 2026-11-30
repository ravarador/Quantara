//! Halts on the API (Doc 4, 4.3; RISK-4): `GET /api/v1/halts`, `POST /api/v1/halts` and `POST /api/v1/halts/resume`.
//!
//! A halt applies the moment it arrives: [`Halts`] holds the halts in force in memory and tells every subscriber at
//! once (the engines, the dashboards over the WebSocket), then saves the row in `ops.TradingHalt` with its audit row.
//! It never needs the PIN, works while PIN actions are locked, and still applies while the database is away: the
//! row waits, in order, and is saved once the database answers. A resume takes the PIN and the database, because it
//! raises risk again; Telegram can't resume at all.

use crate::backend::{Backend, BackendError, HaltRecord, HaltWrite};
use crate::problem::ApiError;
use crate::routes::{Authed, Body, Watching, require_pin};
use crate::server::Api;
use crate::types::{
    EnvHalt, HaltActor, HaltRequest, HaltScope, HaltView, HaltsView, ResumeRequest, WsType,
};
use crate::ws::Event;
use axum::Json;
use axum::extract::State;
use chrono::Utc;
use ops::audit::Actor;
use ops::halts::{Action, Halt, HaltSet, Scope};
use ops::health::Env as HealthEnv;
use std::collections::{BTreeSet, VecDeque};
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

/// `ops.TradingHalt.Reason` holds this many characters.
pub const MAX_REASON: usize = 400;

/// The halts in force, shared by the routes, Telegram and whatever trades. Cloning it is cheap.
#[derive(Clone)]
pub struct Halts {
    tx: Arc<watch::Sender<HaltSet>>,
    inner: Arc<Mutex<Inner>>,
}

#[derive(Default)]
struct Inner {
    /// Rows still to save, oldest first.
    pending: VecDeque<HaltWrite>,
    /// Scopes changed since the start: the database's older rows don't overwrite them when they load.
    touched: BTreeSet<Scope>,
    loaded: bool,
}

impl Default for Halts {
    fn default() -> Self {
        Halts::new()
    }
}

impl Halts {
    pub fn new() -> Halts {
        let (tx, _) = watch::channel(HaltSet::new());
        Halts {
            tx: Arc::new(tx),
            inner: Arc::new(Mutex::new(Inner::default())),
        }
    }

    /// Every change, the moment it applies. A receiver sees the latest state, so a slow one never acts on an old one.
    pub fn subscribe(&self) -> watch::Receiver<HaltSet> {
        self.tx.subscribe()
    }

    pub fn current(&self) -> HaltSet {
        self.tx.borrow().clone()
    }

    /// Whether every halt and resume has been saved.
    pub fn saved(&self) -> bool {
        self.inner.lock().unwrap().pending.is_empty()
    }

    /// Whether the rows from before this start have been read.
    pub fn loaded(&self) -> bool {
        self.inner.lock().unwrap().loaded
    }

    fn apply(&self, scope: Scope, action: Action, halt: Halt) {
        self.tx.send_if_modified(|s| {
            let before = s.clone();
            s.apply(scope, action, halt);
            *s != before
        });
    }

    /// The rows from before this start, for every scope not changed since.
    pub fn load(&self, rows: &[HaltRecord]) {
        let mut g = self.inner.lock().unwrap();
        for r in rows {
            if !g.touched.contains(&r.scope) {
                self.apply(
                    r.scope,
                    r.action,
                    Halt {
                        actor: r.actor,
                        reason: r.reason.clone(),
                        since_utc: r.at,
                    },
                );
            }
        }
        g.loaded = true;
    }
}

pub fn scope_of(s: HaltScope) -> Scope {
    match s {
        HaltScope::All => Scope::All,
        HaltScope::Virtual => Scope::Env(HealthEnv::Virtual),
        HaltScope::Paper => Scope::Env(HealthEnv::Paper),
        HaltScope::Live => Scope::Env(HealthEnv::Live),
    }
}

pub fn halt_scope(s: Scope) -> HaltScope {
    match s {
        Scope::All => HaltScope::All,
        Scope::Env(HealthEnv::Virtual) => HaltScope::Virtual,
        Scope::Env(HealthEnv::Paper) => HaltScope::Paper,
        Scope::Env(HealthEnv::Live) => HaltScope::Live,
    }
}

fn actor_view(a: Actor) -> HaltActor {
    match a {
        Actor::Telegram => HaltActor::Telegram,
        Actor::System | Actor::Ai => HaltActor::System,
        Actor::User => HaltActor::User,
    }
}

fn api_env(e: HealthEnv) -> crate::types::Env {
    match e {
        HealthEnv::Virtual => crate::types::Env::Virtual,
        HealthEnv::Paper => crate::types::Env::Paper,
        HealthEnv::Live => crate::types::Env::Live,
    }
}

pub fn view(set: &HaltSet, saved: bool) -> HaltsView {
    HaltsView {
        halts: set
            .iter()
            .map(|(scope, h)| HaltView {
                scope: halt_scope(scope),
                actor: actor_view(h.actor),
                reason: h.reason.clone(),
                since_utc: h.since_utc,
            })
            .collect(),
        environments: HealthEnv::ALL
            .iter()
            .map(|e| {
                let by = set.why(*e).map(|(s, _)| halt_scope(s));
                EnvHalt {
                    env: api_env(*e),
                    halted: by.is_some(),
                    by,
                }
            })
            .collect(),
        saved,
    }
}

/// A halted environment's entries gate is closed, and says why, beside whatever else blocks it.
pub fn close_gates(r: &mut crate::types::StatusReport, set: &HaltSet) {
    for g in &mut r.environments {
        let env = match g.env {
            crate::types::Env::Virtual => HealthEnv::Virtual,
            crate::types::Env::Paper => HealthEnv::Paper,
            crate::types::Env::Live => HealthEnv::Live,
        };
        if let Some((scope, h)) = set.why(env) {
            let how = match h.actor {
                Actor::Telegram => "with /halt on Telegram",
                Actor::User => "from the dashboard",
                Actor::System | Actor::Ai => "by the service",
            };
            let what = if scope == Scope::All {
                "Halted, with every environment,"
            } else {
                "Halted"
            };
            g.entries.open = false;
            g.entries
                .reasons
                .insert(0, format!("{what} {how}: resume with your PIN"));
        }
    }
}

fn clip(reason: &str) -> String {
    let r = reason.trim();
    r.chars().take(MAX_REASON).collect()
}

/// Halts `scope` at once and saves the row. Halting a scope already halted changes nothing and writes nothing.
/// Returns whether it is saved; a database that is away keeps the row for [`flush`].
pub async fn halt<B: Backend>(
    st: &Api<B>,
    scope: Scope,
    actor: Actor,
    reason: &str,
    by: &str,
    via: &'static str,
) -> bool {
    let reason = clip(reason);
    {
        let mut g = st.halts.inner.lock().unwrap();
        if st.halts.current().get(scope).is_some() {
            return g.pending.is_empty();
        }
        g.touched.insert(scope);
        st.halts.apply(
            scope,
            Action::Halt,
            Halt {
                actor,
                reason: reason.clone(),
                since_utc: Utc::now(),
            },
        );
        g.pending.push_back(HaltWrite {
            scope,
            action: Action::Halt,
            actor,
            reason,
            by: by.to_string(),
            via,
        });
    }
    tracing::warn!(
        event = "HALT",
        scope = scope.db_name(),
        actor = actor.db_name(),
        via,
        "entries halted"
    );
    publish(st);
    flush(st).await;
    st.halts.saved()
}

/// Saves what is pending, in order. A database that is away keeps the rest; a refusal is a bug, logged, and that
/// row is dropped so it can't hold back the others (the halt itself stays in force).
pub async fn flush<B: Backend>(st: &Api<B>) {
    loop {
        let Some(w) = st.halts.inner.lock().unwrap().pending.front().cloned() else {
            return;
        };
        match st.backend.record_halt(&w).await {
            Ok(_) => {}
            Err(BackendError::Unavailable(_)) => return,
            Err(e) => {
                tracing::error!(event = "HALT_SAVE_FAILED", detail = %e, "a halt couldn't be saved");
            }
        }
        st.halts.inner.lock().unwrap().pending.pop_front();
    }
}

/// The halts from before this start, once the database answers. True once done.
pub async fn load<B: Backend>(st: &Api<B>) -> bool {
    match st.backend.halts().await {
        Ok(rows) => {
            st.halts.load(&rows);
            publish(st);
            true
        }
        Err(_) => false,
    }
}

fn publish<B>(st: &Api<B>) {
    st.hub.publish(Event {
        kind: WsType::Halt,
        env: None,
        symbol: None,
        data: serde_json::to_value(view(&st.halts.current(), st.halts.saved())).unwrap_or_default(),
    });
}

/// `GET /api/v1/halts`. The header asks every few seconds, so asking doesn't keep a session alive.
pub async fn list<B: Backend>(State(st): State<Api<B>>, _w: Watching) -> Json<HaltsView> {
    Json(view(&st.halts.current(), st.halts.saved()))
}

/// `POST /api/v1/halts`: no PIN, and it works with the database away.
pub async fn create<B: Backend>(
    State(st): State<Api<B>>,
    a: Authed,
    Body(req): Body<HaltRequest>,
) -> Json<HaltsView> {
    let reason = req
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .unwrap_or("Halted from the dashboard");
    halt(
        &st,
        scope_of(req.scope),
        Actor::User,
        reason,
        &a.username,
        "dashboard",
    )
    .await;
    Json(view(&st.halts.current(), st.halts.saved()))
}

/// `POST /api/v1/halts/resume`: the PIN, then the row, then entries may start again. The halts still waiting to be
/// saved go first, so the log never shows a resume before its halt.
pub async fn resume<B: Backend>(
    State(st): State<Api<B>>,
    a: Authed,
    Body(req): Body<ResumeRequest>,
) -> Result<Json<HaltsView>, ApiError> {
    let u = require_pin(&st, &a, req.pin).await?;
    let scope = scope_of(req.scope);
    flush(&st).await;
    if !st.halts.saved() {
        return Err(ApiError::DbUnavailable);
    }
    if st.halts.current().get(scope).is_none() {
        return Ok(Json(view(&st.halts.current(), true)));
    }
    let w = HaltWrite {
        scope,
        action: Action::Resume,
        actor: Actor::User,
        reason: "Resumed from the dashboard".into(),
        by: u.username.clone(),
        via: "dashboard",
    };
    let at = st.backend.record_halt(&w).await?;
    {
        let mut g = st.halts.inner.lock().unwrap();
        g.touched.insert(scope);
        st.halts.apply(
            scope,
            Action::Resume,
            Halt {
                actor: Actor::User,
                reason: w.reason.clone(),
                since_utc: at,
            },
        );
    }
    tracing::warn!(
        event = "RESUME",
        scope = scope.db_name(),
        "entries may start again"
    );
    publish(&st);
    Ok(Json(view(&st.halts.current(), st.halts.saved())))
}
