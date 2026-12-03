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

/// When each `event_type` row of `env` for `account` (its `$.account` in the details) was written, oldest first:
/// the Live day's starts, from which its sessions behind it are counted (Stage 5, B80).
pub async fn event_times(
    c: &mut Client,
    event_type: &str,
    env: &str,
    account: &str,
) -> Result<Vec<chrono::DateTime<chrono::Utc>>, StoreError> {
    let rows = c
        .query(
            "SELECT OccurredUtc FROM ops.SystemEvent
             WHERE EventType = @P1 AND Env = @P2 AND JSON_VALUE(DetailsJson, '$.account') = @P3
             ORDER BY Seq;",
            &[&event_type, &env, &account],
        )
        .await?
        .into_first_result()
        .await?;
    rows.iter()
        .map(|r| {
            r.get::<chrono::NaiveDateTime, _>(0)
                .map(|t| t.and_utc())
                .ok_or(StoreError::Shape("SystemEvent.OccurredUtc"))
        })
        .collect()
}

/// One row of the engine's audit chain, appended to `ops.AuditLog` by `ops.usp_AppendAudit`, which gives it its
/// place in the database's chain and its time. `details_json` carries the engine's own mark for the row, so a row
/// saved already, by a try whose answer was lost, is not appended again: false then.
pub async fn append_engine_audit(
    c: &mut Client,
    actor: &str,
    action: &str,
    env: Option<&str>,
    entity: Option<(&str, u128)>,
    details_json: &str,
) -> Result<bool, StoreError> {
    let (kind, id) = match entity {
        Some((k, id)) => (Some(k), Some(tiberius::Uuid::from_u128(id))),
        None => (None, None),
    };
    let n = c
        .query(
            "IF EXISTS (SELECT 1 FROM ops.AuditLog
                        WHERE Seq > ISNULL((SELECT MAX(Seq) FROM ops.AuditLog), 0) - 500
                          AND Action = @P2 AND DetailsJson = @P6)
                 SELECT 0;
             ELSE
             BEGIN
                 EXEC ops.usp_AppendAudit @Actor = @P1, @Action = @P2, @Env = @P3, @EntityType = @P4,
                      @EntityId = @P5, @DetailsJson = @P6;
                 SELECT 1;
             END;",
            &[&actor, &action, &env, &kind, &id, &details_json],
        )
        .await?
        .into_row()
        .await?
        .and_then(|r| r.get::<i32, _>(0))
        .ok_or(StoreError::Shape("the audit row's answer"))?;
    Ok(n == 1)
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

/// `ops.usp_VerifyAuditChain` with the newest row's hash too, for the audit page: (first bad row, rows checked,
/// last hash). The hash is `None` when the log is empty.
pub async fn audit_check(
    c: &mut Client,
) -> Result<(Option<i64>, i64, Option<[u8; 32]>), StoreError> {
    let row = c
        .simple_query(
            "DECLARE @b BIGINT, @r BIGINT, @h BINARY(32);
             EXEC ops.usp_VerifyAuditChain @FirstBadSeq = @b OUTPUT, @RowsChecked = @r OUTPUT, @LastHash = @h OUTPUT;
             SELECT @b, @r, @h;",
        )
        .await?
        .into_row()
        .await?
        .ok_or(StoreError::Shape("usp_VerifyAuditChain"))?;
    let last = match row.get::<&[u8], _>(2) {
        None => None,
        Some(h) => Some(h.try_into().map_err(|_| StoreError::Shape("LastHash"))?),
    };
    Ok((
        row.get::<i64, _>(0),
        row.get::<i64, _>(1)
            .ok_or(StoreError::Shape("RowsChecked"))?,
        last,
    ))
}

// The service's side of the user (Doc 4; Doc 10, 10.2), written as `app_engine` by the dashboard's API. Each change
// writes its audit row in the same transaction, with the username and never a password, PIN or hash.

/// The one user as the API checks it, with the database's own clock, so a PIN lockout is judged by the same clock
/// that set it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceUser {
    pub username: String,
    pub password_hash: String,
    pub pin_hash: String,
    pub failed_pins: i32,
    pub pin_locked_until: Option<chrono::DateTime<chrono::Utc>>,
    pub db_now: chrono::DateTime<chrono::Utc>,
}

fn utc(t: chrono::NaiveDateTime) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::from_naive_utc_and_offset(t, chrono::Utc)
}

/// The one user, or none. More than one is refused, since the dashboard has one.
pub async fn service_user(c: &mut Client) -> Result<Option<ServiceUser>, StoreError> {
    let rows = c
        .simple_query(
            "SELECT Username, PasswordHash, PinHash, FailedPinCount, PinLockedUntilUtc, SYSUTCDATETIME() \
             FROM ops.AppUser ORDER BY Username;",
        )
        .await?
        .into_first_result()
        .await?;
    let mut users = Vec::with_capacity(rows.len());
    for r in &rows {
        let text = |i: usize, what: &'static str| -> Result<String, StoreError> {
            Ok(r.get::<&str, _>(i)
                .ok_or(StoreError::Shape(what))?
                .to_string())
        };
        users.push(ServiceUser {
            username: text(0, "AppUser.Username")?,
            password_hash: text(1, "AppUser.PasswordHash")?,
            pin_hash: text(2, "AppUser.PinHash")?,
            failed_pins: r
                .get::<i32, _>(3)
                .ok_or(StoreError::Shape("AppUser.FailedPinCount"))?,
            pin_locked_until: r.get::<chrono::NaiveDateTime, _>(4).map(utc),
            db_now: utc(r
                .get::<chrono::NaiveDateTime, _>(5)
                .ok_or(StoreError::Shape("SYSUTCDATETIME()"))?),
        });
    }
    match users.len() {
        0 | 1 => Ok(users.pop()),
        n => Err(StoreError::Refused(format!(
            "there are {n} users, and the dashboard has one"
        ))),
    }
}

/// Runs `sql` in a transaction that holds the user's lock, then returns the rows of its last result set. `sql` sees
/// `@id`, the user's id, and refuses with 51212 when `@P1` no longer names the user.
async fn user_change(
    c: &mut Client,
    sql: &str,
    params: &[&dyn tiberius::ToSql],
) -> Result<Vec<Row>, StoreError> {
    let wrapped = format!(
        "SET NOCOUNT ON; SET XACT_ABORT ON; BEGIN TRANSACTION;
         DECLARE @rc INT; EXEC @rc = sp_getapplock @Resource = N'ops.AppUser', @LockMode = 'Exclusive',
             @LockOwner = 'Transaction', @LockTimeout = 10000;
         IF @rc < 0 THROW 51210, 'Another change to the user is running.', 1;
         DECLARE @id UNIQUEIDENTIFIER = (SELECT UserId FROM ops.AppUser WHERE Username = @P1);
         IF @id IS NULL THROW 51212, 'The user changed while this request ran.', 1;
         {sql}
         COMMIT TRANSACTION;"
    );
    let mut sets = c.query(wrapped, params).await?.into_results().await?;
    Ok(sets.pop().unwrap_or_default())
}

/// Details for the dashboard's audit rows, built by SQL Server's own JSON writer: `{"username":...,"via":"dashboard"}`
/// plus `extra`, a list of `, <expression> AS <name>` items.
fn dashboard_details(extra: &str) -> String {
    format!(
        "(SELECT @P1 AS username, 'dashboard' AS via{extra} FOR JSON PATH, INCLUDE_NULL_VALUES, WITHOUT_ARRAY_WRAPPER)"
    )
}

fn user_audit(action: &str, details: &str) -> String {
    format!(
        "DECLARE @d_{action} NVARCHAR(MAX) = {details};
         EXEC ops.usp_AppendAudit @Actor = 'USER', @Action = '{action}', @EntityType = 'AppUser', @EntityId = @id,
             @DetailsJson = @d_{action};"
    )
}

/// A sign-in with the right password: the failed sign-ins are cleared and the time kept (audit `SIGN_IN`).
pub async fn sign_in_succeeded(c: &mut Client, username: &str) -> Result<(), StoreError> {
    let sql = format!(
        "UPDATE ops.AppUser SET FailedLoginCount = 0, LastLoginUtc = SYSUTCDATETIME() WHERE UserId = @id;
         {}",
        user_audit("SIGN_IN", &dashboard_details(""))
    );
    user_change(c, &sql, &[&username]).await.map(drop)
}

/// A sign-in refused for a wrong password, for the one user (audit `SIGN_IN_FAILED`). `slowed` says that this
/// failure made the API slow sign-ins down, which Doc 10, 10.2 makes a security event (`SIGN_IN_SLOWED`).
pub async fn sign_in_failed(
    c: &mut Client,
    username: &str,
    slowed: bool,
) -> Result<(), StoreError> {
    let mut sql = format!(
        "UPDATE ops.AppUser SET FailedLoginCount = FailedLoginCount + 1 WHERE UserId = @id;
         DECLARE @n INT = (SELECT FailedLoginCount FROM ops.AppUser WHERE UserId = @id);
         {}",
        user_audit(
            "SIGN_IN_FAILED",
            &dashboard_details(", @n AS failedSignIns")
        )
    );
    if slowed {
        sql.push_str(&user_audit("SIGN_IN_SLOWED", &dashboard_details("")));
    }
    user_change(c, &sql, &[&username]).await.map(drop)
}

/// A sign-in with a username that isn't the user's. Nothing names the user, so the audit row (`SIGN_IN_FAILED`) has
/// no entity and doesn't keep what was typed, which could be a password typed into the wrong box.
pub async fn sign_in_unknown(c: &mut Client, slowed: bool) -> Result<(), StoreError> {
    let mut sql = String::from(
        "SET NOCOUNT ON; SET XACT_ABORT ON; BEGIN TRANSACTION;
         DECLARE @d NVARCHAR(MAX) = (SELECT CAST(0 AS BIT) AS knownUser, 'dashboard' AS via FOR JSON PATH, WITHOUT_ARRAY_WRAPPER);
         EXEC ops.usp_AppendAudit @Actor = 'USER', @Action = 'SIGN_IN_FAILED', @DetailsJson = @d;",
    );
    if slowed {
        sql.push_str(
            "SET @d = (SELECT 'dashboard' AS via FOR JSON PATH, WITHOUT_ARRAY_WRAPPER);
             EXEC ops.usp_AppendAudit @Actor = 'USER', @Action = 'SIGN_IN_SLOWED', @DetailsJson = @d;",
        );
    }
    sql.push_str("COMMIT TRANSACTION;");
    c.execute(sql, &[]).await?;
    Ok(())
}

/// A wrong PIN (audit `PIN_WRONG`). The `lock_after`th wrong PIN in a row locks PIN actions for `lock_minutes`
/// minutes by the database's clock and starts the count again (audit `PIN_LOCKED`). Returns when the lockout ends,
/// if this PIN started one.
pub async fn pin_wrong(
    c: &mut Client,
    username: &str,
    lock_after: i32,
    lock_minutes: i32,
) -> Result<Option<chrono::DateTime<chrono::Utc>>, StoreError> {
    let sql = format!(
        "UPDATE ops.AppUser SET FailedPinCount = FailedPinCount + 1 WHERE UserId = @id;
         DECLARE @n INT = (SELECT FailedPinCount FROM ops.AppUser WHERE UserId = @id);
         DECLARE @until DATETIME2(3) = NULL;
         {wrong}
         IF @n >= @P2
         BEGIN
             SET @until = DATEADD(MINUTE, @P3, SYSUTCDATETIME());
             UPDATE ops.AppUser SET FailedPinCount = 0, PinLockedUntilUtc = @until WHERE UserId = @id;
             {locked}
         END;
         SELECT @until;",
        wrong = user_audit("PIN_WRONG", &dashboard_details(", @n AS wrongPins")),
        locked = user_audit(
            "PIN_LOCKED",
            &dashboard_details(", CONVERT(VARCHAR(30), @until, 127) + 'Z' AS lockedUntilUtc")
        ),
    );
    let rows = user_change(c, &sql, &[&username, &lock_after, &lock_minutes]).await?;
    Ok(rows
        .first()
        .and_then(|r| r.get::<chrono::NaiveDateTime, _>(0))
        .map(utc))
}

/// A right PIN: the count of wrong ones starts again. Writes nothing when it is already zero.
pub async fn pin_right(c: &mut Client, username: &str) -> Result<(), StoreError> {
    c.execute(
        "UPDATE ops.AppUser SET FailedPinCount = 0 WHERE Username = @P1 AND FailedPinCount <> 0;",
        &[&username],
    )
    .await?;
    Ok(())
}

/// A new password set from the dashboard, after the PIN was checked (audit `PASSWORD_CHANGED`).
pub async fn change_password(
    c: &mut Client,
    username: &str,
    password_hash: &str,
) -> Result<(), StoreError> {
    let sql = format!(
        "UPDATE ops.AppUser SET PasswordHash = @P2, FailedLoginCount = 0 WHERE UserId = @id;
         {}",
        user_audit("PASSWORD_CHANGED", &dashboard_details(""))
    );
    user_change(c, &sql, &[&username, &password_hash])
        .await
        .map(drop)
}

/// A new PIN set from the dashboard, after the current PIN was checked (audit `PIN_CHANGED`).
pub async fn change_pin(c: &mut Client, username: &str, pin_hash: &str) -> Result<(), StoreError> {
    let sql = format!(
        "UPDATE ops.AppUser SET PinHash = @P2, FailedPinCount = 0, PinLockedUntilUtc = NULL WHERE UserId = @id;
         {}",
        user_audit("PIN_CHANGED", &dashboard_details(""))
    );
    user_change(c, &sql, &[&username, &pin_hash])
        .await
        .map(drop)
}

/// The `Seq` of the latest audit row with this action, if any. The service watches `USER_RESET` with it, to end
/// every session after `tradingctl user reset` (Doc 10, 10.2).
pub async fn latest_audit_seq(c: &mut Client, action: &str) -> Result<Option<i64>, StoreError> {
    let row = c
        .query(
            "SELECT MAX(Seq) FROM ops.AuditLog WHERE Action = @P1;",
            &[&action],
        )
        .await?
        .into_row()
        .await?;
    Ok(row.and_then(|r| r.get::<i64, _>(0)))
}
