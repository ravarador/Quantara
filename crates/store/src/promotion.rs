//! What a promotion is decided on, and its record (Stage 5, B63; Doc 12, 12.9).
//!
//! [`facts`] reads the evidence as plain rows and counts: the gate check itself is `gates::check`, which the API
//! feeds from here. [`write`] makes the promoted bot and the `trd.Promotion` row. The API runs both between
//! [`begin`] and [`commit`], so the check that allows a promotion and the rows it writes see the same database.
//!
//! What a promotion copies: the source bot's current strategy assignments and its universe entries still in
//! force. Never limits or money, and no position: the new bot starts flat (ENV-6).

use crate::journal::{id, int, text, time};
use crate::{Client, StoreError};
use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use tiberius::{ToSql, Uuid};

/// The database's refusals, as error numbers.
pub const ANOTHER_PROMOTION: u32 = 51240;
pub const ALREADY_PROMOTED: u32 = 51241;
pub const NO_TARGET_ACCOUNT: u32 = 51242;
pub const NO_SOURCE_BOT: u32 = 51243;
/// `trd.TR_Promotion_OpenDiffs` (V003): a reconciliation difference is open in the source account.
pub const OPEN_DIFFERENCE: u32 = 51050;

/// A bot and its account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotRow {
    pub bot_id: u128,
    pub name: String,
    pub status: String,
    pub account_id: u128,
    pub account_name: String,
    /// The bot this one was promoted from, if any.
    pub promoted_from: Option<u128>,
}

/// An account a promoted bot can go to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountRow {
    pub account_id: u128,
    pub name: String,
    pub status: String,
}

/// One closed round trip of the bot (`trd.Trade`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TripRow {
    /// After costs, in CAD. `None` when the trade has no CAD figure, which the caller treats as a fault.
    pub net_cad: Option<Decimal>,
    pub max_qty: Decimal,
    pub fx_rate_at_close: Option<Decimal>,
    pub held_overnight: bool,
    pub exit_reason: String,
}

/// One run of a test (`ops.TestRun`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestRunRow {
    pub kind: String,
    pub test_no: i32,
    pub env: String,
    pub passed: bool,
    pub run_utc: DateTime<Utc>,
    /// `$.flattenMs` of the notes, when the run measured flatten-all.
    pub flatten_ms: Option<i32>,
}

/// One row of `ops.TradingHalt`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HaltRow {
    pub at: DateTime<Utc>,
    /// `ALL` or the environment.
    pub scope: String,
    /// A halt, or the resume that ended one.
    pub halt: bool,
}

/// The evidence, as the database holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Facts {
    /// Trips and sessions count from here: the latest of the bot's creation, the account's last reset, the newest
    /// version among the strategies the bot is assigned now and, in Virtual, the first fill of the newest simulator
    /// version.
    pub counted_from: DateTime<Utc>,
    pub open_recon_diffs: i32,
    pub open_critical_alerts: i32,
    /// Stocks whose position differs from the executions' net shares, plus executions with no cash row.
    pub ledger_mismatches: i32,
    /// `SERVERPROPERTY('Edition')`.
    pub sql_edition: String,
    /// The last restore drill that passed (`RESTORE_DRILL_OK` in `ops.SystemEvent`).
    pub drill_ok_utc: Option<DateTime<Utc>>,
    pub trips: Vec<TripRow>,
    /// The days since `counted_from` the account has a daily snapshot for, oldest first.
    pub snapshot_days: Vec<NaiveDate>,
    /// Every start of the service since `counted_from`.
    pub service_starts: Vec<DateTime<Utc>>,
    /// Every halt and resume of the whole platform or of this environment, oldest first.
    pub halts: Vec<HaltRow>,
    /// When the engine raised a daily-loss or drawdown trigger in this environment, since `counted_from`.
    pub loss_halts: Vec<DateTime<Utc>>,
    /// Every recorded run, any environment.
    pub test_runs: Vec<TestRunRow>,
    /// The bot's entries that filled, and how many had their stop acknowledged no later than 10 seconds after the
    /// entry's first fill.
    pub entries: i32,
    pub entries_stopped_in_10s: i32,
}

/// The environment's bots, by name.
pub async fn bots(c: &mut Client, env: &str) -> Result<Vec<BotRow>, StoreError> {
    let rows = c
        .query(
            "SELECT b.BotId, b.Name, b.Status, a.AccountId, a.Name, b.PromotedFromBotId
             FROM trd.Bot AS b JOIN trd.Account AS a ON a.AccountId = b.AccountId AND a.Env = b.Env
             WHERE b.Env = @P1 ORDER BY b.Name, b.BotId;",
            &[&env],
        )
        .await?
        .into_first_result()
        .await?;
    rows.iter()
        .map(|r| {
            Ok(BotRow {
                bot_id: id(r, 0, "Bot.BotId")?,
                name: text(r, 1, "Bot.Name")?,
                status: text(r, 2, "Bot.Status")?,
                account_id: id(r, 3, "Account.AccountId")?,
                account_name: text(r, 4, "Account.Name")?,
                promoted_from: r.get::<Uuid, _>(5).map(|u| u.as_u128()),
            })
        })
        .collect()
}

/// The environment's accounts, oldest first.
pub async fn accounts(c: &mut Client, env: &str) -> Result<Vec<AccountRow>, StoreError> {
    let rows = c
        .query(
            "SELECT AccountId, Name, Status FROM trd.Account WHERE Env = @P1 ORDER BY CreatedUtc, AccountId;",
            &[&env],
        )
        .await?
        .into_first_result()
        .await?;
    rows.iter()
        .map(|r| {
            Ok(AccountRow {
                account_id: id(r, 0, "Account.AccountId")?,
                name: text(r, 1, "Account.Name")?,
                status: text(r, 2, "Account.Status")?,
            })
        })
        .collect()
}

async fn times(
    c: &mut Client,
    sql: &str,
    p: &[&dyn ToSql],
    what: &'static str,
) -> Result<Vec<DateTime<Utc>>, StoreError> {
    let rows = c.query(sql, p).await?.into_first_result().await?;
    rows.iter().map(|r| time(r, 0, what)).collect()
}

/// The evidence for promoting `bot`, whose account is `account`, out of `env` (as the database spells it).
pub async fn facts(
    c: &mut Client,
    env: &str,
    bot: u128,
    account: u128,
) -> Result<Facts, StoreError> {
    let b = Uuid::from_u128(bot);
    let a = Uuid::from_u128(account);
    let row = c
        .query(
            "SELECT
                (SELECT MAX(v) FROM (VALUES
                    ((SELECT CreatedUtc FROM trd.Bot WHERE BotId = @P1)),
                    ((SELECT MAX(EntryUtc) FROM trd.CashLedger WHERE AccountId = @P2 AND EntryType = 'RESET')),
                    ((SELECT MAX(s.CreatedUtc) FROM trd.vCurrentAssignment AS ca
                        JOIN ref.Strategy AS s ON s.StrategyId = ca.StrategyId WHERE ca.BotId = @P1)),
                    ((SELECT MIN(e.ExecUtc) FROM trd.Execution AS e
                        WHERE e.AccountId = @P2 AND e.SimModelVersion =
                            (SELECT TOP (1) SimModelVersion FROM trd.Execution
                             WHERE AccountId = @P2 AND SimModelVersion IS NOT NULL ORDER BY Seq DESC)))
                 ) AS t(v)),
                (SELECT COUNT(*) FROM trd.ReconciliationDiff AS d
                    JOIN trd.ReconciliationRun AS r ON r.RunId = d.RunId
                    WHERE r.Env = @P3 AND d.ResolvedUtc IS NULL),
                (SELECT COUNT(*) FROM ops.AlertLog WHERE Severity = 'CRITICAL' AND AcknowledgedUtc IS NULL),
                (SELECT COUNT(*) FROM
                    (SELECT InstrumentId, Qty FROM trd.Position WHERE AccountId = @P2) AS p
                    FULL JOIN (SELECT InstrumentId, SUM(CASE Side WHEN 'BUY' THEN Qty ELSE -Qty END) AS Qty
                               FROM trd.vEffectiveExecution WHERE AccountId = @P2 GROUP BY InstrumentId) AS e
                        ON e.InstrumentId = p.InstrumentId
                    WHERE COALESCE(p.Qty, 0) <> COALESCE(e.Qty, 0))
                + (SELECT COUNT(*) FROM trd.vEffectiveExecution AS e
                    WHERE e.AccountId = @P2 AND NOT EXISTS (SELECT 1 FROM trd.CashLedger AS l
                        WHERE l.ExecutionId = e.ExecutionId AND l.EntryType IN ('BUY', 'SELL'))),
                CONVERT(NVARCHAR(128), SERVERPROPERTY('Edition')),
                (SELECT MAX(OccurredUtc) FROM ops.SystemEvent WHERE EventType = 'RESTORE_DRILL_OK');",
            &[&b, &a, &env],
        )
        .await?
        .into_row()
        .await?
        .ok_or(StoreError::Shape("the promotion's counts"))?;
    let counted_from = time(&row, 0, "the bot's creation")?;
    let from = counted_from.naive_utc();
    let open_recon_diffs = int(&row, 1, "open differences")?;
    let open_critical_alerts = int(&row, 2, "open Critical alerts")?;
    let ledger_mismatches = int(&row, 3, "ledger mismatches")?;
    let sql_edition = text(&row, 4, "the edition")?;
    let drill_ok_utc = row
        .get::<chrono::NaiveDateTime, _>(5)
        .map(|t| DateTime::from_naive_utc_and_offset(t, Utc));

    let rows = c
        .query(
            "SELECT TradingPnlCad, MaxQty, FxRateAtClose, HeldOvernight, ExitReason
             FROM trd.Trade WHERE BotId = @P1 AND Env = @P2 AND ClosedUtc IS NOT NULL AND OpenedUtc >= @P3
             ORDER BY ClosedUtc, TradeId;",
            &[&b, &env, &from],
        )
        .await?
        .into_first_result()
        .await?;
    let trips = rows
        .iter()
        .map(|r| {
            Ok(TripRow {
                net_cad: r.get::<Decimal, _>(0),
                max_qty: r
                    .get::<Decimal, _>(1)
                    .ok_or(StoreError::Shape("Trade.MaxQty"))?,
                fx_rate_at_close: r.get::<Decimal, _>(2),
                held_overnight: r
                    .get::<bool, _>(3)
                    .ok_or(StoreError::Shape("Trade.HeldOvernight"))?,
                exit_reason: text(r, 4, "Trade.ExitReason")?,
            })
        })
        .collect::<Result<Vec<_>, StoreError>>()?;

    let rows = c
        .query(
            "SELECT AsOfDate FROM trd.DailyAccountSnapshot
             WHERE AccountId = @P1 AND AsOfDate >= CAST(@P2 AS DATE) ORDER BY AsOfDate;",
            &[&a, &from],
        )
        .await?
        .into_first_result()
        .await?;
    let snapshot_days = rows
        .iter()
        .map(|r| {
            r.get::<NaiveDate, _>(0)
                .ok_or(StoreError::Shape("Snapshot.AsOfDate"))
        })
        .collect::<Result<Vec<_>, StoreError>>()?;

    let service_starts = times(
        c,
        "SELECT OccurredUtc FROM ops.SystemEvent WHERE EventType = 'SERVICE_STARTING' AND OccurredUtc >= @P1
         ORDER BY Seq;",
        &[&from],
        "SystemEvent.OccurredUtc",
    )
    .await?;
    let rows = c
        .query(
            "SELECT CreatedUtc, Scope, Action FROM ops.TradingHalt WHERE Scope IN ('ALL', @P1) ORDER BY Seq;",
            &[&env],
        )
        .await?
        .into_first_result()
        .await?;
    let halts = rows
        .iter()
        .map(|r| {
            Ok(HaltRow {
                at: time(r, 0, "TradingHalt.CreatedUtc")?,
                scope: text(r, 1, "TradingHalt.Scope")?,
                halt: text(r, 2, "TradingHalt.Action")? == "HALT",
            })
        })
        .collect::<Result<Vec<_>, StoreError>>()?;
    let loss_halts = times(
        c,
        "SELECT OccurredUtc FROM ops.AuditLog
         WHERE Action = 'TRIGGER_RAISED' AND Env = @P1 AND OccurredUtc >= @P2
           AND JSON_VALUE(DetailsJson, '$.trigger') IN ('DAILY_LOSS', 'DRAWDOWN')
         ORDER BY Seq;",
        &[&env, &from],
        "AuditLog.OccurredUtc",
    )
    .await?;

    let rows = c
        .query(
            "SELECT Kind, TestNo, Env, Passed, RunUtc, TRY_CONVERT(INT, JSON_VALUE(NotesJson, '$.flattenMs'))
             FROM ops.TestRun ORDER BY Seq;",
            &[],
        )
        .await?
        .into_first_result()
        .await?;
    let test_runs = rows
        .iter()
        .map(|r| {
            Ok(TestRunRow {
                kind: text(r, 0, "TestRun.Kind")?,
                test_no: int(r, 1, "TestRun.TestNo")?,
                env: text(r, 2, "TestRun.Env")?,
                passed: r
                    .get::<bool, _>(3)
                    .ok_or(StoreError::Shape("TestRun.Passed"))?,
                run_utc: time(r, 4, "TestRun.RunUtc")?,
                flatten_ms: r.get::<i32, _>(5),
            })
        })
        .collect::<Result<Vec<_>, StoreError>>()?;

    let row = c
        .query(
            "WITH entry AS (
                 SELECT i.IntentId, MIN(ev.EventUtc) AS FirstFill
                 FROM trd.OrderIntent AS i
                 JOIN trd.OrderEvent AS ev ON ev.IntentId = i.IntentId
                      AND ev.EventType IN ('PARTIALLY_FILLED', 'FILLED')
                 WHERE i.BotId = @P1 AND i.Env = @P2 AND i.Purpose = 'ENTRY' AND i.CreatedUtc >= @P3
                 GROUP BY i.IntentId)
             SELECT COUNT(*), COUNT(ok.IntentId)
             FROM entry AS e
             OUTER APPLY (SELECT TOP (1) s.IntentId
                          FROM trd.OrderIntent AS s
                          JOIN trd.OrderEvent AS ack ON ack.IntentId = s.IntentId AND ack.EventType = 'ACKNOWLEDGED'
                          WHERE s.ParentIntentId = e.IntentId AND s.Purpose = 'STOP'
                            AND ack.EventUtc <= DATEADD(SECOND, 10, e.FirstFill)) AS ok;",
            &[&b, &env, &from],
        )
        .await?
        .into_row()
        .await?
        .ok_or(StoreError::Shape("the entries"))?;
    Ok(Facts {
        counted_from,
        open_recon_diffs,
        open_critical_alerts,
        ledger_mismatches,
        sql_edition,
        drill_ok_utc,
        trips,
        snapshot_days,
        service_starts,
        halts,
        loss_halts,
        test_runs,
        entries: int(&row, 0, "entries")?,
        entries_stopped_in_10s: int(&row, 1, "entries with a stop")?,
    })
}

/// Opens the transaction a promotion is checked and written in, and takes the lock that lets one run at a time.
pub async fn begin(c: &mut Client) -> Result<(), StoreError> {
    let sql = format!(
        "SET NOCOUNT ON; SET XACT_ABORT ON; BEGIN TRANSACTION;
         DECLARE @rc INT; EXEC @rc = sp_getapplock @Resource = N'trd.Promotion', @LockMode = 'Exclusive',
             @LockOwner = 'Transaction', @LockTimeout = 10000;
         IF @rc < 0 THROW {ANOTHER_PROMOTION}, 'Another promotion is running.', 1;"
    );
    c.simple_query(sql).await?.into_results().await?;
    Ok(())
}

pub async fn commit(c: &mut Client) -> Result<(), StoreError> {
    c.simple_query("COMMIT TRANSACTION;")
        .await?
        .into_results()
        .await?;
    Ok(())
}

/// Ends the transaction with nothing written. Safe when none is open.
pub async fn rollback(c: &mut Client) -> Result<(), StoreError> {
    c.simple_query("IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION;")
        .await?
        .into_results()
        .await?;
    Ok(())
}

/// What [`write`] records.
#[derive(Debug, Clone)]
pub struct NewPromotion<'a> {
    pub from_bot: u128,
    /// As the database spells them.
    pub from_env: &'a str,
    pub to_env: &'a str,
    pub to_account: u128,
    pub bot_name: &'a str,
    /// The verdict the decision was made on (`GateResultsJson`).
    pub gate_json: &'a str,
    pub decided_by: &'a str,
    pub note: Option<&'a str>,
}

/// What [`write`] made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Written {
    pub bot_id: u128,
    pub promotion_id: u128,
    pub assignments: i32,
    pub universe_entries: i32,
}

/// Makes the promoted bot, flat and `CREATED`, with the source bot's current assignments and its universe entries
/// still in force, then the `trd.Promotion` row and a `BOT_PROMOTED` audit row. Call it between [`begin`] and
/// [`commit`]. An assignment the AI chose is copied as yours, because its AI decision belongs to the other
/// environment.
pub async fn write(c: &mut Client, n: &NewPromotion<'_>) -> Result<Written, StoreError> {
    let from = Uuid::from_u128(n.from_bot);
    let to = Uuid::from_u128(n.to_account);
    let p: [&dyn ToSql; 8] = [
        &from,
        &n.from_env,
        &to,
        &n.to_env,
        &n.bot_name,
        &n.gate_json,
        &n.decided_by,
        &n.note,
    ];
    let sql = format!(
        "SET NOCOUNT ON; SET XACT_ABORT ON;
         IF @@TRANCOUNT = 0 THROW 51249, 'A promotion is written inside its transaction.', 1;
         IF NOT EXISTS (SELECT 1 FROM trd.Bot WHERE BotId = @P1 AND Env = @P2)
             THROW {NO_SOURCE_BOT}, 'The bot to promote is not in that environment.', 1;
         IF NOT EXISTS (SELECT 1 FROM trd.Account WHERE AccountId = @P3 AND Env = @P4 AND Status = 'ACTIVE')
             THROW {NO_TARGET_ACCOUNT}, 'The account to promote into is not an active account of that environment.', 1;
         IF EXISTS (SELECT 1 FROM trd.Bot WHERE PromotedFromBotId = @P1 AND Env = @P4)
             THROW {ALREADY_PROMOTED}, 'This bot was promoted already.', 1;
         DECLARE @b UNIQUEIDENTIFIER = NEWID(), @pr UNIQUEIDENTIFIER = NEWID(), @na INT, @nu INT;
         INSERT trd.Bot (BotId, AccountId, Env, Name, PromotedFromBotId, PromotedFromEnv)
             VALUES (@b, @P3, @P4, @P5, @P1, @P2);
         INSERT trd.StrategyAssignment (BotId, Env, InstrumentId, StrategyId, ParamsJson, Source, Rationale)
             SELECT @b, @P4, ca.InstrumentId, ca.StrategyId, ca.ParamsJson,
                    CASE ca.Source WHEN 'AI' THEN 'USER' ELSE ca.Source END, N'Copied at promotion'
             FROM trd.vCurrentAssignment AS ca WHERE ca.BotId = @P1 AND ca.Env = @P2;
         SET @na = @@ROWCOUNT;
         INSERT trd.UniverseEntry (BotId, Env, InstrumentId, Scope, TradingDate, CanMonitor, CanTrade)
             SELECT @b, @P4, u.InstrumentId, u.Scope, u.TradingDate, u.CanMonitor, u.CanTrade
             FROM trd.UniverseEntry AS u
             WHERE u.BotId = @P1 AND u.Env = @P2 AND u.RevokedUtc IS NULL
               AND (u.Scope = 'STANDING' OR u.TradingDate >= CAST(SYSUTCDATETIME() AS DATE));
         SET @nu = @@ROWCOUNT;
         DECLARE @open INT = (SELECT COUNT(*) FROM trd.ReconciliationDiff AS d
             JOIN trd.ReconciliationRun AS r ON r.RunId = d.RunId
             JOIN trd.Bot AS sb ON sb.AccountId = r.AccountId
             WHERE sb.BotId = @P1 AND d.ResolvedUtc IS NULL);
         INSERT trd.Promotion (PromotionId, FromBotId, FromEnv, ToBotId, ToEnv, GateResultsJson, OpenReconDiffs,
                               DecidedBy, Note)
             VALUES (@pr, @P1, @P2, @b, @P4, @P6, @open, @P7, @P8);
         DECLARE @d NVARCHAR(MAX) = (SELECT @P7 AS username, 'dashboard' AS via, @P1 AS fromBotId, @P2 AS fromEnv,
             @P3 AS toAccountId, @P5 AS bot, @pr AS promotionId, @na AS assignments, @nu AS universeEntries,
             @P8 AS note FOR JSON PATH, WITHOUT_ARRAY_WRAPPER);
         EXEC ops.usp_AppendAudit @Actor = 'USER', @Action = 'BOT_PROMOTED', @Env = @P4,
             @EntityType = 'Bot', @EntityId = @b, @DetailsJson = @d;
         SELECT @b, @pr, @na, @nu;"
    );
    let row = c
        .query(sql, &p)
        .await?
        .into_row()
        .await?
        .ok_or(StoreError::Shape("the promoted bot's ids"))?;
    Ok(Written {
        bot_id: id(&row, 0, "the new bot")?,
        promotion_id: id(&row, 1, "the promotion")?,
        assignments: int(&row, 2, "assignments copied")?,
        universe_entries: int(&row, 3, "universe entries copied")?,
    })
}
