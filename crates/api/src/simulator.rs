//! The simulator's settings on the API (Doc 9, 9.10): the fill model's four settings and the regulatory fee rates
//! that Virtual's fills, and Paper's and Live's shadow predictions, are made with, and the IBKR price plan that
//! Virtual's commissions and every environment's cost check count on.
//!
//! * **Reading** needs a session. **Changing** takes the PIN: a change starts a new simulator version, and the
//!   promotion check counts only the Virtual sessions on the newest version (Doc 9, 9.11).
//! * Until you save any, the simulator runs on its built-in defaults, version `sim-2`.
//! * A change is a new version of Virtual's settings with its audit row ([`store::simulator::CHANGED`]); saving
//!   the values already in force writes nothing. The trading day reads them every few seconds and uses them at
//!   once if Virtual hasn't sent an order yet in this run of the service, otherwise from the next open, so one
//!   session's fills are never of two versions.
//!
//! Choices of mine, where the blueprint is silent: one set of settings for all three environments, kept in
//! Virtual's settings; the tick size isn't a setting, because US stocks above a dollar trade in cents.

use crate::backend::Backend;
use crate::problem::ApiError;
use crate::routes::{Authed, Body, require_pin};
use crate::server::Api;
use crate::types::{PricePlan, SimulatorRequest, SimulatorView};
use axum::Json;
use axum::extract::State;
use sim::costs::Plan;
use sim::model::{DEFAULT_VERSION, Model};
use store::simulator::{CHANGED, PATH, SCOPE, parse, to_json};

/// The settings saved now: the defaults when none are.
pub async fn current<B: Backend>(st: &Api<B>) -> Result<Model, ApiError> {
    let part = st.backend.settings_part(SCOPE, PATH).await?;
    parse(part.as_deref()).map_err(ApiError::internal)
}

pub fn view(m: &Model) -> SimulatorView {
    let p = &m.params;
    let r = &m.reg;
    SimulatorView {
        version: m.version(),
        is_default: m.version() == DEFAULT_VERSION,
        arrival_ms: p.arrival_ms,
        stop_ms: p.stop_ms,
        impact_ticks: p.impact_ticks,
        queue_fraction: p.queue_fraction.normalize(),
        sec_rate: r.sec_rate.normalize(),
        taf_per_share: r.taf_per_share.normalize(),
        taf_max: r.taf_max.map(|t| t.normalize()),
        cat_per_share: r.cat_per_share.normalize(),
        plan: match m.plan {
            Plan::Fixed => PricePlan::Fixed,
            Plan::Tiered => PricePlan::Tiered,
        },
    }
}

/// `GET /api/v1/simulator`: the settings in force and their version.
pub async fn get<B: Backend>(
    State(st): State<Api<B>>,
    _a: Authed,
) -> Result<Json<SimulatorView>, ApiError> {
    Ok(Json(view(&current(&st).await?)))
}

/// `PUT /api/v1/simulator`: new settings, with the PIN. Every setting is given; the tick size keeps its own.
pub async fn put<B: Backend>(
    State(st): State<Api<B>>,
    a: Authed,
    Body(req): Body<SimulatorRequest>,
) -> Result<Json<SimulatorView>, ApiError> {
    let mut new = Model::default();
    new.params.arrival_ms = req.arrival_ms;
    new.params.stop_ms = req.stop_ms;
    new.params.impact_ticks = req.impact_ticks;
    new.params.queue_fraction = req.queue_fraction;
    new.reg.sec_rate = req.sec_rate;
    new.reg.taf_per_share = req.taf_per_share;
    new.reg.taf_max = req.taf_max;
    new.reg.cat_per_share = req.cat_per_share;
    new.plan = match req.plan {
        PricePlan::Fixed => Plan::Fixed,
        PricePlan::Tiered => Plan::Tiered,
    };
    let problems = new.problems();
    if let Some((name, why)) = problems.first() {
        return Err(ApiError::fields(
            format!("{name} {why}"),
            problems.iter().map(|(n, _)| (*n).to_string()).collect(),
        ));
    }
    let u = require_pin(&st, &a, req.pin).await?;
    let was = current(&st).await?;
    if was != new {
        st.backend
            .save_settings_part(&u.username, SCOPE, PATH, &to_json(&new), CHANGED)
            .await?;
        tracing::info!(
            event = "SIM_SETTINGS_CHANGED",
            from = %was.version(),
            to = %new.version(),
            "the simulator's settings were changed"
        );
    }
    Ok(Json(view(&current(&st).await?)))
}
