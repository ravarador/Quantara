//! The stock screens' routes: search (UNI-1), watchlists (UNI-2), each environment's approved stocks with their
//! monitoring and trading permissions (UNI-3), and a stock's stored bars for its chart (UNI-6).
//!
//! Search and watchlists are yours, not an environment's, so they sit outside `/env/{env}/`; approvals belong to one
//! environment's bot and live under it, refusing another environment's ids as `ENV_MISMATCH` (ENV-2). Nothing here
//! places, cancels or sells anything: taking a stock off a list or revoking it leaves its orders and positions as they
//! are (UNI-2), and an open position is still managed to its exit (Doc 4, 4.4).

use crate::backend::{
    ApprovalWrite, Approved, Backend, Changed, IdKind, ListChange, PriceBar, StockWrite,
};
use crate::problem::ApiError;
use crate::review;
use crate::routes::{Authed, Body, bad_query, code_of, date_of, env_of, given, id_of, missing};
use crate::server::Api;
use crate::types::{
    BarRow, Bars, Env, Interval, NewApproval, NewStock, Permissions, Quote, Scope, Stock,
    StockSearch, UniverseEntry, UniverseView, Watchlist, WatchlistAdd, WatchlistName,
};
use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use rust_decimal::{Decimal, RoundingStrategy};
use std::collections::HashMap;

/// The most stocks one search shows.
pub const SEARCH_LIMIT: usize = 20;
/// The longest search text.
pub const MAX_QUERY: usize = 50;

pub(crate) fn params(
    q: Result<Query<HashMap<String, String>>, QueryRejection>,
) -> Result<HashMap<String, String>, ApiError> {
    q.map(|Query(q)| q)
        .map_err(|e| ApiError::validation(StatusCode::BAD_REQUEST, e.body_text()))
}

/// Text from a body: trimmed, from 1 to `max` characters and no control characters.
fn text_of(field: &str, what: &str, v: &str, max: usize) -> Result<String, (String, String)> {
    let t = v.trim();
    if t.is_empty() {
        Err((field.into(), format!("{what} is empty")))
    } else if t.chars().count() > max {
        Err((
            field.into(),
            format!("{what} is longer than {max} characters"),
        ))
    } else if t.chars().any(char::is_control) {
        Err((
            field.into(),
            format!("{what} has a control character in it"),
        ))
    } else {
        Ok(t.to_string())
    }
}

/// A refusal of some of a body's fields (422), each with what is wrong with it.
pub(crate) fn refused(problems: Vec<(String, String)>) -> ApiError {
    let detail = problems
        .iter()
        .map(|(_, p)| capitalized(p))
        .collect::<Vec<_>>()
        .join(". ");
    ApiError::fields(
        format!("{detail}."),
        problems.into_iter().map(|(f, _)| f).collect(),
    )
}

fn capitalized(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

/// A symbol as `ref.Instrument` keeps it: up to 16 capitals, digits, `.` or `-`. Lower case is taken and raised.
fn symbol_text(v: &str) -> Option<String> {
    let up = v.trim().to_ascii_uppercase();
    let ok = !up.is_empty()
        && up.len() <= 16
        && up
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || matches!(c, '.' | '-'));
    ok.then_some(up)
}

/// `GET /api/v1/instruments?q=`: active stocks whose symbol starts with `q` or whose name contains it (UNI-1).
pub async fn search<B: Backend>(
    State(st): State<Api<B>>,
    _a: Authed,
    q: Result<Query<HashMap<String, String>>, QueryRejection>,
) -> Result<Json<StockSearch>, ApiError> {
    let q = params(q)?;
    let text = given(q.get("q")).unwrap_or("").to_string();
    if text.chars().count() > MAX_QUERY {
        return Err(bad_query(
            "q",
            format!("q is longer than {MAX_QUERY} characters"),
        ));
    }
    if text.is_empty() {
        return Ok(Json(StockSearch {
            q: text,
            stocks: Vec::new(),
            more: false,
        }));
    }
    let limit = i64::try_from(SEARCH_LIMIT + 1).unwrap_or(i64::MAX);
    let mut stocks = st.backend.search_stocks(&text, limit).await?;
    let more = stocks.len() > SEARCH_LIMIT;
    stocks.truncate(SEARCH_LIMIT);
    Ok(Json(StockSearch {
        q: text,
        stocks,
        more,
    }))
}

/// `POST /api/v1/instruments`: a stock entered by hand (201), until IBKR's contract search fills them in.
pub async fn add_stock<B: Backend>(
    State(st): State<Api<B>>,
    a: Authed,
    Body(req): Body<NewStock>,
) -> Result<Response, ApiError> {
    let mut problems = Vec::new();
    let symbol = symbol_text(&req.symbol).unwrap_or_else(|| {
        problems.push((
            "symbol".into(),
            format!(
                "the symbol must be up to 16 letters, digits, '.' or '-', not {:?}",
                req.symbol
            ),
        ));
        String::new()
    });
    let exchange = req.exchange.trim().to_ascii_uppercase();
    if !(2..=16).contains(&exchange.len())
        || !exchange
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
    {
        problems.push((
            "exchange".into(),
            format!(
                "the exchange must be 2 to 16 letters or digits, such as NASDAQ or NYSE, not {:?}",
                req.exchange
            ),
        ));
    }
    let currency = req.currency.trim().to_ascii_uppercase();
    if !matches!(currency.as_str(), "USD" | "CAD") {
        problems.push((
            "currency".into(),
            format!("the currency must be USD or CAD, not {:?}", req.currency),
        ));
    }
    let name = match req.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
        None => None,
        Some(n) => match text_of("name", "the name", n, 200) {
            Ok(n) => Some(n),
            Err(p) => {
                problems.push(p);
                None
            }
        },
    };
    if !problems.is_empty() {
        return Err(refused(problems));
    }
    let w = StockWrite {
        username: a.username,
        symbol,
        exchange,
        currency,
        name,
    };
    match st.backend.add_stock(&w).await? {
        Some(stock) => {
            tracing::info!(event = "INSTRUMENT_ADDED", symbol = %stock.symbol, exchange = %stock.exchange,
                currency = %stock.currency, "a stock was added by hand");
            Ok((StatusCode::CREATED, Json(stock)).into_response())
        }
        None => Err(refused(vec![(
            "symbol".into(),
            format!(
                "{} on {} in {} is already there",
                w.symbol, w.exchange, w.currency
            ),
        )])),
    }
}

/// `GET /api/v1/watchlists`: every watchlist by name, with its stocks (UNI-2).
pub async fn watchlists<B: Backend>(
    State(st): State<Api<B>>,
    _a: Authed,
) -> Result<Json<Vec<Watchlist>>, ApiError> {
    Ok(Json(st.backend.watchlists().await?))
}

fn list_name(req: &WatchlistName) -> Result<String, ApiError> {
    text_of("name", "the name", &req.name, 100).map_err(|p| refused(vec![p]))
}

fn name_taken(name: &str) -> ApiError {
    refused(vec![(
        "name".into(),
        format!("there is already a watchlist called {name:?}"),
    )])
}

/// `POST /api/v1/watchlists`: a new, empty watchlist (201). Names are unique, ignoring case.
pub async fn create_watchlist<B: Backend>(
    State(st): State<Api<B>>,
    a: Authed,
    Body(req): Body<WatchlistName>,
) -> Result<Response, ApiError> {
    let name = list_name(&req)?;
    let Some(id) = st.backend.create_watchlist(&a.username, &name).await? else {
        return Err(name_taken(&name));
    };
    let list = st
        .backend
        .watchlists()
        .await?
        .into_iter()
        .find(|w| w.watchlist_id == id)
        .ok_or_else(|| ApiError::internal("the new watchlist wasn't there to read back"))?;
    Ok((StatusCode::CREATED, Json(list)).into_response())
}

fn list_change(c: ListChange, name: Option<&str>) -> Result<StatusCode, ApiError> {
    match c {
        ListChange::Done | ListChange::Unchanged => Ok(StatusCode::NO_CONTENT),
        ListChange::NoSuchList => Err(ApiError::NotFound("watchlist")),
        ListChange::NoSuchStock => Err(ApiError::NotFound("stock")),
        ListChange::NameTaken => Err(name_taken(name.unwrap_or_default())),
    }
}

/// `PUT /api/v1/watchlists/{id}`: renames a watchlist (204).
pub async fn rename_watchlist<B: Backend>(
    State(st): State<Api<B>>,
    a: Authed,
    Path(id): Path<String>,
    Body(req): Body<WatchlistName>,
) -> Result<StatusCode, ApiError> {
    let id = id_of(&id)?;
    let name = list_name(&req)?;
    list_change(
        st.backend.rename_watchlist(&a.username, id, &name).await?,
        Some(&name),
    )
}

/// `POST /api/v1/watchlists/{id}/items`: puts a stock on a watchlist (204, also when it was already there).
pub async fn add_to_watchlist<B: Backend>(
    State(st): State<Api<B>>,
    a: Authed,
    Path(id): Path<String>,
    Body(req): Body<WatchlistAdd>,
) -> Result<StatusCode, ApiError> {
    let id = id_of(&id)?;
    list_change(
        st.backend
            .add_to_watchlist(&a.username, id, req.instrument_id)
            .await?,
        None,
    )
}

/// `DELETE /api/v1/watchlists/{id}/items/{instrumentId}`: takes a stock off a watchlist (204, also when it wasn't on
/// it). Its orders and positions stay as they are (UNI-2).
pub async fn remove_from_watchlist<B: Backend>(
    State(st): State<Api<B>>,
    a: Authed,
    Path((id, instrument)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let (id, instrument) = (id_of(&id)?, id_of(&instrument)?);
    list_change(
        st.backend
            .remove_from_watchlist(&a.username, id, instrument)
            .await?,
        None,
    )
}

pub(crate) fn entry_of(env: Env, e: UniverseEntry) -> Result<UniverseEntry, ApiError> {
    if e.env == env {
        Ok(e)
    } else {
        Err(ApiError::internal(format!(
            "the backend returned approval {} of another environment",
            e.entry_id
        )))
    }
}

/// `GET /api/v1/env/{env}/universe?date=`: the environment's bots and the approvals in force on the day, today in
/// New York unless `date` says otherwise.
pub async fn universe<B: Backend>(
    State(st): State<Api<B>>,
    _a: Authed,
    Path(env): Path<String>,
    q: Result<Query<HashMap<String, String>>, QueryRejection>,
) -> Result<Json<UniverseView>, ApiError> {
    let env = env_of(&env)?;
    let date = date_of("date", params(q)?.get("date"))?;
    let u = st.backend.universe(env, date).await?;
    let entries = u
        .entries
        .into_iter()
        .map(|e| entry_of(env, e))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Json(UniverseView {
        env,
        date: u.date,
        today: u.today,
        bots: u.bots,
        entries,
    }))
}

/// The universe cap's refusal (UNI-5): monitoring one more stock that day would pass it.
pub(crate) fn universe_full(cap: i32) -> ApiError {
    refused(vec![(
        "canMonitor".into(),
        format!(
            "the universe is full: {cap} stocks are monitored that day across the three environments. Revoke one, \
             turn its monitoring off, or raise the cap in the scanner's settings"
        ),
    )])
}

pub(crate) fn needs_monitor(can_monitor: bool, can_trade: bool) -> Result<(), ApiError> {
    if can_trade && !can_monitor {
        return Err(refused(vec![(
            "canTrade".into(),
            "trading a stock needs monitoring it too".into(),
        )]));
    }
    Ok(())
}

/// `POST /api/v1/env/{env}/universe`: approves a stock yourself for one of the environment's bots (201), for one New
/// York trading day or standing.
pub async fn approve<B: Backend>(
    State(st): State<Api<B>>,
    a: Authed,
    Path(env): Path<String>,
    Body(req): Body<NewApproval>,
) -> Result<Response, ApiError> {
    let env = env_of(&env)?;
    needs_monitor(req.can_monitor, req.can_trade)?;
    let day = match (req.scope, req.date) {
        (Scope::Day, Some(d)) => Some(d),
        (Scope::Day, None) => {
            return Err(refused(vec![(
                "date".into(),
                "a day's approval needs its date".into(),
            )]));
        }
        (Scope::Standing, None) => None,
        (Scope::Standing, Some(_)) => {
            return Err(refused(vec![(
                "date".into(),
                "a standing approval has no date".into(),
            )]));
        }
    };
    let w = ApprovalWrite {
        username: a.username,
        env,
        bot_id: req.bot_id,
        instrument_id: req.instrument_id,
        day,
        can_monitor: req.can_monitor,
        can_trade: req.can_trade,
    };
    match st.backend.approve(&w).await? {
        Approved::Done(e) => {
            let e = entry_of(env, *e)?;
            tracing::info!(event = "UNIVERSE_APPROVED", env = env.as_path(), symbol = %e.stock.symbol,
                bot = %e.bot_id, can_trade = e.can_trade, "a stock was approved");
            Ok((StatusCode::CREATED, Json(e)).into_response())
        }
        Approved::NoSuchBot => Err(missing(&st, env, IdKind::Bot, req.bot_id, "bot").await),
        Approved::NoSuchStock => Err(ApiError::NotFound("stock")),
        Approved::PastDay => Err(refused(vec![(
            "date".into(),
            format!(
                "{} has already passed in New York",
                day.map(|d| d.to_string()).unwrap_or_default()
            ),
        )])),
        Approved::Already => Err(refused(vec![(
            "instrumentId".into(),
            match day {
                Some(d) => format!("this bot already has this stock approved for {d}"),
                None => "this bot already has a standing approval for this stock".into(),
            },
        )])),
        Approved::Full(cap) => Err(universe_full(cap)),
    }
}

/// `PUT /api/v1/env/{env}/universe/{entryId}`: sets an approval's monitoring and trading permissions (UNI-3).
pub async fn set_permissions<B: Backend>(
    State(st): State<Api<B>>,
    a: Authed,
    Path((env, entry)): Path<(String, String)>,
    Body(req): Body<Permissions>,
) -> Result<Json<UniverseEntry>, ApiError> {
    let (env, entry) = (env_of(&env)?, id_of(&entry)?);
    needs_monitor(req.can_monitor, req.can_trade)?;
    match st
        .backend
        .set_permissions(&a.username, env, entry, req.can_monitor, req.can_trade)
        .await?
    {
        Changed::Done(e) => {
            let e = entry_of(env, *e)?;
            tracing::info!(event = "UNIVERSE_CHANGED", env = env.as_path(), symbol = %e.stock.symbol,
                can_monitor = e.can_monitor, can_trade = e.can_trade, "an approval's permissions were set");
            Ok(Json(e))
        }
        Changed::NoSuchEntry => {
            Err(missing(&st, env, IdKind::UniverseEntry, entry, "approval").await)
        }
        Changed::Full(cap) => Err(universe_full(cap)),
    }
}

/// `DELETE /api/v1/env/{env}/universe/{entryId}`: revokes an approval (204). An open position in the stock is still
/// managed to its exit.
pub async fn revoke<B: Backend>(
    State(st): State<Api<B>>,
    a: Authed,
    Path((env, entry)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let (env, entry) = (env_of(&env)?, id_of(&entry)?);
    if st.backend.revoke(&a.username, env, entry).await? {
        tracing::info!(event = "UNIVERSE_REVOKED", env = env.as_path(), entry = %entry, "an approval was revoked");
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(missing(&st, env, IdKind::UniverseEntry, entry, "approval").await)
    }
}

/// The one listing a market route means: the symbol's, narrowed by `exchange` and `currency` when it has several.
async fn listing_of<B: Backend>(
    st: &Api<B>,
    symbol: &str,
    q: &HashMap<String, String>,
) -> Result<Stock, ApiError> {
    let symbol = symbol_text(symbol).ok_or_else(|| {
        ApiError::validation(
            StatusCode::BAD_REQUEST,
            format!("{symbol:?} is not a symbol: up to 16 letters, digits, '.' or '-'"),
        )
    })?;
    let exchange = code_of("exchange", q.get("exchange"), 16)?;
    let currency = code_of("currency", q.get("currency"), 3)?;
    let mut all = st.backend.listings(&symbol).await?;
    all.retain(|s| {
        exchange
            .as_ref()
            .is_none_or(|e| s.exchange.eq_ignore_ascii_case(e))
            && currency
                .as_ref()
                .is_none_or(|c| s.currency.eq_ignore_ascii_case(c))
    });
    match all.len() {
        0 => Err(ApiError::NotFound("stock")),
        1 => Ok(all.remove(0)),
        _ => {
            let each = all
                .iter()
                .map(|s| format!("{} in {}", s.exchange, s.currency))
                .collect::<Vec<_>>()
                .join(" and ");
            Err(ApiError::Validation {
                status: StatusCode::UNPROCESSABLE_ENTITY,
                detail: format!(
                    "{symbol} is listed on {each}: choose one with exchange and currency."
                ),
                fields: vec!["exchange".into(), "currency".into()],
            })
        }
    }
}

/// How many bars a chart of each size shows, and how far back it looks for them when no dates are given.
pub fn chart_size(i: Interval) -> (usize, Duration) {
    match i {
        // An hour of a session.
        Interval::FiveSeconds => (720, Duration::days(7)),
        // A whole regular session.
        Interval::OneMinute => (390, Duration::days(14)),
        // About a year of sessions.
        Interval::OneDay => (250, Duration::days(450)),
    }
}

/// The longest moving average, which needs this many bars before the first one shown, less one.
const SMA_LONG: usize = 50;
const SMA_SHORT: usize = 20;

fn interval_of(v: Option<&String>) -> Result<Interval, ApiError> {
    match given(v) {
        None | Some("1d") => Ok(Interval::OneDay),
        Some("1m") => Ok(Interval::OneMinute),
        Some("5s") => Ok(Interval::FiveSeconds),
        Some(other) => Err(bad_query(
            "interval",
            format!("interval must be 5s, 1m or 1d, not {other:?}"),
        )),
    }
}

/// The times the bars must start in. A daily bar starts at midnight UTC of its trading date, so its dates are UTC's;
/// a bar within the day starts in New York's day.
fn window(
    i: Interval,
    from: Option<NaiveDate>,
    to: Option<NaiveDate>,
    now: DateTime<Utc>,
) -> (DateTime<Utc>, DateTime<Utc>) {
    let start = |d: NaiveDate| match i {
        Interval::OneDay => d.and_hms_opt(0, 0, 0).unwrap_or_default().and_utc(),
        _ => review::day_start(d),
    };
    let end = match to {
        Some(d) => start(d.succ_opt().unwrap_or(d)),
        None => match i {
            Interval::OneDay => start(review::session_date(now).succ_opt().unwrap_or_default()),
            _ => now + Duration::seconds(1),
        },
    };
    let begin = from.map_or_else(|| end - chart_size(i).1, start);
    (begin, end)
}

/// The simple moving average of the `n` closes up to each bar, rounded to 4 places; none until there are `n`.
fn sma(closes: &[Decimal], n: usize) -> Vec<Option<Decimal>> {
    let mut out = Vec::with_capacity(closes.len());
    let mut sum = Decimal::ZERO;
    let count = Decimal::from(u32::try_from(n).unwrap_or(u32::MAX));
    for (i, c) in closes.iter().enumerate() {
        sum += c;
        if i >= n {
            sum -= closes[i - n];
        }
        out.push((i + 1 >= n).then(|| {
            (sum / count)
                .round_dp_with_strategy(4, RoundingStrategy::MidpointAwayFromZero)
                .normalize()
        }));
    }
    out
}

/// The bars a chart shows, the newest `shown` of `bars`, each with its moving averages over every bar before it.
pub fn chart(bars: &[PriceBar], shown: usize) -> Vec<BarRow> {
    let closes: Vec<Decimal> = bars.iter().map(|b| b.close).collect();
    let (short, long) = (sma(&closes, SMA_SHORT), sma(&closes, SMA_LONG));
    let skip = bars.len().saturating_sub(shown);
    bars.iter()
        .enumerate()
        .zip(short)
        .zip(long)
        .skip(skip)
        .map(|(((i, b), s20), s50)| {
            let before = i.checked_sub(1).map(|p| closes[p]);
            let change = before.map(|p| (b.close - p).normalize());
            let change_pct = before.filter(|p| !p.is_zero()).map(|p| {
                ((b.close - p) * Decimal::ONE_HUNDRED / p)
                    .round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero)
                    .normalize()
            });
            BarRow {
                start_utc: b.start_utc,
                open: b.open.normalize(),
                high: b.high.normalize(),
                low: b.low.normalize(),
                close: b.close.normalize(),
                volume: b.volume.normalize(),
                label: b.label.clone(),
                sma20: s20,
                sma50: s50,
                change,
                change_pct,
            }
        })
        .collect()
}

/// `GET /api/v1/market/{symbol}/bars?interval=&from=&to=&exchange=&currency=`: the stock's newest stored bars in the
/// window, oldest first, with their 20- and 50-bar moving averages (UNI-6). `from` and `to` are dates, both included.
pub async fn bars<B: Backend>(
    State(st): State<Api<B>>,
    _a: Authed,
    Path(symbol): Path<String>,
    q: Result<Query<HashMap<String, String>>, QueryRejection>,
) -> Result<Json<Bars>, ApiError> {
    let q = params(q)?;
    let interval = interval_of(q.get("interval"))?;
    let (from, to) = (date_of("from", q.get("from"))?, date_of("to", q.get("to"))?);
    if let (Some(f), Some(t)) = (from, to)
        && f > t
    {
        return Err(ApiError::Validation {
            status: StatusCode::BAD_REQUEST,
            detail: format!("from ({f}) is after to ({t})"),
            fields: vec!["from".into(), "to".into()],
        });
    }
    let stock = listing_of(&st, &symbol, &q).await?;
    let (begin, end) = window(interval, from, to, Utc::now());
    let shown = chart_size(interval).0;
    let limit = i64::try_from(shown + SMA_LONG - 1).unwrap_or(i64::MAX);
    let stored = st
        .backend
        .bars(stock.instrument_id, interval, begin, end, limit)
        .await?;
    if stored.windows(2).any(|w| w[0].start_utc >= w[1].start_utc) {
        return Err(ApiError::internal(
            "the backend's bars weren't oldest first",
        ));
    }
    Ok(Json(Bars {
        more: stored.len() > shown,
        bars: chart(&stored, shown),
        stock,
        interval,
        from,
        to,
    }))
}

/// What the quote route says while the market data session has sent no price for the symbol.
pub const NO_QUOTES: &str = "No price has come from IBKR's market data for this stock since the service started: it streams the stocks it is watching, while the Gateway is connected. The chart shows the stored bars.";

/// `GET /api/v1/market/{symbol}/quote`: the latest quote with its age, once there is market data (UNI-6).
pub async fn quote<B: Backend>(
    State(st): State<Api<B>>,
    _a: Authed,
    Path(symbol): Path<String>,
    q: Result<Query<HashMap<String, String>>, QueryRejection>,
) -> Result<Json<Quote>, ApiError> {
    let q = params(q)?;
    let stock = listing_of(&st, &symbol, &q).await?;
    let price = st.hub.last_price(&stock.symbol);
    Ok(Json(Quote {
        available: price.is_some(),
        reason: price.is_none().then(|| NO_QUOTES.into()),
        price,
        stock,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    #[test]
    fn moving_averages_start_once_there_are_enough_bars() {
        let closes: Vec<Decimal> = (1..=25).map(Decimal::from).collect();
        let s = sma(&closes, 20);
        assert_eq!(s[18], None);
        assert_eq!(s[19], Some(d("10.5")), "1 to 20");
        assert_eq!(s[24], Some(d("15.5")), "6 to 25");
        let thirds = sma(&[d("1"), d("1"), d("2")], 3);
        assert_eq!(thirds[2], Some(d("1.3333")));
        assert_eq!(sma(&[d("1"), d("2")], 3), [None, None]);
    }

    #[test]
    fn a_chart_shows_the_newest_bars_with_averages_over_the_ones_before() {
        let t0 = Utc.with_ymd_and_hms(2026, 11, 2, 14, 30, 0).unwrap();
        let bars: Vec<PriceBar> = (0..60)
            .map(|i| PriceBar {
                start_utc: t0 + Duration::minutes(i),
                open: Decimal::from(i),
                high: Decimal::from(i + 1),
                low: Decimal::from(i),
                close: Decimal::from(i),
                volume: d("100.0000"),
                label: "HISTORICAL".into(),
            })
            .collect();
        let rows = chart(&bars, 10);
        assert_eq!(rows.len(), 10);
        assert_eq!(rows[0].start_utc, t0 + Duration::minutes(50));
        // Closes 31 to 50 and 1 to 50: whole averages over bars the chart doesn't show.
        assert_eq!(rows[0].sma20, Some(d("40.5")));
        assert_eq!(rows[0].sma50, Some(d("25.5")));
        assert_eq!(rows[0].volume.to_string(), "100");
        assert_eq!(
            (rows[0].change, rows[0].change_pct),
            (Some(d("1")), Some(d("2.04"))),
            "50 from 49"
        );
        let first = chart(&bars[..5], 10);
        assert_eq!(
            (first.len(), first[0].change, first[0].change_pct),
            (5, None, None)
        );
        assert_eq!(first[1].change_pct, None, "from a close of 0");
    }

    #[test]
    fn windows_follow_the_bar_size() {
        let now = Utc.with_ymd_and_hms(2026, 11, 27, 18, 0, 0).unwrap();
        let day = |s: &str| NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap();
        let (b, e) = window(
            Interval::OneDay,
            Some(day("2026-11-02")),
            Some(day("2026-11-27")),
            now,
        );
        assert_eq!(b, Utc.with_ymd_and_hms(2026, 11, 2, 0, 0, 0).unwrap());
        assert_eq!(e, Utc.with_ymd_and_hms(2026, 11, 28, 0, 0, 0).unwrap());
        let (b, e) = window(
            Interval::OneMinute,
            Some(day("2026-11-27")),
            Some(day("2026-11-27")),
            now,
        );
        assert_eq!(
            b,
            Utc.with_ymd_and_hms(2026, 11, 27, 5, 0, 0).unwrap(),
            "midnight in New York"
        );
        assert_eq!(e, Utc.with_ymd_and_hms(2026, 11, 28, 5, 0, 0).unwrap());
        let (b, e) = window(Interval::FiveSeconds, None, None, now);
        assert_eq!(e - b, Duration::days(7));
        assert!(e > now);
        let (_, e) = window(Interval::OneDay, None, None, now);
        assert_eq!(
            e,
            Utc.with_ymd_and_hms(2026, 11, 28, 0, 0, 0).unwrap(),
            "today's bar is in"
        );
    }

    #[test]
    fn symbols_are_capitals_digits_dots_and_dashes() {
        assert_eq!(symbol_text(" brk.b "), Some("BRK.B".into()));
        assert_eq!(symbol_text("BF-B"), Some("BF-B".into()));
        assert_eq!(symbol_text(""), None);
        assert_eq!(symbol_text("A_B"), None);
        assert_eq!(symbol_text("ABCDEFGHIJKLMNOPQ"), None);
    }
}
