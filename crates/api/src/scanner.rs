//! The scanner's list and the dates the bots trade around (Stage 5, B52): each morning's suggestions for your approval
//! (UNI-4), with the universe cap they count against (UNI-5); the scanner's filters; earnings dates you enter or
//! correct (Doc 8, 8.11); and splits and dividends entered by hand (Doc 9, 9.7).
//!
//! A suggestion is only a suggestion: nothing is monitored or traded until you approve it, for its own day or standing,
//! with Monitor and Trade as you choose. Earnings dates and corporate actions are the stock's, not an environment's, so
//! they sit outside `/env/{env}/`.

use crate::backend::{
    ActionRecorded, ActionWrite, Backend, Decided, Decision, EarningsChange, IdKind,
};
use crate::problem::ApiError;
use crate::routes::{Authed, Body, date_of, env_of, id_of, missing, require_pin};
use crate::server::Api;
use crate::stocks::{entry_of, needs_monitor, params, refused, universe_full};
use crate::types::{
    ActionKind, CorporateAction, EarningsDate, EarningsList, Env, NewCorporateAction, NewEarnings,
    PickOutcome, PicksDay, PicksReport, PicksSide, ScannerSettings, Scope, SuggestionApproval,
    SuggestionsView, UniverseEntry,
};
use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use chrono::NaiveDate;
use marketdata::scanner::{MAX_SUGGESTIONS, Settings};
use rust_decimal::Decimal;
use std::collections::HashMap;

/// Where each environment's filters live in its settings.
pub const SCANNER_PATH: &str = "$.scanner";
/// Where the universe cap lives in the GLOBAL settings: `{"cap": n}`.
pub const UNIVERSE_PATH: &str = "$.universe";
/// The largest cap: the market data lines left after SPY, QQQ and USD.CAD (Doc 8, 8.4).
pub const MAX_CAP: i32 = MAX_SUGGESTIONS as i32;

fn scope_of(env: Env) -> &'static str {
    env.domain().as_str()
}

/// `GET /api/v1/env/{env}/scanner/suggestions?date=`: the day's list (today in New York unless asked), each bot's
/// best first, with how full the day's universe is.
pub async fn suggestions<B: Backend>(
    State(st): State<Api<B>>,
    _a: Authed,
    Path(env): Path<String>,
    q: Result<Query<HashMap<String, String>>, QueryRejection>,
) -> Result<Json<SuggestionsView>, ApiError> {
    let env = env_of(&env)?;
    let date = date_of("date", params(q)?.get("date"))?;
    let s = st.backend.suggestions(env, date).await?;
    if let Some(other) = s.suggestions.iter().find(|x| x.env != env) {
        return Err(ApiError::internal(format!(
            "the backend returned suggestion {} of another environment",
            other.suggestion_id
        )));
    }
    Ok(Json(SuggestionsView {
        env,
        date: s.date,
        today: s.today,
        suggestions: s.suggestions,
        universe_count: s.universe_count,
        universe_cap: s.universe_cap,
    }))
}

/// The most days the picks report covers, and the days it covers unless asked.
pub const REPORT_MAX_DAYS: u32 = 90;
pub const REPORT_DAYS: u32 = 30;

/// A stock's move from its day's open to its close, in percent to two places.
fn move_pct(open: Option<Decimal>, close: Option<Decimal>) -> Option<Decimal> {
    match (open, close) {
        (Some(o), Some(c)) if o > Decimal::ZERO => {
            Some(((c - o) / o * Decimal::ONE_HUNDRED).round_dp(2))
        }
        _ => None,
    }
}

fn side(moves: &[Option<Decimal>]) -> PicksSide {
    let measured: Vec<Decimal> = moves.iter().flatten().copied().collect();
    let n = measured.len();
    PicksSide {
        count: moves.len() as u32,
        measured: n as u32,
        up: measured.iter().filter(|m| **m > Decimal::ZERO).count() as u32,
        avg_move_pct: (n > 0)
            .then(|| (measured.iter().copied().sum::<Decimal>() / Decimal::from(n)).round_dp(2)),
    }
}

/// `GET /api/v1/env/{env}/scanner/picks-report?days=`: Claude's picks beside what it passed on, over the last
/// `days` New York days (30 unless asked, at most 90).
pub async fn picks_report<B: Backend>(
    State(st): State<Api<B>>,
    _a: Authed,
    Path(env): Path<String>,
    q: Result<Query<HashMap<String, String>>, QueryRejection>,
) -> Result<Json<PicksReport>, ApiError> {
    let env = env_of(&env)?;
    let q = params(q)?;
    let days = match crate::routes::given(q.get("days")) {
        None => REPORT_DAYS,
        Some(t) => match t.parse::<u32>() {
            Ok(n) if (1..=REPORT_MAX_DAYS).contains(&n) => n,
            _ => {
                return Err(crate::routes::bad_query(
                    "days",
                    format!("days must be a whole number from 1 to {REPORT_MAX_DAYS}, not {t:?}"),
                ));
            }
        },
    };
    let snap = st.backend.pick_outcomes(env, days).await?;
    let mut days_out: Vec<PicksDay> = Vec::new();
    let (mut all_picked, mut all_passed) = (Vec::new(), Vec::new());
    for o in &snap.rows {
        let m = move_pct(o.open, o.close);
        if o.pick {
            all_picked.push(m);
        } else {
            all_passed.push(m);
        }
        if days_out.last().map(|d| d.date) != Some(o.trading_date) {
            days_out.push(PicksDay {
                date: o.trading_date,
                picked: side(&[]),
                passed: side(&[]),
                stocks: Vec::new(),
            });
        }
        let day = days_out.last_mut().expect("just pushed");
        day.stocks.push(PickOutcome {
            symbol: o.symbol.clone(),
            verdict: if o.pick { "PICK" } else { "PASS" }.into(),
            rank: o.rank,
            status: o.status.clone(),
            move_pct: m,
        });
    }
    for d in &mut days_out {
        let of = |pick: bool| -> Vec<Option<Decimal>> {
            d.stocks
                .iter()
                .filter(|s| (s.verdict == "PICK") == pick)
                .map(|s| s.move_pct)
                .collect()
        };
        (d.picked, d.passed) = (side(&of(true)), side(&of(false)));
    }
    days_out.reverse();
    let (picked, passed) = (side(&all_picked), side(&all_passed));
    let edge_pct = picked
        .avg_move_pct
        .zip(passed.avg_move_pct)
        .map(|(a, b)| a - b);
    Ok(Json(PicksReport {
        env,
        from: snap.from,
        to: snap.to,
        picked,
        passed,
        edge_pct,
        days: days_out,
    }))
}

async fn decided<B: Backend>(
    st: &Api<B>,
    env: Env,
    id: uuid::Uuid,
    d: Decided,
) -> Result<Option<UniverseEntry>, ApiError> {
    match d {
        Decided::Approved(e) => Ok(Some(entry_of(env, *e)?)),
        Decided::Rejected => Ok(None),
        Decided::NoSuchSuggestion => {
            Err(missing(st, env, IdKind::Suggestion, id, "suggestion").await)
        }
        Decided::NotPending(status) => Err(ApiError::fields(
            format!(
                "This suggestion was already decided or has expired: it is {}.",
                status.to_ascii_lowercase().replace('_', " ")
            ),
            Vec::new(),
        )),
        Decided::PastDay => Err(ApiError::fields(
            "This suggestion's day has passed in New York.",
            Vec::new(),
        )),
        Decided::Already => Err(refused(vec![(
            "scope".into(),
            "this bot already has this stock approved for that scope".into(),
        )])),
        Decided::Full(cap) => Err(universe_full(cap)),
    }
}

/// `POST /api/v1/env/{env}/scanner/suggestions/{id}/approve`: approves a pending suggestion for its own day or
/// standing, with Monitor and Trade as given (201, the new approval).
pub async fn approve<B: Backend>(
    State(st): State<Api<B>>,
    a: Authed,
    Path((env, id)): Path<(String, String)>,
    Body(req): Body<SuggestionApproval>,
) -> Result<Response, ApiError> {
    let (env, id) = (env_of(&env)?, id_of(&id)?);
    needs_monitor(req.can_monitor, req.can_trade)?;
    let d = Decision {
        username: a.username,
        env,
        suggestion_id: id,
        approve: Some((req.scope == Scope::Standing, req.can_monitor, req.can_trade)),
    };
    let r = st.backend.decide(&d).await?;
    match decided(&st, env, id, r).await? {
        Some(e) => {
            tracing::info!(event = "UNIVERSE_APPROVED", env = env.as_path(), symbol = %e.stock.symbol,
                bot = %e.bot_id, can_trade = e.can_trade, suggestion = %id, "a scanner suggestion was approved");
            Ok((StatusCode::CREATED, Json(e)).into_response())
        }
        None => Err(ApiError::internal("an approval that approved nothing")),
    }
}

/// `POST /api/v1/env/{env}/scanner/suggestions/{id}/reject`: rejects a pending suggestion (204).
pub async fn reject<B: Backend>(
    State(st): State<Api<B>>,
    a: Authed,
    Path((env, id)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let (env, id) = (env_of(&env)?, id_of(&id)?);
    let d = Decision {
        username: a.username,
        env,
        suggestion_id: id,
        approve: None,
    };
    let r = st.backend.decide(&d).await?;
    decided(&st, env, id, r).await?;
    tracing::info!(event = "SCANNER_REJECTED", env = env.as_path(), suggestion = %id, "a scanner suggestion was rejected");
    Ok(StatusCode::NO_CONTENT)
}

fn settings_view(s: &Settings, cap: i32) -> ScannerSettings {
    ScannerSettings {
        scan_codes: s.scan_codes.clone(),
        location: s.location.clone(),
        min_price_usd: s.min_price_usd,
        max_price_usd: s.max_price_usd,
        min_avg_dollar_volume_usd: s.min_avg_dollar_volume_usd,
        min_atr_pct: s.min_atr_pct,
        max_atr_pct: s.max_atr_pct,
        skip_earnings_within_days: s.skip_earnings_within_days,
        max_suggestions: s.max_suggestions,
        universe_cap: cap,
        ai_picks: s.ai_picks,
        ai_max_picks: s.ai_max_picks,
        pin: None,
    }
}

async fn current<B: Backend>(st: &Api<B>, env: Env) -> Result<(Settings, i32), ApiError> {
    let text = st
        .backend
        .settings_part(scope_of(env), SCANNER_PATH)
        .await?;
    let s = Settings::from_json(text.as_deref()).map_err(ApiError::internal)?;
    let cap = st
        .backend
        .settings_part("GLOBAL", UNIVERSE_PATH)
        .await?
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v["cap"].as_i64())
        .and_then(|c| i32::try_from(c).ok())
        .unwrap_or(store::stocks::DEFAULT_UNIVERSE_CAP);
    Ok((s, cap))
}

/// `GET /api/v1/env/{env}/scanner/settings`: the environment's filters, and the cap all three share.
pub async fn settings<B: Backend>(
    State(st): State<Api<B>>,
    _a: Authed,
    Path(env): Path<String>,
) -> Result<Json<ScannerSettings>, ApiError> {
    let env = env_of(&env)?;
    let (s, cap) = current(&st, env).await?;
    Ok(Json(settings_view(&s, cap)))
}

/// `PUT /api/v1/env/{env}/scanner/settings`: new filters for the next morning's scan, and the cap. Each part that
/// changes is a new settings version with its audit row; one that doesn't change writes nothing.
pub async fn save_settings<B: Backend>(
    State(st): State<Api<B>>,
    a: Authed,
    Path(env): Path<String>,
    Body(req): Body<ScannerSettings>,
) -> Result<Json<ScannerSettings>, ApiError> {
    let env = env_of(&env)?;
    let new = Settings {
        scan_codes: req
            .scan_codes
            .iter()
            .map(|c| c.trim().to_ascii_uppercase())
            .collect(),
        location: req.location.trim().to_ascii_uppercase(),
        min_price_usd: req.min_price_usd.normalize(),
        max_price_usd: req.max_price_usd.normalize(),
        min_avg_dollar_volume_usd: req.min_avg_dollar_volume_usd.normalize(),
        min_atr_pct: req.min_atr_pct.normalize(),
        max_atr_pct: req.max_atr_pct.normalize(),
        skip_earnings_within_days: req.skip_earnings_within_days,
        max_suggestions: req.max_suggestions,
        ai_picks: req.ai_picks,
        ai_max_picks: req.ai_max_picks,
    };
    let mut problems: Vec<(String, String)> = new
        .problems()
        .into_iter()
        .map(|(f, p)| (f.to_string(), p))
        .collect();
    if !(1..=MAX_CAP).contains(&req.universe_cap) {
        problems.push((
            "universeCap".into(),
            format!("the universe cap must be from 1 to {MAX_CAP} stocks"),
        ));
    }
    if !problems.is_empty() {
        return Err(refused(problems));
    }
    let (was, was_cap) = current(&st, env).await?;
    // Letting Claude approve stocks where a broker account trades loosens a rule, so it takes your PIN, as raising a
    // limit does. Turning it off, or anything in Virtual, doesn't.
    if new.ai_picks && !was.ai_picks && env != Env::Virtual {
        require_pin(&st, &a, req.pin.clone()).await?;
    }
    if was != new {
        let json = serde_json::to_string(&new).map_err(|e| ApiError::internal(e.to_string()))?;
        st.backend
            .save_settings_part(
                &a.username,
                scope_of(env),
                SCANNER_PATH,
                &json,
                "SCANNER_SETTINGS_CHANGED",
            )
            .await?;
        tracing::info!(
            event = "SCANNER_SETTINGS_CHANGED",
            env = env.as_path(),
            "the scanner's filters were changed"
        );
    }
    if was_cap != req.universe_cap {
        let json = serde_json::json!({ "cap": req.universe_cap }).to_string();
        st.backend
            .save_settings_part(
                &a.username,
                "GLOBAL",
                UNIVERSE_PATH,
                &json,
                "UNIVERSE_CAP_CHANGED",
            )
            .await?;
        tracing::info!(
            event = "UNIVERSE_CAP_CHANGED",
            from = was_cap,
            to = req.universe_cap,
            "the universe cap was changed"
        );
    }
    let (s, cap) = current(&st, env).await?;
    Ok(Json(settings_view(&s, cap)))
}

/// `GET /api/v1/earnings?from=&instrumentId=`: the dates in force from `from` (today in New York) on, for every stock
/// or one, with the feed's newest fetch.
pub async fn earnings<B: Backend>(
    State(st): State<Api<B>>,
    _a: Authed,
    q: Result<Query<HashMap<String, String>>, QueryRejection>,
) -> Result<Json<EarningsList>, ApiError> {
    let q = params(q)?;
    let from = date_of("from", q.get("from"))?;
    let instrument = match crate::routes::given(q.get("instrumentId")) {
        None => None,
        Some(t) => Some(id_of(t).map_err(|_| {
            crate::routes::bad_query("instrumentId", format!("{t:?} is not an id"))
        })?),
    };
    let e = st.backend.earnings(from, instrument).await?;
    Ok(Json(EarningsList {
        from: e.from,
        dates: e.dates,
        last_fetch_utc: e.last_fetch.map(|(t, _)| t),
        last_fetch_failed: e.last_fetch.is_some_and(|(_, ok)| !ok),
    }))
}

fn earnings_change(c: EarningsChange) -> Result<EarningsDate, ApiError> {
    match c {
        EarningsChange::Done(e) => Ok(*e),
        EarningsChange::NoSuchStock => Err(ApiError::NotFound("stock")),
        EarningsChange::NoSuchDate => Err(ApiError::NotFound("earnings date of yours")),
        EarningsChange::PastDay => Err(refused(vec![(
            "date".into(),
            "that date has already passed in New York".into(),
        )])),
    }
}

/// `POST /api/v1/earnings`: enters or corrects a stock's date and timing (200, the date in force). Yours replaces the
/// feed's for that quarter.
pub async fn enter<B: Backend>(
    State(st): State<Api<B>>,
    a: Authed,
    Body(req): Body<NewEarnings>,
) -> Result<Json<EarningsDate>, ApiError> {
    let e = earnings_change(
        st.backend
            .enter_earnings(&a.username, req.instrument_id, req.date, req.timing)
            .await?,
    )?;
    tracing::info!(event = "EARNINGS_ENTERED", symbol = %e.stock.symbol, date = %e.date,
        timing = e.timing.db_name(), "an earnings date was entered");
    Ok(Json(e))
}

/// `DELETE /api/v1/earnings/{instrumentId}/{date}`: withdraws one of your dates (204): the feed's apply again.
pub async fn withdraw<B: Backend>(
    State(st): State<Api<B>>,
    a: Authed,
    Path((instrument, date)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let instrument = id_of(&instrument)?;
    let date = NaiveDate::parse_from_str(&date, "%Y-%m-%d").map_err(|_| {
        ApiError::validation(
            StatusCode::BAD_REQUEST,
            format!("{date:?} is not a date such as 2026-12-08"),
        )
    })?;
    let e = earnings_change(
        st.backend
            .withdraw_earnings(&a.username, instrument, date)
            .await?,
    )?;
    tracing::info!(event = "EARNINGS_WITHDRAWN", symbol = %e.stock.symbol, date = %e.date,
        "an earnings date was withdrawn");
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/v1/corporate-actions?from=`: splits and dividends with an ex-date or pay date from `from` on, every
/// one when it isn't given.
pub async fn actions<B: Backend>(
    State(st): State<Api<B>>,
    _a: Authed,
    q: Result<Query<HashMap<String, String>>, QueryRejection>,
) -> Result<Json<Vec<CorporateAction>>, ApiError> {
    let from = date_of("from", params(q)?.get("from"))?;
    Ok(Json(st.backend.corporate_actions(from).await?))
}

/// The largest ratio or cash a column holds: DECIMAL(18,8) and DECIMAL(18,6).
const MAX_RATIO_DP: u32 = 8;
const MAX_CASH_DP: u32 = 6;

/// `POST /api/v1/corporate-actions`: records a split or a dividend (201). A split needs its ratio (new shares for each
/// old one) and no cash; a dividend needs its cash per share, currency and pay date, on or after the ex-date.
pub async fn record<B: Backend>(
    State(st): State<Api<B>>,
    a: Authed,
    Body(req): Body<NewCorporateAction>,
) -> Result<Response, ApiError> {
    let mut p: Vec<(String, String)> = Vec::new();
    let currency = req
        .currency
        .as_deref()
        .map(|c| c.trim().to_ascii_uppercase())
        .filter(|c| !c.is_empty());
    match req.kind {
        ActionKind::Split => {
            match req.split_ratio {
                None => p.push(("splitRatio".into(), "a split needs its ratio".into())),
                Some(r) if r <= Decimal::ZERO || r == Decimal::ONE => p.push((
                    "splitRatio".into(),
                    "the ratio is new shares for each old one, above 0 and not 1".into(),
                )),
                Some(r)
                    if r.normalize().scale() > MAX_RATIO_DP
                        || r >= Decimal::from(10_000_000_000i64) =>
                {
                    p.push((
                        "splitRatio".into(),
                        format!(
                            "the ratio has more than {MAX_RATIO_DP} decimal places or is too large"
                        ),
                    ))
                }
                Some(_) => {}
            }
            if req.cash_per_share.is_some() {
                p.push((
                    "cashPerShare".into(),
                    "a split has no cash per share".into(),
                ));
            }
            if currency.is_some() {
                p.push(("currency".into(), "a split has no currency".into()));
            }
        }
        ActionKind::Dividend => {
            match req.cash_per_share {
                None => p.push((
                    "cashPerShare".into(),
                    "a dividend needs its cash per share".into(),
                )),
                Some(c) if c <= Decimal::ZERO => p.push((
                    "cashPerShare".into(),
                    "the cash per share must be above 0".into(),
                )),
                Some(c) if c.normalize().scale() > MAX_CASH_DP || c >= Decimal::from(1_000_000_000_000i64) => {
                    p.push((
                        "cashPerShare".into(),
                        format!("the cash per share has more than {MAX_CASH_DP} decimal places or is too large"),
                    ))
                }
                Some(_) => {}
            }
            if !matches!(currency.as_deref(), Some("USD" | "CAD")) {
                p.push((
                    "currency".into(),
                    "a dividend's currency must be USD or CAD".into(),
                ));
            }
            match req.pay_date {
                None => p.push(("payDate".into(), "a dividend needs its pay date".into())),
                Some(d) if d < req.ex_date => p.push((
                    "payDate".into(),
                    "the pay date can't be before the ex-date".into(),
                )),
                Some(_) => {}
            }
            if req.split_ratio.is_some() {
                p.push(("splitRatio".into(), "a dividend has no split ratio".into()));
            }
        }
    }
    if !p.is_empty() {
        return Err(refused(p));
    }
    let w = ActionWrite {
        username: a.username,
        instrument_id: req.instrument_id,
        kind: req.kind,
        ex_date: req.ex_date,
        pay_date: req.pay_date,
        split_ratio: req.split_ratio.map(|r| r.normalize()),
        cash_per_share: req.cash_per_share.map(|c| c.normalize()),
        currency,
    };
    match st.backend.record_action(&w).await? {
        ActionRecorded::Done(a) => {
            tracing::info!(event = "CORPORATE_ACTION_RECORDED", symbol = %a.stock.symbol,
                kind = a.kind.db_name(), ex_date = %a.ex_date, "a corporate action was recorded");
            Ok((StatusCode::CREATED, Json(*a)).into_response())
        }
        ActionRecorded::Already => Err(refused(vec![(
            "exDate".into(),
            format!(
                "this stock already has a {} on {}",
                w.kind.db_name().to_ascii_lowercase(),
                w.ex_date
            ),
        )])),
        ActionRecorded::NoSuchStock => Err(ApiError::NotFound("stock")),
    }
}
