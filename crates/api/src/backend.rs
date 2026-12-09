//! What the API needs from the rest of the service. In the service it is [`crate::sql::SqlBackend`], on the
//! database; the tests use [`MemoryBackend`], which keeps the same rules in memory.

use crate::types::{
    Account, ActionKind, AuditEntry, BotRef, CorporateAction, EarningsDate, EarningsTiming, Env,
    Interval, OpenTrade, Order, Scope, Stock, StockAssignment, Suggestion, UniverseEntry,
    WatchItem, Watchlist,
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
    Suggestion,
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
    /// The environment's trades still open, oldest first.
    fn open_trades(&self, env: Env) -> impl Future<Output = Res<Vec<OpenTrade>>> + Send;
    /// The newest assignment of each stock in the environment made at or after `since`, by symbol.
    fn assignments(
        &self,
        env: Env,
        since: DateTime<Utc>,
    ) -> impl Future<Output = Res<Vec<StockAssignment>>> + Send;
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
    /// Sets an approval's permissions, with an audit row when they change.
    fn set_permissions(
        &self,
        username: &str,
        env: Env,
        entry: Uuid,
        can_monitor: bool,
        can_trade: bool,
    ) -> impl Future<Output = Res<Changed>> + Send;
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
    /// The environment's scanner suggestions on `date` (today in New York when `None`), each bot's best first, with
    /// the day's universe size and cap.
    fn suggestions(
        &self,
        env: Env,
        date: Option<NaiveDate>,
    ) -> impl Future<Output = Res<SuggestionSnapshot>> + Send;
    /// What Claude judged in the environment over the `days` New York days ending today, each stock with its
    /// day's open and close when the daily bar is kept (V004).
    fn pick_outcomes(
        &self,
        env: Env,
        days: u32,
    ) -> impl Future<Output = Res<OutcomeSnapshot>> + Send;
    /// The environment's shadow rows of orders that ended in the seven New York days ending on `to` (today when
    /// `None`), and the times IBKR took to acknowledge the orders sent in them (Doc 9, 9.10).
    fn shadow(
        &self,
        env: Env,
        to: Option<NaiveDate>,
    ) -> impl Future<Output = Res<ShadowSnapshot>> + Send;
    /// Approves (`approve` is `Some`) or rejects a pending suggestion, with its audit row.
    fn decide(&self, d: &Decision) -> impl Future<Output = Res<Decided>> + Send;
    /// Earnings dates in force from `from` (today in New York when `None`) on, for every stock or one, by date then
    /// symbol; with the newest fetch.
    fn earnings(
        &self,
        from: Option<NaiveDate>,
        instrument: Option<Uuid>,
    ) -> impl Future<Output = Res<EarningsSnapshot>> + Send;
    /// Enters or corrects a date (source `MANUAL`), with its audit row; a date before today in New York is refused.
    fn enter_earnings(
        &self,
        username: &str,
        instrument: Uuid,
        date: NaiveDate,
        timing: EarningsTiming,
    ) -> impl Future<Output = Res<EarningsChange>> + Send;
    /// Withdraws one of your dates, with its audit row: the feed's dates apply again.
    fn withdraw_earnings(
        &self,
        username: &str,
        instrument: Uuid,
        date: NaiveDate,
    ) -> impl Future<Output = Res<EarningsChange>> + Send;
    /// Corporate actions with an ex-date or pay date from `from` on, every one when `None`.
    fn corporate_actions(
        &self,
        from: Option<NaiveDate>,
    ) -> impl Future<Output = Res<Vec<CorporateAction>>> + Send;
    /// Records a split or a dividend, with its audit row.
    fn record_action(&self, w: &ActionWrite) -> impl Future<Output = Res<ActionRecorded>> + Send;
    /// One part of a settings scope (`GLOBAL`, `VIRTUAL`, `PAPER` or `LIVE`), such as `$.scanner`, as JSON text.
    fn settings_part(
        &self,
        scope: &str,
        path: &str,
    ) -> impl Future<Output = Res<Option<String>>> + Send;
    /// Saves one part of a settings scope as a new version in force at once, with its audit row (`action`).
    fn save_settings_part(
        &self,
        username: &str,
        scope: &str,
        path: &str,
        json: &str,
        action: &str,
    ) -> impl Future<Output = Res<()>> + Send;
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
    /// Who a promotion out of `from` is between: that environment's bots, and the next environment's accounts and
    /// bots (Doc 12, 12.9).
    fn promotion_parties(&self, from: Env) -> impl Future<Output = Res<PromotionParties>> + Send;
    /// The evidence for promoting `bot`, whose account is `account`, out of `from`.
    fn promotion_facts(
        &self,
        from: Env,
        bot: Uuid,
        account: Uuid,
    ) -> impl Future<Output = Res<store::promotion::Facts>> + Send;
    /// Reads the evidence again and hands it to `judge`, then writes the promotion when it allows one: the check
    /// and the rows it allows are one transaction.
    fn promote(
        &self,
        w: &PromotionWrite,
        judge: Judge<'_>,
    ) -> impl Future<Output = Res<Promoted>> + Send;
    /// What the environment's reconciliation screen shows from the database: its account, the last `checks`
    /// checks, the open differences and the shares marked as yours. `None` while it has no account.
    fn reconciliation(
        &self,
        env: Env,
        checks: i64,
    ) -> impl Future<Output = Res<Option<ReconSnapshot>>> + Send;
    /// You resolve an open difference of `env`, with its audit row. False when it has none with that id.
    fn resolve_difference(
        &self,
        env: Env,
        diff: Uuid,
        resolution: &str,
        username: &str,
    ) -> impl Future<Output = Res<bool>> + Send;
    /// You mark `qty` shares of a stock as yours in the environment's account, with its audit row.
    fn mark_holding(
        &self,
        env: Env,
        symbol: &str,
        qty: Decimal,
        note: Option<&str>,
        username: &str,
    ) -> impl Future<Output = Res<HoldingMarked>> + Send;
    /// What you did on the reconciliation screen that the trading day carries out in memory: its audit row.
    /// `symbol` for a cleared order block.
    fn recon_action(
        &self,
        env: Env,
        action: &'static str,
        username: &str,
        symbol: Option<&str>,
    ) -> impl Future<Output = Res<()>> + Send;
    /// You cleared a hold on the dashboard's panel: its audit row, before the day hears of it.
    fn hold_cleared(
        &self,
        env: Env,
        username: &str,
        hold: &str,
    ) -> impl Future<Output = Res<()>> + Send;
    /// The Telegram chat you connected, if any.
    fn telegram_chat(&self) -> impl Future<Output = Res<Option<TelegramChat>>> + Send;
    /// Connects a chat, or forgets it with `None`, with its audit row.
    fn set_telegram_chat(
        &self,
        username: &str,
        chat: Option<&TelegramChat>,
    ) -> impl Future<Output = Res<()>> + Send;
}

/// What a reconciliation screen reads from the database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconSnapshot {
    pub account: store::recon::ScreenAccount,
    /// Newest first.
    pub runs: Vec<store::recon::RunSummary>,
    /// Oldest first.
    pub open: Vec<store::recon::OpenDiff>,
    pub holdings: Vec<store::recon::Holding>,
}

/// The details of a reconciliation screen action's audit row.
pub fn recon_details(username: &str, symbol: Option<&str>) -> serde_json::Value {
    match symbol {
        Some(s) => serde_json::json!({ "username": username, "via": "dashboard", "symbol": s }),
        None => serde_json::json!({ "username": username, "via": "dashboard" }),
    }
}

/// The details of a hold's audit row.
pub fn hold_details(username: &str, hold: &str) -> serde_json::Value {
    serde_json::json!({ "username": username, "via": "dashboard", "hold": hold })
}

/// What marking shares as yours came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldingMarked {
    Done,
    /// The environment has no account.
    NoAccount,
    /// No US stock has that symbol.
    NoStock,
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
    /// The day's universe already has this many stocks (UNI-5).
    Full(i32),
}

/// What [`Backend::set_permissions`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Changed {
    Done(Box<UniverseEntry>),
    /// No such approval in force in that environment.
    NoSuchEntry,
    /// Monitoring it again would take the day's universe past this many stocks (UNI-5).
    Full(i32),
}

/// One stock Claude judged, with its day's open and close once the bar is kept ([`Backend::pick_outcomes`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredOutcome {
    pub trading_date: NaiveDate,
    pub symbol: String,
    pub pick: bool,
    pub rank: Option<i32>,
    pub status: String,
    pub open: Option<Decimal>,
    pub close: Option<Decimal>,
}

/// [`Backend::pick_outcomes`]: the window, both days included, and its rows, oldest day first, picks first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutcomeSnapshot {
    pub from: NaiveDate,
    pub to: NaiveDate,
    pub rows: Vec<StoredOutcome>,
}

/// [`Backend::suggestions`].
#[derive(Debug, Clone, PartialEq)]
pub struct SuggestionSnapshot {
    pub date: NaiveDate,
    pub today: NaiveDate,
    pub suggestions: Vec<Suggestion>,
    pub universe_count: i32,
    pub universe_cap: i32,
}

/// [`Backend::shadow`].
#[derive(Debug, Clone, PartialEq)]
pub struct ShadowSnapshot {
    /// The week's last day.
    pub to: NaiveDate,
    pub today: NaiveDate,
    pub samples: Vec<sim::calibration::Sample>,
    pub acks_ms: Vec<i64>,
}

/// `trd.SimShadow`, for the backend in memory.
#[derive(Debug, Clone)]
pub struct StoredShadow {
    pub env: Env,
    /// When IBKR said the order had ended.
    pub ended_utc: DateTime<Utc>,
    pub sample: sim::calibration::Sample,
}

/// One order's time to IBKR's acknowledgement, for the backend in memory.
#[derive(Debug, Clone)]
pub struct StoredAck {
    pub env: Env,
    pub sent_utc: DateTime<Utc>,
    pub ms: i64,
}

/// A decision on a suggestion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub username: String,
    pub env: Env,
    pub suggestion_id: Uuid,
    /// `(standing, can_monitor, can_trade)` to approve; `None` to reject.
    pub approve: Option<(bool, bool, bool)>,
}

/// What [`Backend::decide`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decided {
    Approved(Box<UniverseEntry>),
    Rejected,
    NoSuchSuggestion,
    /// Already decided, or expired: its status.
    NotPending(String),
    PastDay,
    /// The bot already has the stock approved for that scope.
    Already,
    Full(i32),
}

/// [`Backend::earnings`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EarningsSnapshot {
    pub from: NaiveDate,
    pub dates: Vec<EarningsDate>,
    /// The newest fetch: when, and whether it succeeded.
    pub last_fetch: Option<(DateTime<Utc>, bool)>,
}

/// What entering or withdrawing a date did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EarningsChange {
    Done(Box<EarningsDate>),
    NoSuchStock,
    /// No date of yours on that day to withdraw.
    NoSuchDate,
    /// The date is before today in New York.
    PastDay,
}

/// A corporate action to record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionWrite {
    pub username: String,
    pub instrument_id: Uuid,
    pub kind: ActionKind,
    pub ex_date: NaiveDate,
    pub pay_date: Option<NaiveDate>,
    pub split_ratio: Option<Decimal>,
    pub cash_per_share: Option<Decimal>,
    pub currency: Option<String>,
}

/// What [`Backend::record_action`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionRecorded {
    Done(Box<CorporateAction>),
    /// The same kind of action on the same ex-date is already there.
    Already,
    NoSuchStock,
}

/// `trd.ScannerSuggestion`, for the backend in memory.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredSuggestion {
    pub suggestion: Suggestion,
}

/// `ref.EarningsEvent`, for the backend in memory. `source` is `ALPHAVANTAGE`, `MANUAL` or `WITHDRAWN`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredEarnings {
    pub instrument_id: Uuid,
    pub date: NaiveDate,
    pub timing: EarningsTiming,
    pub source: String,
    pub retrieved_utc: DateTime<Utc>,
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
    /// The scanner's suggestion it was approved from, if any.
    pub suggestion_id: Option<Uuid>,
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

/// The bots a promotion can start from and where it can go.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PromotionParties {
    pub bots: Vec<store::promotion::BotRow>,
    pub target_accounts: Vec<store::promotion::AccountRow>,
    pub target_bots: Vec<store::promotion::BotRow>,
}

/// Decides on the evidence read inside the promotion's transaction: the verdict's JSON to record when every hard
/// item passed, or nothing.
pub type Judge<'a> = &'a (dyn Fn(&store::promotion::Facts) -> Option<String> + Send + Sync);

/// A promotion to write (`POST /api/v1/promotions`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromotionWrite {
    pub username: String,
    pub from: Env,
    pub to: Env,
    pub bot_id: Uuid,
    pub account_id: Uuid,
    pub to_account_id: Uuid,
    pub bot_name: String,
    pub note: Option<String>,
}

/// What became of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Promoted {
    Done {
        bot_id: Uuid,
        promotion_id: Uuid,
        assignments: i32,
        universe_entries: i32,
    },
    /// The check inside the transaction didn't allow it: the evidence it saw.
    Blocked(Box<store::promotion::Facts>),
    /// A reconciliation difference opened between the check and the row: the database's own refusal (V003).
    OpenDifference,
    AlreadyPromoted,
    NoTargetAccount,
    NoSourceBot,
    /// Another promotion held the lock.
    Busy,
}

/// A promotion the backend in memory wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredPromotion {
    pub write: PromotionWrite,
    pub gate_json: String,
    pub bot_id: Uuid,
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
    /// `universe.cap` in the GLOBAL settings; 45 when `None`.
    pub universe_cap: Option<i32>,
    /// `trd.ScannerSuggestion`.
    pub suggestions: Vec<StoredSuggestion>,
    /// `md.BarDaily`, as far as the picks report reads it: a stock's open and close on a day.
    pub daily_moves: Vec<(Uuid, NaiveDate, Decimal, Decimal)>,
    /// `trd.Trade` rows with no close, each with its environment.
    pub open_trades: Vec<(Env, OpenTrade)>,
    /// `ops.AuditLog`'s ASSIGNMENT rows in `Seq` order, each with its environment.
    pub assignments: Vec<(Env, StockAssignment)>,
    /// `ref.EarningsEvent`.
    pub earnings: Vec<StoredEarnings>,
    /// The earnings feed's fetches, oldest first: when, and whether each succeeded.
    pub earnings_fetches: Vec<(DateTime<Utc>, bool)>,
    /// `trd.CorporateAction`, in the order recorded.
    pub corporate_actions: Vec<CorporateAction>,
    /// Settings parts by scope and path, such as (`VIRTUAL`, `$.scanner`), as JSON text.
    pub settings: BTreeMap<(String, String), String>,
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
    /// The bots a promotion can start from, with their accounts, by environment.
    pub promotion_bots: Vec<(Env, store::promotion::BotRow)>,
    /// What the evidence queries read; an empty database's when `None`.
    pub promotion_facts: Option<store::promotion::Facts>,
    /// What the promotion's own transaction reads, once, to test evidence that moves after the check.
    pub promotion_facts_in_tx: Option<store::promotion::Facts>,
    /// `trd.Promotion`, in the order written.
    pub promotions: Vec<StoredPromotion>,
    /// When set, every call fails with this, as a database that went away.
    pub down: Option<BackendError>,
    /// When set, the trades, the days and the approvals come from every environment, as a query that lost its `Env =`
    /// would give them, so a test can see the routes refuse rows that aren't theirs.
    pub ignore_env: bool,
    /// What each environment's reconciliation screen reads.
    pub recon: Vec<(Env, ReconSnapshot)>,
    /// `trd.SimShadow`, in the order the rows were written.
    pub shadow: Vec<StoredShadow>,
    /// The times to IBKR's acknowledgement, in the order the orders were sent.
    pub acks: Vec<StoredAck>,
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
                IdKind::Suggestion => m
                    .suggestions
                    .iter()
                    .find(|s| s.suggestion.suggestion_id == id)
                    .map(|s| s.suggestion.env),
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

    async fn open_trades(&self, env: Env) -> Res<Vec<OpenTrade>> {
        self.with(|m| {
            let mut v: Vec<OpenTrade> = m
                .open_trades
                .iter()
                .filter(|t| m.ignore_env || t.0 == env)
                .map(|t| t.1.clone())
                .collect();
            v.sort_by_key(|t| (t.opened_utc, t.trade_id));
            Ok(v)
        })
    }

    async fn assignments(&self, env: Env, since: DateTime<Utc>) -> Res<Vec<StockAssignment>> {
        self.with(|m| {
            // The newest of each stock, as the table's highest Seq would be: the last one pushed.
            let mut newest: BTreeMap<String, StockAssignment> = BTreeMap::new();
            for (e, a) in &m.assignments {
                if (m.ignore_env || *e == env) && a.at_utc >= since {
                    newest.insert(a.symbol.clone(), a.clone());
                }
            }
            Ok(newest.into_values().collect())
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
            let cap_day = a.day.unwrap_or(crate::review::session_date(t));
            if a.can_monitor
                && let Some(cap) = universe_full(m, a.instrument_id, cap_day)
            {
                return Ok(Approved::Full(cap));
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
                suggestion_id: None,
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
    ) -> Res<Changed> {
        self.with(|m| {
            let Some(i) = m
                .universe
                .iter()
                .position(|e| e.entry_id == entry && e.env == env && e.revoked_utc.is_none())
            else {
                return Ok(Changed::NoSuchEntry);
            };
            let was = m.universe[i].clone();
            if was.can_monitor != can_monitor || was.can_trade != can_trade {
                if can_trade && !can_monitor {
                    return Err(BackendError::Failed(
                        "547: CK_Universe_TradeNeedsMonitor".into(),
                    ));
                }
                let day = was.day.unwrap_or(crate::review::session_date(now(m)));
                if can_monitor
                    && !was.can_monitor
                    && let Some(cap) = universe_full(m, was.instrument_id, day)
                {
                    return Ok(Changed::Full(cap));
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
            Ok(entry_view(m, &now_entry)
                .map(|e| Changed::Done(Box::new(e)))
                .unwrap_or(Changed::NoSuchEntry))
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
            // The scanner's suggestion it came from, if that day hasn't passed, can be approved again.
            if let Some(id) = e.suggestion_id {
                let today = crate::review::session_date(t);
                if let Some(s) = m.suggestions.iter_mut().find(|s| {
                    s.suggestion.suggestion_id == id
                        && s.suggestion.trading_date >= today
                        && s.suggestion.status.starts_with("APPROVED")
                }) {
                    s.suggestion.status = "PENDING".into();
                    s.suggestion.decided_utc = None;
                }
            }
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

    async fn shadow(&self, env: Env, to: Option<NaiveDate>) -> Res<ShadowSnapshot> {
        self.with(|m| {
            let today = crate::calibration::today(now(m));
            let to = to.unwrap_or(today);
            let (_, start, end) = crate::calibration::week(to);
            Ok(ShadowSnapshot {
                to,
                today,
                samples: m
                    .shadow
                    .iter()
                    .filter(|r| r.env == env && r.ended_utc >= start && r.ended_utc < end)
                    .map(|r| r.sample.clone())
                    .collect(),
                acks_ms: m
                    .acks
                    .iter()
                    .filter(|a| a.env == env && a.sent_utc >= start && a.sent_utc < end)
                    .map(|a| a.ms)
                    .collect(),
            })
        })
    }

    async fn pick_outcomes(&self, env: Env, days: u32) -> Res<OutcomeSnapshot> {
        self.with(|m| {
            let to = crate::review::session_date(now(m));
            let from = to - chrono::Duration::days(i64::from(days.max(1)) - 1);
            let mut rows: Vec<StoredOutcome> = m
                .suggestions
                .iter()
                .map(|s| &s.suggestion)
                .filter(|s| {
                    (m.ignore_env || s.env == env) && s.trading_date >= from && s.trading_date <= to
                })
                .filter_map(|s| {
                    let ai = s.ai.as_ref()?;
                    let bar = m
                        .daily_moves
                        .iter()
                        .find(|b| b.0 == s.stock.instrument_id && b.1 == s.trading_date);
                    Some(StoredOutcome {
                        trading_date: s.trading_date,
                        symbol: s.stock.symbol.clone(),
                        pick: ai.verdict == "PICK",
                        rank: ai.rank,
                        status: s.status.clone(),
                        open: bar.map(|b| b.2),
                        close: bar.map(|b| b.3),
                    })
                })
                .collect();
            rows.sort_by(|a, b| {
                (a.trading_date, !a.pick, a.rank, &a.symbol).cmp(&(
                    b.trading_date,
                    !b.pick,
                    b.rank,
                    &b.symbol,
                ))
            });
            Ok(OutcomeSnapshot { from, to, rows })
        })
    }

    async fn suggestions(&self, env: Env, date: Option<NaiveDate>) -> Res<SuggestionSnapshot> {
        self.with(|m| {
            let today = crate::review::session_date(now(m));
            let day = date.unwrap_or(today);
            let mut list: Vec<Suggestion> = m
                .suggestions
                .iter()
                .map(|s| s.suggestion.clone())
                .filter(|s| (m.ignore_env || s.env == env) && s.trading_date == day)
                .collect();
            list.sort_by(|a, b| {
                (&a.bot_name, a.bot_id, a.rank, &a.stock.symbol).cmp(&(
                    &b.bot_name,
                    b.bot_id,
                    b.rank,
                    &b.stock.symbol,
                ))
            });
            Ok(SuggestionSnapshot {
                date: day,
                today,
                suggestions: list,
                universe_count: i32::try_from(monitored(m, day).len()).unwrap_or(i32::MAX),
                universe_cap: cap_of(m),
            })
        })
    }

    async fn decide(&self, d: &Decision) -> Res<Decided> {
        self.with(|m| {
            let t = ops::audit::to_millis(now(m));
            let Some(i) = m.suggestions.iter().position(|s| {
                s.suggestion.suggestion_id == d.suggestion_id && s.suggestion.env == d.env
            }) else {
                return Ok(Decided::NoSuchSuggestion);
            };
            let s = m.suggestions[i].suggestion.clone();
            if s.status != "PENDING" {
                return Ok(Decided::NotPending(s.status));
            }
            let Some((standing, can_monitor, can_trade)) = d.approve else {
                m.suggestions[i].suggestion.status = "REJECTED".into();
                m.suggestions[i].suggestion.decided_utc = Some(t);
                let details = serde_json::json!({
                    "symbol": s.stock.symbol, "botId": s.bot_id, "tradingDate": s.trading_date,
                    "username": d.username,
                });
                let event = ops::audit::Event::new(ops::audit::Actor::User, "SCANNER_REJECTED")
                    .env(audit_env(d.env))
                    .entity("ScannerSuggestion", s.suggestion_id.as_u128())
                    .details(&details);
                push_event(m, event, Some(&d.username));
                return Ok(Decided::Rejected);
            };
            if s.trading_date < crate::review::session_date(t) {
                return Ok(Decided::PastDay);
            }
            if !m
                .bots
                .iter()
                .any(|b| b.bot_id == s.bot_id && b.env == d.env)
            {
                return Ok(Decided::NoSuchSuggestion);
            }
            if can_trade && !can_monitor {
                return Err(BackendError::Failed(
                    "547: CK_Universe_TradeNeedsMonitor".into(),
                ));
            }
            if can_monitor
                && let Some(cap) = universe_full(m, s.stock.instrument_id, s.trading_date)
            {
                return Ok(Decided::Full(cap));
            }
            let day = (!standing).then_some(s.trading_date);
            let in_force = m.universe.iter().any(|e| {
                e.bot_id == s.bot_id
                    && e.instrument_id == s.stock.instrument_id
                    && e.day == day
                    && e.revoked_utc.is_none()
            });
            if in_force {
                return Ok(Decided::Already);
            }
            let e = StoredEntry {
                entry_id: Uuid::new_v4(),
                bot_id: s.bot_id,
                env: d.env,
                instrument_id: s.stock.instrument_id,
                day,
                can_monitor,
                can_trade,
                approved_utc: t,
                revoked_utc: None,
                suggestion_id: Some(s.suggestion_id),
            };
            m.universe.push(e.clone());
            m.suggestions[i].suggestion.status = if standing {
                "APPROVED_STANDING".into()
            } else {
                "APPROVED_DAY".into()
            };
            m.suggestions[i].suggestion.decided_utc = Some(t);
            let details = serde_json::json!({
                "symbol": s.stock.symbol, "instrumentId": s.stock.instrument_id, "botId": s.bot_id,
                "scope": if standing { "STANDING" } else { "DAY" }, "tradingDate": day,
                "canMonitor": can_monitor, "canTrade": can_trade, "suggestionId": s.suggestion_id,
                "username": d.username,
            });
            universe_event(
                m,
                "UNIVERSE_APPROVED",
                d.env,
                e.entry_id,
                &details,
                &d.username,
            );
            let view =
                entry_view(m, &e).ok_or_else(|| BackendError::Failed("the new approval".into()))?;
            Ok(Decided::Approved(Box::new(view)))
        })
    }

    async fn earnings(
        &self,
        from: Option<NaiveDate>,
        instrument: Option<Uuid>,
    ) -> Res<EarningsSnapshot> {
        self.with(|m| {
            let from = from.unwrap_or(crate::review::session_date(now(m)));
            let mut dates: Vec<(EarningsDate, std::cmp::Reverse<String>)> = m
                .earnings
                .iter()
                .filter(|e| {
                    e.date >= from
                        && matches!(e.source.as_str(), "MANUAL" | "ALPHAVANTAGE")
                        && instrument.is_none_or(|i| i == e.instrument_id)
                })
                .filter_map(|e| {
                    earnings_view(m, e).map(|v| (v, std::cmp::Reverse(e.source.clone())))
                })
                .collect();
            dates.sort_by(|a, b| {
                (a.0.date, &a.0.stock.symbol, &a.1).cmp(&(b.0.date, &b.0.stock.symbol, &b.1))
            });
            Ok(EarningsSnapshot {
                from,
                dates: dates.into_iter().map(|(d, _)| d).collect(),
                last_fetch: m.earnings_fetches.last().copied(),
            })
        })
    }

    async fn enter_earnings(
        &self,
        username: &str,
        instrument: Uuid,
        date: NaiveDate,
        timing: EarningsTiming,
    ) -> Res<EarningsChange> {
        self.with(|m| {
            let Some(symbol) = stock_of(m, instrument)
                .filter(|s| s.sec_type == "STK" && s.active)
                .map(|s| s.stock.symbol.clone())
            else {
                return Ok(EarningsChange::NoSuchStock);
            };
            let t = ops::audit::to_millis(now(m));
            if date < crate::review::session_date(t) {
                return Ok(EarningsChange::PastDay);
            }
            let was = m
                .earnings
                .iter()
                .position(|e| e.instrument_id == instrument && e.date == date);
            let (was_timing, was_source) = match was {
                Some(i) => {
                    let w = m.earnings[i].clone();
                    m.earnings[i].timing = timing;
                    m.earnings[i].source = "MANUAL".into();
                    m.earnings[i].retrieved_utc = t;
                    (Some(w.timing.db_name()), Some(w.source))
                }
                None => {
                    m.earnings.push(StoredEarnings {
                        instrument_id: instrument,
                        date,
                        timing,
                        source: "MANUAL".into(),
                        retrieved_utc: t,
                    });
                    (None, None)
                }
            };
            let details = serde_json::json!({
                "symbol": symbol, "date": date,
                "timing": { "from": was_timing, "to": timing.db_name() },
                "source": { "from": was_source }, "username": username,
            });
            let event = ops::audit::Event::new(ops::audit::Actor::User, "EARNINGS_ENTERED")
                .entity("EarningsEvent", instrument.as_u128())
                .details(&details);
            push_event(m, event, Some(username));
            let row = m
                .earnings
                .iter()
                .find(|e| e.instrument_id == instrument && e.date == date)
                .cloned()
                .ok_or_else(|| BackendError::Failed("the entered date".into()))?;
            earnings_view(m, &row)
                .map(|v| EarningsChange::Done(Box::new(v)))
                .ok_or_else(|| BackendError::Failed("the entered date".into()))
        })
    }

    async fn withdraw_earnings(
        &self,
        username: &str,
        instrument: Uuid,
        date: NaiveDate,
    ) -> Res<EarningsChange> {
        self.with(|m| {
            let t = ops::audit::to_millis(now(m));
            let Some(i) = m.earnings.iter().position(|e| {
                e.instrument_id == instrument && e.date == date && e.source == "MANUAL"
            }) else {
                return Ok(EarningsChange::NoSuchDate);
            };
            m.earnings[i].source = "WITHDRAWN".into();
            m.earnings[i].retrieved_utc = t;
            let row = m.earnings[i].clone();
            let symbol = stock_of(m, instrument).map(|s| s.stock.symbol.clone());
            let details =
                serde_json::json!({ "symbol": symbol, "date": date, "username": username });
            let event = ops::audit::Event::new(ops::audit::Actor::User, "EARNINGS_WITHDRAWN")
                .entity("EarningsEvent", instrument.as_u128())
                .details(&details);
            push_event(m, event, Some(username));
            earnings_view(m, &row)
                .map(|v| EarningsChange::Done(Box::new(v)))
                .ok_or_else(|| BackendError::Failed("the withdrawn date".into()))
        })
    }

    async fn corporate_actions(&self, from: Option<NaiveDate>) -> Res<Vec<CorporateAction>> {
        self.with(|m| {
            let mut out: Vec<CorporateAction> = m
                .corporate_actions
                .iter()
                .filter(|a| {
                    from.is_none_or(|f| a.ex_date >= f || a.pay_date.is_some_and(|p| p >= f))
                })
                .cloned()
                .collect();
            out.sort_by(|a, b| {
                (a.ex_date, &a.stock.symbol, a.kind.db_name()).cmp(&(
                    b.ex_date,
                    &b.stock.symbol,
                    b.kind.db_name(),
                ))
            });
            Ok(out)
        })
    }

    async fn record_action(&self, w: &ActionWrite) -> Res<ActionRecorded> {
        self.with(|m| {
            let Some(stock) = stock_of(m, w.instrument_id)
                .filter(|s| s.sec_type == "STK")
                .map(|s| s.stock.clone())
            else {
                return Ok(ActionRecorded::NoSuchStock);
            };
            // CK_CorporateAction_Shape.
            let shape = match w.kind {
                ActionKind::Split => w.split_ratio.is_some_and(|r| r > Decimal::ZERO)
                    && w.cash_per_share.is_none(),
                ActionKind::Dividend => w.cash_per_share.is_some_and(|c| c > Decimal::ZERO)
                    && w.currency.is_some()
                    && w.split_ratio.is_none(),
            };
            if !shape {
                return Err(BackendError::Failed(
                    "547: CK_CorporateAction_Shape".into(),
                ));
            }
            if m.corporate_actions.iter().any(|a| {
                a.stock.instrument_id == w.instrument_id && a.kind == w.kind && a.ex_date == w.ex_date
            }) {
                return Ok(ActionRecorded::Already);
            }
            let a = CorporateAction {
                action_id: Uuid::new_v4(),
                stock,
                kind: w.kind,
                ex_date: w.ex_date,
                pay_date: w.pay_date,
                split_ratio: w.split_ratio,
                cash_per_share: w.cash_per_share,
                currency: w.currency.clone(),
                source: "MANUAL".into(),
                recorded_utc: ops::audit::to_millis(now(m)),
            };
            m.corporate_actions.push(a.clone());
            let details = serde_json::json!({
                "symbol": a.stock.symbol, "kind": w.kind.db_name(), "exDate": w.ex_date, "payDate": w.pay_date,
                "splitRatio": w.split_ratio.map(|d| d.to_string()),
                "cashPerShare": w.cash_per_share.map(|d| d.to_string()),
                "currency": w.currency, "username": w.username,
            });
            let event = ops::audit::Event::new(ops::audit::Actor::User, "CORPORATE_ACTION_RECORDED")
                .entity("CorporateAction", a.action_id.as_u128())
                .details(&details);
            push_event(m, event, Some(&w.username));
            Ok(ActionRecorded::Done(Box::new(a)))
        })
    }

    async fn settings_part(&self, scope: &str, path: &str) -> Res<Option<String>> {
        self.with(|m| {
            if scope == "GLOBAL" && path == "$.universe" {
                return Ok(m
                    .universe_cap
                    .map(|c| serde_json::json!({ "cap": c }).to_string()));
            }
            Ok(m.settings
                .get(&(scope.to_string(), path.to_string()))
                .cloned())
        })
    }

    async fn save_settings_part(
        &self,
        username: &str,
        scope: &str,
        path: &str,
        json: &str,
        action: &str,
    ) -> Res<()> {
        self.with(|m| {
            let env = match scope {
                "GLOBAL" => None,
                "VIRTUAL" => Some(Env::Virtual),
                "PAPER" => Some(Env::Paper),
                "LIVE" => Some(Env::Live),
                other => return Err(BackendError::Failed(format!("no settings scope {other}"))),
            };
            let new: serde_json::Value = serde_json::from_str(json)
                .map_err(|e| BackendError::Failed(format!("JSON_QUERY: {e}")))?;
            let was = if scope == "GLOBAL" && path == "$.universe" {
                let was = m.universe_cap;
                m.universe_cap = new["cap"].as_i64().and_then(|c| i32::try_from(c).ok());
                was.map(|c| serde_json::json!({ "cap": c }))
            } else {
                m.settings
                    .insert((scope.to_string(), path.to_string()), json.to_string())
                    .and_then(|w| serde_json::from_str(&w).ok())
            };
            let details =
                serde_json::json!({ "path": path, "from": was, "to": new, "username": username });
            let mut event =
                ops::audit::Event::new(ops::audit::Actor::User, action).details(&details);
            event.entity_type = Some("SettingsVersion".into());
            if let Some(e) = env {
                event = event.env(audit_env(e));
            }
            push_event(m, event, Some(username));
            Ok(())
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

    async fn reconciliation(&self, env: Env, checks: i64) -> Res<Option<ReconSnapshot>> {
        self.with(|m| {
            Ok(m.recon.iter().find(|(e, _)| *e == env).map(|(_, s)| {
                let mut s = s.clone();
                s.runs.truncate(usize::try_from(checks).unwrap_or(0));
                s
            }))
        })
    }

    async fn resolve_difference(
        &self,
        env: Env,
        diff: Uuid,
        resolution: &str,
        username: &str,
    ) -> Res<bool> {
        self.with(|m| {
            let Some((_, s)) = m.recon.iter_mut().find(|(e, _)| *e == env) else {
                return Ok(false);
            };
            let before = s.open.len();
            s.open.retain(|d| d.diff_id != diff.as_u128());
            if s.open.len() == before {
                return Ok(false);
            }
            let mut event = ops::audit::Event::new(ops::audit::Actor::User, "RECON_DIFF_RESOLVED")
                .details(&serde_json::json!({ "username": username, "resolution": resolution }))
                .env(audit_env(env));
            event.entity_type = Some("ReconciliationDiff".into());
            event.entity_id = Some(diff.as_u128());
            push_event(m, event, Some(username));
            Ok(true)
        })
    }

    async fn mark_holding(
        &self,
        env: Env,
        symbol: &str,
        qty: Decimal,
        note: Option<&str>,
        username: &str,
    ) -> Res<HoldingMarked> {
        self.with(|m| {
            if !m.recon.iter().any(|(e, _)| *e == env) {
                return Ok(HoldingMarked::NoAccount);
            }
            if !m.stocks.iter().any(|s| {
                s.stock.symbol == symbol && s.stock.currency == "USD" && s.sec_type == "STK"
            }) {
                return Ok(HoldingMarked::NoStock);
            }
            let at = millis(now(m));
            let s = &mut m.recon.iter_mut().find(|(e, _)| *e == env).unwrap().1;
            s.holdings.retain(|h| h.symbol != symbol);
            if qty > Decimal::ZERO {
                s.holdings.push(store::recon::Holding {
                    symbol: symbol.to_string(),
                    qty,
                    marked_by: username.to_string(),
                    note: note.map(str::to_string),
                    marked_utc: at,
                });
                s.holdings.sort_by(|a, b| a.symbol.cmp(&b.symbol));
            }
            let mut event = ops::audit::Event::new(ops::audit::Actor::User, "SHARES_MARKED_YOURS")
                .details(&serde_json::json!({
                    "username": username, "symbol": symbol, "qty": qty.to_string(), "note": note
                }))
                .env(audit_env(env));
            event.entity_type = Some("ManualHolding".into());
            push_event(m, event, Some(username));
            Ok(HoldingMarked::Done)
        })
    }

    async fn recon_action(
        &self,
        env: Env,
        action: &'static str,
        username: &str,
        symbol: Option<&str>,
    ) -> Res<()> {
        self.with(|m| {
            let mut event = ops::audit::Event::new(ops::audit::Actor::User, action)
                .details(&recon_details(username, symbol))
                .env(audit_env(env));
            event.entity_type = Some("Reconciliation".into());
            push_event(m, event, Some(username));
            Ok(())
        })
    }

    async fn hold_cleared(&self, env: Env, username: &str, hold: &str) -> Res<()> {
        self.with(|m| {
            let mut event = ops::audit::Event::new(ops::audit::Actor::User, "HOLD_CLEARED")
                .details(&hold_details(username, hold))
                .env(audit_env(env));
            event.entity_type = Some("Bot".into());
            push_event(m, event, Some(username));
            Ok(())
        })
    }

    async fn promotion_parties(&self, from: Env) -> Res<PromotionParties> {
        self.with(|m| {
            let Some(to) = next_env(from) else {
                return Ok(PromotionParties::default());
            };
            let of = |m: &Memory, env: Env| -> Vec<store::promotion::BotRow> {
                m.promotion_bots
                    .iter()
                    .filter(|(e, _)| *e == env)
                    .map(|(_, b)| b.clone())
                    .collect()
            };
            let mut accounts: Vec<&Account> = m.accounts.values().filter(|a| a.env == to).collect();
            accounts.sort_by_key(|a| (a.created_utc, a.account_id));
            Ok(PromotionParties {
                bots: of(m, from),
                target_accounts: accounts
                    .into_iter()
                    .map(|a| store::promotion::AccountRow {
                        account_id: a.account_id.as_u128(),
                        name: a.name.clone(),
                        status: a.status.clone(),
                    })
                    .collect(),
                target_bots: of(m, to),
            })
        })
    }

    async fn promotion_facts(
        &self,
        _from: Env,
        _bot: Uuid,
        _account: Uuid,
    ) -> Res<store::promotion::Facts> {
        self.with(|m| Ok(memory_facts(m)))
    }

    async fn promote(&self, w: &PromotionWrite, judge: Judge<'_>) -> Res<Promoted> {
        self.with(|m| {
            if !m
                .promotion_bots
                .iter()
                .any(|(e, b)| *e == w.from && b.bot_id == w.bot_id.as_u128())
            {
                return Ok(Promoted::NoSourceBot);
            }
            if !m
                .accounts
                .values()
                .any(|a| a.account_id == w.to_account_id && a.env == w.to && a.status == "ACTIVE")
            {
                return Ok(Promoted::NoTargetAccount);
            }
            if m.promotion_bots
                .iter()
                .any(|(e, b)| *e == w.to && b.promoted_from == Some(w.bot_id.as_u128()))
            {
                return Ok(Promoted::AlreadyPromoted);
            }
            let facts = match m.promotion_facts_in_tx.take() {
                Some(f) => f,
                None => memory_facts(m),
            };
            let Some(gate_json) = judge(&facts) else {
                return Ok(Promoted::Blocked(Box::new(facts)));
            };
            if facts.open_recon_diffs > 0 {
                return Ok(Promoted::OpenDifference);
            }
            let bot_id = Uuid::new_v4();
            let account_name = m
                .accounts
                .get(&w.to_account_id)
                .map(|a| a.name.clone())
                .unwrap_or_default();
            m.promotion_bots.push((
                w.to,
                store::promotion::BotRow {
                    bot_id: bot_id.as_u128(),
                    name: w.bot_name.clone(),
                    status: "CREATED".into(),
                    account_id: w.to_account_id.as_u128(),
                    account_name,
                    promoted_from: Some(w.bot_id.as_u128()),
                },
            ));
            m.promotions.push(StoredPromotion {
                write: w.clone(),
                gate_json,
                bot_id,
            });
            let details = serde_json::json!({
                "username": w.username, "via": "dashboard", "fromBotId": w.bot_id, "toAccountId": w.to_account_id,
                "bot": w.bot_name, "note": w.note,
            });
            let mut event = ops::audit::Event::new(ops::audit::Actor::User, "BOT_PROMOTED")
                .env(audit_env(w.to))
                .details(&details);
            event.entity_type = Some("Bot".into());
            push_event(m, event, Some(&w.username));
            Ok(Promoted::Done {
                bot_id,
                promotion_id: Uuid::new_v4(),
                assignments: 0,
                universe_entries: 0,
            })
        })
    }
}

/// The environment a promotion out of `from` goes to (`CK_Promotion_Path`).
pub const fn next_env(from: Env) -> Option<Env> {
    match from {
        Env::Virtual => Some(Env::Paper),
        Env::Paper => Some(Env::Live),
        Env::Live => None,
    }
}

fn memory_facts(m: &Memory) -> store::promotion::Facts {
    m.promotion_facts
        .clone()
        .unwrap_or_else(|| store::promotion::Facts {
            counted_from: DateTime::UNIX_EPOCH,
            open_recon_diffs: 0,
            ledger_mismatches: 0,
            sql_edition: "Developer Edition (64-bit)".into(),
            drill_ok_utc: None,
            trips: Vec::new(),
            snapshot_days: Vec::new(),
            service_starts: Vec::new(),
            halts: Vec::new(),
            loss_halts: Vec::new(),
            test_runs: Vec::new(),
            entries: 0,
            entries_stopped_in_10s: 0,
        })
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

fn cap_of(m: &Memory) -> i32 {
    m.universe_cap
        .unwrap_or(store::stocks::DEFAULT_UNIVERSE_CAP)
}

/// The stocks monitored on `day` in any environment, standing or for the day (UNI-5).
fn monitored(m: &Memory, day: NaiveDate) -> std::collections::BTreeSet<Uuid> {
    m.universe
        .iter()
        .filter(|e| e.revoked_utc.is_none() && e.can_monitor && e.day.is_none_or(|d| d == day))
        .map(|e| e.instrument_id)
        .collect()
}

/// The cap, when monitoring `instrument` on `day` would take the universe past it. A stock already in it adds none.
fn universe_full(m: &Memory, instrument: Uuid, day: NaiveDate) -> Option<i32> {
    let on = monitored(m, day);
    let cap = cap_of(m);
    (!on.contains(&instrument) && on.len() >= usize::try_from(cap).unwrap_or(0)).then_some(cap)
}

fn earnings_view(m: &Memory, e: &StoredEarnings) -> Option<EarningsDate> {
    Some(EarningsDate {
        stock: stock_of(m, e.instrument_id)?.stock.clone(),
        date: e.date,
        timing: e.timing,
        source: e.source.clone(),
        retrieved_utc: e.retrieved_utc,
    })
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
