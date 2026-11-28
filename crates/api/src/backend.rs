//! What the API needs from the rest of the service. In the service it is [`crate::sql::SqlBackend`], on the
//! database; the tests use [`MemoryBackend`], which keeps the same rules in memory.

use crate::types::{Account, AuditEntry, Env, Order};
use chrono::{DateTime, Utc};
use std::collections::BTreeMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

/// Why the backend couldn't answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendError {
    /// The database is down or didn't answer in time: the UI tries again later (503 `DB_UNAVAILABLE`).
    Unavailable(String),
    /// The database answered with an error: a bug (500 `INTERNAL`).
    Failed(String),
}

impl std::fmt::Display for BackendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BackendError::Unavailable(m) => write!(f, "database unavailable: {m}"),
            BackendError::Failed(m) => write!(f, "database error: {m}"),
        }
    }
}

pub type Res<T> = Result<T, BackendError>;

/// The one dashboard user (`ops.AppUser`), with the database's clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserRecord {
    pub username: String,
    pub password_hash: String,
    pub pin_hash: String,
    pub pin_locked_until: Option<DateTime<Utc>>,
    pub db_now: DateTime<Utc>,
}

impl UserRecord {
    /// When PIN actions unlock, if they are locked now.
    pub fn pin_locked(&self) -> Option<DateTime<Utc>> {
        self.pin_locked_until.filter(|u| *u > self.db_now)
    }
}

/// The kind of id a route names, for the environment check (ENV-2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdKind {
    Account,
    Intent,
}

/// Each call is one short database step. Lookups that return a row take the route's environment and never return a
/// row of another one; [`Backend::owner`] says whose an id is, only to report a mismatch.
pub trait Backend: Send + Sync + 'static {
    fn user(&self) -> impl Future<Output = Res<Option<UserRecord>>> + Send;
    fn sign_in_succeeded(&self, username: &str) -> impl Future<Output = Res<()>> + Send;
    /// `username` is `None` when what was typed isn't the user's name. `slowed` when this failure slowed sign-ins.
    fn sign_in_failed(
        &self,
        username: Option<&str>,
        slowed: bool,
    ) -> impl Future<Output = Res<()>> + Send;
    /// Counts a wrong PIN; the `lock_after`th in a row locks PIN actions for `lock_minutes`. Returns the end of the
    /// lockout when this PIN started one.
    fn pin_wrong(
        &self,
        username: &str,
        lock_after: i32,
        lock_minutes: i32,
    ) -> impl Future<Output = Res<Option<DateTime<Utc>>>> + Send;
    fn pin_right(&self, username: &str) -> impl Future<Output = Res<()>> + Send;
    fn change_password(&self, username: &str, hash: &str) -> impl Future<Output = Res<()>> + Send;
    fn change_pin(&self, username: &str, hash: &str) -> impl Future<Output = Res<()>> + Send;
    /// The latest `tradingctl user reset`, as an increasing number, if there was one.
    fn latest_reset(&self) -> impl Future<Output = Res<Option<i64>>> + Send;
    fn accounts(&self, env: Env) -> impl Future<Output = Res<Vec<Account>>> + Send;
    fn account(&self, env: Env, id: Uuid) -> impl Future<Output = Res<Option<Account>>> + Send;
    fn order(&self, env: Env, id: Uuid) -> impl Future<Output = Res<Option<Order>>> + Send;
    fn owner(&self, kind: IdKind, id: Uuid) -> impl Future<Output = Res<Option<Env>>> + Send;
    /// The audit log, newest first: at most `limit` rows, older than `before` when given.
    fn audit_page(
        &self,
        before: Option<i64>,
        limit: i64,
    ) -> impl Future<Output = Res<Vec<AuditEntry>>> + Send;
    /// `ops.usp_VerifyAuditChain`.
    fn audit_check(&self) -> impl Future<Output = Res<ChainCheck>> + Send;
}

/// What the audit chain check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainCheck {
    /// The first row whose hashes don't match; none when the chain is whole.
    pub first_bad: Option<i64>,
    pub rows_checked: i64,
    /// The newest row's hash; none when the log is empty.
    pub last_hash: Option<[u8; 32]>,
}

/// One audit row the in-memory backend kept: the action and the username, if any.
pub type AuditRow = (String, Option<String>);

#[derive(Debug, Default)]
pub struct Memory {
    pub user: Option<StoredUser>,
    pub now: Option<DateTime<Utc>>,
    pub audit: Vec<AuditRow>,
    /// The same rows as a hash chain, as `ops.usp_AppendAudit` would write them.
    pub chain: Vec<ops::audit::Row>,
    pub resets: Option<i64>,
    pub accounts: BTreeMap<Uuid, Account>,
    pub orders: BTreeMap<Uuid, Order>,
    /// When set, every call fails with this, as a database that went away.
    pub down: Option<BackendError>,
}

#[derive(Debug, Clone)]
pub struct StoredUser {
    pub username: String,
    pub password_hash: String,
    pub pin_hash: String,
    pub failed_logins: i32,
    pub failed_pins: i32,
    pub pin_locked_until: Option<DateTime<Utc>>,
}

/// The backend in memory, for tests. Its clock is [`Memory::now`] when set, else the real one.
#[derive(Clone, Default)]
pub struct MemoryBackend(pub Arc<Mutex<Memory>>);

impl MemoryBackend {
    pub fn with_user(username: &str, password_hash: &str, pin_hash: &str) -> MemoryBackend {
        let b = MemoryBackend::default();
        b.0.lock().unwrap().user = Some(StoredUser {
            username: username.into(),
            password_hash: password_hash.into(),
            pin_hash: pin_hash.into(),
            failed_logins: 0,
            failed_pins: 0,
            pin_locked_until: None,
        });
        b
    }

    fn with<T>(&self, f: impl FnOnce(&mut Memory) -> Res<T>) -> Res<T> {
        let mut m = self.0.lock().unwrap();
        if let Some(e) = &m.down {
            return Err(e.clone());
        }
        f(&mut m)
    }

    /// What `tradingctl user reset` does: new hashes, the counts and the lockout cleared, and its audit row.
    pub fn reset_user(&self, password_hash: &str, pin_hash: &str) {
        let mut m = self.0.lock().unwrap();
        let u = m.user.as_mut().expect("a user");
        u.password_hash = password_hash.into();
        u.pin_hash = pin_hash.into();
        u.failed_logins = 0;
        u.failed_pins = 0;
        u.pin_locked_until = None;
        let name = u.username.clone();
        push_audit(&mut m, "USER_RESET", Some(&name));
        m.resets = Some(m.resets.unwrap_or(0) + 1);
    }

    pub fn audit(&self) -> Vec<AuditRow> {
        self.0.lock().unwrap().audit.clone()
    }

    pub fn actions(&self) -> Vec<String> {
        self.audit().into_iter().map(|(a, _)| a).collect()
    }

    /// Changes row `seq`'s details behind the chain's back, as someone editing the table directly would.
    pub fn tamper_audit(&self, seq: u64) {
        let mut m = self.0.lock().unwrap();
        let r = m
            .chain
            .iter_mut()
            .find(|r| r.seq == seq)
            .expect("a row with that seq");
        r.event.details_json = Some(r#"{"username":"someone else","via":"dashboard"}"#.into());
    }
}

fn now(m: &Memory) -> DateTime<Utc> {
    m.now.unwrap_or_else(Utc::now)
}

/// Adds an audit row, with its details as the database writes them: the username, or that what was typed isn't it.
fn push_audit(m: &mut Memory, action: &str, username: Option<&str>) {
    let details = match username {
        Some(u) => serde_json::json!({ "username": u, "via": "dashboard" }),
        None => serde_json::json!({ "knownUser": false, "via": "dashboard" }),
    };
    let event = ops::audit::Event::new(ops::audit::Actor::User, action).details(&details);
    let at = ops::audit::to_millis(now(m));
    let id = Uuid::new_v4().as_u128();
    let prev_hash = m.chain.last().map_or(ops::audit::GENESIS, |r| r.row_hash);
    let row_hash = ops::audit::row_hash(&ops::audit::canonical(id, at, &event, &prev_hash));
    let seq = m.chain.last().map_or(1, |r| r.seq + 1);
    m.chain.push(ops::audit::Row {
        seq,
        audit_id: id,
        at,
        event,
        prev_hash,
        row_hash,
    });
    m.audit.push((action.into(), username.map(str::to_string)));
}

fn audit_entry(r: &ops::audit::Row) -> AuditEntry {
    AuditEntry {
        seq: i64::try_from(r.seq).unwrap_or(i64::MAX),
        audit_id: Uuid::from_u128(r.audit_id),
        occurred_utc: r.at,
        actor: r.event.actor.db_name().into(),
        action: r.event.action.clone(),
        env: r.event.env.map(|e| match e {
            ops::health::Env::Virtual => Env::Virtual,
            ops::health::Env::Paper => Env::Paper,
            ops::health::Env::Live => Env::Live,
        }),
        entity_type: r.event.entity_type.clone(),
        entity_id: r.event.entity_id.map(Uuid::from_u128),
        details: r.event.details_json.clone(),
        row_hash: ops::audit::hex(&r.row_hash),
    }
}

fn user_mut<'a>(m: &'a mut Memory, username: &str) -> Res<&'a mut StoredUser> {
    m.user
        .as_mut()
        .filter(|u| u.username == username)
        .ok_or_else(|| BackendError::Failed("the user changed while this request ran".into()))
}

impl Backend for MemoryBackend {
    async fn user(&self) -> Res<Option<UserRecord>> {
        self.with(|m| {
            let db_now = now(m);
            Ok(m.user.as_ref().map(|u| UserRecord {
                username: u.username.clone(),
                password_hash: u.password_hash.clone(),
                pin_hash: u.pin_hash.clone(),
                pin_locked_until: u.pin_locked_until,
                db_now,
            }))
        })
    }

    async fn sign_in_succeeded(&self, username: &str) -> Res<()> {
        self.with(|m| {
            user_mut(m, username)?.failed_logins = 0;
            push_audit(m, "SIGN_IN", Some(username));
            Ok(())
        })
    }

    async fn sign_in_failed(&self, username: Option<&str>, slowed: bool) -> Res<()> {
        self.with(|m| {
            if let Some(name) = username {
                user_mut(m, name)?.failed_logins += 1;
            }
            push_audit(m, "SIGN_IN_FAILED", username);
            if slowed {
                push_audit(m, "SIGN_IN_SLOWED", username);
            }
            Ok(())
        })
    }

    async fn pin_wrong(
        &self,
        username: &str,
        lock_after: i32,
        lock_minutes: i32,
    ) -> Res<Option<DateTime<Utc>>> {
        self.with(|m| {
            let t = now(m);
            let u = user_mut(m, username)?;
            u.failed_pins += 1;
            let mut locked = None;
            if u.failed_pins >= lock_after {
                u.failed_pins = 0;
                let until = t + chrono::Duration::minutes(i64::from(lock_minutes));
                u.pin_locked_until = Some(until);
                locked = Some(until);
            }
            push_audit(m, "PIN_WRONG", Some(username));
            if locked.is_some() {
                push_audit(m, "PIN_LOCKED", Some(username));
            }
            Ok(locked)
        })
    }

    async fn pin_right(&self, username: &str) -> Res<()> {
        self.with(|m| {
            user_mut(m, username)?.failed_pins = 0;
            Ok(())
        })
    }

    async fn change_password(&self, username: &str, hash: &str) -> Res<()> {
        self.with(|m| {
            let u = user_mut(m, username)?;
            u.password_hash = hash.into();
            u.failed_logins = 0;
            push_audit(m, "PASSWORD_CHANGED", Some(username));
            Ok(())
        })
    }

    async fn change_pin(&self, username: &str, hash: &str) -> Res<()> {
        self.with(|m| {
            let u = user_mut(m, username)?;
            u.pin_hash = hash.into();
            u.failed_pins = 0;
            u.pin_locked_until = None;
            push_audit(m, "PIN_CHANGED", Some(username));
            Ok(())
        })
    }

    async fn latest_reset(&self) -> Res<Option<i64>> {
        self.with(|m| Ok(m.resets))
    }

    async fn accounts(&self, env: Env) -> Res<Vec<Account>> {
        self.with(|m| {
            Ok(m.accounts
                .values()
                .filter(|a| a.env == env)
                .cloned()
                .collect())
        })
    }

    async fn account(&self, env: Env, id: Uuid) -> Res<Option<Account>> {
        self.with(|m| Ok(m.accounts.get(&id).filter(|a| a.env == env).cloned()))
    }

    async fn order(&self, env: Env, id: Uuid) -> Res<Option<Order>> {
        self.with(|m| Ok(m.orders.get(&id).filter(|o| o.env == env).cloned()))
    }

    async fn owner(&self, kind: IdKind, id: Uuid) -> Res<Option<Env>> {
        self.with(|m| {
            Ok(match kind {
                IdKind::Account => m.accounts.get(&id).map(|a| a.env),
                IdKind::Intent => m.orders.get(&id).map(|o| o.env),
            })
        })
    }

    async fn audit_page(&self, before: Option<i64>, limit: i64) -> Res<Vec<AuditEntry>> {
        self.with(|m| {
            Ok(m.chain
                .iter()
                .rev()
                .map(audit_entry)
                .filter(|e| before.is_none_or(|b| e.seq < b))
                .take(usize::try_from(limit).unwrap_or(0))
                .collect())
        })
    }

    async fn audit_check(&self) -> Res<ChainCheck> {
        self.with(|m| {
            let v = ops::audit::verify(&m.chain);
            Ok(ChainCheck {
                first_bad: v.first_bad.map(|s| i64::try_from(s).unwrap_or(i64::MAX)),
                rows_checked: i64::try_from(v.rows_checked).unwrap_or(i64::MAX),
                last_hash: v.last_hash,
            })
        })
    }
}
