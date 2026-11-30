//! Live arming on the API (ENV-5; Doc 4, 4.3 and 4.4; Doc 1, criterion 9): `GET /api/v1/env/live/arming`,
//! `POST /api/v1/env/live/arm` with `ARM LIVE` and the PIN, and `POST /api/v1/env/live/disarm`.
//!
//! [`LiveArming`] holds the arming in memory and tells whatever trades Live at once ([`LiveArming::subscribe`]). It
//! starts disarmed with every start of the service and nothing loads it back, so a restart always leaves Live
//! disarmed. Arming raises risk, so it takes the confirmation, the PIN and the database, whose audit row is written
//! before Live is armed. Disarming lowers it: no PIN, it applies at once even with the database away, and its row is
//! saved once the database answers, before any new arming. At 5:00 PM in New York the service disarms Live itself
//! ([`run`]); between that moment and the next look, the arming already counts as ended.

use crate::backend::{ArmingWrite, Backend, BackendError};
use crate::problem::ApiError;
use crate::routes::{Authed, Body, Watching, require_pin};
use crate::server::Api;
use crate::types::{ArmRequest, ArmingView, StatusReport, WsType};
use crate::ws::Event;
use axum::Json;
use axum::extract::State;
use chrono::{DateTime, Utc};
use ops::arming::{Arming, Disarm};
use ops::audit::Actor;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;

/// How often [`run`] looks for 5:00 PM and for disarms still to save.
pub const LOOK_EVERY: Duration = Duration::from_secs(1);

/// What the Live entries gate says while Live isn't armed.
pub const NOT_ARMED: &str = "Live isn't armed: arm it with your PIN and ARM LIVE";

/// The time the arming goes by: the PC's clock in the service, one the tests move by hand.
pub type Clock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

/// Live's arming, shared by the routes, the 5:00 PM loop and whatever trades Live. Cloning it is cheap.
#[derive(Clone)]
pub struct LiveArming {
    tx: Arc<watch::Sender<Arming>>,
    /// Audit rows still to save, oldest first: only disarms wait, an arming is saved before it applies.
    pending: Arc<Mutex<VecDeque<ArmingWrite>>>,
    clock: Clock,
}

impl Default for LiveArming {
    fn default() -> Self {
        LiveArming::new()
    }
}

impl LiveArming {
    /// Disarmed, as every start is, on the PC's clock.
    pub fn new() -> LiveArming {
        LiveArming::with_clock(Arc::new(Utc::now))
    }

    /// Disarmed, on another clock.
    pub fn with_clock(clock: Clock) -> LiveArming {
        let (tx, _) = watch::channel(Arming::disarmed());
        LiveArming {
            tx: Arc::new(tx),
            pending: Arc::new(Mutex::new(VecDeque::new())),
            clock,
        }
    }

    /// The time on this arming's clock.
    pub fn now(&self) -> DateTime<Utc> {
        (self.clock)()
    }

    /// Every change, the moment it applies.
    pub fn subscribe(&self) -> watch::Receiver<Arming> {
        self.tx.subscribe()
    }

    pub fn current(&self) -> Arming {
        self.tx.borrow().clone()
    }

    pub fn is_armed(&self, now: DateTime<Utc>) -> bool {
        self.tx.borrow().is_armed(now)
    }

    /// Whether every disarm has been saved.
    pub fn saved(&self) -> bool {
        self.pending.lock().unwrap().is_empty()
    }

    /// Disarms at once and queues its row; false when it wasn't armed, which writes nothing.
    fn disarm_now(&self, actor: Actor, by: &str, why: Disarm) -> bool {
        let mut pending = self.pending.lock().unwrap();
        let mut was = false;
        self.tx.send_if_modified(|a| {
            was = a.disarm();
            was
        });
        if was {
            pending.push_back(ArmingWrite {
                armed: false,
                actor,
                by: by.to_string(),
                until_utc: None,
                reason: why.words(),
            });
        }
        was
    }
}

pub fn view(a: &Arming, saved: bool, now: DateTime<Utc>) -> ArmingView {
    let armed = a.armed(now);
    ArmingView {
        armed: armed.is_some(),
        by: armed.map(|x| x.by.clone()),
        since_utc: armed.map(|x| x.since_utc),
        until_utc: armed.map(|x| x.until_utc),
        saved,
        now_utc: now,
    }
}

fn current_view<B>(st: &Api<B>) -> ArmingView {
    view(&st.arming.current(), st.arming.saved(), st.arming.now())
}

/// Live's entries gate is closed while Live isn't armed, and says so beside whatever else blocks it.
pub fn close_gate(r: &mut StatusReport, armed: bool) {
    if armed {
        return;
    }
    for g in &mut r.environments {
        if g.env == crate::types::Env::Live {
            g.entries.open = false;
            g.entries.reasons.push(NOT_ARMED.to_string());
        }
    }
}

fn publish<B>(st: &Api<B>) {
    st.hub.publish(Event {
        kind: WsType::Arming,
        env: Some(crate::types::Env::Live),
        symbol: None,
        data: serde_json::to_value(current_view(st)).unwrap_or_default(),
    });
}

/// Saves the disarms waiting, in order. A database that is away keeps the rest; a refusal is a bug, logged, and that
/// row is dropped so it can't hold back the others (Live stays disarmed whatever happens to the row).
pub async fn flush<B: Backend>(st: &Api<B>) {
    loop {
        let Some(w) = st.arming.pending.lock().unwrap().front().cloned() else {
            return;
        };
        match st.backend.record_arming(&w).await {
            Ok(()) => {}
            Err(BackendError::Unavailable(_)) => return,
            Err(e) => {
                tracing::error!(event = "ARMING_SAVE_FAILED", detail = %e, "a disarm couldn't be saved");
            }
        }
        st.arming.pending.lock().unwrap().pop_front();
    }
}

/// Disarms Live at once, for `actor`, and saves the row. Returns whether it was armed.
pub async fn disarm<B: Backend>(st: &Api<B>, actor: Actor, by: &str, why: Disarm) -> bool {
    let was = st.arming.disarm_now(actor, by, why);
    if was {
        tracing::warn!(
            event = "LIVE_DISARMED",
            actor = actor.db_name(),
            reason = why.words(),
            "Live disarmed"
        );
        publish(st);
    }
    flush(st).await;
    was
}

/// `GET /api/v1/env/live/arming`. The page asks every few seconds, so asking doesn't keep a session alive.
pub async fn get<B: Backend>(State(st): State<Api<B>>, _w: Watching) -> Json<ArmingView> {
    Json(current_view(&st))
}

/// `POST /api/v1/env/live/arm`: `ARM LIVE` first, so a typo never costs a PIN try, then the PIN, then the audit row,
/// then Live is armed until the next 5:00 PM in New York.
pub async fn arm<B: Backend>(
    State(st): State<Api<B>>,
    a: Authed,
    Body(req): Body<ArmRequest>,
) -> Result<Json<ArmingView>, ApiError> {
    if !ops::arming::confirmed(&req.confirm) {
        return Err(ApiError::fields(
            format!("type {} exactly to arm Live", ops::arming::CONFIRM),
            vec!["confirm".into()],
        ));
    }
    let u = require_pin(&st, &a, req.pin).await?;
    // The disarms waiting go first, so the log never shows an arming before the disarm it follows.
    flush(&st).await;
    if !st.arming.saved() {
        return Err(ApiError::DbUnavailable);
    }
    let now = st.arming.now();
    let until = ops::arming::disarm_at(now);
    st.backend
        .record_arming(&ArmingWrite {
            armed: true,
            actor: Actor::User,
            by: u.username.clone(),
            until_utc: Some(until),
            reason: "",
        })
        .await?;
    st.arming.tx.send_modify(|x| {
        x.arm(&u.username, now);
    });
    tracing::warn!(event = "LIVE_ARMED", until = %until, "Live armed until 5:00 PM in New York");
    publish(&st);
    Ok(Json(current_view(&st)))
}

/// `POST /api/v1/env/live/disarm`: no PIN, and it works with the database away.
pub async fn disarm_route<B: Backend>(State(st): State<Api<B>>, a: Authed) -> Json<ArmingView> {
    disarm(&st, Actor::User, &a.username, Disarm::User).await;
    Json(current_view(&st))
}

/// Until the service stops: disarms Live at 5:00 PM in New York, with the service's audit row, and saves the disarms
/// that waited for the database.
pub async fn run<B: Backend>(st: Api<B>, every: Duration) {
    let mut tick = tokio::time::interval(every);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let expired = st.arming.current().expired(st.arming.now()).is_some();
        if expired {
            disarm(&st, Actor::System, "", Disarm::FivePm).await;
        } else if !st.arming.saved() {
            flush(&st).await;
        }
    }
}
