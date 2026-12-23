//! The journal (`trd.Trade`, JRN-1) and the daily snapshots (`trd.DailyAccountSnapshot`), read as `app_engine` by the
//! dashboard's review screens (JRN-2, JRN-3) and its CSV export (JRN-4). Nothing here writes: the engine journals
//! each round trip as it closes, and the after-close review writes the day's snapshot (Doc 3, 3.10).

use crate::{Client, StoreError};
use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use rust_decimal::Decimal;
use tiberius::{Row, ToSql, Uuid};

/// Which closed trades to read. Each filter left as `None` keeps every trade.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TradeQuery {
    /// Closed at or after.
    pub closed_from: Option<DateTime<Utc>>,
    /// Closed before.
    pub closed_before: Option<DateTime<Utc>>,
    /// `ref.Strategy.Code`, every version.
    pub strategy: Option<String>,
    /// `ref.Instrument.Symbol`.
    pub symbol: Option<String>,
    /// At most this many rows; the caller asks for one more than it shows to know when there are more.
    pub limit: i64,
}

/// One closed round trip, with the names the journal shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trade {
    pub trade_id: u128,
    pub account_id: u128,
    pub account_name: String,
    pub env: String,
    pub bot_name: Option<String>,
    pub symbol: String,
    pub currency: String,
    pub strategy: Option<String>,
    pub strategy_version: Option<i32>,
    pub regime: Option<String>,
    pub opened_utc: DateTime<Utc>,
    pub closed_utc: DateTime<Utc>,
    pub max_qty: Decimal,
    pub avg_entry_price: Decimal,
    pub avg_exit_price: Decimal,
    pub gross_pnl: Option<Decimal>,
    pub fees: Decimal,
    pub net_pnl: Decimal,
    pub trading_pnl_cad: Option<Decimal>,
    pub fx_rate_at_close: Option<Decimal>,
    pub holding_minutes: Option<i32>,
    pub held_overnight: bool,
    pub entry_reason: String,
    pub exit_reason: String,
    pub exit_note: Option<String>,
    pub mae_pct: Option<Decimal>,
    pub mfe_pct: Option<Decimal>,
}

/// One account's day (`trd.DailyAccountSnapshot`), in CAD.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Day {
    pub account_id: u128,
    pub account_name: String,
    pub env: String,
    pub as_of: NaiveDate,
    pub equity_cad: Decimal,
    pub realized_trading_pnl_cad: Decimal,
    pub unrealized_pnl_cad: Decimal,
    pub fx_pnl_cad: Decimal,
    pub fees_cad: Decimal,
    pub high_water_mark_cad: Decimal,
    pub drawdown_pct: Decimal,
    pub open_positions: i32,
    pub trades_closed: i32,
}

pub(crate) fn text(r: &Row, i: usize, what: &'static str) -> Result<String, StoreError> {
    r.get::<&str, _>(i)
        .map(str::to_string)
        .ok_or(StoreError::Shape(what))
}

pub(crate) fn dec(r: &Row, i: usize, what: &'static str) -> Result<Decimal, StoreError> {
    r.get::<Decimal, _>(i).ok_or(StoreError::Shape(what))
}

pub(crate) fn id(r: &Row, i: usize, what: &'static str) -> Result<u128, StoreError> {
    r.get::<Uuid, _>(i)
        .map(|u| u.as_u128())
        .ok_or(StoreError::Shape(what))
}

pub(crate) fn time(r: &Row, i: usize, what: &'static str) -> Result<DateTime<Utc>, StoreError> {
    r.get::<NaiveDateTime, _>(i)
        .map(|t| DateTime::from_naive_utc_and_offset(t, Utc))
        .ok_or(StoreError::Shape(what))
}

pub(crate) fn int(r: &Row, i: usize, what: &'static str) -> Result<i32, StoreError> {
    r.get::<i32, _>(i).ok_or(StoreError::Shape(what))
}

/// The closed trades of one environment (`env` as the database spells it) that match `q`, in no set order: the
/// caller sorts them, so both backends order ties the same way.
///
/// Trades closed before 23 Dec 2026 were saved with fees of 0. Theirs are read as what the net result is below the
/// gross one, which is what is saved now.
pub async fn trades(c: &mut Client, env: &str, q: &TradeQuery) -> Result<Vec<Trade>, StoreError> {
    let from = q.closed_from.map(|t| t.naive_utc());
    let before = q.closed_before.map(|t| t.naive_utc());
    let p: [&dyn ToSql; 6] = [&env, &from, &before, &q.strategy, &q.symbol, &q.limit];
    let rows = c
        .query(
            "SELECT TOP (@P6) t.TradeId, t.AccountId, a.Name, t.Env, b.Name, i.Symbol, t.Currency, s.Code, s.Version,
                    t.RegimeAtEntry, t.OpenedUtc, t.ClosedUtc, t.MaxQty, t.AvgEntryPrice, t.AvgExitPrice,
                    t.GrossPnlNative,
                    CASE WHEN t.FeesNative = 0 THEN ISNULL(t.GrossPnlNative - t.NetPnlNative, 0) ELSE t.FeesNative END,
                    t.NetPnlNative, t.TradingPnlCad, t.FxRateAtClose,
                    t.HoldingMinutes, t.HeldOvernight, t.EntryReason, t.ExitReason, t.ExitNote, t.MaePct, t.MfePct
             FROM trd.Trade AS t
             JOIN trd.Account AS a ON a.AccountId = t.AccountId AND a.Env = t.Env
             JOIN ref.Instrument AS i ON i.InstrumentId = t.InstrumentId
             LEFT JOIN trd.Bot AS b ON b.BotId = t.BotId AND b.Env = t.Env
             LEFT JOIN ref.Strategy AS s ON s.StrategyId = t.EntryStrategyId
             WHERE t.Env = @P1 AND t.ClosedUtc IS NOT NULL
               AND (@P2 IS NULL OR t.ClosedUtc >= @P2)
               AND (@P3 IS NULL OR t.ClosedUtc < @P3)
               AND (@P4 IS NULL OR s.Code = @P4)
               AND (@P5 IS NULL OR i.Symbol = @P5)
             ORDER BY t.ClosedUtc, t.TradeId",
            &p,
        )
        .await?
        .into_first_result()
        .await?;
    rows.iter()
        .map(|r| {
            Ok(Trade {
                trade_id: id(r, 0, "Trade.TradeId")?,
                account_id: id(r, 1, "Trade.AccountId")?,
                account_name: text(r, 2, "Account.Name")?,
                env: text(r, 3, "Trade.Env")?,
                bot_name: r.get::<&str, _>(4).map(str::to_string),
                symbol: text(r, 5, "Instrument.Symbol")?,
                currency: text(r, 6, "Trade.Currency")?,
                strategy: r.get::<&str, _>(7).map(str::to_string),
                strategy_version: r.get::<i32, _>(8),
                regime: r.get::<&str, _>(9).map(str::to_string),
                opened_utc: time(r, 10, "Trade.OpenedUtc")?,
                closed_utc: time(r, 11, "Trade.ClosedUtc")?,
                max_qty: dec(r, 12, "Trade.MaxQty")?,
                avg_entry_price: dec(r, 13, "Trade.AvgEntryPrice")?,
                avg_exit_price: dec(r, 14, "Trade.AvgExitPrice")?,
                gross_pnl: r.get::<Decimal, _>(15),
                fees: dec(r, 16, "Trade.FeesNative")?,
                net_pnl: dec(r, 17, "Trade.NetPnlNative")?,
                trading_pnl_cad: r.get::<Decimal, _>(18),
                fx_rate_at_close: r.get::<Decimal, _>(19),
                holding_minutes: r.get::<i32, _>(20),
                held_overnight: r
                    .get::<bool, _>(21)
                    .ok_or(StoreError::Shape("Trade.HeldOvernight"))?,
                entry_reason: text(r, 22, "Trade.EntryReason")?,
                exit_reason: text(r, 23, "Trade.ExitReason")?,
                exit_note: r.get::<&str, _>(24).map(str::to_string),
                mae_pct: r.get::<Decimal, _>(25),
                mfe_pct: r.get::<Decimal, _>(26),
            })
        })
        .collect()
}

/// The daily snapshots of one environment's accounts from `from` to `to`, both included, oldest first.
pub async fn days(
    c: &mut Client,
    env: &str,
    from: Option<NaiveDate>,
    to: Option<NaiveDate>,
) -> Result<Vec<Day>, StoreError> {
    let p: [&dyn ToSql; 3] = [&env, &from, &to];
    let rows = c
        .query(
            "SELECT d.AccountId, a.Name, d.Env, d.AsOfDate, d.EquityCad, d.RealizedTradingPnlCad, d.UnrealizedPnlCad,
                    d.FxPnlCad, d.FeesCad, d.HighWaterMarkCad, d.DrawdownPct, d.OpenPositions, d.TradesClosed
             FROM trd.DailyAccountSnapshot AS d
             JOIN trd.Account AS a ON a.AccountId = d.AccountId AND a.Env = d.Env
             WHERE d.Env = @P1
               AND (@P2 IS NULL OR d.AsOfDate >= @P2)
               AND (@P3 IS NULL OR d.AsOfDate <= @P3)
             ORDER BY d.AsOfDate, a.Name, d.AccountId",
            &p,
        )
        .await?
        .into_first_result()
        .await?;
    rows.iter()
        .map(|r| {
            Ok(Day {
                account_id: id(r, 0, "DailyAccountSnapshot.AccountId")?,
                account_name: text(r, 1, "Account.Name")?,
                env: text(r, 2, "DailyAccountSnapshot.Env")?,
                as_of: r
                    .get::<NaiveDate, _>(3)
                    .ok_or(StoreError::Shape("DailyAccountSnapshot.AsOfDate"))?,
                equity_cad: dec(r, 4, "DailyAccountSnapshot.EquityCad")?,
                realized_trading_pnl_cad: dec(r, 5, "DailyAccountSnapshot.RealizedTradingPnlCad")?,
                unrealized_pnl_cad: dec(r, 6, "DailyAccountSnapshot.UnrealizedPnlCad")?,
                fx_pnl_cad: dec(r, 7, "DailyAccountSnapshot.FxPnlCad")?,
                fees_cad: dec(r, 8, "DailyAccountSnapshot.FeesCad")?,
                high_water_mark_cad: dec(r, 9, "DailyAccountSnapshot.HighWaterMarkCad")?,
                drawdown_pct: dec(r, 10, "DailyAccountSnapshot.DrawdownPct")?,
                open_positions: int(r, 11, "DailyAccountSnapshot.OpenPositions")?,
                trades_closed: int(r, 12, "DailyAccountSnapshot.TradesClosed")?,
            })
        })
        .collect()
}
