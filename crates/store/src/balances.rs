//! A Virtual account's daily balances as they were saved (`trd.DailyAccountSnapshot`), read at a start with what they
//! can be worked out again from: the day's first summary (`ops.AuditLog`) and the closing prices of the stocks the
//! account traded (`md.BarDaily`, or the day's last 1-minute bar in `md.Bar1m`).

use crate::{Client, StoreError};
use chrono::NaiveDate;
use rust_decimal::Decimal;
use std::collections::BTreeMap;
use tiberius::{Row, Uuid};

/// One day's balance, as its row has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Balance {
    pub as_of: NaiveDate,
    pub cash_cad: Decimal,
    pub cash_usd: Decimal,
    pub market_value_usd: Decimal,
    pub usd_cad: Decimal,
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

impl Balance {
    /// USD was held and valued at a USD.CAD rate of 1, which no day has: it was saved before the rate was known.
    pub fn without_rate(&self) -> bool {
        self.usd_cad == Decimal::ONE
            && !(self.cash_usd.is_zero() && self.market_value_usd.is_zero())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Saved {
    /// Oldest first.
    pub days: Vec<Balance>,
    /// The equity in each session's first summary. Read only when a balance was saved without its rate, as the
    /// closing prices are.
    pub summaries: BTreeMap<NaiveDate, Decimal>,
    pub closes: BTreeMap<(String, NaiveDate), Decimal>,
}

fn dec(r: &Row, i: usize, what: &'static str) -> Result<Decimal, StoreError> {
    r.get::<Decimal, _>(i).ok_or(StoreError::Shape(what))
}

fn day(r: &Row, i: usize) -> Result<NaiveDate, StoreError> {
    r.get::<NaiveDate, _>(i)
        .ok_or(StoreError::Shape("a balance's date"))
}

/// The balances from `since` on.
pub async fn load(c: &mut Client, account: u128, since: NaiveDate) -> Result<Saved, StoreError> {
    let a = Uuid::from_u128(account);
    let mut out = Saved::default();
    let rows = c
        .query(
            "SELECT AsOfDate, CashCad, CashUsd, MarketValueUsd, UsdCadRate, EquityCad, RealizedTradingPnlCad,
                    UnrealizedPnlCad, FxPnlCad, FeesCad, HighWaterMarkCad, DrawdownPct, OpenPositions, TradesClosed
             FROM trd.DailyAccountSnapshot
             WHERE AccountId = @P1 AND Env = 'VIRTUAL' AND AsOfDate >= @P2 ORDER BY AsOfDate;",
            &[&a, &since],
        )
        .await?
        .into_first_result()
        .await?;
    for r in &rows {
        out.days.push(Balance {
            as_of: day(r, 0)?,
            cash_cad: dec(r, 1, "CashCad")?,
            cash_usd: dec(r, 2, "CashUsd")?,
            market_value_usd: dec(r, 3, "MarketValueUsd")?,
            usd_cad: dec(r, 4, "UsdCadRate")?,
            equity_cad: dec(r, 5, "EquityCad")?,
            realized_trading_pnl_cad: dec(r, 6, "RealizedTradingPnlCad")?,
            unrealized_pnl_cad: dec(r, 7, "UnrealizedPnlCad")?,
            fx_pnl_cad: dec(r, 8, "FxPnlCad")?,
            fees_cad: dec(r, 9, "FeesCad")?,
            high_water_mark_cad: dec(r, 10, "HighWaterMarkCad")?,
            drawdown_pct: dec(r, 11, "DrawdownPct")?,
            open_positions: r
                .get::<i32, _>(12)
                .ok_or(StoreError::Shape("OpenPositions"))?,
            trades_closed: r
                .get::<i32, _>(13)
                .ok_or(StoreError::Shape("TradesClosed"))?,
        });
    }
    if !out.days.iter().any(Balance::without_rate) {
        return Ok(out);
    }
    let rows = c
        .query(
            "SELECT TRY_CONVERT(DATE, JSON_VALUE(DetailsJson, '$.session'), 23),
                    TRY_CONVERT(DECIMAL(19,4), JSON_VALUE(DetailsJson, '$.equity_cad'))
             FROM ops.AuditLog WHERE Action = 'SUMMARY' AND Env = 'VIRTUAL' ORDER BY Seq;",
            &[],
        )
        .await?
        .into_first_result()
        .await?;
    for r in &rows {
        if let (Some(d), Some(equity)) = (r.get::<NaiveDate, _>(0), r.get::<Decimal, _>(1)) {
            out.summaries.entry(d).or_insert(equity);
        }
    }
    let rows = c
        .query(
            "SELECT d.AsOfDate, i.Symbol, COALESCE(b.[Close], m.[Close])
             FROM trd.DailyAccountSnapshot AS d
             CROSS JOIN (SELECT DISTINCT InstrumentId FROM trd.Execution WHERE AccountId = @P1) AS x
             JOIN ref.Instrument AS i ON i.InstrumentId = x.InstrumentId
             LEFT JOIN md.BarDaily AS b ON b.InstrumentId = x.InstrumentId AND b.TradingDate = d.AsOfDate
             OUTER APPLY (SELECT TOP (1) k.[Close] FROM md.Bar1m AS k
                 WHERE k.InstrumentId = x.InstrumentId AND k.BarStartUtc >= CONVERT(DATETIME2(0), d.AsOfDate)
                   AND k.BarStartUtc < DATEADD(HOUR, 21, CONVERT(DATETIME2(0), d.AsOfDate))
                 ORDER BY k.BarStartUtc DESC) AS m
             WHERE d.AccountId = @P1 AND d.AsOfDate >= @P2 AND COALESCE(b.[Close], m.[Close]) IS NOT NULL;",
            &[&a, &since],
        )
        .await?
        .into_first_result()
        .await?;
    for r in &rows {
        let symbol = r
            .get::<&str, _>(1)
            .ok_or(StoreError::Shape("a closing price's stock"))?;
        out.closes.insert(
            (symbol.to_string(), day(r, 0)?),
            dec(r, 2, "a closing price")?,
        );
    }
    Ok(out)
}
