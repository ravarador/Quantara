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
