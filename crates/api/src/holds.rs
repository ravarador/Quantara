//! The hold panel (Doc 5, 5.3): `GET /api/v1/env/{env}/holds` and `POST /api/v1/env/{env}/holds/clear`.
//!
//! Some triggers need you and have no screen of their own: the drawdown limit, a stop IBKR didn't confirm in time,
//! and a fault in the account's actor. The panel lists the ones raised now and clears one with the PIN: the trigger
//! is resolved in the trading day, and the bot runs again unless something else still holds it. An account fault
//! is cleared only after a clean reconciliation; when the day refuses, it says why in an alert and an audit row.
//!
//! The other triggers that need you are cleared where they belong: a reconciliation's on its screen, a halt on the
//! halt bar, a disarmed Live by arming it. This route refuses them.
//!
//! The blueprint says these triggers need you and that you resume with the PIN; the panel, its routes and their
//! shapes are this build's own.

use crate::backend::Backend;
use crate::problem::ApiError;
use crate::recon::{Ask, DeskLink};
use crate::routes::{Authed, Body, Watching, env_of, require_pin};
use crate::server::Api;
use crate::types::{ClearHoldRequest, Env, HoldsView};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use engine::bot::Trigger;

fn view_of(env: Env, l: &DeskLink) -> HoldsView {
    let s = l.state();
    HoldsView {
        env,
        running: s.running,
        holds: s.holds,
    }
}

fn name(env: Env) -> &'static str {
    match env {
        Env::Virtual => "Virtual",
        Env::Paper => "Paper",
        Env::Live => "Live",
    }
}

/// `GET /api/v1/env/{env}/holds`. The panel asks every few seconds, so asking doesn't keep a session alive.
pub async fn get<B: Backend>(
    State(st): State<Api<B>>,
    _w: Watching,
    Path(env): Path<String>,
) -> Result<Json<HoldsView>, ApiError> {
    let env = env_of(&env)?;
    Ok(Json(view_of(env, st.desks.day(env))))
}

/// `POST /api/v1/env/{env}/holds/clear`: you looked into the hold, and the bot may run again. The answer is the
/// panel as it stands when the ask is sent; the day clears the hold a moment later.
pub async fn clear<B: Backend>(
    State(st): State<Api<B>>,
    a: Authed,
    Path(env): Path<String>,
    Body(req): Body<ClearHoldRequest>,
) -> Result<Json<HoldsView>, ApiError> {
    let env = env_of(&env)?;
    let hold = req.hold.trim().to_string();
    match Trigger::from_code(&hold) {
        Some(t) if t.cleared_on_dashboard() => {}
        Some(_) => {
            return Err(ApiError::fields(
                format!(
                    "{hold} isn't cleared here: a reconciliation's holds are on its screen, a halt is resumed on the halt bar, and Live is armed on its page"
                ),
                vec!["hold".into()],
            ));
        }
        None => {
            return Err(ApiError::fields(
                format!("{hold} isn't a hold"),
                vec!["hold".into()],
            ));
        }
    }
    let l = st.desks.day(env);
    let u = require_pin(&st, &a, req.pin).await?;
    let s = l.state();
    if !s.running {
        return Err(ApiError::validation(
            StatusCode::CONFLICT,
            format!(
                "{}'s trading day isn't running, so there is no hold to clear: start it, then try again",
                name(env)
            ),
        ));
    }
    if !s.holds.contains(&hold) {
        return Err(ApiError::validation(
            StatusCode::CONFLICT,
            format!("{hold} isn't holding {}'s bot now", name(env)),
        ));
    }
    st.backend.hold_cleared(env, &u.username, &hold).await?;
    if !l.ask(Ask::ClearHold {
        trigger: hold,
        by: u.username,
    }) {
        return Err(ApiError::validation(
            StatusCode::CONFLICT,
            format!("{}'s trading day stopped before it heard you", name(env)),
        ));
    }
    Ok(Json(view_of(env, l)))
}
