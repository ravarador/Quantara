//! What the API needs from the rest of the service. In the service it is [`crate::sql::SqlBackend`], on the
//! database; the tests use [`MemoryBackend`], which keeps the same rules in memory.

use crate::types::{Account, AuditEntry, Env, Order};
use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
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
    /// The environment's limit sets that matter now: each account's set in effect and the sets waiting after it.
    fn limits(&self, env: Env) -> impl Future<Output = Res<LimitsSnapshot>> + Send;
    /// Saves a limit change and its audit row together. `None`, with nothing saved, when the account's limits moved
    /// since the change was worked out, so it is worked out again.
    fn save_limits(
        &self,
        w: &LimitsWrite,
    ) -> impl Future<Output = Res<Option<Vec<WrittenSet>>>> + Send;
    /// The environment's closed trades that match `q`, at most `q.limit` of them, in no set order.
    fn trades(
        &self,
        env: Env,
        q: &TradeQuery,
    ) -> impl Future<Output = Res<Vec<StoredTrade>>> + Send;
    /// The environment's daily snapshots from `from` to `to`, both included, oldest first.
    fn days(
        &self,
        env: Env,
        from: Option<NaiveDate>,
        to: Option<NaiveDate>,
    ) -> impl Future<Output = Res<Vec<StoredDay>>> + Send;
}

pub use store::journal::TradeQuery;

/// One closed round trip (`trd.Trade`), with the names the journal shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredTrade {
    pub trade_id: Uuid,
    pub account_id: Uuid,
    pub account_name: String,
    pub env: Env,
    pub bot_name: Option<String>,
    pub symbol: String,
    pub currency: String,
    pub strategy: Option<String>,
    pub strategy_version: Option<i32>,
    pub regime: Option<String>,
    pub opened_utc: DateTime<Utc>,
    pub closed_utc: DateTime<Utc>,
    pub max_qty: Decimal,
    pub avg_entry_price: Decimal,
    pub avg_exit_price: Decimal,
    pub gross_pnl: Option<Decimal>,
    pub fees: Decimal,
    pub net_pnl: Decimal,
    pub trading_pnl_cad: Option<Decimal>,
    pub fx_rate_at_close: Option<Decimal>,
    pub holding_minutes: Option<i32>,
    pub held_overnight: bool,
    pub entry_reason: String,
    pub exit_reason: String,
    pub exit_note: Option<String>,
    pub mae_pct: Option<Decimal>,
    pub mfe_pct: Option<Decimal>,
}

/// One account's day (`trd.DailyAccountSnapshot`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredDay {
    pub account_id: Uuid,
    pub account_name: String,
    pub env: Env,
    pub as_of: NaiveDate,
    pub equity_cad: Decimal,
    pub realized_trading_pnl_cad: Decimal,
    pub unrealized_pnl_cad: Decimal,
    pub fx_pnl_cad: Decimal,
    pub fees_cad: Decimal,
    pub high_water_mark_cad: Decimal,
    pub drawdown_pct: Decimal,
    pub open_positions: i32,
    pub trades_closed: i32,
}

/// One stored limit set (`trd.RiskLimitSet`).
#[derive(Debug, Clone, PartialEq)]
pub struct StoredSet {
    pub seq: i64,
    pub limit_set_id: Uuid,
    pub account_id: Uuid,
    pub env: Env,
    pub limits: risk::Limits,
    pub effective_from_utc: DateTime<Utc>,
    pub created_utc: DateTime<Utc>,
    pub created_by: String,
    pub reason: Option<String>,
}

/// [`Backend::limits`]: the sets, oldest first within each account, and the database's clock when it read them. A
/// set is waiting when it starts after `db_now`.
#[derive(Debug, Clone, PartialEq)]
pub struct LimitsSnapshot {
    pub db_now: DateTime<Utc>,
    pub sets: Vec<StoredSet>,
}

impl LimitsSnapshot {
    /// One account's set in effect, and the sets waiting after it.
    pub fn of(&self, account: Uuid) -> (Option<&StoredSet>, Vec<&StoredSet>) {
        let mine = self.sets.iter().filter(|s| s.account_id == account);
        let (waiting, started): (Vec<&StoredSet>, Vec<&StoredSet>) =
            mine.partition(|s| s.effective_from_utc > self.db_now);
        (started.into_iter().max_by_key(|s| s.seq), waiting)
    }
}

/// A limit change to save: at most a set that starts now and one that starts when the cooling-off ends.
#[derive(Debug, Clone, PartialEq)]
pub struct LimitsWrite {
    pub username: String,
    pub env: Env,
    pub account_id: Uuid,
    /// The set in effect and the newest set when the change was worked out.
    pub expected_effective: Option<i64>,
    pub expected_latest: Option<i64>,
    pub now: Option<risk::Limits>,
    pub later: Option<risk::Limits>,
    pub reason: Option<String>,
    /// The audit row's details; the backend adds `effectiveFromUtc`, when the whole change applies.
    pub details: serde_json::Map<String, serde_json::Value>,
}

/// A set [`Backend::save_limits`] wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrittenSet {
    pub seq: i64,
    pub limit_set_id: Uuid,
    pub effective_from_utc: DateTime<Utc>,
    pub created_utc: DateTime<Utc>,
    /// It starts when the cooling-off ends.
    pub waits: bool,
}

/// What a Paper or Live raise waits, by the database's clock: 15 minutes and 5 seconds (Doc 7, 7.7).
pub const COOLING_OFF: chrono::Duration =
    chrono::Duration::milliseconds(store::limits::COOLING_OFF_MS);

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
    /// `trd.RiskLimitSet`, in `Seq` order.
    pub limit_sets: Vec<StoredSet>,
    /// Sets that another change writes just before the next saves, one each, to test a change that races another.
    pub racing: Vec<StoredSet>,
    /// `trd.Trade`'s closed trades, in any order.
    pub trades: Vec<StoredTrade>,
    /// `trd.DailyAccountSnapshot`, in any order.
    pub days: Vec<StoredDay>,
    /// When set, every call fails with this, as a database that went away.
    pub down: Option<BackendError>,
    /// When set, the trades and the days come from every environment, as a query that lost its `Env =` would give
    /// them, so a test can see the routes refuse rows that aren't theirs.
    pub ignore_env: bool,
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
    push_event(m, event, username);
}

fn audit_env(e: Env) -> ops::health::Env {
    match e {
        Env::Virtual => ops::health::Env::Virtual,
        Env::Paper => ops::health::Env::Paper,
        Env::Live => ops::health::Env::Live,
    }
}

fn push_event(m: &mut Memory, event: ops::audit::Event, username: Option<&str>) {
    let action = event.action.clone();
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
    m.audit.push((action, username.map(str::to_string)));
}

/// Mirrors `TR_RiskLimitSet_CoolingOff`: a Paper or Live set that starts within 15 minutes may not loosen any limit
/// of the set in effect before it.
fn cooling_off_refuses(m: &Memory, new: &StoredSet, now: DateTime<Utc>) -> bool {
    if new.env == Env::Virtual || new.effective_from_utc >= now + chrono::Duration::minutes(15) {
        return false;
    }
    let cur = m
        .limit_sets
        .iter()
        .filter(|p| {
            p.account_id == new.account_id && p.seq < new.seq && p.effective_from_utc <= now
        })
        .max_by_key(|p| p.seq);
    cur.is_some_and(|c| !c.limits.loosened_by(&new.limits).is_empty())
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

    async fn limits(&self, env: Env) -> Res<LimitsSnapshot> {
        self.with(|m| {
            let db_now = ops::audit::to_millis(now(m));
            let effective = |account: Uuid| {
                m.limit_sets
                    .iter()
                    .filter(|s| s.account_id == account && s.effective_from_utc <= db_now)
                    .map(|s| s.seq)
                    .max()
            };
            let mut sets: Vec<StoredSet> = m
                .limit_sets
                .iter()
                .filter(|s| s.env == env)
                .filter(|s| {
                    let cur = effective(s.account_id);
                    cur == Some(s.seq)
                        || (s.seq > cur.unwrap_or(0) && s.effective_from_utc > db_now)
                })
                .cloned()
                .collect();
            sets.sort_by_key(|s| (s.account_id, s.seq));
            Ok(LimitsSnapshot { db_now, sets })
        })
    }

    async fn save_limits(&self, w: &LimitsWrite) -> Res<Option<Vec<WrittenSet>>> {
        self.with(|m| {
            let t = ops::audit::to_millis(now(m));
            if !m.racing.is_empty() {
                let mut other = m.racing.remove(0);
                other.seq = m.limit_sets.last().map_or(0, |s| s.seq) + 1;
                m.limit_sets.push(other);
            }
            let mine = || m.limit_sets.iter().filter(|s| s.account_id == w.account_id);
            let cur = mine()
                .filter(|s| s.effective_from_utc <= t)
                .map(|s| s.seq)
                .max();
            let last = mine().map(|s| s.seq).max();
            if cur != w.expected_effective || last != w.expected_latest {
                return Ok(None);
            }
            if !m
                .accounts
                .get(&w.account_id)
                .is_some_and(|a| a.env == w.env)
            {
                return Err(BackendError::Failed(
                    "547: the account isn't in this environment (FK_Limits_Account)".into(),
                ));
            }
            let mut seq = m.limit_sets.last().map_or(0, |s| s.seq);
            let mut new = Vec::new();
            for (limits, waits) in [(&w.now, false), (&w.later, true)] {
                let Some(limits) = limits else { continue };
                seq += 1;
                new.push(StoredSet {
                    seq,
                    limit_set_id: Uuid::new_v4(),
                    account_id: w.account_id,
                    env: w.env,
                    limits: limits.clone(),
                    effective_from_utc: if waits { t + COOLING_OFF } else { t },
                    created_utc: t,
                    created_by: w.username.clone(),
                    reason: w.reason.clone(),
                });
            }
            let Some(entity) = new.last().map(|s| s.limit_set_id) else {
                return Err(BackendError::Failed("a limit change with no sets".into()));
            };
            // The trigger sees each INSERT after the ones before it, as in SQL Server.
            let before = m.limit_sets.len();
            for s in &new {
                if cooling_off_refuses(m, s, t) {
                    m.limit_sets.truncate(before);
                    return Err(BackendError::Failed(
                        "51010: Raising a Paper or Live risk limit needs a 15-minute cooling-off."
                            .into(),
                    ));
                }
                m.limit_sets.push(s.clone());
            }
            let eff = new.iter().map(|s| s.effective_from_utc).max().unwrap_or(t);
            let mut details = w.details.clone();
            details.insert(
                "effectiveFromUtc".into(),
                serde_json::Value::String(format!("{}Z", ops::audit::time_text(eff))),
            );
            let event = ops::audit::Event::new(ops::audit::Actor::User, "LIMITS_CHANGED")
                .env(audit_env(w.env))
                .entity("RiskLimitSet", entity.as_u128())
                .details(&serde_json::Value::Object(details));
            push_event(m, event, Some(&w.username));
            Ok(Some(
                new.iter()
                    .map(|s| WrittenSet {
                        seq: s.seq,
                        limit_set_id: s.limit_set_id,
                        effective_from_utc: s.effective_from_utc,
                        created_utc: s.created_utc,
                        waits: s.effective_from_utc > t,
                    })
                    .collect(),
            ))
        })
    }

    async fn trades(&self, env: Env, q: &TradeQuery) -> Res<Vec<StoredTrade>> {
        self.with(|m| {
            let mut v: Vec<StoredTrade> = m
                .trades
                .iter()
                .filter(|t| {
                    (m.ignore_env || t.env == env)
                        && q.closed_from.is_none_or(|f| t.closed_utc >= f)
                        && q.closed_before.is_none_or(|b| t.closed_utc < b)
                        && q.strategy
                            .as_ref()
                            .is_none_or(|s| t.strategy.as_ref() == Some(s))
                        && q.symbol.as_ref().is_none_or(|s| &t.symbol == s)
                })
                .cloned()
                .collect();
            v.sort_by_key(|t| (t.closed_utc, t.trade_id));
            v.truncate(usize::try_from(q.limit).unwrap_or(0));
            Ok(v)
        })
    }

    async fn days(
        &self,
        env: Env,
        from: Option<NaiveDate>,
        to: Option<NaiveDate>,
    ) -> Res<Vec<StoredDay>> {
        self.with(|m| {
            let mut v: Vec<StoredDay> = m
                .days
                .iter()
                .filter(|d| {
                    (m.ignore_env || d.env == env)
                        && from.is_none_or(|f| d.as_of >= f)
                        && to.is_none_or(|t| d.as_of <= t)
                })
                .cloned()
                .collect();
            v.sort_by(|a, b| {
                (a.as_of, &a.account_name, a.account_id).cmp(&(
                    b.as_of,
                    &b.account_name,
                    b.account_id,
                ))
            });
            Ok(v)
        })
    }
}
