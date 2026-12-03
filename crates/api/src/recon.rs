//! The reconciliation screen (Doc 5, 5.3; Doc 8, 8.8): `/api/v1/env/{env}/reconciliation` for Paper and Live.
//!
//! The screen shows the checks of the account against IBKR and the differences still open, and it is where you
//! settle what the platform won't settle itself: resolve a difference, mark shares as yours, take IBKR's cash
//! figure, say an order of yours is gone, and let the account trade again after a position nobody explained.
//!
//! The database keeps the checks, the differences and your shares; the trading day keeps the rest in memory. A
//! [`DeskLink`] joins the two: the routes send the day an [`Ask`], as they tell it about a halt, and the day
//! publishes its [`DeskState`]. Asking for a check needs no PIN, because it only reads IBKR. Everything else takes
//! the PIN: each lets the bot trade again or changes what it believes it owns. Each of those is audited here,
//! where you did it, before the day hears of it.
//!
//! The blueprint names the screen and what is resolved on it; the routes and their shapes are this build's own.

use crate::backend::{Backend, HoldingMarked, ReconSnapshot};
use crate::problem::ApiError;
use crate::routes::{Authed, Body, Watching, env_of, id_of, require_pin};
use crate::server::Api;
use crate::types::{
    ClearOrderBlockRequest, Env, MarkHoldingRequest, ReconAccount, ReconCheck, ReconDifference,
    ReconHolding, ReconPinRequest, ReconciliationView, ResolveDifferenceRequest,
};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use rust_decimal::Decimal;
use std::sync::Arc;
use tokio::sync::{broadcast, watch};
use uuid::Uuid;

/// How many checks the screen lists.
pub const CHECKS: i64 = 20;
/// `trd.ReconciliationDiff.Resolution` and `trd.ManualHolding.Note` hold this many characters.
pub const MAX_NOTE: usize = 400;
/// `ref.Instrument.Symbol` holds this many.
pub const MAX_SYMBOL: usize = 32;

/// What the screen asks of an environment's trading day.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ask {
    /// Check the account against IBKR now.
    Check,
    /// The differences or your shares changed in the database: read them again, then check.
    Reload,
    /// Take IBKR's US dollar balance as the books' own, then check.
    TakeCash { by: String },
    /// The order of yours for this stock is gone: its entries may start again.
    ClearOrderBlock { symbol: String, by: String },
    /// The position nobody explained is settled: the account may trade again.
    Resume { by: String },
    /// A hold the dashboard's panel clears (`engine::bot::Trigger::code`), and who cleared it: see
    /// [`crate::holds`]. Virtual's day takes this ask and no other.
    ClearHold { trigger: String, by: String },
}

/// What an environment's trading day tells the screen.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeskState {
    pub running: bool,
    /// Sorted.
    pub blocked_by_your_orders: Vec<String>,
    /// The bot waits for you because a check found a difference.
    pub mismatch: bool,
    /// The bot waits for you because a check found a position or a fill no order of its own explains.
    pub unexpected: bool,
    /// The holds the dashboard's panel clears that are raised now, by their codes, in the engine's order.
    pub holds: Vec<String>,
}

/// One environment's link between the screen and its trading day. Cloning it is cheap.
#[derive(Clone)]
pub struct DeskLink {
    asks: broadcast::Sender<Ask>,
    state: Arc<watch::Sender<DeskState>>,
}

impl Default for DeskLink {
    fn default() -> Self {
        DeskLink {
            asks: broadcast::channel(64).0,
            state: Arc::new(watch::channel(DeskState::default()).0),
        }
    }
}

impl DeskLink {
    /// The trading day's end: every ask from now on. One that falls behind by more than 64 sees `Lagged`, and
    /// should read everything again.
    pub fn listen(&self) -> broadcast::Receiver<Ask> {
        self.asks.subscribe()
    }

    /// The trading day says how it stands.
    pub fn publish(&self, s: DeskState) {
        self.state.send_if_modified(|now| {
            if *now == s {
                return false;
            }
            *now = s;
            true
        });
    }

    /// What the day last said. It counts as running only while something listens: a day that died without
    /// saying so isn't running.
    pub fn state(&self) -> DeskState {
        let mut s = self.state.borrow().clone();
        s.running = s.running && self.asks.receiver_count() > 0;
        if !s.running {
            s = DeskState::default();
        }
        s
    }

    /// Sends the day an ask. False when no day is running to take it.
    pub fn ask(&self, a: Ask) -> bool {
        self.state().running && self.asks.send(a).is_ok()
    }
}

/// Each environment's link to its trading day. The reconciliation screen uses Paper's and Live's; the hold panel
/// uses all three.
#[derive(Clone, Default)]
pub struct Desks {
    pub paper: DeskLink,
    pub live: DeskLink,
    /// Virtual's: only the hold panel's asks.
    pub simulated: DeskLink,
}

impl Desks {
    /// The environment's day, for the hold panel.
    pub fn day(&self, env: Env) -> &DeskLink {
        match env {
            Env::Virtual => &self.simulated,
            Env::Paper => &self.paper,
            Env::Live => &self.live,
        }
    }

    /// Virtual has none: its account is simulated, with no broker to check it against.
    pub fn of(&self, env: Env) -> Option<&DeskLink> {
        match env {
            Env::Virtual => None,
            Env::Paper => Some(&self.paper),
            Env::Live => Some(&self.live),
        }
    }
}

fn link<'a, B>(st: &'a Api<B>, env: &str) -> Result<(Env, &'a DeskLink), ApiError> {
    let env = env_of(env)?;
    match st.desks.of(env) {
        Some(l) => Ok((env, l)),
        None => Err(ApiError::validation(
            StatusCode::BAD_REQUEST,
            "Virtual has no broker to reconcile with: use paper or live",
        )),
    }
}

fn not_running(env: Env) -> ApiError {
    let name = match env {
        Env::Virtual => "Virtual",
        Env::Paper => "Paper",
        Env::Live => "Live",
    };
    ApiError::validation(
        StatusCode::CONFLICT,
        format!(
            "{name}'s trading day isn't running, so there is nothing to ask IBKR with: start it, then try again"
        ),
    )
}

fn view_of(env: Env, state: DeskState, snap: Option<ReconSnapshot>) -> ReconciliationView {
    let (account, differences, holdings, checks) = match snap {
        None => (None, vec![], vec![], vec![]),
        Some(s) => (
            Some(ReconAccount {
                account_id: Uuid::from_u128(s.account.account_id),
                name: s.account.name,
                broker_code: s.account.broker_code,
            }),
            s.open
                .into_iter()
                .map(|d| ReconDifference {
                    diff_id: Uuid::from_u128(d.diff_id),
                    run_id: Uuid::from_u128(d.run_id),
                    trigger: d.trigger,
                    found_utc: d.found_utc,
                    kind: d.kind,
                    symbol: d.symbol,
                    expected: d.expected,
                    actual: d.actual,
                })
                .collect(),
            s.holdings
                .into_iter()
                .map(|h| ReconHolding {
                    symbol: h.symbol,
                    qty: h.qty,
                    marked_by: h.marked_by,
                    note: h.note,
                    marked_utc: h.marked_utc,
                })
                .collect(),
            s.runs
                .into_iter()
                .map(|r| ReconCheck {
                    run_id: Uuid::from_u128(r.run_id),
                    trigger: r.trigger,
                    started_utc: r.started_utc,
                    finished_utc: r.finished_utc,
                    result: r.result,
                    diff_count: r.diff_count,
                })
                .collect(),
        ),
    };
    ReconciliationView {
        env,
        account,
        running: state.running,
        mismatch: state.mismatch,
        unexpected: state.unexpected,
        blocked_by_your_orders: state.blocked_by_your_orders,
        differences,
        holdings,
        checks,
    }
}

async fn answer<B: Backend>(
    st: &Api<B>,
    env: Env,
    l: &DeskLink,
) -> Result<Json<ReconciliationView>, ApiError> {
    let snap = st.backend.reconciliation(env, CHECKS).await?;
    Ok(Json(view_of(env, l.state(), snap)))
}

fn field(name: &str, detail: impl Into<String>) -> ApiError {
    ApiError::fields(detail, vec![name.to_string()])
}

/// A symbol as the database spells it: trimmed, in capitals.
fn symbol_of(text: &str) -> Result<String, ApiError> {
    let s = text.trim().to_uppercase();
    if s.is_empty() || s.chars().count() > MAX_SYMBOL {
        return Err(field(
            "symbol",
            format!("symbol must have 1 to {MAX_SYMBOL} characters"),
        ));
    }
    Ok(s)
}

/// `GET /api/v1/env/{env}/reconciliation`. The page asks again every few seconds, so asking doesn't keep a session
/// alive.
pub async fn get<B: Backend>(
    State(st): State<Api<B>>,
    _w: Watching,
    Path(env): Path<String>,
) -> Result<Json<ReconciliationView>, ApiError> {
    let (env, l) = link(&st, &env)?;
    answer(&st, env, l).await
}

/// `POST /api/v1/env/{env}/reconciliation/check`: check the account against IBKR now. No PIN: it only reads.
pub async fn check<B: Backend>(
    State(st): State<Api<B>>,
    _a: Authed,
    Path(env): Path<String>,
) -> Result<Json<ReconciliationView>, ApiError> {
    let (env, l) = link(&st, &env)?;
    if !l.ask(Ask::Check) {
        return Err(not_running(env));
    }
    answer(&st, env, l).await
}

/// `POST /api/v1/env/{env}/reconciliation/differences/{id}/resolve`: you looked into a difference and settled it.
/// The day then checks again, so one IBKR still shows comes back as a new difference.
pub async fn resolve<B: Backend>(
    State(st): State<Api<B>>,
    a: Authed,
    Path((env, id)): Path<(String, String)>,
    Body(req): Body<ResolveDifferenceRequest>,
) -> Result<Json<ReconciliationView>, ApiError> {
    let (env, l) = link(&st, &env)?;
    let id = id_of(&id)?;
    let note = req.note.trim().to_string();
    if note.is_empty() || note.chars().count() > MAX_NOTE {
        return Err(field(
            "note",
            format!("note must say what you found, in 1 to {MAX_NOTE} characters"),
        ));
    }
    let u = require_pin(&st, &a, req.pin).await?;
    if !st
        .backend
        .resolve_difference(env, id, &note, &u.username)
        .await?
    {
        return Err(ApiError::NotFound("open difference"));
    }
    tracing::info!(event = "RECON_DIFF_RESOLVED", env = env.as_path(), diff = %id, "a difference was resolved");
    l.ask(Ask::Reload);
    answer(&st, env, l).await
}

/// `POST /api/v1/env/{env}/reconciliation/holdings`: so many shares of a stock are yours, and the bot leaves them
/// alone; zero says none any more.
pub async fn mark_holding<B: Backend>(
    State(st): State<Api<B>>,
    a: Authed,
    Path(env): Path<String>,
    Body(req): Body<MarkHoldingRequest>,
) -> Result<Json<ReconciliationView>, ApiError> {
    let (env, l) = link(&st, &env)?;
    let symbol = symbol_of(&req.symbol)?;
    let qty = req.qty.normalize();
    if qty < Decimal::ZERO || qty.scale() > 4 || qty >= Decimal::from(1_000_000_000) {
        return Err(field(
            "qty",
            "qty must be zero or more, under a billion, with at most 4 decimals",
        ));
    }
    let note = req
        .note
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_string);
    if note.as_ref().is_some_and(|n| n.chars().count() > MAX_NOTE) {
        return Err(field(
            "note",
            format!("note must have at most {MAX_NOTE} characters"),
        ));
    }
    let u = require_pin(&st, &a, req.pin).await?;
    match st
        .backend
        .mark_holding(env, &symbol, qty, note.as_deref(), &u.username)
        .await?
    {
        HoldingMarked::Done => {}
        HoldingMarked::NoAccount => return Err(ApiError::NotFound("account")),
        HoldingMarked::NoStock => {
            return Err(field(
                "symbol",
                format!("no US stock {symbol} is on file: add it on the Stocks page first"),
            ));
        }
    }
    tracing::info!(event = "SHARES_MARKED_YOURS", env = env.as_path(), symbol = %symbol, qty = %qty, "shares marked as yours");
    l.ask(Ask::Reload);
    answer(&st, env, l).await
}

/// `POST /api/v1/env/{env}/reconciliation/cash`: take IBKR's US dollar balance as the books' own.
pub async fn take_cash<B: Backend>(
    State(st): State<Api<B>>,
    a: Authed,
    Path(env): Path<String>,
    Body(req): Body<ReconPinRequest>,
) -> Result<Json<ReconciliationView>, ApiError> {
    let (env, l) = link(&st, &env)?;
    let u = require_pin(&st, &a, req.pin).await?;
    if !l.state().running {
        return Err(not_running(env));
    }
    st.backend
        .recon_action(env, "RECON_CASH_TAKEN", &u.username, None)
        .await?;
    if !l.ask(Ask::TakeCash { by: u.username }) {
        return Err(not_running(env));
    }
    answer(&st, env, l).await
}

/// `POST /api/v1/env/{env}/reconciliation/order-block/clear`: the order of yours is gone.
pub async fn clear_order_block<B: Backend>(
    State(st): State<Api<B>>,
    a: Authed,
    Path(env): Path<String>,
    Body(req): Body<ClearOrderBlockRequest>,
) -> Result<Json<ReconciliationView>, ApiError> {
    let (env, l) = link(&st, &env)?;
    let symbol = symbol_of(&req.symbol)?;
    let u = require_pin(&st, &a, req.pin).await?;
    if !l.state().blocked_by_your_orders.contains(&symbol) {
        return Err(if l.state().running {
            ApiError::NotFound("stock blocked by an order of yours")
        } else {
            not_running(env)
        });
    }
    st.backend
        .recon_action(env, "ORDER_BLOCK_CLEARED", &u.username, Some(&symbol))
        .await?;
    if !l.ask(Ask::ClearOrderBlock {
        symbol,
        by: u.username,
    }) {
        return Err(not_running(env));
    }
    answer(&st, env, l).await
}

/// `POST /api/v1/env/{env}/reconciliation/resume`: what a check found is settled, so the bot may run again. If
/// IBKR still shows it, the next check stops the bot again.
pub async fn resume<B: Backend>(
    State(st): State<Api<B>>,
    a: Authed,
    Path(env): Path<String>,
    Body(req): Body<ReconPinRequest>,
) -> Result<Json<ReconciliationView>, ApiError> {
    let (env, l) = link(&st, &env)?;
    let u = require_pin(&st, &a, req.pin).await?;
    if !l.state().running {
        return Err(not_running(env));
    }
    st.backend
        .recon_action(env, "RECON_RESUMED", &u.username, None)
        .await?;
    if !l.ask(Ask::Resume { by: u.username }) {
        return Err(not_running(env));
    }
    answer(&st, env, l).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_day_counts_as_running_only_while_it_listens() {
        let l = DeskLink::default();
        assert!(!l.ask(Ask::Check), "nobody runs");
        let mut rx = l.listen();
        assert!(!l.ask(Ask::Check), "listening, but it hasn't said it runs");
        let up = DeskState {
            running: true,
            blocked_by_your_orders: vec!["AAPL".into()],
            mismatch: false,
            unexpected: true,
            holds: vec![],
        };
        l.publish(up.clone());
        assert_eq!(l.state(), up);
        assert!(l.ask(Ask::Reload));
        assert_eq!(rx.try_recv().unwrap(), Ask::Reload);
        // The day died without a word: what it last said no longer counts.
        drop(rx);
        assert_eq!(l.state(), DeskState::default());
        assert!(!l.ask(Ask::Check));
    }

    #[test]
    fn virtual_has_no_link_and_the_others_have_their_own() {
        let d = Desks::default();
        assert!(d.of(Env::Virtual).is_none());
        let _paper = d.paper.listen();
        d.paper.publish(DeskState {
            running: true,
            ..DeskState::default()
        });
        assert!(d.of(Env::Paper).unwrap().state().running);
        assert!(!d.of(Env::Live).unwrap().state().running);
    }
}
