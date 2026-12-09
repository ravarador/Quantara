//! What the bot is doing now, for the overview page: the trades still open (`trd.Trade` with no close, with the
//! position's stop and the bracket's target) and the strategy each stock was last given (`ops.AuditLog`'s
//! ASSIGNMENT rows, the only place the engine keeps them). Read as `app_engine`; nothing here writes.

use crate::journal::{dec, id, text, time};
use crate::{Client, StoreError};
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;

/// One round trip that hasn't closed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenTrade {
    pub trade_id: u128,
    pub account_name: String,
    pub bot_name: Option<String>,
    pub symbol: String,
    pub currency: String,
    pub opened_utc: DateTime<Utc>,
    /// The shares held now; the most it held when the position's row isn't there.
    pub qty: Decimal,
    pub avg_entry_price: Decimal,
    pub entry_reason: String,
    /// `trd.Position.ProtectiveStop`.
    pub stop: Option<Decimal>,
    /// The limit of the newest TARGET order for the stock in that account.
    pub target: Option<Decimal>,
}

/// The trades of `env` (as the database spells it) that are still open, oldest first.
pub async fn open_trades(c: &mut Client, env: &str) -> Result<Vec<OpenTrade>, StoreError> {
    let rows = c
        .query(
            "SELECT t.TradeId, a.Name, b.Name, i.Symbol, t.Currency, t.OpenedUtc, ISNULL(p.Qty, t.MaxQty),
                    t.AvgEntryPrice, t.EntryReason, p.ProtectiveStop,
                    (SELECT TOP (1) o.LimitPrice FROM trd.OrderIntent AS o
                     WHERE o.AccountId = t.AccountId AND o.Env = t.Env AND o.InstrumentId = t.InstrumentId
                       AND o.Purpose = 'TARGET'
                     ORDER BY o.CreatedUtc DESC, o.IntentId)
             FROM trd.Trade AS t
             JOIN trd.Account AS a ON a.AccountId = t.AccountId AND a.Env = t.Env
             JOIN ref.Instrument AS i ON i.InstrumentId = t.InstrumentId
             LEFT JOIN trd.Bot AS b ON b.BotId = t.BotId AND b.Env = t.Env
             LEFT JOIN trd.Position AS p ON p.AccountId = t.AccountId AND p.Env = t.Env AND p.TradeId = t.TradeId
             WHERE t.Env = @P1 AND t.ClosedUtc IS NULL
             ORDER BY t.OpenedUtc, t.TradeId;",
            &[&env],
        )
        .await?
        .into_first_result()
        .await?;
    rows.iter()
        .map(|r| {
            Ok(OpenTrade {
                trade_id: id(r, 0, "Trade.TradeId")?,
                account_name: text(r, 1, "Account.Name")?,
                bot_name: r.get::<&str, _>(2).map(str::to_string),
                symbol: text(r, 3, "Instrument.Symbol")?,
                currency: text(r, 4, "Trade.Currency")?,
                opened_utc: time(r, 5, "Trade.OpenedUtc")?,
                qty: dec(r, 6, "Trade.MaxQty")?,
                avg_entry_price: dec(r, 7, "Trade.AvgEntryPrice")?,
                entry_reason: text(r, 8, "Trade.EntryReason")?,
                stop: r.get::<Decimal, _>(9),
                target: r.get::<Decimal, _>(10),
            })
        })
        .collect()
}

/// The strategy a stock was last given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assignment {
    pub symbol: String,
    /// The strategy's code; `NO_TRADE` when the stock is to be left alone.
    pub strategy: String,
    pub version: Option<i32>,
    /// 0 to 1, as the model gave it.
    pub confidence: Option<Decimal>,
    /// The model's reason, on rows written since the engine began keeping it.
    pub explanation: Option<String>,
    pub at: DateTime<Utc>,
}

/// The newest assignment of each stock in `env` made at or after `since`, by symbol.
pub async fn assignments(
    c: &mut Client,
    env: &str,
    since: DateTime<Utc>,
) -> Result<Vec<Assignment>, StoreError> {
    let since = since.naive_utc();
    let rows = c
        .query(
            "SELECT x.Symbol, x.Strategy, x.Version, x.Confidence, x.Explanation, x.OccurredUtc
             FROM (SELECT JSON_VALUE(DetailsJson, '$.symbol') AS Symbol,
                          JSON_VALUE(DetailsJson, '$.strategy') AS Strategy,
                          TRY_CONVERT(int, JSON_VALUE(DetailsJson, '$.version')) AS Version,
                          TRY_CONVERT(decimal(9,3), JSON_VALUE(DetailsJson, '$.confidence')) AS Confidence,
                          JSON_VALUE(DetailsJson, '$.explanation') AS Explanation,
                          OccurredUtc,
                          ROW_NUMBER() OVER (PARTITION BY JSON_VALUE(DetailsJson, '$.symbol') ORDER BY Seq DESC) AS Rn
                   FROM ops.AuditLog
                   WHERE Action = 'ASSIGNMENT' AND Env = @P1 AND OccurredUtc >= @P2) AS x
             WHERE x.Rn = 1 AND x.Symbol IS NOT NULL AND x.Strategy IS NOT NULL
             ORDER BY x.Symbol;",
            &[&env, &since],
        )
        .await?
        .into_first_result()
        .await?;
    rows.iter()
        .map(|r| {
            Ok(Assignment {
                symbol: text(r, 0, "ASSIGNMENT's symbol")?,
                strategy: text(r, 1, "ASSIGNMENT's strategy")?,
                version: r.get::<i32, _>(2),
                confidence: r.get::<Decimal, _>(3),
                explanation: r.get::<&str, _>(4).map(str::to_string),
                at: time(r, 5, "AuditLog.OccurredUtc")?,
            })
        })
        .collect()
}
