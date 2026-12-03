//! The cash plan's Settings amount on the API (Paper desk stage, part 6; Doc 5, 5.11; Doc 8, 8.10): the USD a
//! Paper or Live account should hold before the open. When the account holds less, the trading day converts CAD
//! in one USD.CAD order before 9:00. Virtual has none: its simulator converts at each entry (CAP-3).
//!
//! * **Reading** needs a session. **Changing** takes the PIN: the amount lets the bot move your money between
//!   currencies.
//! * **Zero is off**, and it is what an environment has until you set one.
//! * A change is a new settings version with its audit row ([`store::cash_plan::CHANGED`]); a change to the
//!   amount already in force writes nothing. The trading day reads the amount in force every few seconds.

use crate::backend::Backend;
use crate::problem::ApiError;
use crate::routes::{Authed, Body, env_of, require_pin};
use crate::server::Api;
use crate::types::{CashPlanRequest, CashPlanView, Env};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use rust_decimal::Decimal;
use store::cash_plan::{CHANGED, PATH, parse, problem, to_json};

/// Paper or Live, and its settings scope.
fn broker(env: &str) -> Result<(Env, &'static str), ApiError> {
    match env_of(env)? {
        Env::Virtual => Err(ApiError::validation(
            StatusCode::BAD_REQUEST,
            "Virtual has no cash plan: its simulator converts CAD at each entry. Use paper or live",
        )),
        Env::Paper => Ok((Env::Paper, "PAPER")),
        Env::Live => Ok((Env::Live, "LIVE")),
    }
}

async fn current<B: Backend>(st: &Api<B>, scope: &str) -> Result<Decimal, ApiError> {
    let part = st.backend.settings_part(scope, PATH).await?;
    parse(part.as_deref()).map_err(ApiError::internal)
}

fn view(env: Env, usd: Decimal) -> CashPlanView {
    CashPlanView {
        env,
        usd_amount: usd.normalize(),
    }
}

/// `GET /api/v1/env/{env}/cash-plan`: the amount in force; 0 when none was ever set.
pub async fn get<B: Backend>(
    State(st): State<Api<B>>,
    _a: Authed,
    Path(env): Path<String>,
) -> Result<Json<CashPlanView>, ApiError> {
    let (env, scope) = broker(&env)?;
    Ok(Json(view(env, current(&st, scope).await?)))
}

/// `PUT /api/v1/env/{env}/cash-plan`: a new amount, with the PIN.
pub async fn put<B: Backend>(
    State(st): State<Api<B>>,
    a: Authed,
    Path(env): Path<String>,
    Body(req): Body<CashPlanRequest>,
) -> Result<Json<CashPlanView>, ApiError> {
    let (env, scope) = broker(&env)?;
    if let Some(p) = problem(req.usd_amount) {
        return Err(ApiError::fields(p, vec!["usdAmount".into()]));
    }
    let u = require_pin(&st, &a, req.pin).await?;
    let new = req.usd_amount.normalize();
    let was = current(&st, scope).await?;
    if was != new {
        st.backend
            .save_settings_part(&u.username, scope, PATH, &to_json(new), CHANGED)
            .await?;
        tracing::info!(
            event = "CASH_PLAN_CHANGED",
            env = env.as_path(),
            from = %was,
            to = %new,
            "the cash plan's amount was changed"
        );
    }
    Ok(Json(view(env, current(&st, scope).await?)))
}
