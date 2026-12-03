//! Accounts and their bots, made by `tradingctl account add-virtual` (Stage 5, before B54). Nothing else writes
//! `trd.Account` or `trd.Bot` yet: the dashboard and the API only read them.
//!
//! The Virtual account, its one bot, its first limits (Doc 7, 7.2's Virtual defaults) and an `ACCOUNT_CREATED` audit
//! row go in one transaction, so a failure leaves none of them. There is one Virtual account: a second is refused.

use crate::limits::{COLUMNS, Values, placeholders};
use crate::{Client, StoreError};
use rust_decimal::Decimal;
use tiberius::{ToSql, Uuid};

/// The database's refusals, as error numbers.
pub const VIRTUAL_EXISTS: u32 = 51230;
pub const ANOTHER_ACCOUNT_CHANGE: u32 = 51231;
pub const BROKER_CODE_TAKEN: u32 = 51232;

/// What [`create_virtual`] makes.
#[derive(Debug, Clone)]
pub struct NewVirtual<'a> {
    pub name: &'a str,
    /// In CAD, the account's base currency.
    pub starting_cad: Decimal,
    pub bot_name: &'a str,
    pub limits: &'a risk::Limits,
    /// Who made it, for `trd.RiskLimitSet.CreatedBy` and the audit row.
    pub created_by: &'a str,
}

/// The ids [`create_virtual`] gave them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Created {
    pub account_id: u128,
    pub bot_id: u128,
}

/// Makes the Virtual account, its bot (status `CREATED`, as the engine's first start expects), its limits in effect
/// at once and the audit row. Refused, writing nothing, when a Virtual account exists already.
pub async fn create_virtual(c: &mut Client, n: &NewVirtual<'_>) -> Result<Created, StoreError> {
    let limits = Values::of(n.limits)?;
    let mut p: Vec<&dyn ToSql> = vec![&n.name, &n.starting_cad, &n.bot_name, &n.created_by];
    let values = placeholders(p.len() + 1);
    limits.push(&mut p);
    let cols = COLUMNS.join(", ");
    let sql = format!(
        "SET NOCOUNT ON; SET XACT_ABORT ON; BEGIN TRANSACTION;
         DECLARE @rc INT; EXEC @rc = sp_getapplock @Resource = N'trd.Account', @LockMode = 'Exclusive',
             @LockOwner = 'Transaction', @LockTimeout = 10000;
         IF @rc < 0 THROW {ANOTHER_ACCOUNT_CHANGE}, 'Another change to the accounts is running.', 1;
         IF EXISTS (SELECT 1 FROM trd.Account WHERE Env = 'VIRTUAL')
             THROW {VIRTUAL_EXISTS}, 'A Virtual account exists already.', 1;
         DECLARE @a UNIQUEIDENTIFIER = NEWID(), @b UNIQUEIDENTIFIER = NEWID();
         INSERT trd.Account (AccountId, Env, Name, StartingCapital) VALUES (@a, 'VIRTUAL', @P1, @P2);
         INSERT trd.Bot (BotId, AccountId, Env, Name) VALUES (@b, @a, 'VIRTUAL', @P3);
         INSERT trd.RiskLimitSet (AccountId, Env, {cols}, EffectiveFromUtc, CreatedBy, Reason)
             VALUES (@a, 'VIRTUAL', {values}, CAST(SYSUTCDATETIME() AS DATETIME2(3)), @P4,
                     N'The Virtual defaults, Doc 7, 7.2');
         DECLARE @d NVARCHAR(MAX) = (SELECT @P1 AS name, @P2 AS startingCapitalCad, @P3 AS bot, @b AS botId,
             @P4 AS username, 'tradingctl' AS via FOR JSON PATH, WITHOUT_ARRAY_WRAPPER);
         EXEC ops.usp_AppendAudit @Actor = 'USER', @Action = 'ACCOUNT_CREATED', @Env = 'VIRTUAL',
             @EntityType = 'Account', @EntityId = @a, @DetailsJson = @d;
         COMMIT TRANSACTION;
         SELECT @a, @b;"
    );
    let row = c
        .query(sql, &p)
        .await
        .map_err(|e| refusal(StoreError::from(e)))?
        .into_row()
        .await
        .map_err(|e| refusal(StoreError::from(e)))?
        .ok_or(StoreError::Shape("the new account's ids"))?;
    let id = |i: usize| {
        row.get::<Uuid, _>(i)
            .map(|u| u.as_u128())
            .ok_or(StoreError::Shape("a new id"))
    };
    Ok(Created {
        account_id: id(0)?,
        bot_id: id(1)?,
    })
}

/// What [`create_paper`] and [`create_live`] make.
#[derive(Debug, Clone)]
pub struct NewPaper<'a> {
    pub name: &'a str,
    /// IBKR's account code: `DU` and digits for a paper account, `U` and digits for a live one.
    pub broker_code: &'a str,
    /// What the limits' order cap was worked out from, in CAD, for the audit row. The account stores no capital:
    /// its equity is the broker's.
    pub equity_cad: Decimal,
    pub limits: &'a risk::Limits,
    pub created_by: &'a str,
}

/// Makes a Paper account with its limits in effect at once and the audit row. It makes no bot: a Paper bot comes
/// only from promoting a Virtual one (Doc 4). Refused, writing nothing, when an account has that code already.
pub async fn create_paper(c: &mut Client, n: &NewPaper<'_>) -> Result<u128, StoreError> {
    create_broker(c, BrokerEnv::Paper, n).await
}

/// The same for a Live account (Stage 5, B80): its limits are the Paper ones, so Paper rehearsed what Live does.
/// It makes no bot: a Live bot comes only from promoting the Paper one.
pub async fn create_live(c: &mut Client, n: &NewPaper<'_>) -> Result<u128, StoreError> {
    create_broker(c, BrokerEnv::Live, n).await
}

/// The environments with an IBKR account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrokerEnv {
    Paper,
    Live,
}

impl BrokerEnv {
    pub const fn as_str(self) -> &'static str {
        match self {
            BrokerEnv::Paper => "PAPER",
            BrokerEnv::Live => "LIVE",
        }
    }
}

async fn create_broker(
    c: &mut Client,
    env: BrokerEnv,
    n: &NewPaper<'_>,
) -> Result<u128, StoreError> {
    let env = env.as_str();
    let limits = Values::of(n.limits)?;
    let mut p: Vec<&dyn ToSql> = vec![&n.name, &n.broker_code, &n.equity_cad, &n.created_by];
    let values = placeholders(p.len() + 1);
    limits.push(&mut p);
    let cols = COLUMNS.join(", ");
    let sql = format!(
        "SET NOCOUNT ON; SET XACT_ABORT ON; BEGIN TRANSACTION;
         DECLARE @rc INT; EXEC @rc = sp_getapplock @Resource = N'trd.Account', @LockMode = 'Exclusive',
             @LockOwner = 'Transaction', @LockTimeout = 10000;
         IF @rc < 0 THROW {ANOTHER_ACCOUNT_CHANGE}, 'Another change to the accounts is running.', 1;
         IF EXISTS (SELECT 1 FROM trd.Account WHERE BrokerAccountCode = @P2)
             THROW {BROKER_CODE_TAKEN}, 'An account has that broker code already.', 1;
         DECLARE @a UNIQUEIDENTIFIER = NEWID();
         INSERT trd.Account (AccountId, Env, Name, BrokerAccountCode) VALUES (@a, '{env}', @P1, @P2);
         INSERT trd.RiskLimitSet (AccountId, Env, {cols}, EffectiveFromUtc, CreatedBy, Reason)
             VALUES (@a, '{env}', {values}, CAST(SYSUTCDATETIME() AS DATETIME2(3)), @P4,
                     N'The Paper and Live defaults, Doc 7, 7.2');
         DECLARE @d NVARCHAR(MAX) = (SELECT @P1 AS name, @P2 AS brokerAccountCode, @P3 AS equityCadForLimits,
             @P4 AS username, 'tradingctl' AS via FOR JSON PATH, WITHOUT_ARRAY_WRAPPER);
         EXEC ops.usp_AppendAudit @Actor = 'USER', @Action = 'ACCOUNT_CREATED', @Env = '{env}',
             @EntityType = 'Account', @EntityId = @a, @DetailsJson = @d;
         COMMIT TRANSACTION;
         SELECT @a;"
    );
    let row = c
        .query(sql, &p)
        .await
        .map_err(|e| refusal(StoreError::from(e)))?
        .into_row()
        .await
        .map_err(|e| refusal(StoreError::from(e)))?
        .ok_or(StoreError::Shape("the new account's id"))?;
    row.get::<Uuid, _>(0)
        .map(|u| u.as_u128())
        .ok_or(StoreError::Shape("a new id"))
}

fn refusal(e: StoreError) -> StoreError {
    match e.code() {
        Some(BROKER_CODE_TAKEN) => StoreError::Refused(
            "an account has that IBKR code already; each broker account is added once".into(),
        ),
        Some(VIRTUAL_EXISTS) => StoreError::Refused(
            "a Virtual account exists already; there is one, and it keeps its trades".into(),
        ),
        _ => e,
    }
}

/// The Virtual account and its bot, as tradingd's Virtual day reads them at its start (Stage 5, B54).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VirtualAccount {
    pub account_id: u128,
    pub name: String,
    /// In CAD.
    pub starting_cad: Decimal,
    /// `ACTIVE`, `SUSPENDED` or `CLOSED`.
    pub status: String,
    pub bot_id: u128,
    pub bot_name: String,
    pub bot_status: String,
}

/// The Virtual account and its first bot by name, if `tradingctl account add-virtual` has made them.
pub async fn virtual_account(c: &mut Client) -> Result<Option<VirtualAccount>, StoreError> {
    let row = c
        .query(
            "SELECT TOP (1) a.AccountId, a.Name, a.StartingCapital, a.Status, b.BotId, b.Name, b.Status
             FROM trd.Account a JOIN trd.Bot b ON b.AccountId = a.AccountId AND b.Env = a.Env
             WHERE a.Env = 'VIRTUAL'
             ORDER BY a.CreatedUtc, b.Name, b.BotId;",
            &[],
        )
        .await?
        .into_row()
        .await?;
    let Some(r) = row else {
        return Ok(None);
    };
    let id = |i: usize, what: &'static str| {
        r.get::<Uuid, _>(i)
            .map(|u| u.as_u128())
            .ok_or(StoreError::Shape(what))
    };
    let text = |i: usize, what: &'static str| {
        r.get::<&str, _>(i)
            .map(str::to_string)
            .ok_or(StoreError::Shape(what))
    };
    Ok(Some(VirtualAccount {
        account_id: id(0, "AccountId")?,
        name: text(1, "Account.Name")?,
        starting_cad: r
            .get::<Decimal, _>(2)
            .ok_or(StoreError::Shape("StartingCapital"))?,
        status: text(3, "Account.Status")?,
        bot_id: id(4, "BotId")?,
        bot_name: text(5, "Bot.Name")?,
        bot_status: text(6, "Bot.Status")?,
    }))
}

/// A Paper or Live account with its bot, as tradingd's Paper or Live day reads them at its start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaperAccount {
    pub account_id: u128,
    pub bot_id: u128,
    pub bot_status: String,
}

/// The Paper account with this IBKR code and its bot. `None` until both exist: the account is added with
/// `tradingctl`, and its bot comes from promoting the Virtual one (Doc 4).
pub async fn paper_account(
    c: &mut Client,
    broker_code: &str,
) -> Result<Option<PaperAccount>, StoreError> {
    broker_account(c, BrokerEnv::Paper, broker_code).await
}

/// The account of `env` with this IBKR code and its bot, as [`paper_account`]. A Live bot comes from promoting
/// the Paper one.
pub async fn broker_account(
    c: &mut Client,
    env: BrokerEnv,
    broker_code: &str,
) -> Result<Option<PaperAccount>, StoreError> {
    let env = env.as_str();
    let row = c
        .query(
            "SELECT TOP (1) a.AccountId, b.BotId, b.Status
             FROM trd.Account a JOIN trd.Bot b ON b.AccountId = a.AccountId AND b.Env = a.Env
             WHERE a.Env = @P2 AND a.BrokerAccountCode = @P1
             ORDER BY b.CreatedUtc, b.BotId;",
            &[&broker_code, &env],
        )
        .await?
        .into_row()
        .await?;
    let Some(r) = row else {
        return Ok(None);
    };
    let id = |i: usize, what: &'static str| {
        r.get::<Uuid, _>(i)
            .map(|u| u.as_u128())
            .ok_or(StoreError::Shape(what))
    };
    Ok(Some(PaperAccount {
        account_id: id(0, "AccountId")?,
        bot_id: id(1, "BotId")?,
        bot_status: r
            .get::<&str, _>(2)
            .map(str::to_string)
            .ok_or(StoreError::Shape("Bot.Status"))?,
    }))
}

/// Writes the bot's state as the engine has it (`trd.Bot.Status`), so the dashboard shows it. Returns whether the
/// bot was there.
pub async fn set_bot_status(
    c: &mut Client,
    bot_id: u128,
    status: &str,
) -> Result<bool, StoreError> {
    let b = Uuid::from_u128(bot_id);
    let row = c
        .query(
            "SET NOCOUNT ON;
             UPDATE trd.Bot SET Status = @P2 WHERE BotId = @P1 AND Status <> @P2;
             SELECT COUNT(*) FROM trd.Bot WHERE BotId = @P1;",
            &[&b, &status],
        )
        .await?
        .into_row()
        .await?;
    Ok(row.and_then(|r| r.get::<i32, _>(0)).unwrap_or(0) == 1)
}
