//! `ops.AlertLog` (Doc 3; Doc 10, 10.9) and the audit rows of the secrets (Doc 10, 10.3).
//!
//! One row per alert, written when it is raised. Acknowledging it fills `AcknowledgedUtc`, the one column the service
//! may update. A condition clearing isn't written: after a restart, one that still holds is raised again.

use crate::{Client, StoreError};
use tiberius::Uuid;

/// One `ops.AlertLog` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlertRow {
    pub alert_id: u128,
    /// `INFO`, `WARN` or `CRITICAL`.
    pub severity: String,
    pub category: String,
    /// `VIRTUAL`, `PAPER` or `LIVE`.
    pub env: Option<String>,
    pub message: String,
    /// The alert's whole key, such as `gateway.paper`.
    pub dedup_key: Option<String>,
    pub created_utc: chrono::DateTime<chrono::Utc>,
    pub acknowledged_utc: Option<chrono::DateTime<chrono::Utc>>,
}

/// Saves a new alert. Saving the same id again, after an answer that was lost, changes nothing.
pub async fn save_alert(c: &mut Client, a: &AlertRow) -> Result<(), StoreError> {
    let id = Uuid::from_u128(a.alert_id);
    let created = a.created_utc.naive_utc();
    c.execute(
        "IF NOT EXISTS (SELECT 1 FROM ops.AlertLog WHERE AlertId = @P1)
             INSERT ops.AlertLog (AlertId, Severity, Category, Env, Message, DedupKey, CreatedUtc)
             VALUES (@P1, @P2, @P3, @P4, @P5, @P6, @P7);",
        &[
            &id,
            &a.severity.as_str(),
            &a.category.as_str(),
            &a.env.as_deref(),
            &a.message.as_str(),
            &a.dedup_key.as_deref(),
            &created,
        ],
    )
    .await?;
    Ok(())
}

/// Marks an alert acknowledged. One already acknowledged keeps its first time.
pub async fn acknowledge_alert(
    c: &mut Client,
    alert_id: u128,
    at: chrono::DateTime<chrono::Utc>,
) -> Result<(), StoreError> {
    let id = Uuid::from_u128(alert_id);
    let at = at.naive_utc();
    c.execute(
        "UPDATE ops.AlertLog SET AcknowledgedUtc = @P2 WHERE AlertId = @P1 AND AcknowledgedUtc IS NULL;",
        &[&id, &at],
    )
    .await?;
    Ok(())
}

/// The newest `limit` alerts, newest first.
pub async fn recent_alerts(c: &mut Client, limit: i64) -> Result<Vec<AlertRow>, StoreError> {
    let rows = c
        .query(
            "SELECT TOP (@P1) AlertId, Severity, Category, Env, Message, DedupKey, CreatedUtc, AcknowledgedUtc
             FROM ops.AlertLog ORDER BY Seq DESC;",
            &[&limit],
        )
        .await?
        .into_first_result()
        .await?;
    rows.into_iter()
        .map(|r| {
            Ok(AlertRow {
                alert_id: r
                    .get::<Uuid, _>(0)
                    .ok_or(StoreError::Shape("AlertId"))?
                    .as_u128(),
                severity: r.get::<&str, _>(1).unwrap_or_default().to_string(),
                category: r.get::<&str, _>(2).unwrap_or_default().to_string(),
                env: r.get::<&str, _>(3).map(str::to_string),
                message: r.get::<&str, _>(4).unwrap_or_default().to_string(),
                dedup_key: r.get::<&str, _>(5).map(str::to_string),
                created_utc: r
                    .get::<chrono::NaiveDateTime, _>(6)
                    .ok_or(StoreError::Shape("CreatedUtc"))?
                    .and_utc(),
                acknowledged_utc: r.get::<chrono::NaiveDateTime, _>(7).map(|t| t.and_utc()),
            })
        })
        .collect()
}

/// A secret stored or removed from Settings: an audit row with its name only, never its value (`SECRET_STORED` or
/// `SECRET_REMOVED`, Doc 10, 10.3).
pub async fn secret_changed(
    c: &mut Client,
    username: &str,
    name: &str,
    stored: bool,
) -> Result<(), StoreError> {
    let action = if stored {
        "SECRET_STORED"
    } else {
        "SECRET_REMOVED"
    };
    c.execute(
        "SET NOCOUNT ON; SET XACT_ABORT ON;
         DECLARE @d NVARCHAR(MAX) = (SELECT @P1 AS username, 'dashboard' AS via, @P2 AS name
             FOR JSON PATH, WITHOUT_ARRAY_WRAPPER);
         EXEC ops.usp_AppendAudit @Actor = 'USER', @Action = @P3, @EntityType = 'Secret', @DetailsJson = @d;",
        &[&username, &name, &action],
    )
    .await?;
    Ok(())
}
