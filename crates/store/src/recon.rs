//! `trd.ReconciliationRun` and `trd.ReconciliationDiff` (Doc 3; Doc 8, 8.8; PORT-2): one row per check of an
//! account against its broker, and one per difference the platform couldn't settle itself.
//!
//! A run is saved once it has finished, with its differences, in one transaction. An open difference (one with no
//! `ResolvedUtc`) blocks a promotion (`trd.usp_Promote`) and keeps the account's entries suspended until you
//! resolve it on the reconciliation screen.

use crate::{Client, StoreError};
use chrono::{DateTime, Utc};
use tiberius::Uuid;

/// One difference of a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffRow {
    pub diff_id: u128,
    /// `POSITION`, `CASH`, `OPEN_ORDER`, `EXECUTION` or `PROTECTION`.
    pub kind: String,
    /// The stock, if the difference is about one. A symbol the database doesn't know is saved without one.
    pub symbol: Option<String>,
    pub expected: String,
    pub actual: String,
}

/// One finished check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunRow {
    pub run_id: u128,
    pub account_id: u128,
    /// `VIRTUAL`, `PAPER` or `LIVE`.
    pub env: String,
    /// `STARTUP`, `RECONNECT`, `PERIODIC`, `EOD`, `RESUME` or `MANUAL`.
    pub trigger: String,
    pub started_utc: DateTime<Utc>,
    pub finished_utc: DateTime<Utc>,
    /// `OK`, `MISMATCH` or `FAILED`.
    pub result: String,
    pub diffs: Vec<DiffRow>,
}

/// The columns are NVARCHAR(400); a longer text is cut, never refused, because the run must be saved.
fn cut(s: &str) -> String {
    s.chars().take(400).collect()
}

/// Saves a finished run with its differences, all or nothing. Saving the same run again, after an answer that
/// was lost, changes nothing.
pub async fn save_run(c: &mut Client, r: &RunRow) -> Result<(), StoreError> {
    let diffs: Vec<serde_json::Value> = r
        .diffs
        .iter()
        .map(|d| {
            serde_json::json!({
                "id": Uuid::from_u128(d.diff_id).to_string(),
                "kind": d.kind,
                "symbol": d.symbol,
                "expected": cut(&d.expected),
                "actual": cut(&d.actual),
            })
        })
        .collect();
    let diffs = serde_json::Value::Array(diffs).to_string();
    let count = i32::try_from(r.diffs.len()).unwrap_or(i32::MAX);
    c.execute(
        "SET NOCOUNT ON; SET XACT_ABORT ON;
         IF NOT EXISTS (SELECT 1 FROM trd.ReconciliationRun WHERE RunId = @P1)
         BEGIN
             BEGIN TRANSACTION;
             INSERT trd.ReconciliationRun (RunId, AccountId, Env, TriggerType, StartedUtc, FinishedUtc, Result, DiffCount)
                 VALUES (@P1, @P2, @P3, @P4, @P5, @P6, @P7, @P8);
             INSERT trd.ReconciliationDiff (DiffId, RunId, Kind, InstrumentId, Expected, Actual)
                 SELECT j.id, @P1, j.kind,
                        (SELECT TOP (1) i.InstrumentId FROM ref.Instrument AS i WHERE i.Symbol = j.symbol),
                        j.expected, j.actual
                 FROM OPENJSON(@P9) WITH (id UNIQUEIDENTIFIER '$.id', kind VARCHAR(12) '$.kind',
                     symbol VARCHAR(32) '$.symbol', expected NVARCHAR(400) '$.expected',
                     actual NVARCHAR(400) '$.actual') AS j;
             COMMIT;
         END;",
        &[
            &Uuid::from_u128(r.run_id),
            &Uuid::from_u128(r.account_id),
            &r.env.as_str(),
            &r.trigger.as_str(),
            &r.started_utc.naive_utc(),
            &r.finished_utc.naive_utc(),
            &r.result.as_str(),
            &count,
            &diffs.as_str(),
        ],
    )
    .await?;
    Ok(())
}

/// A difference nobody has resolved yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenDiff {
    pub diff_id: u128,
    pub run_id: u128,
    pub trigger: String,
    pub found_utc: DateTime<Utc>,
    pub kind: String,
    pub symbol: Option<String>,
    pub expected: String,
    pub actual: String,
}

/// The account's open differences, oldest first. While there is one, its entries stay suspended, also after a
/// restart.
pub async fn open_diffs(
    c: &mut Client,
    account_id: u128,
    env: &str,
) -> Result<Vec<OpenDiff>, StoreError> {
    let rows = c
        .query(
            "SELECT d.DiffId, r.RunId, r.TriggerType, r.StartedUtc, d.Kind, i.Symbol, d.Expected, d.Actual
             FROM trd.ReconciliationDiff AS d
             JOIN trd.ReconciliationRun AS r ON r.RunId = d.RunId
             LEFT JOIN ref.Instrument AS i ON i.InstrumentId = d.InstrumentId
             WHERE r.AccountId = @P1 AND r.Env = @P2 AND d.ResolvedUtc IS NULL
             ORDER BY r.StartedUtc, d.Kind, i.Symbol, d.DiffId;",
            &[&Uuid::from_u128(account_id), &env],
        )
        .await?
        .into_first_result()
        .await?;
    rows.into_iter()
        .map(|r| {
            let id = |i: usize, what: &'static str| {
                r.get::<Uuid, _>(i)
                    .map(|u| u.as_u128())
                    .ok_or(StoreError::Shape(what))
            };
            Ok(OpenDiff {
                diff_id: id(0, "DiffId")?,
                run_id: id(1, "RunId")?,
                trigger: r.get::<&str, _>(2).unwrap_or_default().to_string(),
                found_utc: r
                    .get::<chrono::NaiveDateTime, _>(3)
                    .ok_or(StoreError::Shape("StartedUtc"))?
                    .and_utc(),
                kind: r.get::<&str, _>(4).unwrap_or_default().to_string(),
                symbol: r.get::<&str, _>(5).map(str::to_string),
                expected: r.get::<&str, _>(6).unwrap_or_default().to_string(),
                actual: r.get::<&str, _>(7).unwrap_or_default().to_string(),
            })
        })
        .collect()
}

// ---- The reconciliation screen (the Paper desk stage, part 5) -------------------------------------------------------

/// The account an environment's reconciliation screen shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenAccount {
    pub account_id: u128,
    pub name: String,
    /// IBKR's code for it.
    pub broker_code: Option<String>,
}

/// The environment's account that trades: the one with a bot, else its oldest. `None` when it has none.
pub async fn screen_account(
    c: &mut Client,
    env: &str,
) -> Result<Option<ScreenAccount>, StoreError> {
    let row = c
        .query(
            "SELECT TOP (1) a.AccountId, a.Name, a.BrokerAccountCode
             FROM trd.Account AS a
             WHERE a.Env = @P1
             ORDER BY CASE WHEN EXISTS (SELECT 1 FROM trd.Bot AS b WHERE b.AccountId = a.AccountId) THEN 0 ELSE 1 END,
                      a.CreatedUtc, a.AccountId;",
            &[&env],
        )
        .await?
        .into_row()
        .await?;
    let Some(r) = row else {
        return Ok(None);
    };
    Ok(Some(ScreenAccount {
        account_id: r
            .get::<Uuid, _>(0)
            .map(|u| u.as_u128())
            .ok_or(StoreError::Shape("AccountId"))?,
        name: r.get::<&str, _>(1).unwrap_or_default().to_string(),
        broker_code: r.get::<&str, _>(2).map(str::to_string),
    }))
}

/// One check, as the screen lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunSummary {
    pub run_id: u128,
    pub trigger: String,
    pub started_utc: DateTime<Utc>,
    pub finished_utc: Option<DateTime<Utc>>,
    pub result: Option<String>,
    pub diff_count: i32,
}

/// The account's last checks, newest first.
pub async fn recent_runs(
    c: &mut Client,
    account_id: u128,
    env: &str,
    limit: i64,
) -> Result<Vec<RunSummary>, StoreError> {
    let rows = c
        .query(
            "SELECT TOP (@P3) RunId, TriggerType, StartedUtc, FinishedUtc, Result, ISNULL(DiffCount, 0)
             FROM trd.ReconciliationRun
             WHERE AccountId = @P1 AND Env = @P2
             ORDER BY StartedUtc DESC, RunId;",
            &[&Uuid::from_u128(account_id), &env, &limit],
        )
        .await?
        .into_first_result()
        .await?;
    rows.into_iter()
        .map(|r| {
            Ok(RunSummary {
                run_id: r
                    .get::<Uuid, _>(0)
                    .map(|u| u.as_u128())
                    .ok_or(StoreError::Shape("RunId"))?,
                trigger: r.get::<&str, _>(1).unwrap_or_default().to_string(),
                started_utc: r
                    .get::<chrono::NaiveDateTime, _>(2)
                    .ok_or(StoreError::Shape("StartedUtc"))?
                    .and_utc(),
                finished_utc: r.get::<chrono::NaiveDateTime, _>(3).map(|t| t.and_utc()),
                result: r.get::<&str, _>(4).map(str::to_string),
                diff_count: r.get::<i32, _>(5).unwrap_or(0),
            })
        })
        .collect()
}

/// You resolve a difference: its resolution and time are set, with the audit row, in one transaction. False,
/// writing nothing, when the environment has no open difference with that id: it is resolved already, or it is
/// another environment's.
pub async fn resolve(
    c: &mut Client,
    env: &str,
    diff_id: u128,
    resolution: &str,
    by: &str,
) -> Result<bool, StoreError> {
    let resolution = cut(resolution);
    let row = c
        .query(
            "SET NOCOUNT ON; SET XACT_ABORT ON; BEGIN TRANSACTION;
             UPDATE d SET Resolution = @P3, ResolvedUtc = CAST(SYSUTCDATETIME() AS DATETIME2(3))
             FROM trd.ReconciliationDiff AS d
             JOIN trd.ReconciliationRun AS r ON r.RunId = d.RunId
             WHERE d.DiffId = @P1 AND r.Env = @P2 AND d.ResolvedUtc IS NULL;
             DECLARE @n INT = @@ROWCOUNT;
             IF @n = 1
             BEGIN
                 DECLARE @d NVARCHAR(MAX) = (SELECT @P4 AS username, @P3 AS resolution
                     FOR JSON PATH, WITHOUT_ARRAY_WRAPPER);
                 EXEC ops.usp_AppendAudit @Actor = 'USER', @Action = 'RECON_DIFF_RESOLVED', @Env = @P2,
                     @EntityType = 'ReconciliationDiff', @EntityId = @P1, @DetailsJson = @d;
             END;
             COMMIT TRANSACTION;
             SELECT @n;",
            &[&Uuid::from_u128(diff_id), &env, &resolution.as_str(), &by],
        )
        .await?
        .into_row()
        .await?;
    Ok(row.and_then(|r| r.get::<i32, _>(0)) == Some(1))
}

/// Something you did on the reconciliation screen that the trading day carries out in memory: taking IBKR's cash
/// figure (`RECON_CASH_TAKEN`), clearing the block an order of yours put on a stock (`ORDER_BLOCK_CLEARED`), or
/// letting the bot run again (`RECON_RESUMED`). One audit row, by `USER`.
pub async fn audit_action(
    c: &mut Client,
    env: &str,
    action: &str,
    details_json: &str,
) -> Result<(), StoreError> {
    c.execute(
        "SET NOCOUNT ON; SET XACT_ABORT ON;
         EXEC ops.usp_AppendAudit @Actor = 'USER', @Action = @P2, @Env = @P1, @EntityType = 'Reconciliation',
             @DetailsJson = @P3;",
        &[&env, &action, &details_json],
    )
    .await?;
    Ok(())
}

/// You cleared a hold on the dashboard's panel: `HOLD_CLEARED`, with the bot as its entity type.
pub async fn audit_hold(c: &mut Client, env: &str, details_json: &str) -> Result<(), StoreError> {
    c.execute(
        "SET NOCOUNT ON; SET XACT_ABORT ON;
         EXEC ops.usp_AppendAudit @Actor = 'USER', @Action = 'HOLD_CLEARED', @Env = @P1, @EntityType = 'Bot',
             @DetailsJson = @P2;",
        &[&env, &details_json],
    )
    .await?;
    Ok(())
}

/// Shares you hold yourself in a bot's account (`trd.vManualHolding`): the latest row of each stock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Holding {
    pub symbol: String,
    pub qty: rust_decimal::Decimal,
    pub marked_by: String,
    pub note: Option<String>,
    pub marked_utc: DateTime<Utc>,
}

/// The shares marked as yours in the account now, by symbol. A stock whose latest row says none is left out.
pub async fn holdings(c: &mut Client, account_id: u128) -> Result<Vec<Holding>, StoreError> {
    let rows = c
        .query(
            "SELECT i.Symbol, h.Qty, h.MarkedBy, h.Note, h.CreatedUtc
             FROM trd.vManualHolding AS h
             JOIN ref.Instrument AS i ON i.InstrumentId = h.InstrumentId
             WHERE h.AccountId = @P1 AND h.Qty > 0
             ORDER BY i.Symbol;",
            &[&Uuid::from_u128(account_id)],
        )
        .await?
        .into_first_result()
        .await?;
    rows.into_iter()
        .map(|r| {
            Ok(Holding {
                symbol: r.get::<&str, _>(0).unwrap_or_default().to_string(),
                qty: r
                    .get::<rust_decimal::Decimal, _>(1)
                    .ok_or(StoreError::Shape("Qty"))?,
                marked_by: r.get::<&str, _>(2).unwrap_or_default().to_string(),
                note: r.get::<&str, _>(3).map(str::to_string),
                marked_utc: r
                    .get::<chrono::NaiveDateTime, _>(4)
                    .ok_or(StoreError::Shape("CreatedUtc"))?
                    .and_utc(),
            })
        })
        .collect()
}

/// You mark `qty` shares of a stock as yours in the account (zero: none any more): one more row, with the audit
/// row, in one transaction. False, writing nothing, when no US stock has that symbol.
pub async fn mark_holding(
    c: &mut Client,
    account_id: u128,
    env: &str,
    symbol: &str,
    qty: rust_decimal::Decimal,
    note: Option<&str>,
    by: &str,
) -> Result<bool, StoreError> {
    let note = note.map(cut);
    let row = c
        .query(
            "SET NOCOUNT ON; SET XACT_ABORT ON; BEGIN TRANSACTION;
             DECLARE @i UNIQUEIDENTIFIER = (SELECT TOP (1) InstrumentId FROM ref.Instrument
                 WHERE Symbol = @P3 AND Currency = 'USD' ORDER BY InstrumentId);
             IF @i IS NOT NULL
             BEGIN
                 DECLARE @h UNIQUEIDENTIFIER = NEWID();
                 INSERT trd.ManualHolding (ManualHoldingId, AccountId, Env, InstrumentId, Qty, MarkedBy, Note)
                     VALUES (@h, @P1, @P2, @i, @P4, @P6, @P5);
                 DECLARE @d NVARCHAR(MAX) = (SELECT @P6 AS username, @P3 AS symbol,
                     CAST(@P4 AS VARCHAR(40)) AS qty, @P5 AS note FOR JSON PATH, WITHOUT_ARRAY_WRAPPER);
                 EXEC ops.usp_AppendAudit @Actor = 'USER', @Action = 'SHARES_MARKED_YOURS', @Env = @P2,
                     @EntityType = 'ManualHolding', @EntityId = @h, @DetailsJson = @d;
             END;
             COMMIT TRANSACTION;
             SELECT CASE WHEN @i IS NULL THEN 0 ELSE 1 END;",
            &[
                &Uuid::from_u128(account_id),
                &env,
                &symbol,
                &qty,
                &note.as_deref(),
                &by,
            ],
        )
        .await?
        .into_row()
        .await?;
    Ok(row.and_then(|r| r.get::<i32, _>(0)) == Some(1))
}
