//! The `ops` tables Phase 0 uses: heartbeats and system events (written by the service as `app_engine`), and your
//! dashboard user (written by tradingctl as the administrator). Every change to the user writes an audit row in the
//! same transaction, through `ops.usp_AppendAudit`, with the user name and never a hash.

use crate::{Client, StoreError};
use std::time::{Duration, Instant};
use tiberius::Row;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BeatStatus {
    Ok,
    Degraded,
    Down,
}

impl BeatStatus {
    fn as_str(self) -> &'static str {
        match self {
            BeatStatus::Ok => "OK",
            BeatStatus::Degraded => "DEGRADED",
            BeatStatus::Down => "DOWN",
        }
    }
}

/// The Database check (Doc 10, 10.5): writes this component's `ops.Heartbeat` row and reads it back. Returns how long
/// the round trip took, which the health board compares with its 1-second limit.
pub async fn beat(
    c: &mut Client,
    component: &str,
    status: BeatStatus,
    detail: Option<&str>,
) -> Result<Duration, StoreError> {
    let t0 = Instant::now();
    let row = c
        .query(
            "SET NOCOUNT ON;
             DECLARE @now DATETIME2(3) = SYSUTCDATETIME();
             UPDATE ops.Heartbeat SET Status = @P2, Detail = @P3, LastBeatUtc = @now WHERE Component = @P1;
             IF @@ROWCOUNT = 0
                 INSERT ops.Heartbeat (Component, Status, Detail, LastBeatUtc) VALUES (@P1, @P2, @P3, @now);
             SELECT Status FROM ops.Heartbeat WHERE Component = @P1 AND LastBeatUtc = @now;",
            &[&component, &status.as_str(), &detail],
        )
        .await?
        .into_row()
        .await?;
    match row.as_ref().and_then(|r| r.get::<&str, _>(0)) {
        Some(s) if s == status.as_str() => Ok(t0.elapsed()),
        _ => Err(StoreError::Shape(
            "the heartbeat row didn't read back as written",
        )),
    }
}

/// One row in `ops.SystemEvent`. `event_type` is at most 24 characters; `details_json` must be JSON.
pub async fn record_event(
    c: &mut Client,
    event_type: &str,
    env: Option<&str>,
    details_json: Option<&str>,
) -> Result<(), StoreError> {
    c.execute(
        "INSERT ops.SystemEvent (EventType, Env, DetailsJson) VALUES (@P1, @P2, @P3)",
        &[&event_type, &env, &details_json],
    )
    .await?;
    Ok(())
}

/// Builds `{"name":"value",...}` in SQL Server, so values are escaped by the server's own JSON writer.
const DETAILS: &str =
    "(SELECT @P1 AS username, 'tradingctl' AS via FOR JSON PATH, WITHOUT_ARRAY_WRAPPER)";

/// The dashboard has one user (Doc 4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct User {
    pub username: String,
    pub password_hash: String,
    pub pin_hash: String,
    pub failed_logins: i32,
    pub failed_pins: i32,
    pub pin_locked: bool,
}

fn user_from(r: &Row) -> Result<User, StoreError> {
    Ok(User {
        username: r
            .get::<&str, _>(0)
            .ok_or(StoreError::Shape("AppUser.Username"))?
            .to_string(),
        password_hash: r
            .get::<&str, _>(1)
            .ok_or(StoreError::Shape("AppUser.PasswordHash"))?
            .to_string(),
        pin_hash: r
            .get::<&str, _>(2)
            .ok_or(StoreError::Shape("AppUser.PinHash"))?
            .to_string(),
        failed_logins: r
            .get::<i32, _>(3)
            .ok_or(StoreError::Shape("AppUser.FailedLoginCount"))?,
        failed_pins: r
            .get::<i32, _>(4)
            .ok_or(StoreError::Shape("AppUser.FailedPinCount"))?,
        pin_locked: r.get::<i32, _>(5).ok_or(StoreError::Shape("PinLocked"))? == 1,
    })
}

/// Every user, which is none or one.
pub async fn users(c: &mut Client) -> Result<Vec<User>, StoreError> {
    let rows = c
        .simple_query(
            "SELECT Username, PasswordHash, PinHash, FailedLoginCount, FailedPinCount, \
             IIF(PinLockedUntilUtc > SYSUTCDATETIME(), 1, 0) FROM ops.AppUser ORDER BY Username;",
        )
        .await?
        .into_first_result()
        .await?;
    rows.iter().map(user_from).collect()
}

async fn in_transaction(
    c: &mut Client,
    sql: &str,
    params: &[&dyn tiberius::ToSql],
) -> Result<(), StoreError> {
    let wrapped = format!(
        "SET XACT_ABORT ON; BEGIN TRANSACTION;
         DECLARE @rc INT; EXEC @rc = sp_getapplock @Resource = N'ops.AppUser', @LockMode = 'Exclusive',
             @LockOwner = 'Transaction', @LockTimeout = 10000;
         IF @rc < 0 THROW 51210, 'Another change to the user is running.', 1;
         {sql}
         COMMIT TRANSACTION;"
    );
    c.execute(wrapped, params).await?;
    Ok(())
}

/// `tradingctl user create`: the first and only user. Refused when a user exists already (error 51211).
pub async fn create_user(
    c: &mut Client,
    username: &str,
    password_hash: &str,
    pin_hash: &str,
) -> Result<(), StoreError> {
    let sql = format!(
        "IF EXISTS (SELECT 1 FROM ops.AppUser)
             THROW 51211, 'A user exists already. Use tradingctl user reset to set a new password and PIN.', 1;
         DECLARE @id UNIQUEIDENTIFIER = NEWID();
         INSERT ops.AppUser (UserId, Username, PasswordHash, PinHash) VALUES (@id, @P1, @P2, @P3);
         DECLARE @d NVARCHAR(MAX) = {DETAILS};
         EXEC ops.usp_AppendAudit @Actor = 'USER', @Action = 'USER_CREATED', @EntityType = 'AppUser',
             @EntityId = @id, @DetailsJson = @d;"
    );
    in_transaction(c, &sql, &[&username, &password_hash, &pin_hash])
        .await
        .map_err(refusal)
}

/// `tradingctl user reset`: a new password and PIN for the one user, with the failure counts and the PIN lockout
/// cleared (Doc 10, 10.2).
pub async fn reset_user(
    c: &mut Client,
    password_hash: &str,
    pin_hash: &str,
) -> Result<String, StoreError> {
    let username = only_user(c).await?;
    let sql = format!(
        "DECLARE @id UNIQUEIDENTIFIER = (SELECT UserId FROM ops.AppUser WHERE Username = @P1);
         UPDATE ops.AppUser SET PasswordHash = @P2, PinHash = @P3, FailedLoginCount = 0, FailedPinCount = 0,
             PinLockedUntilUtc = NULL WHERE UserId = @id;
         DECLARE @d NVARCHAR(MAX) = {DETAILS};
         EXEC ops.usp_AppendAudit @Actor = 'USER', @Action = 'USER_RESET', @EntityType = 'AppUser',
             @EntityId = @id, @DetailsJson = @d;"
    );
    in_transaction(c, &sql, &[&username.as_str(), &password_hash, &pin_hash]).await?;
    Ok(username)
}

/// `tradingctl user set-pin`: a new PIN only, with the PIN failure count and lockout cleared.
pub async fn set_pin(c: &mut Client, pin_hash: &str) -> Result<String, StoreError> {
    let username = only_user(c).await?;
    let sql = format!(
        "DECLARE @id UNIQUEIDENTIFIER = (SELECT UserId FROM ops.AppUser WHERE Username = @P1);
         UPDATE ops.AppUser SET PinHash = @P2, FailedPinCount = 0, PinLockedUntilUtc = NULL WHERE UserId = @id;
         DECLARE @d NVARCHAR(MAX) = {DETAILS};
         EXEC ops.usp_AppendAudit @Actor = 'USER', @Action = 'PIN_SET', @EntityType = 'AppUser',
             @EntityId = @id, @DetailsJson = @d;"
    );
    in_transaction(c, &sql, &[&username.as_str(), &pin_hash]).await?;
    Ok(username)
}

async fn only_user(c: &mut Client) -> Result<String, StoreError> {
    let all = users(c).await?;
    match all.as_slice() {
        [u] => Ok(u.username.clone()),
        [] => Err(StoreError::Refused(
            "there is no user yet: run tradingctl user create".into(),
        )),
        _ => Err(StoreError::Refused(format!(
            "there are {} users, and the dashboard has one",
            all.len()
        ))),
    }
}

/// Turns the server's "a user exists already" error into a plain refusal.
fn refusal(e: StoreError) -> StoreError {
    match e.code() {
        Some(51211) => StoreError::Refused(
            "a user exists already: use tradingctl user reset to set a new password and PIN".into(),
        ),
        _ => e,
    }
}

/// `ops.usp_VerifyAuditChain`: the first row whose hash doesn't match, if any, and how many rows were checked.
pub async fn verify_audit_chain(c: &mut Client) -> Result<(Option<i64>, i64), StoreError> {
    let row = c
        .simple_query(
            "DECLARE @b BIGINT, @r BIGINT, @h BINARY(32);
             EXEC ops.usp_VerifyAuditChain @FirstBadSeq = @b OUTPUT, @RowsChecked = @r OUTPUT, @LastHash = @h OUTPUT;
             SELECT @b, @r;",
        )
        .await?
        .into_row()
        .await?
        .ok_or(StoreError::Shape("usp_VerifyAuditChain"))?;
    Ok((
        row.get::<i64, _>(0),
        row.get::<i64, _>(1)
            .ok_or(StoreError::Shape("RowsChecked"))?,
    ))
}
