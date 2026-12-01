//! What the dashboard's API reads by environment (Doc 4, 4.1). Every query that returns a row takes the
//! environment from the route and filters on it, so a Paper route can't read a Live row even with a Live id in its
//! path. [`owner`] answers the other question, which environment an id belongs to, only so a mismatch can be
//! reported as one (ENV-2).

use crate::{Client, StoreError};
use rust_decimal::Decimal;
use tiberius::{Row, Uuid};

/// The kind of id a route names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Account,
    Intent,
    Bot,
    UniverseEntry,
    Suggestion,
}

/// `trd.Account`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub account_id: u128,
    pub env: String,
    pub name: String,
    pub base_currency: String,
    pub broker_account_code: Option<String>,
    pub starting_capital: Option<Decimal>,
    pub status: String,
    pub created_utc: chrono::DateTime<chrono::Utc>,
}

/// `trd.OrderIntent`, with its stock's symbol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Intent {
    pub intent_id: u128,
    pub account_id: u128,
    pub env: String,
    pub symbol: String,
    pub purpose: String,
    pub side: String,
    pub qty: Decimal,
    pub order_type: String,
    pub limit_price: Option<Decimal>,
    pub stop_price: Option<Decimal>,
    pub time_in_force: String,
    pub reason: Option<String>,
    pub created_utc: chrono::DateTime<chrono::Utc>,
}

fn text(r: &Row, i: usize, what: &'static str) -> Result<String, StoreError> {
    Ok(r.get::<&str, _>(i)
        .ok_or(StoreError::Shape(what))?
        .to_string())
}

fn id(r: &Row, i: usize, what: &'static str) -> Result<u128, StoreError> {
    Ok(r.get::<Uuid, _>(i)
        .ok_or(StoreError::Shape(what))?
        .as_u128())
}

fn time(
    r: &Row,
    i: usize,
    what: &'static str,
) -> Result<chrono::DateTime<chrono::Utc>, StoreError> {
    let t = r
        .get::<chrono::NaiveDateTime, _>(i)
        .ok_or(StoreError::Shape(what))?;
    Ok(chrono::DateTime::from_naive_utc_and_offset(t, chrono::Utc))
}

const ACCOUNT_COLUMNS: &str =
    "AccountId, Env, Name, BaseCurrency, BrokerAccountCode, StartingCapital, Status, CreatedUtc";

fn account_from(r: &Row) -> Result<Account, StoreError> {
    Ok(Account {
        account_id: id(r, 0, "Account.AccountId")?,
        env: text(r, 1, "Account.Env")?,
        name: text(r, 2, "Account.Name")?,
        base_currency: text(r, 3, "Account.BaseCurrency")?,
        broker_account_code: r.get::<&str, _>(4).map(str::to_string),
        starting_capital: r.get::<Decimal, _>(5),
        status: text(r, 6, "Account.Status")?,
        created_utc: time(r, 7, "Account.CreatedUtc")?,
    })
}

/// The accounts of one environment (`env` as the database spells it, such as `PAPER`), oldest first.
pub async fn accounts(c: &mut Client, env: &str) -> Result<Vec<Account>, StoreError> {
    let rows = c
        .query(
            format!("SELECT {ACCOUNT_COLUMNS} FROM trd.Account WHERE Env = @P1 ORDER BY CreatedUtc, AccountId;"),
            &[&env],
        )
        .await?
        .into_first_result()
        .await?;
    rows.iter().map(account_from).collect()
}

/// One account of one environment; `None` when that environment has no such account, even if another one does.
pub async fn account(
    c: &mut Client,
    env: &str,
    account_id: u128,
) -> Result<Option<Account>, StoreError> {
    let row = c
        .query(
            format!(
                "SELECT {ACCOUNT_COLUMNS} FROM trd.Account WHERE Env = @P1 AND AccountId = @P2;"
            ),
            &[&env, &Uuid::from_u128(account_id)],
        )
        .await?
        .into_row()
        .await?;
    row.as_ref().map(account_from).transpose()
}

/// One order intent of one environment; `None` when that environment has no such intent.
pub async fn intent(
    c: &mut Client,
    env: &str,
    intent_id: u128,
) -> Result<Option<Intent>, StoreError> {
    let row = c
        .query(
            "SELECT i.IntentId, i.AccountId, i.Env, n.Symbol, i.Purpose, i.Side, i.Qty, i.OrderType, i.LimitPrice,
                    i.StopPrice, i.TimeInForce, i.Reason, i.CreatedUtc
             FROM trd.OrderIntent i JOIN ref.Instrument n ON n.InstrumentId = i.InstrumentId
             WHERE i.Env = @P1 AND i.IntentId = @P2;",
            &[&env, &Uuid::from_u128(intent_id)],
        )
        .await?
        .into_row()
        .await?;
    row.map(|r| {
        Ok(Intent {
            intent_id: id(&r, 0, "OrderIntent.IntentId")?,
            account_id: id(&r, 1, "OrderIntent.AccountId")?,
            env: text(&r, 2, "OrderIntent.Env")?,
            symbol: text(&r, 3, "Instrument.Symbol")?,
            purpose: text(&r, 4, "OrderIntent.Purpose")?,
            side: text(&r, 5, "OrderIntent.Side")?,
            qty: r
                .get::<Decimal, _>(6)
                .ok_or(StoreError::Shape("OrderIntent.Qty"))?,
            order_type: text(&r, 7, "OrderIntent.OrderType")?,
            limit_price: r.get::<Decimal, _>(8),
            stop_price: r.get::<Decimal, _>(9),
            time_in_force: text(&r, 10, "OrderIntent.TimeInForce")?,
            reason: r.get::<&str, _>(11).map(str::to_string),
            created_utc: time(&r, 12, "OrderIntent.CreatedUtc")?,
        })
    })
    .transpose()
}

/// Which environment an id belongs to, as the database spells it, or `None` for an id nobody has.
pub async fn owner(c: &mut Client, kind: Kind, id: u128) -> Result<Option<String>, StoreError> {
    let sql = match kind {
        Kind::Account => "SELECT Env FROM trd.Account WHERE AccountId = @P1;",
        Kind::Intent => "SELECT Env FROM trd.OrderIntent WHERE IntentId = @P1;",
        Kind::Bot => "SELECT Env FROM trd.Bot WHERE BotId = @P1;",
        Kind::UniverseEntry => "SELECT Env FROM trd.UniverseEntry WHERE UniverseEntryId = @P1;",
        Kind::Suggestion => "SELECT Env FROM trd.ScannerSuggestion WHERE SuggestionId = @P1;",
    };
    let row = c
        .query(sql, &[&Uuid::from_u128(id)])
        .await?
        .into_row()
        .await?;
    row.map(|r| text(&r, 0, "Env")).transpose()
}

/// One row of `ops.AuditLog`, as the audit page shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditEntry {
    pub seq: i64,
    pub audit_id: u128,
    pub occurred_utc: chrono::DateTime<chrono::Utc>,
    pub actor: String,
    pub action: String,
    pub env: Option<String>,
    pub entity_type: Option<String>,
    pub entity_id: Option<u128>,
    pub details_json: Option<String>,
    pub row_hash: [u8; 32],
}

/// The audit log, newest first: at most `limit` rows, all older than `before` when given (cursor pagination on
/// `Seq`, Doc 4, 4.1).
pub async fn audit_page(
    c: &mut Client,
    before: Option<i64>,
    limit: i64,
) -> Result<Vec<AuditEntry>, StoreError> {
    let rows = c
        .query(
            "SELECT TOP (@P1) Seq, AuditId, OccurredUtc, Actor, Action, Env, EntityType, EntityId, DetailsJson, RowHash
             FROM ops.AuditLog WHERE @P2 IS NULL OR Seq < @P2 ORDER BY Seq DESC;",
            &[&limit, &before],
        )
        .await?
        .into_first_result()
        .await?;
    rows.iter()
        .map(|r| {
            let hash = r
                .get::<&[u8], _>(9)
                .ok_or(StoreError::Shape("AuditLog.RowHash"))?;
            Ok(AuditEntry {
                seq: r
                    .get::<i64, _>(0)
                    .ok_or(StoreError::Shape("AuditLog.Seq"))?,
                audit_id: id(r, 1, "AuditLog.AuditId")?,
                occurred_utc: time(r, 2, "AuditLog.OccurredUtc")?,
                actor: text(r, 3, "AuditLog.Actor")?,
                action: text(r, 4, "AuditLog.Action")?,
                env: r.get::<&str, _>(5).map(str::to_string),
                entity_type: r.get::<&str, _>(6).map(str::to_string),
                entity_id: r.get::<Uuid, _>(7).map(|u| u.as_u128()),
                details_json: r.get::<&str, _>(8).map(str::to_string),
                row_hash: hash
                    .try_into()
                    .map_err(|_| StoreError::Shape("AuditLog.RowHash"))?,
            })
        })
        .collect()
}
