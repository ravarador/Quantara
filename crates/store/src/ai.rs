//! `ai.[Call]` (Doc 3; Doc 6, 6.9): one row per call to the AI, written when the call ends, skipped calls
//! included, with the market as its message told it (`ai.RegimeSnapshot`), and this month's spend read back for the
//! spend counter when the service starts. Both tables are append-only: the service may insert, never update or
//! delete. And `ai.BudgetPolicy`, the cap in force.

use crate::{Client, StoreError};
use chrono::{DateTime, NaiveDateTime, Utc};
use rust_decimal::Decimal;
use sha2::{Digest, Sha256};
use tiberius::{Row, Uuid};

/// The market as a call's message told it: an `ai.RegimeSnapshot` row under the call's own id (Doc 6, 6.3). The
/// database works out whether its label is a change from the last one kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotRow {
    pub at: DateTime<Utc>,
    /// `TREND_UP`, `TREND_DOWN`, `RANGE`, `HIGH_VOL`, `RISK_OFF` or `UNKNOWN`.
    pub regime: String,
    pub features_json: String,
    /// The version of the rules that set the label.
    pub classifier: String,
}

/// One `ai.[Call]` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallRow {
    pub call_id: u128,
    pub bot_id: u128,
    /// `VIRTUAL`, `PAPER` or `LIVE`.
    pub env: String,
    /// `MORNING`, `HOURLY`, `EVENT`, `HOLD_EXIT` or `DAILY_REVIEW`.
    pub purpose: String,
    pub trigger_note: Option<String>,
    /// None for a call that isn't about the market, such as the daily review.
    pub snapshot: Option<SnapshotRow>,
    pub model_requested: String,
    pub model_returned: Option<String>,
    pub effort: String,
    pub request_hash: [u8; 32],
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
    pub cost_usd: Decimal,
    pub http_status: Option<u16>,
    pub stop_reason: Option<String>,
    pub provider_request_id: Option<String>,
    pub outcome: String,
    pub request_json: Option<String>,
    pub response_json: Option<String>,
    pub started_utc: DateTime<Utc>,
    pub finished_utc: Option<DateTime<Utc>>,
}

fn tokens(n: Option<u64>) -> Option<i32> {
    n.map(|n| i32::try_from(n).unwrap_or(i32::MAX))
}

fn clip(s: &Option<String>, max: usize) -> Option<String> {
    s.as_ref().map(|s| s.chars().take(max).collect())
}

/// Saves one call with its snapshot. Saving the same id again, after an answer that was lost, changes nothing.
pub async fn save_call(c: &mut Client, r: &CallRow) -> Result<(), StoreError> {
    let id = Uuid::from_u128(r.call_id);
    let bot = Uuid::from_u128(r.bot_id);
    let hash: &[u8] = &r.request_hash;
    let cost = r.cost_usd.round_dp(6);
    let status = r.http_status.map(i32::from);
    let started = r.started_utc.naive_utc();
    let finished = r.finished_utc.map(|t| t.naive_utc());
    let trigger = clip(&r.trigger_note, 200);
    let returned = clip(&r.model_returned, 64);
    let stop = clip(&r.stop_reason, 24);
    let request_id = clip(&r.provider_request_id, 64);
    let seen = r.snapshot.as_ref();
    let seen_at = seen.map(|s| s.at.naive_utc());
    let seen_hash = seen.map(|s| Sha256::digest(s.features_json.as_bytes()).to_vec());
    c.execute(
        "SET NOCOUNT ON; SET XACT_ABORT ON; BEGIN TRANSACTION;
         IF NOT EXISTS (SELECT 1 FROM ai.[Call] WHERE AiCallId = @P1)
         BEGIN
             IF @P24 IS NOT NULL
                 INSERT ai.RegimeSnapshot (SnapshotId, SnapshotUtc, Regime, FeaturesJson, FeaturesHash,
                     IsMaterialChange, ClassifierVersion)
                 SELECT @P1, @P23, @P24, @P25, @P26, CASE WHEN @P24 = (SELECT TOP (1) Regime
                     FROM ai.RegimeSnapshot ORDER BY Seq DESC) THEN 0 ELSE 1 END, @P27;
             INSERT ai.[Call] (AiCallId, BotId, Env, Purpose, TriggerNote, SnapshotId, ModelRequested, ModelReturned,
                 Effort, RequestHash, InputTokens, OutputTokens, CacheReadTokens, CacheWriteTokens, CostUsd,
                 HttpStatus, StopReason, ProviderRequestId, Outcome, RequestJson, ResponseJson, StartedUtc,
                 FinishedUtc)
             VALUES (@P1, @P2, @P3, @P4, @P5, CASE WHEN @P24 IS NULL THEN NULL ELSE @P1 END, @P6, @P7, @P8, @P9,
                 @P10, @P11, @P12, @P13, @P14, @P15, @P16, @P17, @P18, @P19, @P20, @P21, @P22);
         END;
         COMMIT TRANSACTION;",
        &[
            &id,
            &bot,
            &r.env.as_str(),
            &r.purpose.as_str(),
            &trigger.as_deref(),
            &r.model_requested.as_str(),
            &returned.as_deref(),
            &r.effort.as_str(),
            &hash,
            &tokens(r.input_tokens),
            &tokens(r.output_tokens),
            &tokens(r.cache_read_tokens),
            &tokens(r.cache_write_tokens),
            &cost,
            &status,
            &stop.as_deref(),
            &request_id.as_deref(),
            &r.outcome.as_str(),
            &r.request_json.as_deref(),
            &r.response_json.as_deref(),
            &started,
            &finished,
            &seen_at,
            &seen.map(|s| s.regime.as_str()),
            &seen.map(|s| s.features_json.as_str()),
            &seen_hash.as_deref(),
            &seen.map(|s| s.classifier.as_str()),
        ],
    )
    .await?;
    Ok(())
}

fn utc(t: NaiveDateTime) -> DateTime<Utc> {
    DateTime::from_naive_utc_and_offset(t, Utc)
}

fn text(r: &Row, i: usize) -> Option<String> {
    r.get::<&str, _>(i).map(str::to_string)
}

fn count(r: &Row, i: usize) -> Option<u64> {
    r.get::<i32, _>(i).and_then(|n| u64::try_from(n).ok())
}

/// The calls that started from `from` up to `to`, oldest first.
pub async fn calls_between(
    c: &mut Client,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<Vec<CallRow>, StoreError> {
    let rows = c
        .query(
            "SELECT c.AiCallId, c.BotId, c.Env, c.Purpose, c.TriggerNote, c.ModelRequested, c.ModelReturned, c.Effort,
                    c.RequestHash, c.InputTokens, c.OutputTokens, c.CacheReadTokens, c.CacheWriteTokens, c.CostUsd,
                    c.HttpStatus, c.StopReason, c.ProviderRequestId, c.Outcome, c.RequestJson, c.ResponseJson,
                    c.StartedUtc, c.FinishedUtc, s.SnapshotUtc, s.Regime, s.FeaturesJson, s.ClassifierVersion
             FROM ai.[Call] c LEFT JOIN ai.RegimeSnapshot s ON s.SnapshotId = c.SnapshotId
             WHERE c.StartedUtc >= @P1 AND c.StartedUtc < @P2 ORDER BY c.Seq;",
            &[&from.naive_utc(), &to.naive_utc()],
        )
        .await?
        .into_first_result()
        .await?;
    rows.iter()
        .map(|r| {
            let id = |i: usize, what| {
                r.get::<Uuid, _>(i)
                    .map(|u| u.as_u128())
                    .ok_or(StoreError::Shape(what))
            };
            let hash: [u8; 32] = r
                .get::<&[u8], _>(8)
                .and_then(|b| b.try_into().ok())
                .ok_or(StoreError::Shape("RequestHash"))?;
            Ok(CallRow {
                call_id: id(0, "AiCallId")?,
                bot_id: id(1, "BotId")?,
                env: text(r, 2).ok_or(StoreError::Shape("Env"))?,
                purpose: text(r, 3).ok_or(StoreError::Shape("Purpose"))?,
                trigger_note: text(r, 4),
                snapshot: r.get::<NaiveDateTime, _>(22).map(utc).and_then(|at| {
                    Some(SnapshotRow {
                        at,
                        regime: text(r, 23)?,
                        features_json: text(r, 24)?,
                        classifier: text(r, 25)?,
                    })
                }),
                model_requested: text(r, 5).ok_or(StoreError::Shape("ModelRequested"))?,
                model_returned: text(r, 6),
                effort: text(r, 7).ok_or(StoreError::Shape("Effort"))?,
                request_hash: hash,
                input_tokens: count(r, 9),
                output_tokens: count(r, 10),
                cache_read_tokens: count(r, 11),
                cache_write_tokens: count(r, 12),
                cost_usd: r
                    .get::<Decimal, _>(13)
                    .ok_or(StoreError::Shape("CostUsd"))?,
                http_status: r.get::<i32, _>(14).and_then(|n| u16::try_from(n).ok()),
                stop_reason: text(r, 15),
                provider_request_id: text(r, 16),
                outcome: text(r, 17).ok_or(StoreError::Shape("Outcome"))?,
                request_json: text(r, 18),
                response_json: text(r, 19),
                started_utc: r
                    .get::<NaiveDateTime, _>(20)
                    .map(utc)
                    .ok_or(StoreError::Shape("StartedUtc"))?,
                finished_utc: r.get::<NaiveDateTime, _>(21).map(utc),
            })
        })
        .collect()
}

/// What the calls that started from `from` up to `to` cost: the spend counter's start for the month that runs
/// between them (`ai::budget::month_bounds`, New York's calendar month).
pub async fn spent_between(
    c: &mut Client,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<Decimal, StoreError> {
    let row = c
        .query(
            "SELECT CAST(ISNULL(SUM(CostUsd), 0) AS DECIMAL(19,6)) FROM ai.[Call]
             WHERE StartedUtc >= @P1 AND StartedUtc < @P2;",
            &[&from.naive_utc(), &to.naive_utc()],
        )
        .await?
        .into_row()
        .await?
        .ok_or(StoreError::Shape("the month's spend"))?;
    row.get::<Decimal, _>(0)
        .ok_or(StoreError::Shape("the month's spend"))
}

/// The cap in force at `at` (`ai.BudgetPolicy`): the cap in USD and the two alerts in percent. None when no policy
/// was ever saved, and the default of USD 30 with alerts at 50% and 80% applies.
pub async fn budget_policy(
    c: &mut Client,
    at: DateTime<Utc>,
) -> Result<Option<(Decimal, u32, u32)>, StoreError> {
    let row = c
        .query(
            "SELECT TOP (1) MonthlyCapUsd, AlertPct1, AlertPct2 FROM ai.BudgetPolicy
             WHERE EffectiveFromUtc <= @P1 ORDER BY EffectiveFromUtc DESC, Seq DESC;",
            &[&at.naive_utc()],
        )
        .await?
        .into_row()
        .await?;
    let Some(r) = row else {
        return Ok(None);
    };
    let pct = |i: usize| {
        r.get::<i32, _>(i)
            .and_then(|n| u32::try_from(n).ok())
            .ok_or(StoreError::Shape("a BudgetPolicy alert"))
    };
    Ok(Some((
        r.get::<Decimal, _>(0)
            .ok_or(StoreError::Shape("MonthlyCapUsd"))?,
        pct(1)?,
        pct(2)?,
    )))
}
