//! Halts (`ops.TradingHalt`, Doc 3; Doc 10, 10.5) and the Telegram chat you connected (the GLOBAL row of
//! `ops.SettingsVersion`, Doc 10, 10.9), each change with its audit row in the same transaction; and Live's arming
//! and disarming, which only the audit log records (ENV-5): nothing reads it back to decide whether Live is armed.
//!
//! Both tables are append-only. The newest `ops.TradingHalt` row per scope is that scope's state
//! (`ops.vTradingHalt`); the newest GLOBAL settings row whose time has come holds the chat.

use crate::{Client, StoreError};
use chrono::{DateTime, NaiveDateTime, Utc};
use tiberius::Uuid;

/// The newest `ops.TradingHalt` row of one scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HaltRow {
    /// `ALL`, `VIRTUAL`, `PAPER` or `LIVE`.
    pub scope: String,
    /// `HALT` or `RESUME`.
    pub action: String,
    /// `USER`, `SYSTEM` or `TELEGRAM`.
    pub actor: String,
    pub reason: String,
    pub created_utc: DateTime<Utc>,
}

/// A halt or resume to write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HaltWrite {
    pub scope: String,
    pub action: String,
    pub actor: String,
    pub reason: String,
    /// The audit row's details, as JSON: who, from where, never a secret.
    pub details_json: String,
}

/// The chat that alerts go to and commands come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatRow {
    pub chat_id: i64,
    /// How the dashboard names it: `@username`, or the first name.
    pub name: String,
    pub connected_utc: DateTime<Utc>,
}

/// The latest row of every scope that has one.
pub async fn latest_halts(c: &mut Client) -> Result<Vec<HaltRow>, StoreError> {
    let rows = c
        .simple_query(
            "SELECT Scope, Action, Actor, Reason, CreatedUtc FROM ops.vTradingHalt ORDER BY Scope;",
        )
        .await?
        .into_first_result()
        .await?;
    rows.into_iter()
        .map(|r| {
            Ok(HaltRow {
                scope: r.get::<&str, _>(0).unwrap_or_default().to_string(),
                action: r.get::<&str, _>(1).unwrap_or_default().to_string(),
                actor: r.get::<&str, _>(2).unwrap_or_default().to_string(),
                reason: r.get::<&str, _>(3).unwrap_or_default().to_string(),
                created_utc: r
                    .get::<NaiveDateTime, _>(4)
                    .ok_or(StoreError::Shape("CreatedUtc"))?
                    .and_utc(),
            })
        })
        .collect()
}

/// Writes a halt or resume and its audit row (`HALT` or `RESUME`) in one transaction, and returns the row's time.
pub async fn record_halt(c: &mut Client, w: &HaltWrite) -> Result<DateTime<Utc>, StoreError> {
    let rows = c
        .query(
            "SET NOCOUNT ON; SET XACT_ABORT ON; BEGIN TRANSACTION;
             DECLARE @out TABLE (Id UNIQUEIDENTIFIER, CreatedUtc DATETIME2(3));
             INSERT ops.TradingHalt (Scope, Action, Actor, Reason)
             OUTPUT inserted.HaltId, inserted.CreatedUtc INTO @out
             VALUES (@P1, @P2, @P3, @P4);
             DECLARE @id UNIQUEIDENTIFIER = (SELECT Id FROM @out);
             DECLARE @env VARCHAR(7) = CASE WHEN @P1 = 'ALL' THEN NULL ELSE @P1 END;
             EXEC ops.usp_AppendAudit @Actor = @P3, @Action = @P2, @Env = @env,
                 @EntityType = 'TradingHalt', @EntityId = @id, @DetailsJson = @P5;
             COMMIT TRANSACTION;
             SELECT CreatedUtc FROM @out;",
            &[&w.scope, &w.action, &w.actor, &w.reason, &w.details_json],
        )
        .await?
        .into_first_result()
        .await?;
    rows.first()
        .and_then(|r| r.get::<NaiveDateTime, _>(0))
        .map(|t| t.and_utc())
        .ok_or(StoreError::Shape("TradingHalt.CreatedUtc"))
}

/// Live armed (`LIVE_ARMED`) or disarmed (`LIVE_DISARMED`), by `USER` or `SYSTEM`: one audit row, Env `LIVE`.
pub async fn record_arming(
    c: &mut Client,
    actor: &str,
    action: &str,
    details_json: &str,
) -> Result<(), StoreError> {
    c.execute(
        "SET NOCOUNT ON; SET XACT_ABORT ON;
         EXEC ops.usp_AppendAudit @Actor = @P1, @Action = @P2, @Env = 'LIVE', @EntityType = 'LiveArming',
             @DetailsJson = @P3;",
        &[&actor, &action, &details_json],
    )
    .await?;
    Ok(())
}

/// The connected chat, from the newest GLOBAL settings row in effect.
pub async fn telegram_chat(c: &mut Client) -> Result<Option<ChatRow>, StoreError> {
    let rows = c
        .simple_query(
            "SELECT TOP (1) JSON_VALUE(SettingsJson, '$.telegram.chatId'), JSON_VALUE(SettingsJson, '$.telegram.chatName'),
                 JSON_VALUE(SettingsJson, '$.telegram.connectedUtc')
             FROM ops.SettingsVersion
             WHERE Scope = 'GLOBAL' AND EffectiveFromUtc <= CAST(SYSUTCDATETIME() AS DATETIME2(3))
             ORDER BY Seq DESC;",
        )
        .await?
        .into_first_result()
        .await?;
    let Some(r) = rows.first() else {
        return Ok(None);
    };
    let (Some(id), Some(name), Some(at)) = (
        r.get::<&str, _>(0),
        r.get::<&str, _>(1),
        r.get::<&str, _>(2),
    ) else {
        return Ok(None);
    };
    let chat_id = id
        .parse::<i64>()
        .map_err(|_| StoreError::Shape("telegram.chatId"))?;
    let connected_utc = DateTime::parse_from_rfc3339(at)
        .map_err(|_| StoreError::Shape("telegram.connectedUtc"))?
        .with_timezone(&Utc);
    Ok(Some(ChatRow {
        chat_id,
        name: name.to_string(),
        connected_utc,
    }))
}

/// Connects a chat, or with `None` forgets it: a new GLOBAL settings row that keeps every other setting, and its
/// audit row (`TELEGRAM_CONNECTED` or `TELEGRAM_DISCONNECTED`) naming the chat, in one transaction.
pub async fn set_telegram_chat(
    c: &mut Client,
    username: &str,
    chat: Option<&ChatRow>,
) -> Result<(), StoreError> {
    let (json, action, name) = match chat {
        Some(ch) => (
            Some(
                serde_json::json!({
                    "chatId": ch.chat_id.to_string(),
                    "chatName": ch.name,
                    "connectedUtc": ch.connected_utc.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                })
                .to_string(),
            ),
            "TELEGRAM_CONNECTED",
            Some(ch.name.as_str()),
        ),
        None => (None, "TELEGRAM_DISCONNECTED", None),
    };
    let details =
        serde_json::json!({ "username": username, "via": "dashboard", "chat": name }).to_string();
    c.execute(
        "SET NOCOUNT ON; SET XACT_ABORT ON; BEGIN TRANSACTION;
         DECLARE @now DATETIME2(3) = CAST(SYSUTCDATETIME() AS DATETIME2(3));
         DECLARE @old NVARCHAR(MAX) = (SELECT TOP (1) SettingsJson FROM ops.SettingsVersion WITH (UPDLOCK, HOLDLOCK)
             WHERE Scope = 'GLOBAL' AND EffectiveFromUtc <= @now ORDER BY Seq DESC);
         DECLARE @new NVARCHAR(MAX) = CASE WHEN @P1 IS NULL THEN JSON_MODIFY(ISNULL(@old, N'{}'), '$.telegram', NULL)
             ELSE JSON_MODIFY(ISNULL(@old, N'{}'), '$.telegram', JSON_QUERY(@P1)) END;
         INSERT ops.SettingsVersion (Scope, SettingsJson, EffectiveFromUtc, CreatedBy, Reason)
         VALUES ('GLOBAL', @new, @now, @P2, @P3);
         EXEC ops.usp_AppendAudit @Actor = 'USER', @Action = @P3, @EntityType = 'SettingsVersion', @DetailsJson = @P4;
         COMMIT TRANSACTION;",
        &[&json, &username, &action, &details],
    )
    .await?;
    Ok(())
}

/// Records whether an alert reached Telegram (`SENT`, `FAILED` or `SKIPPED`). The first answer stays.
pub async fn alert_telegram(
    c: &mut Client,
    alert_id: u128,
    status: &str,
) -> Result<(), StoreError> {
    let id = Uuid::from_u128(alert_id);
    c.execute(
        "UPDATE ops.AlertLog SET TelegramStatus = @P2 WHERE AlertId = @P1 AND TelegramStatus IS NULL;",
        &[&id, &status],
    )
    .await?;
    Ok(())
}
