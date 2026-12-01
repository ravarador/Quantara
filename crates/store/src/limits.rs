//! Risk limits (`trd.RiskLimitSet`, Doc 7, 7.7), read and written as `app_engine` by the dashboard's API. Rows are
//! never updated or deleted: each change is a new row, and the newest row whose time has come is the one in effect,
//! as `trd.vEffectiveRiskLimits` says. A row whose time hasn't come is waiting; a newer change replaces it, because
//! a newer row wins once both have started.
//!
//! The database refuses a Paper or Live raise that starts within 15 minutes (`TR_RiskLimitSet_CoolingOff`, error
//! 51010). [`save`] never asks for one: a raise starts 15 minutes and 5 seconds after the database's own clock, set in
//! the INSERT itself (Doc 7, 7.7's finding).

use crate::{Client, StoreError};
use chrono::{DateTime, NaiveDateTime, Utc};
use rust_decimal::Decimal;
use tiberius::{Row, ToSql, Uuid};

/// The 17 limit columns, in the order [`values`] and [`limits_from`] use.
pub(crate) const COLUMNS: [&str; 17] = [
    "RiskPerTradePct",
    "MaxPositionPct",
    "MaxStrategySharePct",
    "MaxOpenPositions",
    "MaxTradesPerDay",
    "MaxOrdersPerMinute",
    "MaxDailyLossPct",
    "MaxDrawdownPct",
    "MaxOvernightExposurePct",
    "MaxOrderValueCad",
    "MaxHoldingDays",
    "MinPrice",
    "MaxSpreadBps",
    "MaxParticipationPct",
    "AllowWeekendHolds",
    "HoldThroughEarnings",
    "EntryCutoffMinutes",
];

/// How long a Paper or Live raise waits, in milliseconds: the database's 15 minutes and a 5-second margin.
pub const COOLING_OFF_MS: i64 = 905_000;

/// Error numbers [`save`] raises itself.
pub const ANOTHER_CHANGE_RUNNING: u32 = 51220;
pub const CHANGED_SINCE_READ: u32 = 51221;

/// One row of `trd.RiskLimitSet`.
#[derive(Debug, Clone, PartialEq)]
pub struct LimitSet {
    pub seq: i64,
    pub limit_set_id: u128,
    pub account_id: u128,
    pub env: String,
    pub limits: risk::Limits,
    pub effective_from_utc: DateTime<Utc>,
    pub created_utc: DateTime<Utc>,
    pub created_by: String,
    pub reason: Option<String>,
}

/// One environment's limit rows that matter now: for each account, the one in effect and any waiting after it.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    /// The database's clock when it read them.
    pub db_now: DateTime<Utc>,
    /// Oldest first within each account. A row is waiting when it starts after `db_now`.
    pub sets: Vec<LimitSet>,
}

fn utc(t: NaiveDateTime) -> DateTime<Utc> {
    DateTime::from_naive_utc_and_offset(t, Utc)
}

fn time(r: &Row, i: usize, what: &'static str) -> Result<DateTime<Utc>, StoreError> {
    r.get::<NaiveDateTime, _>(i)
        .map(utc)
        .ok_or(StoreError::Shape(what))
}

fn dec(r: &Row, i: usize) -> Result<Decimal, StoreError> {
    r.get::<Decimal, _>(i)
        .ok_or(StoreError::Shape("a RiskLimitSet decimal"))
}

fn count(r: &Row, i: usize) -> Result<u32, StoreError> {
    r.get::<i32, _>(i)
        .and_then(|n| u32::try_from(n).ok())
        .ok_or(StoreError::Shape("a RiskLimitSet count"))
}

fn flag(r: &Row, i: usize) -> Result<bool, StoreError> {
    r.get::<bool, _>(i)
        .ok_or(StoreError::Shape("a RiskLimitSet flag"))
}

/// The 17 columns from `at` on, in [`COLUMNS`] order.
fn limits_from(r: &Row, at: usize) -> Result<risk::Limits, StoreError> {
    Ok(risk::Limits {
        risk_per_trade_pct: dec(r, at)?,
        max_position_pct: dec(r, at + 1)?,
        max_strategy_share_pct: dec(r, at + 2)?,
        max_open_positions: count(r, at + 3)?,
        max_trades_per_day: count(r, at + 4)?,
        max_orders_per_minute: count(r, at + 5)?,
        max_daily_loss_pct: dec(r, at + 6)?,
        max_drawdown_pct: dec(r, at + 7)?,
        max_overnight_exposure_pct: dec(r, at + 8)?,
        max_order_value_cad: dec(r, at + 9)?,
        max_holding_days: count(r, at + 10)?,
        min_price_usd: dec(r, at + 11)?,
        max_spread_bps: count(r, at + 12)?,
        max_participation_pct: dec(r, at + 13)?,
        allow_weekend_holds: flag(r, at + 14)?,
        hold_through_earnings: flag(r, at + 15)?,
        entry_cutoff_minutes: count(r, at + 16)?,
    })
}

/// The limits as the INSERT's parameters, in [`COLUMNS`] order.
pub(crate) struct Values {
    decimals: [Decimal; 9],
    counts: [i32; 5],
    cutoff: i32,
    flags: [bool; 2],
}

fn to_int(n: u32) -> Result<i32, StoreError> {
    i32::try_from(n).map_err(|_| StoreError::Refused(format!("{n} is too large for a limit")))
}

impl Values {
    pub(crate) fn of(l: &risk::Limits) -> Result<Values, StoreError> {
        Ok(Values {
            decimals: [
                l.risk_per_trade_pct,
                l.max_position_pct,
                l.max_strategy_share_pct,
                l.max_daily_loss_pct,
                l.max_drawdown_pct,
                l.max_overnight_exposure_pct,
                l.max_order_value_cad,
                l.min_price_usd,
                l.max_participation_pct,
            ],
            counts: [
                to_int(l.max_open_positions)?,
                to_int(l.max_trades_per_day)?,
                to_int(l.max_orders_per_minute)?,
                to_int(l.max_holding_days)?,
                to_int(l.max_spread_bps)?,
            ],
            cutoff: to_int(l.entry_cutoff_minutes)?,
            flags: [l.allow_weekend_holds, l.hold_through_earnings],
        })
    }

    /// Pushes the 17 values in [`COLUMNS`] order.
    pub(crate) fn push<'a>(&'a self, p: &mut Vec<&'a dyn ToSql>) {
        let [
            risk,
            pos,
            share,
            daily,
            drawdown,
            overnight,
            order,
            min_price,
            part,
        ] = &self.decimals;
        let [open, trades, orders, days, spread] = &self.counts;
        let [weekend, earnings] = &self.flags;
        p.extend([
            risk as &dyn ToSql,
            pos,
            share,
            open,
            trades,
            orders,
            daily,
            drawdown,
            overnight,
            order,
            days,
            min_price,
            spread,
            part,
            weekend,
            earnings,
            &self.cutoff,
        ]);
    }
}

/// `@P{first}, ..., @P{first + 16}`.
pub(crate) fn placeholders(first: usize) -> String {
    (first..first + COLUMNS.len())
        .map(|i| format!("@P{i}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The rows of one environment (`env` as the database spells it) that matter now: each account's row in effect,
/// and the rows waiting after it.
pub async fn snapshot(c: &mut Client, env: &str) -> Result<Snapshot, StoreError> {
    let cols = COLUMNS.map(|n| format!("r.{n}")).join(", ");
    let sql = format!(
        "SET NOCOUNT ON;
         DECLARE @now DATETIME2(3) = CAST(SYSUTCDATETIME() AS DATETIME2(3));  -- as trd.vEffectiveRiskLimits rounds it
         SELECT @now;
         SELECT r.Seq, r.RiskLimitSetId, r.AccountId, r.Env, {cols}, r.EffectiveFromUtc, r.CreatedUtc, r.CreatedBy, r.Reason
         FROM trd.RiskLimitSet AS r
         OUTER APPLY (SELECT MAX(e.Seq) AS Seq FROM trd.RiskLimitSet AS e
                      WHERE e.AccountId = r.AccountId AND e.EffectiveFromUtc <= @now) AS cur
         WHERE r.Env = @P1 AND (r.Seq = cur.Seq OR (r.Seq > ISNULL(cur.Seq, 0) AND r.EffectiveFromUtc > @now))
         ORDER BY r.AccountId, r.Seq;"
    );
    let mut results = c.query(sql, &[&env]).await?.into_results().await?;
    let rows = results.pop().ok_or(StoreError::Shape("the limit rows"))?;
    let now = results
        .pop()
        .and_then(|r| r.into_iter().next())
        .ok_or(StoreError::Shape("SYSUTCDATETIME()"))?;
    let db_now = time(&now, 0, "SYSUTCDATETIME()")?;
    let at = 4 + COLUMNS.len();
    let sets = rows
        .iter()
        .map(|r| {
            Ok(LimitSet {
                seq: r
                    .get::<i64, _>(0)
                    .ok_or(StoreError::Shape("RiskLimitSet.Seq"))?,
                limit_set_id: r
                    .get::<Uuid, _>(1)
                    .ok_or(StoreError::Shape("RiskLimitSet.RiskLimitSetId"))?
                    .as_u128(),
                account_id: r
                    .get::<Uuid, _>(2)
                    .ok_or(StoreError::Shape("RiskLimitSet.AccountId"))?
                    .as_u128(),
                env: r
                    .get::<&str, _>(3)
                    .ok_or(StoreError::Shape("RiskLimitSet.Env"))?
                    .to_string(),
                limits: limits_from(r, 4)?,
                effective_from_utc: time(r, at, "RiskLimitSet.EffectiveFromUtc")?,
                created_utc: time(r, at + 1, "RiskLimitSet.CreatedUtc")?,
                created_by: r
                    .get::<&str, _>(at + 2)
                    .ok_or(StoreError::Shape("RiskLimitSet.CreatedBy"))?
                    .to_string(),
                reason: r.get::<&str, _>(at + 3).map(str::to_string),
            })
        })
        .collect::<Result<Vec<_>, StoreError>>()?;
    Ok(Snapshot { db_now, sets })
}

/// One change from the dashboard: at most two new rows, and its audit row.
#[derive(Debug, Clone)]
pub struct Change<'a> {
    pub username: &'a str,
    pub account_id: u128,
    /// As the database spells it, such as `PAPER`.
    pub env: &'a str,
    /// The row in effect, and the newest row, when the change was worked out; the change is refused with
    /// [`CHANGED_SINCE_READ`] when either has moved since.
    pub expected_effective: Option<i64>,
    pub expected_latest: Option<i64>,
    /// Starts now.
    pub now: Option<&'a risk::Limits>,
    /// Starts 15 minutes and 5 seconds from now, by the database's clock.
    pub later: Option<&'a risk::Limits>,
    pub reason: Option<&'a str>,
    /// The audit row's details as a JSON object; the database adds `effectiveFromUtc`, when the whole change applies.
    pub details_json: &'a str,
}

/// A row [`save`] wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saved {
    pub seq: i64,
    pub limit_set_id: u128,
    pub effective_from_utc: DateTime<Utc>,
    pub created_utc: DateTime<Utc>,
    pub waits: bool,
}

/// Writes the change's rows and its `LIMITS_CHANGED` audit row in one transaction, under a lock on the account's
/// limits. Returns `None`, writing nothing, when the account's limits moved since `expected_*` were read (a waiting
/// row started, or another change came first), so the caller works the change out again.
pub async fn save(c: &mut Client, ch: &Change<'_>) -> Result<Option<Vec<Saved>>, StoreError> {
    if ch.now.is_none() && ch.later.is_none() {
        return Err(StoreError::Refused("a limit change with no rows".into()));
    }
    let account = Uuid::from_u128(ch.account_id);
    let now_values = ch.now.map(Values::of).transpose()?;
    let later_values = ch.later.map(Values::of).transpose()?;
    let mut p: Vec<&dyn ToSql> = vec![
        &ch.username,
        &account,
        &ch.env,
        &ch.expected_effective,
        &ch.expected_latest,
        &ch.reason,
        &ch.details_json,
    ];
    let cols = COLUMNS.join(", ");
    let insert = |values: &str, starts: &str, waits: u8| {
        format!(
            "INSERT trd.RiskLimitSet (AccountId, Env, {cols}, EffectiveFromUtc, CreatedBy, Reason)
             OUTPUT inserted.Seq, inserted.RiskLimitSetId, inserted.EffectiveFromUtc, inserted.CreatedUtc, {waits} INTO @out
             VALUES (@P2, @P3, {values}, {starts}, @P1, @P6);"
        )
    };
    let mut inserts = String::new();
    if let Some(v) = &now_values {
        inserts.push_str(&insert(&placeholders(p.len() + 1), "@now", 0));
        v.push(&mut p);
    }
    if let Some(v) = &later_values {
        let starts = format!("DATEADD(MILLISECOND, {COOLING_OFF_MS}, SYSUTCDATETIME())");
        inserts.push_str(&insert(&placeholders(p.len() + 1), &starts, 1));
        v.push(&mut p);
    }
    let sql = format!(
        "SET NOCOUNT ON; SET XACT_ABORT ON; BEGIN TRANSACTION;
         DECLARE @lock NVARCHAR(255) = N'trd.RiskLimitSet:' + CONVERT(NVARCHAR(36), @P2);
         DECLARE @rc INT; EXEC @rc = sp_getapplock @Resource = @lock, @LockMode = 'Exclusive',
             @LockOwner = 'Transaction', @LockTimeout = 10000;
         IF @rc < 0 THROW {ANOTHER_CHANGE_RUNNING}, 'Another change to these limits is running.', 1;
         DECLARE @now DATETIME2(3) = CAST(SYSUTCDATETIME() AS DATETIME2(3));
         DECLARE @cur BIGINT = (SELECT MAX(Seq) FROM trd.RiskLimitSet WHERE AccountId = @P2 AND EffectiveFromUtc <= @now);
         DECLARE @last BIGINT = (SELECT MAX(Seq) FROM trd.RiskLimitSet WHERE AccountId = @P2);
         IF ISNULL(@cur, 0) <> ISNULL(@P4, 0) OR ISNULL(@last, 0) <> ISNULL(@P5, 0)
             THROW {CHANGED_SINCE_READ}, 'The limits changed while this change was worked out.', 1;
         DECLARE @out TABLE (Seq BIGINT, Id UNIQUEIDENTIFIER, EffectiveFromUtc DATETIME2(3), CreatedUtc DATETIME2(3), Waits BIT);
         {inserts}
         DECLARE @eff DATETIME2(3) = (SELECT MAX(EffectiveFromUtc) FROM @out);
         DECLARE @entity UNIQUEIDENTIFIER = (SELECT TOP (1) Id FROM @out ORDER BY Seq DESC);
         DECLARE @d NVARCHAR(MAX) = JSON_MODIFY(@P7, '$.effectiveFromUtc', CONVERT(VARCHAR(30), @eff, 127) + 'Z');
         EXEC ops.usp_AppendAudit @Actor = 'USER', @Action = 'LIMITS_CHANGED', @Env = @P3,
             @EntityType = 'RiskLimitSet', @EntityId = @entity, @DetailsJson = @d;
         COMMIT TRANSACTION;
         SELECT Seq, Id, EffectiveFromUtc, CreatedUtc, Waits FROM @out ORDER BY Seq;"
    );
    let rows = match c.query(sql, &p).await {
        Ok(s) => s.into_results().await,
        Err(e) => Err(e),
    };
    let rows = match rows {
        Ok(mut sets) => sets.pop().unwrap_or_default(),
        Err(e) if e.code() == Some(CHANGED_SINCE_READ) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let saved = rows
        .iter()
        .map(|r| {
            Ok(Saved {
                seq: r.get::<i64, _>(0).ok_or(StoreError::Shape("Seq"))?,
                limit_set_id: r
                    .get::<Uuid, _>(1)
                    .ok_or(StoreError::Shape("RiskLimitSetId"))?
                    .as_u128(),
                effective_from_utc: time(r, 2, "EffectiveFromUtc")?,
                created_utc: time(r, 3, "CreatedUtc")?,
                waits: r.get::<bool, _>(4).ok_or(StoreError::Shape("Waits"))?,
            })
        })
        .collect::<Result<Vec<_>, StoreError>>()?;
    Ok(Some(saved))
}
