//! What the API needs from the rest of the service. In the service it is [`crate::sql::SqlBackend`], on the
//! database; the tests use [`MemoryBackend`], which keeps the same rules in memory.

use crate::types::{
    Account, AuditEntry, BotRef, Env, Interval, Order, Scope, Stock, UniverseEntry, WatchItem,
    Watchlist,
};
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
    Bot,
    UniverseEntry,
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
    /// The backup monitor's three queries, for `database`'s backups (Doc 10, 10.8).
    fn backup_reading(
        &self,
        database: &str,
    ) -> impl Future<Output = Res<store::backups::Reading>> + Send;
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
    /// Active stocks whose symbol starts with `q` or whose name contains it, ignoring case: the symbol itself first,
    /// then symbols that start with it, then names; each by symbol, US dollars first. At most `limit`.
    fn search_stocks(&self, q: &str, limit: i64) -> impl Future<Output = Res<Vec<Stock>>> + Send;
    /// The active listings of one symbol, US dollars first.
    fn listings(&self, symbol: &str) -> impl Future<Output = Res<Vec<Stock>>> + Send;
    /// Adds a stock and its audit row; `None` when that listing is already there.
    fn add_stock(&self, w: &StockWrite) -> impl Future<Output = Res<Option<Stock>>> + Send;
    /// Every watchlist by name, each with its stocks.
    fn watchlists(&self) -> impl Future<Output = Res<Vec<Watchlist>>> + Send;
    /// The new list's id, or `None` when another list has that name, ignoring case.
    fn create_watchlist(
        &self,
        username: &str,
        name: &str,
    ) -> impl Future<Output = Res<Option<Uuid>>> + Send;
    fn rename_watchlist(
        &self,
        username: &str,
        list: Uuid,
        name: &str,
    ) -> impl Future<Output = Res<ListChange>> + Send;
    fn add_to_watchlist(
        &self,
        username: &str,
        list: Uuid,
        instrument: Uuid,
    ) -> impl Future<Output = Res<ListChange>> + Send;
    /// Takes the stock off the list. Nothing else changes: no order, no position (UNI-2).
    fn remove_from_watchlist(
        &self,
        username: &str,
        list: Uuid,
        instrument: Uuid,
    ) -> impl Future<Output = Res<ListChange>> + Send;
    /// The environment's bots and its approvals in force on `date`, today in New York when `None`.
    fn universe(
        &self,
        env: Env,
        date: Option<NaiveDate>,
    ) -> impl Future<Output = Res<UniverseSnapshot>> + Send;
    /// Writes an approval and its audit row.
    fn approve(&self, a: &ApprovalWrite) -> impl Future<Output = Res<Approved>> + Send;
    /// Sets an approval's permissions, with an audit row when they change; `None` when the environment has no such
    /// approval in force.
    fn set_permissions(
        &self,
        username: &str,
        env: Env,
        entry: Uuid,
        can_monitor: bool,
        can_trade: bool,
    ) -> impl Future<Output = Res<Option<UniverseEntry>>> + Send;
    /// Revokes an approval and writes its audit row; `false` when the environment has no such approval in force.
    /// Nothing else changes: an open position is still managed to its exit.
    fn revoke(
        &self,
        username: &str,
        env: Env,
        entry: Uuid,
    ) -> impl Future<Output = Res<bool>> + Send;
    /// The stock's stored bars that start from `from` to before `to`: the newest `limit` of them, oldest first.
    fn bars(
        &self,
        instrument: Uuid,
        interval: Interval,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        limit: i64,
    ) -> impl Future<Output = Res<Vec<PriceBar>>> + Send;
    /// The `Seq` of the newest `PIN_SET` audit row, which `tradingctl user set-pin` writes.
    fn latest_pin_set(&self) -> impl Future<Output = Res<Option<i64>>> + Send;
    /// A secret stored or removed from Settings: its audit row, with the name only (Doc 10, 10.3).
    fn secret_changed(
        &self,
        username: &str,
        name: &str,
        stored: bool,
    ) -> impl Future<Output = Res<()>> + Send;
    /// A new alert, into `ops.AlertLog`. The same one twice changes nothing.
    fn save_alert(&self, a: &notify::Alert) -> impl Future<Output = Res<()>> + Send;
    /// You acknowledged an alert. One already acknowledged keeps its first time.
    fn acknowledge_alert(
        &self,
        id: Uuid,
        at: DateTime<Utc>,
    ) -> impl Future<Output = Res<()>> + Send;
    /// The newest `limit` alerts saved, newest first.
    fn recent_alerts(&self, limit: i64) -> impl Future<Output = Res<Vec<notify::Alert>>> + Send;
    /// Whether an alert reached Telegram: `ops.AlertLog.TelegramStatus`. The first answer stays.
    fn alert_telegram(
        &self,
        id: Uuid,
        status: TelegramStatus,
    ) -> impl Future<Output = Res<()>> + Send;
    /// The newest halt or resume of every scope that has one (`ops.vTradingHalt`).
    fn halts(&self) -> impl Future<Output = Res<Vec<HaltRecord>>> + Send;
    /// A halt or a resume, with its audit row, in one transaction. Returns the row's time.
    fn record_halt(&self, w: &HaltWrite) -> impl Future<Output = Res<DateTime<Utc>>> + Send;
    /// Live armed or disarmed: its audit row (ENV-5). Nothing reads these back: every start is disarmed.
    fn record_arming(&self, w: &ArmingWrite) -> impl Future<Output = Res<()>> + Send;
    /// The Telegram chat you connected, if any.
    fn telegram_chat(&self) -> impl Future<Output = Res<Option<TelegramChat>>> + Send;
    /// Connects a chat, or forgets it with `None`, with its audit row.
    fn set_telegram_chat(
        &self,
        username: &str,
        chat: Option<&TelegramChat>,
    ) -> impl Future<Output = Res<()>> + Send;
}

/// `ops.AlertLog.TelegramStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TelegramStatus {
    Sent,
    Failed,
    /// Telegram wasn't set up: no token, or no chat connected.
    Skipped,
}

impl TelegramStatus {
    pub const fn db_name(self) -> &'static str {
        match self {
            TelegramStatus::Sent => "SENT",
            TelegramStatus::Failed => "FAILED",
            TelegramStatus::Skipped => "SKIPPED",
        }
    }
}

/// The newest row of one scope in `ops.TradingHalt`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HaltRecord {
    pub scope: ops::halts::Scope,
    pub action: ops::halts::Action,
    pub actor: ops::audit::Actor,
    pub reason: String,
    pub at: DateTime<Utc>,
}

/// A halt or resume to save.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HaltWrite {
    pub scope: ops::halts::Scope,
    pub action: ops::halts::Action,
    pub actor: ops::audit::Actor,
    pub reason: String,
    /// Who: the dashboard's user, or the chat's name for Telegram.
    pub by: String,
    /// `dashboard` or `telegram`.
    pub via: &'static str,
}

impl HaltWrite {
    /// The audit row's details: who, from where and the scope.
    pub fn details(&self) -> serde_json::Value {
        let who = if self.via == "telegram" {
            "chat"
        } else {
            "username"
        };
        serde_json::json!({ who: self.by, "via": self.via, "scope": self.scope.db_name() })
    }
}

/// Live armed or disarmed, for its audit row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArmingWrite {
    /// True for `LIVE_ARMED`, false for `LIVE_DISARMED`.
    pub armed: bool,
    /// `USER` from the dashboard, `SYSTEM` at 5:00 PM.
    pub actor: ops::audit::Actor,
    /// The dashboard's user; empty for the service.
    pub by: String,
    /// When an arming ends by itself.
    pub until_utc: Option<DateTime<Utc>>,
    /// Why a disarm happened, in words.
    pub reason: &'static str,
}

impl ArmingWrite {
    pub const fn action(&self) -> &'static str {
        if self.armed {
            "LIVE_ARMED"
        } else {
            "LIVE_DISARMED"
        }
    }

    /// The audit row's details: who and from where, when an arming ends, or why it ended.
    pub fn details(&self) -> serde_json::Value {
        let mut d = serde_json::Map::new();
        if self.actor == ops::audit::Actor::User {
            d.insert("username".into(), self.by.clone().into());
            d.insert("via".into(), "dashboard".into());
        }
        if let Some(u) = self.until_utc {
            d.insert(
                "untilUtc".into(),
                u.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
                    .into(),
            );
        }
        if !self.armed {
            d.insert("reason".into(), self.reason.into());
        }
        serde_json::Value::Object(d)
    }
}

/// The chat alerts go to, and the only one whose commands count (Doc 10, 10.9).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TelegramChat {
    pub chat_id: i64,
    /// `@username`, or the first name.
    pub name: String,
    pub connected_utc: DateTime<Utc>,
}

pub use store::stocks::ListChange;

/// A stock to add by hand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StockWrite {
    pub username: String,
    pub symbol: String,
    pub exchange: String,
    pub currency: String,
    pub name: Option<String>,
}

/// [`Backend::universe`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UniverseSnapshot {
    /// The day it read.
    pub date: NaiveDate,
    /// New York's date today, by the database's clock.
    pub today: NaiveDate,
    pub bots: Vec<BotRef>,
    pub entries: Vec<UniverseEntry>,
}

/// An approval to write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalWrite {
    pub username: String,
    pub env: Env,
    pub bot_id: Uuid,
    pub instrument_id: Uuid,
    /// `None` for a standing approval.
    pub day: Option<NaiveDate>,
    pub can_monitor: bool,
    pub can_trade: bool,
}

/// What [`Backend::approve`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Approved {
    Done(Box<UniverseEntry>),
    /// The bot already has that stock approved for the same scope and day.
    Already,
    /// The environment has no such bot.
    NoSuchBot,
    /// No such active stock.
    NoSuchStock,
    /// The day is before today in New York.
    PastDay,
}

/// One stored bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PriceBar {
    pub start_utc: DateTime<Utc>,
    pub open: Decimal,
    pub high: Decimal,
    pub low: Decimal,
    pub close: Decimal,
    pub volume: Decimal,
    pub label: String,
}

/// A stock as `ref.Instrument` keeps it, for the backend in memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredStock {
    pub stock: Stock,
    /// `STK` or `CASH`.
    pub sec_type: String,
    pub active: bool,
}

/// A watchlist as the backend in memory keeps it: its stocks' ids with when each was added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredList {
    pub watchlist_id: Uuid,
    pub name: String,
    pub created_utc: DateTime<Utc>,
    pub items: Vec<(Uuid, DateTime<Utc>)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredBot {
    pub bot_id: Uuid,
    pub env: Env,
    pub name: String,
    pub status: String,
}

/// `trd.UniverseEntry`, for the backend in memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredEntry {
    pub entry_id: Uuid,
    pub bot_id: Uuid,
    pub env: Env,
    pub instrument_id: Uuid,
    /// `None` for a standing approval.
    pub day: Option<NaiveDate>,
    pub can_monitor: bool,
    pub can_trade: bool,
    pub approved_utc: DateTime<Utc>,
    pub revoked_utc: Option<DateTime<Utc>>,
}

/// One stored bar of one stock, for the backend in memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredBar {
    pub instrument_id: Uuid,
    pub interval: Interval,
    pub bar: PriceBar,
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
    /// `ref.Instrument`.
    pub stocks: Vec<StoredStock>,
    pub watchlists: Vec<StoredList>,
    pub bots: Vec<StoredBot>,
    /// `trd.UniverseEntry`.
    pub universe: Vec<StoredEntry>,
    pub bars: Vec<StoredBar>,
    /// `ops.AlertLog`, in the order saved.
    pub alerts: Vec<notify::Alert>,
    /// How many times `tradingctl user set-pin` ran.
    pub pin_sets: Option<i64>,
    /// When set, a secret's audit row fails as a database gone away would, after the PIN was checked.
    pub fail_secret_audit: bool,
    /// `ops.TradingHalt`, in `Seq` order.
    pub halts: Vec<HaltRecord>,
    /// The GLOBAL settings' Telegram chat.
    pub telegram_chat: Option<TelegramChat>,
    /// `ops.AlertLog.TelegramStatus`, by alert.
    pub telegram_status: BTreeMap<Uuid, TelegramStatus>,
    /// What the backup monitor's queries read: msdb's backups, the suspect pages and the certificate.
    pub backups: store::backups::Reading,
    /// When set, every call fails with this, as a database that went away.
    pub down: Option<BackendError>,
    /// When set, the trades, the days and the approvals come from every environment, as a query that lost its `Env =`
    /// would give them, so a test can see the routes refuse rows that aren't theirs.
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

    /// What `tradingctl user set-pin` does: a new PIN hash, the count and the lockout cleared, and its audit row.
    pub fn set_pin(&self, pin_hash: &str) {
        let mut m = self.0.lock().unwrap();
        let u = m.user.as_mut().expect("a user");
        u.pin_hash = pin_hash.into();
        u.failed_pins = 0;
        u.pin_locked_until = None;
        let name = u.username.clone();
        push_audit(&mut m, "PIN_SET", Some(&name));
        m.pin_sets = Some(m.pin_sets.unwrap_or(0) + 1);
    }

    /// The alerts saved, in the order saved.
    pub fn alerts(&self) -> Vec<notify::Alert> {
        self.0.lock().unwrap().alerts.clone()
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
                IdKind::Bot => m.bots.iter().find(|b| b.bot_id == id).map(|b| b.env),
                IdKind::UniverseEntry => {
                    m.universe.iter().find(|e| e.entry_id == id).map(|e| e.env)
                }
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

    async fn backup_reading(&self, _database: &str) -> Res<store::backups::Reading> {
        self.with(|m| Ok(m.backups.clone()))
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

    async fn search_stocks(&self, q: &str, limit: i64) -> Res<Vec<Stock>> {
        self.with(|m| {
            let lower = q.to_lowercase();
            let mut v: Vec<(u8, Stock)> = m
                .stocks
                .iter()
                .filter(|s| s.sec_type == "STK" && s.active)
                .filter_map(|s| {
                    let symbol = s.stock.symbol.to_lowercase();
                    let named = s
                        .stock
                        .name
                        .as_ref()
                        .is_some_and(|n| n.to_lowercase().contains(&lower));
                    let rank = if symbol == lower {
                        0
                    } else if symbol.starts_with(&lower) {
                        1
                    } else if named {
                        2
                    } else {
                        return None;
                    };
                    Some((rank, s.stock.clone()))
                })
                .collect();
            v.sort_by(|(ra, a), (rb, b)| {
                (ra, &a.symbol, std::cmp::Reverse(&a.currency), &a.exchange).cmp(&(
                    rb,
                    &b.symbol,
                    std::cmp::Reverse(&b.currency),
                    &b.exchange,
                ))
            });
            v.truncate(usize::try_from(limit).unwrap_or(0));
            Ok(v.into_iter().map(|(_, s)| s).collect())
        })
    }

    async fn listings(&self, symbol: &str) -> Res<Vec<Stock>> {
        self.with(|m| Ok(listings_of(m, symbol)))
    }

    async fn add_stock(&self, w: &StockWrite) -> Res<Option<Stock>> {
        self.with(|m| {
            let taken = m.stocks.iter().any(|s| {
                s.sec_type == "STK"
                    && s.stock.symbol.eq_ignore_ascii_case(&w.symbol)
                    && s.stock.exchange.eq_ignore_ascii_case(&w.exchange)
                    && s.stock.currency.eq_ignore_ascii_case(&w.currency)
            });
            if taken {
                return Ok(None);
            }
            let stock = Stock {
                instrument_id: Uuid::new_v4(),
                symbol: w.symbol.clone(),
                exchange: w.exchange.clone(),
                currency: w.currency.clone(),
                name: w.name.clone(),
            };
            m.stocks.push(StoredStock {
                stock: stock.clone(),
                sec_type: "STK".into(),
                active: true,
            });
            let details = serde_json::json!({
                "symbol": w.symbol, "exchange": w.exchange, "currency": w.currency, "name": w.name,
                "username": w.username,
            });
            let event = ops::audit::Event::new(ops::audit::Actor::User, "INSTRUMENT_ADDED")
                .entity("Instrument", stock.instrument_id.as_u128())
                .details(&details);
            push_event(m, event, Some(&w.username));
            Ok(Some(stock))
        })
    }

    async fn watchlists(&self) -> Res<Vec<Watchlist>> {
        self.with(|m| {
            let mut lists: Vec<&StoredList> = m.watchlists.iter().collect();
            lists.sort_by(|a, b| {
                (a.name.to_lowercase(), a.watchlist_id)
                    .cmp(&(b.name.to_lowercase(), b.watchlist_id))
            });
            Ok(lists
                .into_iter()
                .map(|l| {
                    let mut items: Vec<WatchItem> = l
                        .items
                        .iter()
                        .filter_map(|(id, added)| {
                            stock_of(m, *id).map(|s| WatchItem {
                                stock: s.stock.clone(),
                                added_utc: *added,
                            })
                        })
                        .collect();
                    items.sort_by(|a, b| {
                        (a.added_utc, &a.stock.symbol, a.stock.instrument_id).cmp(&(
                            b.added_utc,
                            &b.stock.symbol,
                            b.stock.instrument_id,
                        ))
                    });
                    Watchlist {
                        watchlist_id: l.watchlist_id,
                        name: l.name.clone(),
                        created_utc: l.created_utc,
                        items,
                    }
                })
                .collect())
        })
    }

    async fn create_watchlist(&self, username: &str, name: &str) -> Res<Option<Uuid>> {
        self.with(|m| {
            if m.watchlists.iter().any(|l| same_name(&l.name, name)) {
                return Ok(None);
            }
            let id = Uuid::new_v4();
            let t = ops::audit::to_millis(now(m));
            m.watchlists.push(StoredList {
                watchlist_id: id,
                name: name.into(),
                created_utc: t,
                items: Vec::new(),
            });
            let details = serde_json::json!({ "name": name, "username": username });
            list_event(m, "WATCHLIST_CREATED", id, &details, username);
            Ok(Some(id))
        })
    }

    async fn rename_watchlist(&self, username: &str, list: Uuid, name: &str) -> Res<ListChange> {
        self.with(|m| {
            let Some(was) = m
                .watchlists
                .iter()
                .find(|l| l.watchlist_id == list)
                .map(|l| l.name.clone())
            else {
                return Ok(ListChange::NoSuchList);
            };
            if was == name {
                return Ok(ListChange::Unchanged);
            }
            if m.watchlists
                .iter()
                .any(|l| l.watchlist_id != list && same_name(&l.name, name))
            {
                return Ok(ListChange::NameTaken);
            }
            if let Some(l) = m.watchlists.iter_mut().find(|l| l.watchlist_id == list) {
                l.name = name.into();
            }
            let details = serde_json::json!({ "from": was, "to": name, "username": username });
            list_event(m, "WATCHLIST_RENAMED", list, &details, username);
            Ok(ListChange::Done)
        })
    }

    async fn add_to_watchlist(
        &self,
        username: &str,
        list: Uuid,
        instrument: Uuid,
    ) -> Res<ListChange> {
        self.with(|m| {
            if !m.watchlists.iter().any(|l| l.watchlist_id == list) {
                return Ok(ListChange::NoSuchList);
            }
            let Some(symbol) = stock_of(m, instrument)
                .filter(|s| s.sec_type == "STK")
                .map(|s| s.stock.symbol.clone())
            else {
                return Ok(ListChange::NoSuchStock);
            };
            let t = ops::audit::to_millis(now(m));
            let Some(l) = m.watchlists.iter_mut().find(|l| l.watchlist_id == list) else {
                return Ok(ListChange::NoSuchList);
            };
            if l.items.iter().any(|(i, _)| *i == instrument) {
                return Ok(ListChange::Unchanged);
            }
            l.items.push((instrument, t));
            let details =
                serde_json::json!({ "symbol": symbol, "instrumentId": instrument, "username": username });
            list_event(m, "WATCHLIST_ITEM_ADDED", list, &details, username);
            Ok(ListChange::Done)
        })
    }

    async fn remove_from_watchlist(
        &self,
        username: &str,
        list: Uuid,
        instrument: Uuid,
    ) -> Res<ListChange> {
        self.with(|m| {
            let symbol = stock_of(m, instrument).map(|s| s.stock.symbol.clone());
            let Some(l) = m.watchlists.iter_mut().find(|l| l.watchlist_id == list) else {
                return Ok(ListChange::NoSuchList);
            };
            let before = l.items.len();
            l.items.retain(|(i, _)| *i != instrument);
            if l.items.len() == before {
                return Ok(ListChange::Unchanged);
            }
            let details =
                serde_json::json!({ "symbol": symbol, "instrumentId": instrument, "username": username });
            list_event(m, "WATCHLIST_ITEM_REMOVED", list, &details, username);
            Ok(ListChange::Done)
        })
    }

    async fn universe(&self, env: Env, date: Option<NaiveDate>) -> Res<UniverseSnapshot> {
        self.with(|m| {
            let today = crate::review::session_date(now(m));
            let day = date.unwrap_or(today);
            let mut bots: Vec<BotRef> = m
                .bots
                .iter()
                .filter(|b| b.env == env)
                .map(|b| BotRef {
                    bot_id: b.bot_id,
                    name: b.name.clone(),
                    status: b.status.clone(),
                })
                .collect();
            bots.sort_by(|a, b| (&a.name, a.bot_id).cmp(&(&b.name, b.bot_id)));
            let mut entries: Vec<UniverseEntry> = m
                .universe
                .iter()
                .filter(|e| {
                    (m.ignore_env || e.env == env)
                        && e.revoked_utc.is_none()
                        && e.day.is_none_or(|d| d == day)
                })
                .filter_map(|e| entry_view(m, e))
                .collect();
            entries.sort_by(|a, b| {
                (
                    &a.stock.symbol,
                    std::cmp::Reverse(&a.stock.currency),
                    scope_text(a.scope),
                    a.approved_utc,
                )
                    .cmp(&(
                        &b.stock.symbol,
                        std::cmp::Reverse(&b.stock.currency),
                        scope_text(b.scope),
                        b.approved_utc,
                    ))
            });
            Ok(UniverseSnapshot {
                date: day,
                today,
                bots,
                entries,
            })
        })
    }

    async fn approve(&self, a: &ApprovalWrite) -> Res<Approved> {
        self.with(|m| {
            if !m
                .bots
                .iter()
                .any(|b| b.bot_id == a.bot_id && b.env == a.env)
            {
                return Ok(Approved::NoSuchBot);
            }
            let Some(symbol) = stock_of(m, a.instrument_id)
                .filter(|s| s.sec_type == "STK" && s.active)
                .map(|s| s.stock.symbol.clone())
            else {
                return Ok(Approved::NoSuchStock);
            };
            let t = ops::audit::to_millis(now(m));
            if a.day.is_some_and(|d| d < crate::review::session_date(t)) {
                return Ok(Approved::PastDay);
            }
            if a.can_trade && !a.can_monitor {
                return Err(BackendError::Failed(
                    "547: CK_Universe_TradeNeedsMonitor".into(),
                ));
            }
            let in_force = m.universe.iter().any(|e| {
                e.bot_id == a.bot_id
                    && e.instrument_id == a.instrument_id
                    && e.day == a.day
                    && e.revoked_utc.is_none()
            });
            if in_force {
                return Ok(Approved::Already);
            }
            let e = StoredEntry {
                entry_id: Uuid::new_v4(),
                bot_id: a.bot_id,
                env: a.env,
                instrument_id: a.instrument_id,
                day: a.day,
                can_monitor: a.can_monitor,
                can_trade: a.can_trade,
                approved_utc: t,
                revoked_utc: None,
            };
            m.universe.push(e.clone());
            let details = serde_json::json!({
                "symbol": symbol, "instrumentId": a.instrument_id, "botId": a.bot_id,
                "scope": if a.day.is_some() { "DAY" } else { "STANDING" }, "tradingDate": a.day,
                "canMonitor": a.can_monitor, "canTrade": a.can_trade, "username": a.username,
            });
            universe_event(
                m,
                "UNIVERSE_APPROVED",
                a.env,
                e.entry_id,
                &details,
                &a.username,
            );
            let view =
                entry_view(m, &e).ok_or_else(|| BackendError::Failed("the new approval".into()))?;
            Ok(Approved::Done(Box::new(view)))
        })
    }

    async fn set_permissions(
        &self,
        username: &str,
        env: Env,
        entry: Uuid,
        can_monitor: bool,
        can_trade: bool,
    ) -> Res<Option<UniverseEntry>> {
        self.with(|m| {
            let Some(i) = m
                .universe
                .iter()
                .position(|e| e.entry_id == entry && e.env == env && e.revoked_utc.is_none())
            else {
                return Ok(None);
            };
            let was = m.universe[i].clone();
            if was.can_monitor != can_monitor || was.can_trade != can_trade {
                if can_trade && !can_monitor {
                    return Err(BackendError::Failed(
                        "547: CK_Universe_TradeNeedsMonitor".into(),
                    ));
                }
                m.universe[i].can_monitor = can_monitor;
                m.universe[i].can_trade = can_trade;
                let symbol = stock_of(m, was.instrument_id).map(|s| s.stock.symbol.clone());
                let details = serde_json::json!({
                    "symbol": symbol,
                    "canMonitor": { "from": was.can_monitor, "to": can_monitor },
                    "canTrade": { "from": was.can_trade, "to": can_trade },
                    "username": username,
                });
                universe_event(m, "UNIVERSE_CHANGED", env, entry, &details, username);
            }
            let now_entry = m.universe[i].clone();
            Ok(entry_view(m, &now_entry))
        })
    }

    async fn revoke(&self, username: &str, env: Env, entry: Uuid) -> Res<bool> {
        self.with(|m| {
            let t = ops::audit::to_millis(now(m));
            let Some(e) = m
                .universe
                .iter_mut()
                .find(|e| e.entry_id == entry && e.env == env && e.revoked_utc.is_none())
            else {
                return Ok(false);
            };
            e.revoked_utc = Some(t);
            let instrument = e.instrument_id;
            let symbol = stock_of(m, instrument).map(|s| s.stock.symbol.clone());
            let details = serde_json::json!({ "symbol": symbol, "username": username });
            universe_event(m, "UNIVERSE_REVOKED", env, entry, &details, username);
            Ok(true)
        })
    }

    async fn bars(
        &self,
        instrument: Uuid,
        interval: Interval,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        limit: i64,
    ) -> Res<Vec<PriceBar>> {
        self.with(|m| {
            let mut v: Vec<PriceBar> = m
                .bars
                .iter()
                .filter(|b| {
                    b.instrument_id == instrument
                        && b.interval == interval
                        && b.bar.start_utc >= from
                        && b.bar.start_utc < to
                })
                .map(|b| b.bar.clone())
                .collect();
            v.sort_by_key(|b| std::cmp::Reverse(b.start_utc));
            v.truncate(usize::try_from(limit).unwrap_or(0));
            v.reverse();
            Ok(v)
        })
    }

    async fn latest_pin_set(&self) -> Res<Option<i64>> {
        self.with(|m| Ok(m.pin_sets))
    }

    async fn secret_changed(&self, username: &str, name: &str, stored: bool) -> Res<()> {
        self.with(|m| {
            if m.fail_secret_audit {
                return Err(BackendError::Unavailable("the audit row timed out".into()));
            }
            let action = if stored {
                "SECRET_STORED"
            } else {
                "SECRET_REMOVED"
            };
            let details =
                serde_json::json!({ "username": username, "via": "dashboard", "name": name });
            let mut event =
                ops::audit::Event::new(ops::audit::Actor::User, action).details(&details);
            event.entity_type = Some("Secret".into());
            push_event(m, event, Some(username));
            Ok(())
        })
    }

    async fn save_alert(&self, a: &notify::Alert) -> Res<()> {
        self.with(|m| {
            if !m.alerts.iter().any(|x| x.id == a.id) {
                let mut row = a.clone();
                // As ops.AlertLog keeps it: no clearing, and the time to the millisecond.
                row.cleared_utc = None;
                row.raised_utc = millis(row.raised_utc);
                m.alerts.push(row);
            }
            Ok(())
        })
    }

    async fn acknowledge_alert(&self, id: Uuid, at: DateTime<Utc>) -> Res<()> {
        self.with(|m| {
            if let Some(a) = m.alerts.iter_mut().find(|a| a.id == id) {
                a.acknowledged_utc.get_or_insert(millis(at));
            }
            Ok(())
        })
    }

    async fn recent_alerts(&self, limit: i64) -> Res<Vec<notify::Alert>> {
        self.with(|m| {
            Ok(m.alerts
                .iter()
                .rev()
                .take(usize::try_from(limit).unwrap_or(0))
                .cloned()
                .collect())
        })
    }

    async fn alert_telegram(&self, id: Uuid, status: TelegramStatus) -> Res<()> {
        self.with(|m| {
            m.telegram_status.entry(id).or_insert(status);
            Ok(())
        })
    }

    async fn halts(&self) -> Res<Vec<HaltRecord>> {
        self.with(|m| {
            let mut latest: BTreeMap<ops::halts::Scope, HaltRecord> = BTreeMap::new();
            for h in &m.halts {
                latest.insert(h.scope, h.clone());
            }
            Ok(latest.into_values().collect())
        })
    }

    async fn record_halt(&self, w: &HaltWrite) -> Res<DateTime<Utc>> {
        self.with(|m| {
            if !ops::halts::may(w.actor, w.action) {
                // CK_Halt_TelegramHaltsOnly and CK_Halt_Actor.
                return Err(BackendError::Failed(format!(
                    "{} may not {}",
                    w.actor.db_name(),
                    w.action.db_name()
                )));
            }
            let at = millis(now(m));
            m.halts.push(HaltRecord {
                scope: w.scope,
                action: w.action,
                actor: w.actor,
                reason: w.reason.clone(),
                at,
            });
            let mut event =
                ops::audit::Event::new(w.actor, w.action.db_name()).details(&w.details());
            if let ops::halts::Scope::Env(e) = w.scope {
                event = event.env(e);
            }
            event.entity_type = Some("TradingHalt".into());
            let who = (w.via == "dashboard").then_some(w.by.as_str());
            push_event(m, event, who);
            Ok(at)
        })
    }

    async fn record_arming(&self, w: &ArmingWrite) -> Res<()> {
        self.with(|m| {
            if !matches!(w.actor, ops::audit::Actor::User | ops::audit::Actor::System)
                || (w.armed && w.actor != ops::audit::Actor::User)
            {
                return Err(BackendError::Failed(format!(
                    "{} may not {}",
                    w.actor.db_name(),
                    w.action()
                )));
            }
            let mut event = ops::audit::Event::new(w.actor, w.action())
                .env(ops::health::Env::Live)
                .details(&w.details());
            event.entity_type = Some("LiveArming".into());
            let who = (w.actor == ops::audit::Actor::User).then_some(w.by.as_str());
            push_event(m, event, who);
            Ok(())
        })
    }

    async fn telegram_chat(&self) -> Res<Option<TelegramChat>> {
        self.with(|m| Ok(m.telegram_chat.clone()))
    }

    async fn set_telegram_chat(&self, username: &str, chat: Option<&TelegramChat>) -> Res<()> {
        self.with(|m| {
            let action = if chat.is_some() {
                "TELEGRAM_CONNECTED"
            } else {
                "TELEGRAM_DISCONNECTED"
            };
            let details = serde_json::json!({
                "username": username, "via": "dashboard", "chat": chat.map(|c| c.name.clone()),
            });
            let mut event =
                ops::audit::Event::new(ops::audit::Actor::User, action).details(&details);
            event.entity_type = Some("SettingsVersion".into());
            m.telegram_chat = chat.cloned();
            push_event(m, event, Some(username));
            Ok(())
        })
    }
}

/// A time as `DATETIME2(3)` keeps it.
fn millis(t: DateTime<Utc>) -> DateTime<Utc> {
    DateTime::from_timestamp_millis(t.timestamp_millis()).unwrap_or(t)
}

fn stock_of(m: &Memory, id: Uuid) -> Option<&StoredStock> {
    m.stocks.iter().find(|s| s.stock.instrument_id == id)
}

fn listings_of(m: &Memory, symbol: &str) -> Vec<Stock> {
    let mut v: Vec<Stock> = m
        .stocks
        .iter()
        .filter(|s| s.sec_type == "STK" && s.active && s.stock.symbol.eq_ignore_ascii_case(symbol))
        .map(|s| s.stock.clone())
        .collect();
    v.sort_by(|a, b| {
        (std::cmp::Reverse(&a.currency), &a.exchange)
            .cmp(&(std::cmp::Reverse(&b.currency), &b.exchange))
    });
    v
}

/// Watchlist names are unique ignoring case, as the database's collation compares them.
fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

fn scope_text(s: Scope) -> &'static str {
    match s {
        Scope::Day => "DAY",
        Scope::Standing => "STANDING",
    }
}

fn entry_view(m: &Memory, e: &StoredEntry) -> Option<UniverseEntry> {
    let bot = m.bots.iter().find(|b| b.bot_id == e.bot_id)?;
    let stock = stock_of(m, e.instrument_id)?;
    Some(UniverseEntry {
        entry_id: e.entry_id,
        env: e.env,
        bot_id: e.bot_id,
        bot_name: bot.name.clone(),
        stock: stock.stock.clone(),
        scope: if e.day.is_some() {
            Scope::Day
        } else {
            Scope::Standing
        },
        trading_date: e.day,
        can_monitor: e.can_monitor,
        can_trade: e.can_trade,
        approved_utc: e.approved_utc,
    })
}

fn list_event(
    m: &mut Memory,
    action: &str,
    list: Uuid,
    details: &serde_json::Value,
    username: &str,
) {
    let event = ops::audit::Event::new(ops::audit::Actor::User, action)
        .entity("Watchlist", list.as_u128())
        .details(details);
    push_event(m, event, Some(username));
}

fn universe_event(
    m: &mut Memory,
    action: &str,
    env: Env,
    entry: Uuid,
    details: &serde_json::Value,
    username: &str,
) {
    let event = ops::audit::Event::new(ops::audit::Actor::User, action)
        .env(audit_env(env))
        .entity("UniverseEntry", entry.as_u128())
        .details(details);
    push_event(m, event, Some(username));
}
