//! Backtests (BT-1 to BT-4; Doc 9, 9.6; Stage 5, B65): `POST /api/v1/backtests` runs stored 1-minute bars through
//! the engine itself, [`engine::backtest`], with AI off, and gives back the trades as the journal would show them,
//! what the data covered, and each strategy version's figures next to its Virtual and Paper ones.
//!
//! The blueprint names no route, table or page for backtests, so these are this stage's own choices:
//! * Nothing is stored. A run is a pure function of the stored bars and the request, so it is run when asked.
//! * At most [`MAX_STOCKS`] stocks and [`MAX_SESSIONS`] sessions a run, and one run at a time.
//! * One USD.CAD rate for the whole run, from the request: the platform keeps no rate history to read.
//! * The limits are a new Virtual account's defaults for the starting capital.
//! * The result always says what a backtest can't know: only stocks in today's list are there to test
//!   (survivorship, BT-2), the quotes are made up from each bar's close, and which sessions had no bars.

use crate::backend::{Backend, PriceBar, StoredTrade};
use crate::problem::ApiError;
use crate::review;
use crate::routes::{Authed, Body};
use crate::server::Api;
use crate::types::{
    BacktestChoices, BacktestComparison, BacktestDay, BacktestRequest, BacktestResult,
    BacktestSide, BacktestStock, Env, Interval, StrategyChoice, StrategyParam, TradeRow,
};
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use calendar::Calendar;
use chrono::{DateTime, NaiveDate, Utc};
use domain::{Bar, PriceLabel, Symbol};
use engine::backtest::{self, Assignment, DayData, History, Outcome, Plan};
use engine::regime::Regime;
use rust_decimal::Decimal;
use std::collections::{BTreeMap, BTreeSet};
use store::journal::TradeQuery;
use uuid::Uuid;

pub const MAX_STOCKS: usize = 10;
pub const MAX_SESSIONS: usize = 60;
/// The daily bars a strategy looks back on, and the sessions of 1-minute volumes: what the service reads each morning.
pub const DAILY_SESSIONS: usize = 60;
pub const VOLUME_SESSIONS: usize = strategy::indicators::REL_VOLUME_SESSIONS;
/// Half the spread of a made-up quote when the request gives none: one cent.
pub const DEFAULT_HALF_SPREAD: Decimal = Decimal::from_parts(1, 0, 0, false, 2);
const MAX_ALERTS: usize = 50;
/// The most journal trades one side of the comparison reads.
const MAX_COMPARED: i64 = 20_000;

/// One stock of a checked request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chosen {
    pub symbol: Symbol,
    /// The strategy's code and version, as the catalogue has them.
    pub code: &'static str,
    pub version: u32,
    pub params: Vec<(String, Decimal)>,
}

/// A request that passed its checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    pub sessions: Vec<NaiveDate>,
    pub starting_cad: Decimal,
    pub usd_cad: Decimal,
    pub half_spread: Decimal,
    pub stocks: Vec<Chosen>,
}

fn refuse(detail: String, field: &str) -> ApiError {
    ApiError::fields(detail, vec![field.into()])
}

fn d(n: i64) -> Decimal {
    Decimal::from(n)
}

/// The sessions from `from` to `to`, both included.
fn sessions_between(
    cal: &Calendar,
    from: NaiveDate,
    to: NaiveDate,
) -> Result<Vec<NaiveDate>, ApiError> {
    let mut out = Vec::new();
    let mut day = from;
    while day <= to {
        let known = cal.day(day).map_err(|_| {
            refuse(
                format!(
                    "{day} is outside the calendar, which runs from {} to {}.",
                    cal.first_date(),
                    cal.last_date()
                ),
                "from",
            )
        })?;
        if known.session().is_some() {
            out.push(day);
        }
        day = day
            .succ_opt()
            .ok_or_else(|| refuse("The dates are out of range.".into(), "to"))?;
    }
    Ok(out)
}

/// Checks a request against the calendar and the strategy catalogue. `today` is the session date in New York.
pub fn check(req: &BacktestRequest, today: NaiveDate) -> Result<Checked, ApiError> {
    let cal = Calendar::nyse();
    if req.from > req.to {
        return Err(ApiError::fields(
            format!("from ({}) is after to ({})", req.from, req.to),
            vec!["from".into(), "to".into()],
        ));
    }
    if req.to >= today {
        return Err(refuse(
            format!(
                "A backtest runs finished sessions: to ({}) must be before today ({today}).",
                req.to
            ),
            "to",
        ));
    }
    // Before the calendar is walked, so a range of centuries is refused at once.
    if (req.to - req.from).num_days() > 366 {
        return Err(refuse(
            format!(
                "A backtest runs at most {MAX_SESSIONS} sessions. Choose a shorter range of dates."
            ),
            "to",
        ));
    }
    let sessions = sessions_between(&cal, req.from, req.to)?;
    if sessions.is_empty() {
        return Err(ApiError::fields(
            format!(
                "There is no trading session from {} to {}.",
                req.from, req.to
            ),
            vec!["from".into(), "to".into()],
        ));
    }
    if sessions.len() > MAX_SESSIONS {
        return Err(refuse(
            format!(
                "A backtest runs at most {MAX_SESSIONS} sessions, and {} to {} has {}. Choose a shorter range of dates.",
                req.from,
                req.to,
                sessions.len()
            ),
            "to",
        ));
    }
    if req.starting_capital_cad < d(1_000) || req.starting_capital_cad > d(10_000_000) {
        return Err(refuse(
            "The starting capital must be from 1,000 to 10,000,000 CAD.".into(),
            "startingCapitalCad",
        ));
    }
    if req.usd_cad < Decimal::new(5, 1) || req.usd_cad > d(3) {
        return Err(refuse("USD.CAD must be from 0.5 to 3.".into(), "usdCad"));
    }
    let half_spread = req.half_spread.unwrap_or(DEFAULT_HALF_SPREAD);
    if half_spread < Decimal::ZERO || half_spread > Decimal::ONE {
        return Err(refuse(
            "The half spread must be from 0 to 1 USD.".into(),
            "halfSpread",
        ));
    }
    if req.stocks.is_empty() || req.stocks.len() > MAX_STOCKS {
        return Err(refuse(
            format!("A backtest runs 1 to {MAX_STOCKS} stocks."),
            "stocks",
        ));
    }
    let catalogue = strategy::catalogue();
    let mut seen = BTreeSet::new();
    let mut stocks = Vec::new();
    for s in &req.stocks {
        let symbol = Symbol::new(&s.symbol.trim().to_ascii_uppercase())
            .map_err(|_| refuse(format!("{:?} is not a stock symbol.", s.symbol), "stocks"))?;
        if !seen.insert(symbol.clone()) {
            return Err(refuse(format!("{symbol} is listed twice."), "stocks"));
        }
        let wanted = s.strategy.trim().to_ascii_uppercase();
        let info = catalogue
            .iter()
            .find(|i| i.code == wanted && can_run(i))
            .ok_or_else(|| {
                let codes: Vec<&str> = catalogue
                    .iter()
                    .filter(|i| can_run(i))
                    .map(|i| i.code)
                    .collect();
                refuse(
                    format!(
                        "{:?} is not a strategy that trades. Choose one of {}.",
                        s.strategy,
                        codes.join(", ")
                    ),
                    "stocks",
                )
            })?;
        let mut params = Vec::new();
        for (name, value) in &s.params {
            let range = info
                .envelope
                .iter()
                .find(|r| r.name == name)
                .ok_or_else(|| {
                    let names: Vec<&str> = info.envelope.iter().map(|r| r.name).collect();
                    refuse(
                        format!(
                            "{} has no parameter {name:?}. It has {}.",
                            info.code,
                            names.join(", ")
                        ),
                        "stocks",
                    )
                })?;
            range.check(*value).map_err(|_| {
                refuse(
                    format!(
                        "{symbol}: {name} = {} is outside {}'s range, {} to {} in steps of {}{}.",
                        value.normalize(),
                        info.code,
                        range.min.normalize(),
                        range.max.normalize(),
                        range.step.normalize(),
                        if range.zero_means_off {
                            ", or 0 for off"
                        } else {
                            ""
                        }
                    ),
                    "stocks",
                )
            })?;
            params.push((name.clone(), *value));
        }
        stocks.push(Chosen {
            symbol,
            code: info.code,
            version: info.version,
            params,
        });
    }
    Ok(Checked {
        sessions,
        starting_cad: req.starting_capital_cad,
        usd_cad: req.usd_cad,
        half_spread,
        stocks,
    })
}

/// The stored bars of one stock: daily ones from before the first session, and 1-minute ones from the volume
/// sessions before it to the last close.
#[derive(Debug, Clone, Default)]
pub struct Stored {
    pub daily: Vec<PriceBar>,
    pub minutes: Vec<PriceBar>,
}

fn open_close(cal: &Calendar, date: NaiveDate) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
    cal.day(date).ok()?.session().map(|s| (s.open, s.close))
}

/// The session `n` sessions before `date`, or the earliest the calendar has.
fn sessions_back(cal: &Calendar, date: NaiveDate, n: usize) -> NaiveDate {
    let mut at = date;
    let mut left = n;
    while left > 0 {
        let Some(before) = at.pred_opt() else { break };
        let Ok(day) = cal.day(before) else { break };
        at = before;
        if day.session().is_some() {
            left -= 1;
        }
    }
    at
}

fn midnight(d: NaiveDate) -> DateTime<Utc> {
    d.and_hms_opt(0, 0, 0).unwrap_or_default().and_utc()
}

/// What to read for a run: (daily from, daily before, minutes from, minutes before).
pub fn windows(cal: &Calendar, sessions: &[NaiveDate]) -> Option<[DateTime<Utc>; 4]> {
    let (first, last) = (*sessions.first()?, *sessions.last()?);
    let daily_from = sessions_back(cal, first, DAILY_SESSIONS);
    let minutes_from = open_close(cal, sessions_back(cal, first, VOLUME_SESSIONS))?.0;
    Some([
        midnight(daily_from),
        // A daily bar starts at midnight UTC of its date, and the last session's own bar is never looked back on.
        midnight(last),
        minutes_from,
        open_close(cal, last)?.1,
    ])
}

/// The days to run, each with the earlier sessions as they stood that morning, and what the data covered.
pub fn days_of(
    cal: &Calendar,
    checked: &Checked,
    stored: &BTreeMap<Symbol, Stored>,
) -> (Vec<DayData>, Vec<BacktestStock>) {
    let half: BTreeMap<Symbol, Decimal> = BTreeMap::new();
    let mut volumes: BTreeMap<&Symbol, BTreeMap<NaiveDate, Vec<Decimal>>> = BTreeMap::new();
    for (symbol, s) in stored {
        let v = backtest::session_volumes(cal, s.minutes.iter().map(|b| (b.start_utc, b.volume)));
        volumes.insert(symbol, v);
    }
    let mut cover: BTreeMap<&Symbol, (u32, Vec<NaiveDate>)> = BTreeMap::new();
    let mut days = Vec::new();
    for date in &checked.sessions {
        let Some((open, close)) = open_close(cal, *date) else {
            continue;
        };
        let mut bars = Vec::new();
        let mut history = BTreeMap::new();
        for c in &checked.stocks {
            let empty = Stored::default();
            let s = stored.get(&c.symbol).unwrap_or(&empty);
            let today: Vec<Bar> = s
                .minutes
                .iter()
                .filter(|b| b.start_utc >= open && b.start_utc < close)
                .map(|b| Bar {
                    symbol: c.symbol.clone(),
                    start: b.start_utc,
                    seconds: 60,
                    open: b.open,
                    high: b.high,
                    low: b.low,
                    close: b.close,
                    volume: b.volume,
                    label: PriceLabel::Historical,
                })
                .collect();
            let entry = cover.entry(&c.symbol).or_default();
            entry.0 = entry
                .0
                .saturating_add(u32::try_from(today.len()).unwrap_or(u32::MAX));
            if today.is_empty() {
                entry.1.push(*date);
            }
            bars.extend(today);
            history.insert(
                c.symbol.clone(),
                history_of(cal, &c.symbol, s, volumes.get(&c.symbol), *date),
            );
        }
        days.push(DayData {
            date: *date,
            fx: (checked.usd_cad, checked.usd_cad),
            events: backtest::with_quotes(bars, &half, checked.half_spread),
            history,
        });
    }
    let first = checked.sessions.first().copied();
    let stocks = checked
        .stocks
        .iter()
        .map(|c| {
            let (bars, missing) = cover.remove(&c.symbol).unwrap_or_default();
            let daily = stored.get(&c.symbol).map_or(0, |s| {
                s.daily
                    .iter()
                    .filter(|b| first.is_some_and(|f| b.start_utc.date_naive() < f))
                    .count()
                    .min(DAILY_SESSIONS)
            });
            BacktestStock {
                symbol: c.symbol.to_string(),
                strategy: c.code.to_string(),
                strategy_version: c.version,
                bars,
                daily_bars: u32::try_from(daily).unwrap_or(u32::MAX),
                missing_sessions: missing,
            }
        })
        .collect();
    (days, stocks)
}

/// A stock's sessions before `date`, as the service reads them that morning: the last [`DAILY_SESSIONS`] daily bars
/// and the last [`VOLUME_SESSIONS`] sessions of 1-minute volumes.
fn history_of(
    cal: &Calendar,
    symbol: &Symbol,
    s: &Stored,
    volumes: Option<&BTreeMap<NaiveDate, Vec<Decimal>>>,
    date: NaiveDate,
) -> History {
    let mut daily: Vec<Bar> = s
        .daily
        .iter()
        .filter(|b| b.start_utc.date_naive() < date)
        .map(|b| {
            let day = b.start_utc.date_naive();
            Bar {
                symbol: symbol.clone(),
                start: open_close(cal, day).map_or(b.start_utc, |(open, _)| open),
                seconds: 23_400,
                open: b.open,
                high: b.high,
                low: b.low,
                close: b.close,
                volume: b.volume,
                label: PriceLabel::Historical,
            }
        })
        .collect();
    daily.sort_by_key(|b| b.start);
    let n = daily.len().saturating_sub(DAILY_SESSIONS);
    let daily = daily.split_off(n);
    let mut vols: Vec<Vec<Decimal>> = volumes
        .into_iter()
        .flat_map(|m| m.range(..date))
        .map(|(_, v)| v.clone())
        .collect();
    let n = vols.len().saturating_sub(VOLUME_SESSIONS);
    History {
        daily,
        volumes: vols.split_off(n),
    }
}

/// What a backtest can run: a strategy that trades, on what a stock's own bars say. One that asks how strong the
/// stock was that day would never enter, because the past days' rankings aren't kept.
fn can_run(i: &strategy::Info) -> bool {
    !i.envelope.is_empty() && !i.needs_backdrop
}

/// The closed trades of a run as the journal's rows, in the journal's order, and how many are still open.
pub fn rows_of(outcome: &Outcome, stocks: &[Chosen]) -> (Vec<TradeRow>, u32) {
    let catalogue = strategy::catalogue();
    let mut closed: Vec<StoredTrade> = Vec::new();
    let mut open = 0_u32;
    for (n, t) in outcome.trades.iter().enumerate() {
        let Some(c) = &t.closed else {
            open = open.saturating_add(1);
            continue;
        };
        // The ledger names the strategy by its code and version, or by the name the AI uses for it, `CODE_V1`.
        let version = t.context.strategy.as_deref().and_then(|name| {
            let version = t.context.strategy_version.unwrap_or(1);
            catalogue
                .iter()
                .find(|i| {
                    (i.code == name && i.version == version)
                        || format!("{}_V{}", i.code, i.version) == name
                })
                .map(|i| (i.code, i.version))
        });
        let fallback = stocks
            .iter()
            .find(|s| s.symbol == t.symbol)
            .map(|s| (s.code, s.version));
        let strategy = version.or(fallback);
        closed.push(StoredTrade {
            // A run stores nothing, so its trades have no ids of their own: their place in the run stands in.
            trade_id: Uuid::from_u128(u128::try_from(n).unwrap_or(0) + 1),
            account_id: Uuid::nil(),
            account_name: "Backtest".into(),
            env: Env::Virtual,
            bot_name: None,
            symbol: t.symbol.to_string(),
            currency: "USD".into(),
            strategy: strategy.map(|(code, _)| code.to_string()),
            strategy_version: strategy.and_then(|(_, v)| i32::try_from(v).ok()),
            // The market's label is read from SPY and QQQ: a run without them has none.
            regime: (t.context.regime.clone()).filter(|r| r != Regime::Unknown.code()),
            opened_utc: t.opened_at,
            closed_utc: c.at,
            max_qty: t.max_qty,
            avg_entry_price: c.avg_entry,
            avg_exit_price: c.avg_exit,
            gross_pnl: Some(c.gross_usd),
            fees: t.fees_usd,
            net_pnl: c.net_usd,
            trading_pnl_cad: Some(c.trading_pnl_cad),
            fx_rate_at_close: Some(c.fx_at_close),
            holding_minutes: i32::try_from(c.holding_minutes).ok(),
            held_overnight: c.held_overnight,
            entry_reason: t.context.reason.clone(),
            exit_reason: c.reason.db_name().to_string(),
            exit_note: None,
            mae_pct: Some(c.mae_pct),
            mfe_pct: Some(c.mfe_pct),
        });
    }
    review::sort(&mut closed);
    (closed.iter().map(review::row).collect(), open)
}

fn side(rows: &[&TradeRow]) -> BacktestSide {
    BacktestSide {
        stats: review::stats(rows),
        first: rows.iter().map(|r| r.session_date).min(),
        last: rows.iter().map(|r| r.session_date).max(),
    }
}

/// The journal's closed trades of one strategy version in `env`, in the journal's order.
async fn journal<B: Backend>(
    st: &Api<B>,
    env: Env,
    code: &str,
    version: u32,
) -> Result<Vec<TradeRow>, ApiError> {
    let q = TradeQuery {
        closed_from: None,
        closed_before: None,
        strategy: Some(code.to_string()),
        symbol: None,
        limit: MAX_COMPARED,
    };
    let mut trades = st.backend.trades(env, &q).await?;
    trades.retain(|t| {
        t.env == env
            && t.strategy.as_deref() == Some(code)
            && t.strategy_version.and_then(|v| u32::try_from(v).ok()) == Some(version)
    });
    review::sort(&mut trades);
    Ok(trades.iter().map(review::row).collect())
}

/// What to keep in mind reading the result.
pub fn notes_of(checked: &Checked, stocks: &[BacktestStock], open: u32) -> Vec<String> {
    let mut notes = vec![
        "AI is off: every stock ran the strategy and parameters you chose, each session. No model was called, and positions the hard rules allowed overnight were held.".to_string(),
        format!(
            "IBKR's 1-minute history has no quotes, so each bar is followed by a made-up one at its close: the close less and plus {} USD, showing a tenth of the bar's volume. Prices inside a bar are not used for fills. Real spreads are wider at the open and in fast moves.",
            checked.half_spread.normalize()
        ),
        "Survivorship: only stocks in today's stock list can be tested. Stocks that were delisted or dropped since are missing, which flatters a strategy's past.".to_string(),
        format!(
            "One USD.CAD rate, {}, is used for every session: no rate history is stored.",
            checked.usd_cad.normalize()
        ),
        "The account's change counts what the automatic CAD to USD conversions cost and any trade still open at the end, so it can differ from the closed trades' net.".to_string(),
    ];
    for s in stocks {
        if s.bars == 0 {
            notes.push(format!(
                "{} has no stored 1-minute bars in these sessions, so it never traded.",
                s.symbol
            ));
        } else if !s.missing_sessions.is_empty() {
            notes.push(format!(
                "{} has no 1-minute bars on {} of the {} sessions, so it could not trade on them.",
                s.symbol,
                s.missing_sessions.len(),
                checked.sessions.len()
            ));
        }
        if usize::try_from(s.daily_bars).unwrap_or(0) < DAILY_SESSIONS {
            notes.push(format!(
                "{} has {} of the {DAILY_SESSIONS} daily bars the strategies look back on before the first session. Strategies that need more did not trade it at first.",
                s.symbol, s.daily_bars
            ));
        }
    }
    if open > 0 {
        notes.push(format!(
            "{open} trade{} still open after the last session. {} in the ending equity at the last close, not in the trades or their figures.",
            if open == 1 { " was" } else { "s were" },
            if open == 1 { "It is" } else { "They are" }
        ));
    }
    notes
}

/// `GET /api/v1/backtests/strategies`: what a backtest can be asked for, so the page offers only that.
pub async fn choices(_a: Authed) -> Json<BacktestChoices> {
    let strategies = strategy::catalogue()
        .into_iter()
        .filter(can_run)
        .map(|i| StrategyChoice {
            code: i.code.to_string(),
            version: i.version,
            horizon: i.horizon_db().to_string(),
            description: i.description.to_string(),
            params: i
                .envelope
                .iter()
                .map(|p| StrategyParam {
                    name: p.name.to_string(),
                    min: p.min.normalize(),
                    max: p.max.normalize(),
                    step: p.step.normalize(),
                    default: p.default.normalize(),
                    zero_means_off: p.zero_means_off,
                })
                .collect(),
        })
        .collect();
    Json(BacktestChoices {
        strategies,
        max_stocks: u32::try_from(MAX_STOCKS).unwrap_or(u32::MAX),
        max_sessions: u32::try_from(MAX_SESSIONS).unwrap_or(u32::MAX),
        default_half_spread: DEFAULT_HALF_SPREAD,
    })
}

/// `POST /api/v1/backtests`: runs the request and gives back the result. It reads stored bars and journals and
/// writes nothing, so it needs a session and no PIN. 422 when the request is refused or no stock has any bars,
/// 409 while another run is going.
pub async fn run<B: Backend>(
    State(st): State<Api<B>>,
    _a: Authed,
    Body(req): Body<BacktestRequest>,
) -> Result<Json<BacktestResult>, ApiError> {
    let cal = Calendar::nyse();
    let checked = check(&req, review::session_date(Utc::now()))?;
    // One run at a time: a run keeps a processor busy for its whole length.
    let Ok(_one) = st.backtest.try_lock() else {
        return Err(ApiError::validation(
            StatusCode::CONFLICT,
            "Another backtest is running. Try again when it has finished.",
        ));
    };
    let [daily_from, daily_before, minutes_from, minutes_before] = windows(&cal, &checked.sessions)
        .ok_or_else(|| ApiError::internal("a checked backtest has no sessions"))?;
    let minute_limit =
        i64::try_from((checked.sessions.len() + VOLUME_SESSIONS) * 400).unwrap_or(i64::MAX);
    let mut stored = BTreeMap::new();
    for c in &checked.stocks {
        let listings = st.backend.listings(c.symbol.as_str()).await?;
        let stock = listings
            .iter()
            .find(|l| l.currency == "USD")
            .ok_or_else(|| {
                refuse(
                    format!(
                        "{} isn't a US stock in the stock list. Add it in Stocks first.",
                        c.symbol
                    ),
                    "stocks",
                )
            })?;
        let daily = st
            .backend
            .bars(
                stock.instrument_id,
                Interval::OneDay,
                daily_from,
                daily_before,
                400,
            )
            .await?;
        let minutes = st
            .backend
            .bars(
                stock.instrument_id,
                Interval::OneMinute,
                minutes_from,
                minutes_before,
                minute_limit,
            )
            .await?;
        stored.insert(c.symbol.clone(), Stored { daily, minutes });
    }
    let (days, stocks) = days_of(&cal, &checked, &stored);
    if stocks.iter().all(|s| s.bars == 0) {
        return Err(ApiError::fields(
            format!(
                "No stock has stored 1-minute bars from {} to {}. The service stores them for the stocks it watches.",
                req.from, req.to
            ),
            vec!["from".into(), "to".into(), "stocks".into()],
        ));
    }
    let plan = Plan {
        starting_cad: checked.starting_cad,
        limits: risk::Limits::virtual_defaults(checked.starting_cad),
        times: calendar::Schedule::default(),
        assignments: checked
            .stocks
            .iter()
            .map(|c| {
                (
                    c.symbol.clone(),
                    Assignment {
                        strategy: format!("{}_V{}", c.code, c.version),
                        params: c.params.clone(),
                    },
                )
            })
            .collect(),
    };
    // Off the async workers: a run is minutes of pure computing with nothing to wait for.
    let handle = tokio::runtime::Handle::current();
    let outcome = tokio::task::spawn_blocking(move || {
        handle.block_on(backtest::run(&plan, &BTreeMap::new(), &days))
    })
    .await
    .map_err(ApiError::internal)?
    .map_err(|why| refuse(format!("The backtest could not run: {why}."), "stocks"))?;

    let (trades, open_trades) = rows_of(&outcome, &checked.stocks);
    let all: Vec<&TradeRow> = trades.iter().collect();
    let mut versions: Vec<(&'static str, u32)> =
        checked.stocks.iter().map(|c| (c.code, c.version)).collect();
    versions.sort_unstable();
    versions.dedup();
    let mut comparison = Vec::new();
    for (code, version) in versions {
        let mine: Vec<&TradeRow> = all
            .iter()
            .copied()
            .filter(|r| r.strategy.as_deref() == Some(code) && r.strategy_version == Some(version))
            .collect();
        let virtual_rows = journal(&st, Env::Virtual, code, version).await?;
        let paper_rows = journal(&st, Env::Paper, code, version).await?;
        comparison.push(BacktestComparison {
            strategy: code.to_string(),
            version,
            backtest: side(&mine),
            virtual_env: side(&virtual_rows.iter().collect::<Vec<_>>()),
            paper: side(&paper_rows.iter().collect::<Vec<_>>()),
        });
    }
    let days: Vec<BacktestDay> = outcome
        .snapshots
        .iter()
        .map(|s| BacktestDay {
            date: s.as_of,
            equity_cad: review::cents(s.equity_cad),
            trading_pnl_cad: review::cents(s.trading_pnl_cad),
            open_positions: s.open_positions,
        })
        .collect();
    let ending = days
        .last()
        .map_or_else(|| review::cents(checked.starting_cad), |d| d.equity_cad);
    Ok(Json(BacktestResult {
        from: req.from,
        to: req.to,
        sessions: u32::try_from(checked.sessions.len()).unwrap_or(u32::MAX),
        starting_capital_cad: review::cents(checked.starting_cad),
        ending_equity_cad: ending,
        usd_cad: checked.usd_cad.normalize(),
        half_spread: checked.half_spread.normalize(),
        notes: notes_of(&checked, &stocks, open_trades),
        stocks,
        stats: review::stats(&all),
        trades,
        open_trades,
        days,
        comparison,
        alerts: outcome.alerts.iter().take(MAX_ALERTS).cloned().collect(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::MemoryBackend;
    use crate::server::Config;
    use crate::types::BacktestStockRequest;

    fn date(m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, m, day).unwrap()
    }

    fn request(from: NaiveDate, to: NaiveDate) -> BacktestRequest {
        BacktestRequest {
            from,
            to,
            starting_capital_cad: d(100_000),
            usd_cad: Decimal::new(14, 1),
            half_spread: None,
            stocks: vec![BacktestStockRequest {
                symbol: "AAPL".into(),
                strategy: "ORB".into(),
                params: BTreeMap::new(),
            }],
        }
    }

    fn detail(e: ApiError) -> String {
        match e {
            ApiError::Validation { detail, .. } => detail,
            _ => panic!("not a refusal of the request"),
        }
    }

    #[test]
    fn sixty_sessions_run_and_sixty_one_do_not() {
        let today = date(12, 3);
        // 28 August to 20 November 2026 is 60 sessions (2, 21, 22 and 15): Labor Day is the one weekday off.
        let ok = check(&request(date(8, 28), date(11, 20)), today).unwrap();
        assert_eq!(ok.sessions.len(), 60);
        assert_eq!(
            (ok.sessions[0], ok.sessions[59]),
            (date(8, 28), date(11, 20))
        );
        assert!(!ok.sessions.contains(&date(9, 7)), "Labor Day");
        assert_eq!(ok.half_spread, DEFAULT_HALF_SPREAD);
        let e = check(&request(date(8, 27), date(11, 20)), today).unwrap_err();
        assert!(detail(e).contains("has 61"));
    }

    #[test]
    fn only_finished_sessions_run() {
        let r = request(date(11, 30), date(12, 2));
        assert!(check(&r, date(12, 3)).is_ok(), "yesterday is finished");
        let e = check(&r, date(12, 2)).unwrap_err();
        assert!(detail(e).contains("must be before today (2026-12-02)"));
    }

    #[test]
    fn the_edges_of_the_money_the_rate_and_the_spread_are_allowed() {
        let today = date(12, 3);
        let mut r = request(date(11, 16), date(11, 20));
        for (capital, rate, half) in [("1000", "0.5", "0"), ("10000000", "3", "1")] {
            r.starting_capital_cad = capital.parse().unwrap();
            r.usd_cad = rate.parse().unwrap();
            r.half_spread = Some(half.parse().unwrap());
            let c = check(&r, today).unwrap();
            assert_eq!(c.half_spread, r.half_spread.unwrap());
        }
    }

    #[test]
    fn a_parameter_is_held_to_its_strategys_range() {
        let today = date(12, 3);
        let mut r = request(date(11, 16), date(11, 20));
        let info = strategy::catalogue()
            .into_iter()
            .find(|i| i.code == "ORB")
            .unwrap();
        let range = info
            .envelope
            .iter()
            .find(|p| p.name == "range_minutes")
            .unwrap()
            .clone();
        r.stocks[0].params.insert("range_minutes".into(), range.max);
        let c = check(&r, today).unwrap();
        assert_eq!(
            c.stocks[0].params,
            vec![("range_minutes".to_string(), range.max)]
        );
        assert_eq!(
            (c.stocks[0].code, c.stocks[0].version),
            ("ORB", info.version)
        );
        r.stocks[0]
            .params
            .insert("range_minutes".into(), range.max + range.step);
        assert!(detail(check(&r, today).unwrap_err()).contains("outside ORB's range"));
    }

    #[test]
    fn the_windows_reach_back_for_what_each_morning_reads() {
        let cal = Calendar::nyse();
        let sessions = [date(11, 16), date(11, 17)];
        let [daily_from, daily_before, minutes_from, minutes_before] =
            windows(&cal, &sessions).unwrap();
        // Sixty sessions before 16 November is 21 August (10 in November, 22, 21, and 7 in August); ten before it is 2 November, whose open is 9:30 EST.
        assert_eq!(daily_from, midnight(date(8, 21)));
        assert_eq!(daily_before, midnight(date(11, 17)));
        assert_eq!(minutes_from.to_rfc3339(), "2026-11-02T14:30:00+00:00");
        assert_eq!(minutes_before.to_rfc3339(), "2026-11-17T21:00:00+00:00");
        assert!(windows(&cal, &[]).is_none());
    }

    #[test]
    fn a_mornings_history_is_the_last_sessions_before_it_and_nothing_later() {
        let cal = Calendar::nyse();
        let symbol = Symbol::new("AAPL").unwrap();
        let bar = |start: DateTime<Utc>, close: i64| PriceBar {
            start_utc: start,
            open: d(close),
            high: d(close),
            low: d(close),
            close: d(close),
            volume: d(100),
            label: "HISTORICAL".into(),
        };
        // Daily bars for every session of August to November, newest stored first to show order is not assumed.
        let mut daily = Vec::new();
        let mut day = date(11, 30);
        while day >= date(8, 3) {
            if open_close(&cal, day).is_some() {
                daily.push(bar(
                    midnight(day),
                    i64::from(chrono::Datelike::ordinal(&day)),
                ));
            }
            day = day.pred_opt().unwrap();
        }
        let mut minutes = Vec::new();
        for day in [date(10, 30), date(11, 13), date(11, 16), date(11, 17)] {
            let open = open_close(&cal, day).unwrap().0;
            for m in 0..3 {
                minutes.push(bar(open + chrono::Duration::minutes(m), 7));
            }
        }
        let s = Stored { daily, minutes };
        let volumes =
            backtest::session_volumes(&cal, s.minutes.iter().map(|b| (b.start_utc, b.volume)));
        let h = history_of(&cal, &symbol, &s, Some(&volumes), date(11, 17));
        assert_eq!(h.daily.len(), DAILY_SESSIONS);
        let last = h.daily.last().unwrap();
        assert_eq!(
            last.start,
            open_close(&cal, date(11, 16)).unwrap().0,
            "the session before, at its open"
        );
        assert_eq!(
            last.close,
            d(i64::from(chrono::Datelike::ordinal(&date(11, 16))))
        );
        assert!(
            h.daily.windows(2).all(|w| w[0].start < w[1].start),
            "oldest first"
        );
        assert_eq!(
            h.volumes.len(),
            3,
            "30 October, 13 and 16 November: not the 17th itself"
        );
        assert!(h.volumes.iter().all(|v| v.len() == 3));
    }

    #[tokio::test]
    async fn a_second_backtest_waits_its_turn_with_a_409() {
        let st = Api::new(
            MemoryBackend::with_user("u", "p", "n"),
            Config {
                allowed_hosts: vec![],
                ui_dir: None,
            },
        );
        let _held = st.backtest.clone().try_lock_owned().unwrap();
        let authed = Authed {
            username: "u".into(),
            session: "s".into(),
        };
        let e = run(
            State(st.clone()),
            authed,
            Body(request(date(11, 16), date(11, 20))),
        )
        .await
        .unwrap_err();
        match e {
            ApiError::Validation { status, detail, .. } => {
                assert_eq!(status, StatusCode::CONFLICT);
                assert!(detail.contains("Another backtest is running"));
            }
            _ => panic!("not a refusal"),
        }
    }
}
