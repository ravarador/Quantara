//! What travels between the dashboard and the API (Doc 4, 4.1): camelCase names, decimals as strings, times as ISO
//! 8601 UTC, ids as UUID strings. `cargo test -p api` writes these types to `ui/src/api/types.gen.ts` (Doc 14, 14.6),
//! and check.ps1 fails when that file differs from the one committed.

use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use ts_rs::TS;
use uuid::Uuid;

/// An environment, as the paths spell it (`/api/v1/env/{env}/...`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export, export_to = "types.gen.ts")]
pub enum Env {
    Virtual,
    Paper,
    Live,
}

impl Env {
    pub const ALL: [Env; 3] = [Env::Virtual, Env::Paper, Env::Live];

    /// The path's spelling, in lower case only. Anything else is not an environment.
    pub fn parse(text: &str) -> Option<Env> {
        match text {
            "virtual" => Some(Env::Virtual),
            "paper" => Some(Env::Paper),
            "live" => Some(Env::Live),
            _ => None,
        }
    }

    pub const fn as_path(self) -> &'static str {
        match self {
            Env::Virtual => "virtual",
            Env::Paper => "paper",
            Env::Live => "live",
        }
    }

    pub const fn domain(self) -> domain::Env {
        match self {
            Env::Virtual => domain::Env::Virtual,
            Env::Paper => domain::Env::Paper,
            Env::Live => domain::Env::Live,
        }
    }

    pub const fn from_domain(e: domain::Env) -> Env {
        match e {
            domain::Env::Virtual => Env::Virtual,
            domain::Env::Paper => Env::Paper,
            domain::Env::Live => Env::Live,
        }
    }
}

/// RFC 9457 problem details, with a stable machine code the UI switches on (Doc 4, 4.7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct Problem {
    #[serde(rename = "type")]
    pub kind: String,
    pub title: String,
    pub status: u16,
    pub code: String,
    pub detail: Option<String>,
    /// For `VALIDATION`, the body's fields that were refused, by their names in the body, so the page can mark them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub fields: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "types.gen.ts")]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
}

/// Who is signed in, and whether PIN actions are locked (Doc 4, 4.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct Me {
    pub username: String,
    pub pin_locked_until_utc: Option<DateTime<Utc>>,
}

/// A new password; the current PIN goes with it (Doc 4, 4.3).
#[derive(Debug, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "types.gen.ts")]
pub struct ChangePassword {
    pub new_password: String,
    #[serde(default)]
    #[ts(optional)]
    pub pin: Option<String>,
}

/// A new PIN; the current PIN goes with it (Doc 4, 4.3).
#[derive(Debug, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "types.gen.ts")]
pub struct ChangePin {
    pub new_pin: String,
    #[serde(default)]
    #[ts(optional)]
    pub pin: Option<String>,
}

/// `GET /api/v1/health`: up or down only, for the watchdog, with no login and no details.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct Health {
    pub status: String,
}

/// One account (`trd.Account`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct Account {
    pub account_id: Uuid,
    pub env: Env,
    pub name: String,
    pub base_currency: String,
    pub broker_account_code: Option<String>,
    #[ts(type = "string | null")]
    #[serde(with = "rust_decimal::serde::str_option")]
    pub starting_capital: Option<Decimal>,
    pub status: String,
    pub created_utc: DateTime<Utc>,
}

/// One order intent (`trd.OrderIntent`), as `GET /api/v1/env/{env}/orders/{intentId}` returns it. Its risk decision
/// and events join it in B42.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct Order {
    pub intent_id: Uuid,
    pub account_id: Uuid,
    pub env: Env,
    pub symbol: String,
    pub purpose: String,
    pub side: String,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub qty: Decimal,
    pub order_type: String,
    #[ts(type = "string | null")]
    #[serde(with = "rust_decimal::serde::str_option")]
    pub limit_price: Option<Decimal>,
    #[ts(type = "string | null")]
    #[serde(with = "rust_decimal::serde::str_option")]
    pub stop_price: Option<Decimal>,
    pub time_in_force: String,
    pub reason: Option<String>,
    pub created_utc: DateTime<Utc>,
}

/// The kinds of WebSocket message (Doc 4, 4.5). `pong` answers a client's ping and `error` a message the server
/// couldn't read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export, export_to = "types.gen.ts")]
pub enum WsType {
    Hello,
    Health,
    Halt,
    /// Live armed or disarmed: the data is an [`ArmingView`].
    Arming,
    Account,
    Position,
    Order,
    Fill,
    Bot,
    Assignment,
    Ai,
    Alert,
    Quote,
    Bar,
    Pong,
    Error,
}

/// Every WebSocket message from the server: `seq` starts at 0 with `hello` and goes up by one per message on each
/// connection, so the UI sees a gap as a lost message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct WsMessage {
    #[serde(rename = "type")]
    pub kind: WsType,
    pub env: Option<Env>,
    #[ts(type = "number")]
    pub seq: u64,
    pub ts: DateTime<Utc>,
    #[ts(type = "unknown")]
    pub data: serde_json::Value,
}

/// What the UI may send over the WebSocket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "op", rename_all = "lowercase")]
#[ts(export, export_to = "types.gen.ts")]
pub enum WsClientMessage {
    Subscribe { symbols: Vec<String> },
    Unsubscribe { symbols: Vec<String> },
    Ping,
}

/// `GET /api/v1/status`: everything on the health page (Doc 4, 4.4; Doc 10, 10.5 and 10.9).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct StatusReport {
    /// This build, as `tradingd --version` prints it.
    pub version: String,
    pub started_utc: DateTime<Utc>,
    /// Every check of the health board, reported or not, in a fixed order.
    pub checks: Vec<CheckRow>,
    /// Each environment's gates, with every reason a gate is blocked.
    pub environments: Vec<EnvGates>,
    /// The heartbeat to healthchecks.io, which emails you when the service goes quiet (NOT-2).
    pub heartbeat: HeartbeatView,
    /// The copy of the backups off the PC, once tradingd.toml's `[backup]` section names its status file (Doc 11,
    /// 11.10).
    pub backup_copy: Option<BackupCopyView>,
    /// The backups on this PC, as msdb records them, once tradingd.toml has a `[backup]` section (Doc 10, 10.8).
    pub backup_monitor: Option<BackupMonitorView>,
}

/// What the backup monitor read last (Doc 10, 10.8): every 15 minutes, the newest backups in msdb, the suspect
/// pages and the backup certificate.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct BackupMonitorView {
    /// The newest full backup of the trading database, in minutes ago; `None` when there is none.
    pub full_minutes_ago: Option<i32>,
    /// The newest log backup of the trading database, in minutes ago.
    pub log_minutes_ago: Option<i32>,
    /// When the backup certificate expires, `yyyy-mm-dd`.
    pub certificate_expiry: Option<String>,
    /// Each reason the backup alert holds, in words; empty while it doesn't.
    pub problems: Vec<String>,
    pub checked_utc: Option<DateTime<Utc>>,
}

/// The heartbeat as of its last ping (Doc 10, 10.9).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct HeartbeatView {
    /// Whether the ping URL is stored in Settings → Secrets. Without it there is no heartbeat.
    pub configured: bool,
    pub last_ping_utc: Option<DateTime<Utc>>,
    /// Whether the last ping went to `/fail`, because entries had been suspended for 5 minutes in market hours.
    pub failing: bool,
    /// Why, when it did: each environment suspended, for how long, and what suspends it.
    pub why: Vec<String>,
    /// Whether healthchecks.io took the last ping.
    pub answered: bool,
    /// What its last answer means, when it didn't.
    pub problem: Option<String>,
}

/// The backup copy's status file as tradingd last read it (Doc 11, 11.10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct BackupCopyView {
    /// When the copy last finished, from the file; `None` while the file can't be read.
    pub finished_utc: Option<DateTime<Utc>>,
    pub ok: Option<bool>,
    pub copied: Option<u32>,
    /// What the copy said went wrong.
    pub errors: Vec<String>,
    /// Why the backup alert holds, in words; `None` while it doesn't.
    pub problem: Option<String>,
    pub checked_utc: Option<DateTime<Utc>>,
}

/// How one check of the health board stands now (Doc 10, 10.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub enum CheckState {
    Healthy,
    /// Raises an alert but doesn't block.
    Degraded,
    Down,
    /// Nothing has reported it yet.
    Missing,
    /// Its last report is older than its time to live.
    Stale,
    /// Its last report is dated after now.
    FromTheFuture,
}

/// One check of the health board.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct CheckRow {
    /// A stable key, such as `database` or `gateway.paper`.
    pub key: String,
    /// What the page shows, such as "Database" or "Gateway (Paper)".
    pub name: String,
    /// The environment the check belongs to; none for the shared checks.
    pub env: Option<Env>,
    pub state: CheckState,
    /// Why it is degraded or down, as its reporter said.
    pub detail: Option<String>,
    /// How old its last report is; none when nothing reported it.
    #[ts(type = "number | null")]
    pub age_ms: Option<u64>,
    #[ts(type = "number")]
    pub ttl_ms: u64,
}

/// One environment's two gates (Doc 10, 10.5): new entries need every check; sending exits, stops and cancels needs
/// only the database, the account and, for Paper and Live, the Gateway.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct EnvGates {
    pub env: Env,
    pub entries: GateView,
    pub sending: GateView,
}

/// A gate, open or blocked with every reason, not only the first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct GateView {
    pub open: bool,
    pub reasons: Vec<String>,
}

/// One row of the audit log (`ops.AuditLog`), as the audit page shows it (Doc 10, 10.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct AuditEntry {
    #[ts(type = "number")]
    pub seq: i64,
    pub audit_id: Uuid,
    pub occurred_utc: DateTime<Utc>,
    /// USER, SYSTEM, AI or TELEGRAM.
    pub actor: String,
    pub action: String,
    pub env: Option<Env>,
    pub entity_type: Option<String>,
    pub entity_id: Option<Uuid>,
    /// The row's JSON details as stored, never a password, PIN or hash.
    pub details: Option<String>,
    /// The row's SHA-256 in upper-case hex, as the 5:00 PM summary's anchor spells it, to compare the two.
    pub row_hash: String,
}

/// `GET /api/v1/audit?limit=&before=`: the newest rows first. `nextCursor` goes in `before` for the older ones, and is
/// none on the last page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct AuditPage {
    pub rows: Vec<AuditEntry>,
    pub next_cursor: Option<String>,
}

/// `POST /api/v1/audit/verify`: what `ops.usp_VerifyAuditChain` found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct AuditVerdict {
    /// The first row whose hashes don't match; none when the whole chain checks out.
    #[ts(type = "number | null")]
    pub first_bad_seq: Option<i64>,
    #[ts(type = "number")]
    pub rows_checked: i64,
    /// The newest row's hash in upper-case hex; none when the log is empty.
    pub last_hash: Option<String>,
    pub checked_utc: DateTime<Utc>,
}

/// The 17 risk limits of one set (`trd.RiskLimitSet`; Doc 7, 7.2): percentages, money and prices as decimal strings,
/// counts as numbers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "types.gen.ts")]
pub struct LimitValues {
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub risk_per_trade_pct: Decimal,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub max_position_pct: Decimal,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub max_strategy_share_pct: Decimal,
    pub max_open_positions: u32,
    pub max_trades_per_day: u32,
    pub max_orders_per_minute: u32,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub max_daily_loss_pct: Decimal,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub max_drawdown_pct: Decimal,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub max_overnight_exposure_pct: Decimal,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub max_order_value_cad: Decimal,
    pub max_holding_days: u32,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub min_price_usd: Decimal,
    pub max_spread_bps: u32,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub max_participation_pct: Decimal,
    pub allow_weekend_holds: bool,
    pub hold_through_earnings: bool,
    pub entry_cutoff_minutes: u32,
}

/// One saved set of limits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct LimitSet {
    pub limit_set_id: Uuid,
    pub values: LimitValues,
    /// When it starts (or started), by the database's clock.
    pub effective_from_utc: DateTime<Utc>,
    pub created_utc: DateTime<Utc>,
    pub created_by: String,
    pub reason: Option<String>,
}

/// One account's limits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct AccountLimits {
    pub account_id: Uuid,
    pub account_name: String,
    /// None until the first set is saved; until then the engine refuses every entry.
    pub effective: Option<LimitSet>,
    /// Sets waiting to start, oldest first. Saving any new change replaces them (Doc 7, 7.7).
    pub pending: Vec<LimitSet>,
    /// Doc 7, 7.2's defaults for this account when it has no limits yet; none when they need an equity that isn't
    /// known yet (Paper and Live take it from IBKR).
    pub defaults: Option<LimitValues>,
}

/// What a limit's value is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub enum LimitKind {
    /// A decimal string, with at most `decimals` places.
    Decimal,
    /// A whole number.
    Count,
    /// On or off.
    Flag,
}

/// Which way a limit takes more risk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub enum Looser {
    /// A higher number, or on for a flag, takes more risk (most limits).
    Higher,
    /// A lower number takes more risk (the minimum price and the entry cutoff).
    Lower,
}

/// How the Settings page shows and checks one limit, in the order it shows them. The ranges are the database's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct LimitField {
    /// The name in [`LimitValues`], such as `maxOpenPositions`.
    pub key: String,
    pub label: String,
    pub unit: Option<String>,
    pub note: Option<String>,
    pub kind: LimitKind,
    /// The range as decimal strings; none for a flag.
    pub min: Option<String>,
    /// The value must be above `min`, not equal to it.
    pub min_exclusive: bool,
    pub max: Option<String>,
    pub decimals: u32,
    pub looser: Looser,
}

/// `GET /api/v1/env/{env}/limits`: every account of the environment with the limits in effect and any waiting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct LimitsView {
    pub env: Env,
    /// The database's clock, for the countdown to a waiting set.
    pub db_now_utc: DateTime<Utc>,
    /// How long a raise waits here: 15 minutes and 5 seconds in Paper and Live, 0 in Virtual.
    #[ts(type = "number")]
    pub cooling_off_ms: i64,
    pub fields: Vec<LimitField>,
    pub accounts: Vec<AccountLimits>,
}

/// `POST /api/v1/env/{env}/limits`: a change to one account's limits. `changes` holds only the limits that change,
/// applied to the set in effect when the change is saved; with no set in effect yet it must hold all 17. Raising any
/// limit in Paper or Live needs the PIN; lowering needs none, even while PIN actions are locked.
#[derive(Debug, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "types.gen.ts")]
pub struct LimitsChange {
    pub account_id: Uuid,
    #[ts(type = "Partial<LimitValues>")]
    pub changes: serde_json::Map<String, serde_json::Value>,
    #[serde(default)]
    #[ts(optional)]
    pub reason: Option<String>,
    #[serde(default)]
    #[ts(optional)]
    pub pin: Option<String>,
}

/// What a limit change saved: 200 when it all applies now, 202 when some of it waits (Doc 4, 4.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct LimitsSaved {
    pub account_id: Uuid,
    /// One set, or two for a change that tightens some limits and loosens others in Paper or Live: the tightenings
    /// now, the whole change when the wait ends.
    pub sets: Vec<LimitSet>,
    /// The keys of the limits this change lowers and raises, in [`LimitField`] order.
    pub tightened: Vec<String>,
    pub loosened: Vec<String>,
    /// Some of it waits.
    pub cooling_off: bool,
    /// When the whole change applies.
    pub effective_from_utc: DateTime<Utc>,
    /// It replaced a set that was waiting.
    pub replaced_pending: bool,
}

/// The filters the journal, the review and the export share (Doc 4: `?from=&to=&strategy=&symbol=`), as the API
/// applied them. Dates are New York session dates of the close, both included; a filter left out keeps every trade.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct TradeFilters {
    #[ts(type = "string | null")]
    pub from: Option<NaiveDate>,
    #[ts(type = "string | null")]
    pub to: Option<NaiveDate>,
    /// A strategy's code, every version.
    pub strategy: Option<String>,
    pub symbol: Option<String>,
}

/// One round trip that is still open: what the bot holds now. Prices in the stock's currency.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct OpenTrade {
    pub trade_id: Uuid,
    pub account_name: String,
    pub bot_name: Option<String>,
    pub symbol: String,
    pub currency: String,
    pub opened_utc: DateTime<Utc>,
    /// The shares held now.
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub qty: Decimal,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub avg_entry_price: Decimal,
    /// Why it was entered: the strategy's code.
    pub entry_reason: String,
    /// The protective stop, when the position has one.
    #[ts(type = "string | null")]
    #[serde(with = "rust_decimal::serde::str_option")]
    pub stop: Option<Decimal>,
    /// The take-profit limit, when the entry had one.
    #[ts(type = "string | null")]
    #[serde(with = "rust_decimal::serde::str_option")]
    pub target: Option<Decimal>,
}

/// The strategy a stock was last given, and by Claude's own account why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct StockAssignment {
    pub symbol: String,
    /// The strategy's code; `NO_TRADE` when the stock is to be left alone.
    pub strategy: String,
    pub version: Option<u32>,
    /// 0 to 1.
    #[ts(type = "string | null")]
    #[serde(with = "rust_decimal::serde::str_option")]
    pub confidence: Option<Decimal>,
    /// Claude's reason; none on assignments made before the service kept it.
    pub explanation: Option<String>,
    pub at_utc: DateTime<Utc>,
}

/// `GET /api/v1/env/{env}/activity`: what the bot is doing now. `openTrades` are the round trips not yet closed,
/// oldest first; the journal shows them once they close. `assignments` is each stock's newest assignment since
/// `sinceUtc`, the stocks with a strategy first, then the ones left alone, each by symbol.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct Activity {
    pub env: Env,
    pub open_trades: Vec<OpenTrade>,
    pub since_utc: DateTime<Utc>,
    pub assignments: Vec<StockAssignment>,
}

/// One closed round trip (`trd.Trade`, JRN-1). Prices and P&L in the stock's currency, `netCad` and `feesCad` in CAD
/// cents at the closing rate (Doc 3, 3.10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct TradeRow {
    pub trade_id: Uuid,
    pub account_id: Uuid,
    pub account_name: String,
    pub bot_name: Option<String>,
    pub symbol: String,
    pub currency: String,
    pub strategy: Option<String>,
    pub strategy_version: Option<u32>,
    pub regime: Option<String>,
    pub opened_utc: DateTime<Utc>,
    pub closed_utc: DateTime<Utc>,
    /// The New York date of the close, which the date filters use.
    #[ts(type = "string")]
    pub session_date: NaiveDate,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub qty: Decimal,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub avg_entry_price: Decimal,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub avg_exit_price: Decimal,
    #[ts(type = "string | null")]
    #[serde(with = "rust_decimal::serde::str_option")]
    pub gross_pnl: Option<Decimal>,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub fees: Decimal,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub net_pnl: Decimal,
    #[ts(type = "string | null")]
    #[serde(with = "rust_decimal::serde::str_option")]
    pub fx_rate_at_close: Option<Decimal>,
    /// The trading P&L in CAD, to the cent; null when the trade has none yet (a USD trade with no closing rate).
    #[ts(type = "string | null")]
    #[serde(with = "rust_decimal::serde::str_option")]
    pub net_cad: Option<Decimal>,
    #[ts(type = "string | null")]
    #[serde(with = "rust_decimal::serde::str_option")]
    pub fees_cad: Option<Decimal>,
    pub holding_minutes: Option<u32>,
    pub held_overnight: bool,
    pub entry_reason: String,
    pub exit_reason: String,
    pub exit_note: Option<String>,
    #[ts(type = "string | null")]
    #[serde(with = "rust_decimal::serde::str_option")]
    pub mae_pct: Option<Decimal>,
    #[ts(type = "string | null")]
    #[serde(with = "rust_decimal::serde::str_option")]
    pub mfe_pct: Option<Decimal>,
    /// A Virtual trade: simulated fills, never at IBKR (criterion 8).
    pub simulated: bool,
}

/// The totals the journal shows and the review repeats for the same filters (criterion 10). Amounts in CAD add the
/// trades' amounts to the cent, as the rows show them; a trade with no CAD result counts in `trades` and
/// `withoutCad` only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct Totals {
    pub trades: u32,
    pub without_cad: u32,
    pub wins: u32,
    pub losses: u32,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub net_cad: Decimal,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub fees_cad: Decimal,
}

/// `GET /api/v1/env/{env}/trades`: the closed trades that match, oldest close first, and their totals.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct Journal {
    pub env: Env,
    pub filters: TradeFilters,
    pub trades: Vec<TradeRow>,
    pub totals: Totals,
}

/// How `GET /api/v1/env/{env}/performance` groups the trades.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub enum GroupBy {
    Strategy,
    Stock,
    Regime,
    Weekday,
    Overnight,
}

/// The review's figures for a set of trades (JRN-3). Amounts in CAD to the cent; losses are negative. A figure that
/// needs a trade of a kind there isn't (an average loss with no losing trade) is null.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct Stats {
    pub totals: Totals,
    /// Winning trades in percent of the trades with a CAD result, to one decimal place.
    #[ts(type = "string | null")]
    #[serde(with = "rust_decimal::serde::str_option")]
    pub win_rate_pct: Option<Decimal>,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub gross_win_cad: Decimal,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub gross_loss_cad: Decimal,
    #[ts(type = "string | null")]
    #[serde(with = "rust_decimal::serde::str_option")]
    pub avg_win_cad: Option<Decimal>,
    #[ts(type = "string | null")]
    #[serde(with = "rust_decimal::serde::str_option")]
    pub avg_loss_cad: Option<Decimal>,
    /// Gross wins over gross losses, to two decimal places; null with no losing trade.
    #[ts(type = "string | null")]
    #[serde(with = "rust_decimal::serde::str_option")]
    pub profit_factor: Option<Decimal>,
    /// The average result of a trade.
    #[ts(type = "string | null")]
    #[serde(with = "rust_decimal::serde::str_option")]
    pub expectancy_cad: Option<Decimal>,
    /// The deepest fall of the trades' running total from its highest point, in close order; 0 or more.
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub max_drawdown_cad: Decimal,
    pub avg_holding_minutes: Option<u32>,
    pub overnight: u32,
}

/// One group of the review. `filter` is the value the journal's filter of the same name takes to show these trades,
/// when there is one: a strategy's code or a symbol.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct Group {
    pub key: String,
    pub label: String,
    pub filter: Option<String>,
    pub stats: Stats,
}

/// The trades that closed on one New York session date.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct DayPnl {
    #[ts(type = "string")]
    pub date: NaiveDate,
    pub trades: u32,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub net_cad: Decimal,
}

/// `GET /api/v1/env/{env}/performance`: the figures for every trade the filters keep, the same for each group, and
/// the result of each day. `total.totals` equals the journal's `totals` for the same filters (criterion 10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct Review {
    pub env: Env,
    pub filters: TradeFilters,
    pub group_by: GroupBy,
    pub total: Stats,
    pub groups: Vec<Group>,
    pub daily: Vec<DayPnl>,
}

/// One account's day (`trd.DailyAccountSnapshot`), in CAD to the cent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct EquityDay {
    #[ts(type = "string")]
    pub date: NaiveDate,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub equity_cad: Decimal,
    /// The day's realized trading P&L, without currency moves.
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub trading_pnl_cad: Decimal,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub unrealized_pnl_cad: Decimal,
    /// What currency moves added or took away.
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub fx_pnl_cad: Decimal,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub fees_cad: Decimal,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub high_water_mark_cad: Decimal,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub drawdown_pct: Decimal,
    pub open_positions: u32,
    pub trades_closed: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct AccountEquity {
    pub account_id: Uuid,
    pub account_name: String,
    pub days: Vec<EquityDay>,
}

/// `GET /api/v1/env/{env}/equity-curve`: each account's days from `from` to `to`, both included, oldest first. The
/// whole account's, whatever strategy or stock the review shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct EquityCurve {
    pub env: Env,
    #[ts(type = "string | null")]
    pub from: Option<NaiveDate>,
    #[ts(type = "string | null")]
    pub to: Option<NaiveDate>,
    /// Virtual's money is simulated (criterion 8).
    pub simulated: bool,
    pub accounts: Vec<AccountEquity>,
}

/// A stock (`ref.Instrument`, UNI-1): one listing, on one exchange in one currency.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct Stock {
    pub instrument_id: Uuid,
    pub symbol: String,
    /// The primary exchange, as IBKR names it: `NASDAQ`, `NYSE`, `TSX`…
    pub exchange: String,
    pub currency: String,
    pub name: Option<String>,
}

/// `GET /api/v1/instruments?q=`: active stocks whose symbol starts with `q` or whose name contains it, ignoring case.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct StockSearch {
    pub q: String,
    pub stocks: Vec<Stock>,
    /// More stocks match than these: type more of the name.
    pub more: bool,
}

/// `POST /api/v1/instruments`: a stock entered by hand, until IBKR's contract search fills them in (Phase 3).
#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "types.gen.ts")]
pub struct NewStock {
    pub symbol: String,
    pub exchange: String,
    pub currency: String,
    #[serde(default)]
    #[ts(optional)]
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct WatchItem {
    pub stock: Stock,
    pub added_utc: DateTime<Utc>,
}

/// One watchlist (UNI-2) and its stocks, oldest addition first. Watchlists are yours, not an environment's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct Watchlist {
    pub watchlist_id: Uuid,
    pub name: String,
    pub created_utc: DateTime<Utc>,
    pub items: Vec<WatchItem>,
}

/// `POST /api/v1/watchlists` and `PUT /api/v1/watchlists/{id}`.
#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "types.gen.ts")]
pub struct WatchlistName {
    pub name: String,
}

/// `POST /api/v1/watchlists/{id}/items`.
#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "types.gen.ts")]
pub struct WatchlistAdd {
    pub instrument_id: Uuid,
}

/// An environment's bot, which approvals belong to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct BotRef {
    pub bot_id: Uuid,
    pub name: String,
    pub status: String,
}

/// How long an approval lasts: one New York trading day, or until you revoke it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export, export_to = "types.gen.ts")]
pub enum Scope {
    Day,
    Standing,
}

/// One approved stock (`trd.UniverseEntry`, UNI-3): the bot may watch it when `canMonitor` and trade it when
/// `canTrade`, which needs `canMonitor`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct UniverseEntry {
    pub entry_id: Uuid,
    pub env: Env,
    pub bot_id: Uuid,
    pub bot_name: String,
    pub stock: Stock,
    pub scope: Scope,
    /// The New York trading date of a day's approval.
    #[ts(type = "string | null")]
    pub trading_date: Option<NaiveDate>,
    pub can_monitor: bool,
    pub can_trade: bool,
    pub approved_utc: DateTime<Utc>,
}

/// `GET /api/v1/env/{env}/universe?date=`: the environment's bots, and the approvals in force on `date` (today in New
/// York unless asked): the standing ones and that day's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct UniverseView {
    pub env: Env,
    #[ts(type = "string")]
    pub date: NaiveDate,
    /// The New York date today, by the database's clock: a day's approval can't be for a day before it.
    #[ts(type = "string")]
    pub today: NaiveDate,
    pub bots: Vec<BotRef>,
    pub entries: Vec<UniverseEntry>,
}

/// `POST /api/v1/env/{env}/universe`: approve a stock yourself, for one day (`date`, today or later) or standing.
#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "types.gen.ts")]
pub struct NewApproval {
    pub bot_id: Uuid,
    pub instrument_id: Uuid,
    pub scope: Scope,
    #[serde(default)]
    #[ts(optional, type = "string")]
    pub date: Option<NaiveDate>,
    pub can_monitor: bool,
    pub can_trade: bool,
}

/// `PUT /api/v1/env/{env}/universe/{entryId}`: the approval's two permissions (UNI-3).
#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "types.gen.ts")]
pub struct Permissions {
    pub can_monitor: bool,
    pub can_trade: bool,
}

/// A chart's bar size (Doc 4: `interval=5s`, `1m` or `1d`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "types.gen.ts")]
pub enum Interval {
    #[serde(rename = "5s")]
    FiveSeconds,
    #[serde(rename = "1m")]
    OneMinute,
    #[serde(rename = "1d")]
    OneDay,
}

/// One stored bar, with the 20- and 50-bar simple moving averages of the close up to it (null until there are that
/// many bars) and its change from the bar before. A daily bar starts at midnight UTC of its New York trading date.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct BarRow {
    pub start_utc: DateTime<Utc>,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub open: Decimal,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub high: Decimal,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub low: Decimal,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub close: Decimal,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub volume: Decimal,
    /// `LIVE`, `DELAYED` or `HISTORICAL`.
    pub label: String,
    #[ts(type = "string | null")]
    #[serde(with = "rust_decimal::serde::str_option")]
    pub sma20: Option<Decimal>,
    #[ts(type = "string | null")]
    #[serde(with = "rust_decimal::serde::str_option")]
    pub sma50: Option<Decimal>,
    /// The close less the bar before's close, and that as a percentage to 2 places; null for the first stored bar.
    #[ts(type = "string | null")]
    #[serde(with = "rust_decimal::serde::str_option")]
    pub change: Option<Decimal>,
    #[ts(type = "string | null")]
    #[serde(with = "rust_decimal::serde::str_option")]
    pub change_pct: Option<Decimal>,
}

/// `GET /api/v1/market/{symbol}/bars?interval=&from=&to=`: the newest stored bars in the window, oldest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct Bars {
    pub stock: Stock,
    pub interval: Interval,
    /// The New York dates asked for, both included; null for the latest bars.
    #[ts(type = "string | null")]
    pub from: Option<NaiveDate>,
    #[ts(type = "string | null")]
    pub to: Option<NaiveDate>,
    pub bars: Vec<BarRow>,
    /// The window has more bars than the chart shows: these are its newest.
    pub more: bool,
}

/// `GET /api/v1/market/{symbol}/quote`: the latest quote with its age, once there is market data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct Quote {
    pub stock: Stock,
    pub available: bool,
    /// Why there is no quote.
    pub reason: Option<String>,
    /// The newest price the market data session has sent for this symbol; none until it sends one.
    pub price: Option<LivePrice>,
}

/// A symbol's newest price from the market data session: the body of a `quote` WebSocket message and the quote
/// route's `price`. For the page to show, never to trade on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct LivePrice {
    pub symbol: String,
    #[ts(type = "string")]
    pub bid: Decimal,
    #[ts(type = "string")]
    pub ask: Decimal,
    /// The last trade's price, where the feed sends one.
    #[ts(type = "string | null")]
    pub last: Option<Decimal>,
    pub at_utc: DateTime<Utc>,
    /// `LIVE` or `DELAYED`, as the feed labelled it (`SIMULATED` in the tests' made-up days).
    pub label: String,
}

/// The body of a `bar` WebSocket message: a 1-minute bar of this symbol is complete, so its chart can ask again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct LiveBar {
    pub symbol: String,
    pub start_utc: DateTime<Utc>,
    pub label: String,
}

/// How serious an alert is (Doc 10, 10.9).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export, export_to = "types.gen.ts")]
pub enum AlertSeverity {
    Info,
    Warning,
    Critical,
}

/// A condition holds for a while and clears by itself; an event happened once and shows until you acknowledge it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export, export_to = "types.gen.ts")]
pub enum AlertKind {
    Condition,
    Event,
}

/// One alert on the dashboard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct AlertView {
    pub alert_id: Uuid,
    /// `gateway.paper`, `security.pin_locked`: its category, then what it is about.
    pub key: String,
    pub category: String,
    pub severity: AlertSeverity,
    pub kind: AlertKind,
    pub env: Option<Env>,
    pub message: String,
    pub raised_utc: DateTime<Utc>,
    /// When a condition stopped holding.
    pub cleared_utc: Option<DateTime<Utc>>,
    pub acknowledged_utc: Option<DateTime<Utc>>,
    /// Raised before the service last started, so whether it still holds isn't known.
    pub earlier: bool,
    /// It needs you: a condition that holds, or an event not yet acknowledged.
    pub active: bool,
}

/// `GET /api/v1/alerts` (Doc 4, 4.4): the alerts that need you, and the history, newest first. Both come from the
/// service's memory, so they still show while the database is down.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct AlertsView {
    pub active: Vec<AlertView>,
    pub recent: Vec<AlertView>,
}

/// One of the four secrets (Doc 10, 10.3), never with its value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct SecretView {
    /// `anthropic_api_key`, `telegram_bot_token`, `healthchecks_ping_url` or `alphavantage_api_key`.
    pub name: String,
    pub label: String,
    /// What it is for, and what happens without it.
    pub purpose: String,
    /// When it was stored; null when it isn't.
    pub set_utc: Option<DateTime<Utc>>,
    /// Whether the service can decrypt it now, under its own account (Doc 11, 11.12's check 1: still true after the
    /// service restarts and after Windows does); null when it isn't stored.
    pub readable: Option<bool>,
}

/// `GET /api/v1/secrets`: the three names and when each was stored, never the values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct SecretsView {
    pub secrets: Vec<SecretView>,
    /// False when the service has no secrets file to keep them in, so nothing can be stored.
    pub available: bool,
}

/// `PUT /api/v1/secrets/{name}`: the value, sent once and encrypted at once, with the PIN.
#[derive(Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "types.gen.ts")]
pub struct StoreSecret {
    pub value: String,
    #[serde(default)]
    #[ts(optional)]
    pub pin: Option<String>,
}

/// Never prints the value, even in a panic message or a log line.
impl std::fmt::Debug for StoreSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StoreSecret { value: ***, pin: *** }")
    }
}

/// `DELETE /api/v1/secrets/{name}`, with the PIN.
#[derive(Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "types.gen.ts")]
pub struct RemoveSecret {
    #[serde(default)]
    #[ts(optional)]
    pub pin: Option<String>,
}

impl std::fmt::Debug for RemoveSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RemoveSecret { pin: *** }")
    }
}

/// A halt's scope (`ops.TradingHalt.Scope`): every environment, which is the emergency stop, or one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export, export_to = "types.gen.ts")]
pub enum HaltScope {
    All,
    Virtual,
    Paper,
    Live,
}

/// Who halted: you on the dashboard, you on Telegram, or the service itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export, export_to = "types.gen.ts")]
pub enum HaltActor {
    User,
    Telegram,
    System,
}

/// One halt in force.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct HaltView {
    pub scope: HaltScope,
    pub actor: HaltActor,
    pub reason: String,
    pub since_utc: DateTime<Utc>,
}

/// Whether new entries are halted in one environment, and by which halt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct EnvHalt {
    pub env: Env,
    pub halted: bool,
    /// `all` when the emergency stop halts it, its own scope otherwise; null when it isn't halted.
    pub by: Option<HaltScope>,
}

/// `GET /api/v1/halts` (Doc 4, 4.3): the halts in force and what they mean for each environment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct HaltsView {
    /// The halts in force, in scope order; empty when nothing is halted.
    pub halts: Vec<HaltView>,
    pub environments: Vec<EnvHalt>,
    /// False while a halt waits to be saved because the database is away. It applies already.
    pub saved: bool,
}

/// `POST /api/v1/halts`: halts a scope. It never needs the PIN.
#[derive(Debug, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "types.gen.ts")]
pub struct HaltRequest {
    pub scope: HaltScope,
    /// Why, in your words; "Halted from the dashboard" when left out.
    #[serde(default)]
    #[ts(optional)]
    pub reason: Option<String>,
}

/// `POST /api/v1/halts/resume`: resumes a scope, with the PIN.
#[derive(Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "types.gen.ts")]
pub struct ResumeRequest {
    pub scope: HaltScope,
    #[serde(default)]
    #[ts(optional)]
    pub pin: Option<String>,
}

impl std::fmt::Debug for ResumeRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ResumeRequest {{ scope: {:?}, pin: *** }}", self.scope)
    }
}

/// The chat alerts go to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct TelegramChatView {
    /// `@username`, or the first name.
    pub name: String,
    pub connected_utc: DateTime<Utc>,
}

/// A connection waiting for your message: send `/start <code>` to the bot, or open the link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct PairingView {
    pub code: String,
    /// `https://t.me/<bot>?start=<code>`, which opens the bot with the code ready to send.
    pub link: String,
    pub expires_utc: DateTime<Utc>,
}

/// `GET /api/v1/telegram` (Doc 10, 10.9): the bot, the chat it talks to, and what is wrong, if anything.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct TelegramView {
    /// Whether the bot token is stored in Secrets.
    pub token_stored: bool,
    /// The bot's `@username`, once Telegram has answered for the token.
    pub bot: Option<String>,
    pub chat: Option<TelegramChatView>,
    pub pairing: Option<PairingView>,
    /// What stops Telegram from working now, in words: a refused token, another program polling.
    pub problem: Option<String>,
}

/// `POST /api/v1/telegram/connect` and `DELETE /api/v1/telegram`, with the PIN.
#[derive(Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "types.gen.ts")]
pub struct TelegramPin {
    #[serde(default)]
    #[ts(optional)]
    pub pin: Option<String>,
}

impl std::fmt::Debug for TelegramPin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TelegramPin { pin: *** }")
    }
}

/// `GET /api/v1/env/live/arming` (ENV-5; Doc 4, 4.3): whether Live may open positions. Every start of the service is
/// disarmed; arming lasts until `untilUtc`, the next 5:00 PM in New York, or the next restart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct ArmingView {
    pub armed: bool,
    /// Who armed it, while it is armed.
    pub by: Option<String>,
    pub since_utc: Option<DateTime<Utc>>,
    /// When it disarms by itself: the first 5:00 PM in New York after arming.
    pub until_utc: Option<DateTime<Utc>>,
    /// False while a disarm waits to be saved because the database is away. It applies already.
    pub saved: bool,
    /// The service's clock, for the page's countdown.
    pub now_utc: DateTime<Utc>,
}

/// `POST /api/v1/env/live/arm`: `ARM LIVE` typed out, and the PIN.
#[derive(Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "types.gen.ts")]
pub struct ArmRequest {
    /// Exactly `ARM LIVE`.
    pub confirm: String,
    #[serde(default)]
    #[ts(optional)]
    pub pin: Option<String>,
}

impl std::fmt::Debug for ArmRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ArmRequest {{ confirm: {:?}, pin: *** }}", self.confirm)
    }
}

/// One of the scanner's suggestions (UNI-4): a stock it found for one bot on one New York trading day, waiting for
/// your approval. Nothing is monitored or traded until you approve it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct Suggestion {
    pub suggestion_id: Uuid,
    pub env: Env,
    pub bot_id: Uuid,
    pub bot_name: String,
    #[ts(type = "string")]
    pub trading_date: NaiveDate,
    pub stock: Stock,
    /// The scan that ranked it best, such as `HOT_BY_VOLUME`.
    pub scan_code: String,
    /// Its place in the bot's list, 1 first.
    pub rank: i32,
    /// What the scanner measured: price, 20-day averages, the 14-day ATR, trading days to earnings and the scans.
    #[ts(type = "Record<string, unknown> | null")]
    pub metrics: Option<serde_json::Value>,
    /// Why it was suggested, in words.
    pub reason: String,
    /// `PENDING`, `APPROVED_DAY`, `APPROVED_STANDING`, `REJECTED` or `EXPIRED`.
    pub status: String,
    pub decided_utc: Option<DateTime<Utc>>,
    pub created_utc: DateTime<Utc>,
    /// Claude's verdict, where the environment lets it pick and it judged this suggestion.
    #[serde(default)]
    pub ai: Option<AiVerdict>,
}

/// Claude's verdict on a suggestion: a pick is approved for its day without you; a pass still waits for you.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct AiVerdict {
    /// `PICK` or `PASS`.
    pub verdict: String,
    /// Among the day's picks, 1 is the most wanted; none for a pass.
    pub rank: Option<i32>,
    pub reason: String,
    pub decided_utc: DateTime<Utc>,
}

/// One side of the picks report, Claude's picks or the stocks it passed on: how many, how many of those have their
/// day's bar yet, and how the measured ones moved from the open to the close of their day.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct PicksSide {
    pub count: u32,
    pub measured: u32,
    /// How many of the measured closed above their open.
    pub up: u32,
    /// The average move from open to close, in percent; none while nothing is measured.
    #[ts(type = "string | null")]
    #[serde(with = "rust_decimal::serde::str_option")]
    pub avg_move_pct: Option<Decimal>,
}

/// One stock Claude judged, in the picks report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct PickOutcome {
    pub symbol: String,
    /// `PICK` or `PASS`.
    pub verdict: String,
    pub rank: Option<i32>,
    /// The suggestion's status: a pick that isn't `APPROVED_DAY` wasn't approved (no room, or you had decided).
    pub status: String,
    /// Its day's move from open to close, in percent; none until the day's bar is kept.
    #[ts(type = "string | null")]
    #[serde(with = "rust_decimal::serde::str_option")]
    pub move_pct: Option<Decimal>,
}

/// One trading day of the picks report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct PicksDay {
    #[ts(type = "string")]
    pub date: NaiveDate,
    pub picked: PicksSide,
    pub passed: PicksSide,
    pub stocks: Vec<PickOutcome>,
}

/// `GET /api/v1/env/{env}/scanner/picks-report?days=`: Claude's picks beside the stocks it passed on, by how each
/// moved from the open to the close of its day. It measures the choice of stocks, not the trades: a pick the
/// strategies never entered still counts. `edgePct` is the picks' average less the passes'; none until both sides
/// have a measured stock.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct PicksReport {
    pub env: Env,
    #[ts(type = "string")]
    pub from: NaiveDate,
    #[ts(type = "string")]
    pub to: NaiveDate,
    pub picked: PicksSide,
    pub passed: PicksSide,
    #[ts(type = "string | null")]
    #[serde(with = "rust_decimal::serde::str_option")]
    pub edge_pct: Option<Decimal>,
    /// The days with a verdict, newest first.
    pub days: Vec<PicksDay>,
}

/// `GET /api/v1/env/{env}/scanner/suggestions?date=`: the day's list, each bot's best first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct SuggestionsView {
    pub env: Env,
    #[ts(type = "string")]
    pub date: NaiveDate,
    #[ts(type = "string")]
    pub today: NaiveDate,
    pub suggestions: Vec<Suggestion>,
    /// The stocks monitored that day across every environment, and the cap (UNI-5).
    pub universe_count: i32,
    pub universe_cap: i32,
}

/// `POST /api/v1/env/{env}/scanner/suggestions/{id}/approve`: for its own day or standing, with both permissions.
#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "types.gen.ts")]
pub struct SuggestionApproval {
    pub scope: Scope,
    pub can_monitor: bool,
    pub can_trade: bool,
}

/// When a release comes (`ref.EarningsEvent.Timing`): before the open, after the close, or not known.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "types.gen.ts")]
pub enum EarningsTiming {
    #[serde(rename = "BMO")]
    BeforeOpen,
    #[serde(rename = "AMC")]
    AfterClose,
    #[serde(rename = "UNKNOWN")]
    Unknown,
}

impl EarningsTiming {
    pub const fn db_name(self) -> &'static str {
        match self {
            EarningsTiming::BeforeOpen => "BMO",
            EarningsTiming::AfterClose => "AMC",
            EarningsTiming::Unknown => "UNKNOWN",
        }
    }

    pub fn from_db(s: &str) -> Option<EarningsTiming> {
        match s {
            "BMO" => Some(EarningsTiming::BeforeOpen),
            "AMC" => Some(EarningsTiming::AfterClose),
            "UNKNOWN" => Some(EarningsTiming::Unknown),
            _ => None,
        }
    }
}

/// One earnings date in force (Doc 8, 8.11): the feed's, or one you entered (`MANUAL`), which wins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct EarningsDate {
    pub stock: Stock,
    #[ts(type = "string")]
    pub date: NaiveDate,
    pub timing: EarningsTiming,
    /// `ALPHAVANTAGE` or `MANUAL`.
    pub source: String,
    pub retrieved_utc: DateTime<Utc>,
}

/// `GET /api/v1/earnings?from=&instrumentId=`: the dates in force from `from` (today in New York) on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct EarningsList {
    #[ts(type = "string")]
    pub from: NaiveDate,
    pub dates: Vec<EarningsDate>,
    /// When the feed last answered, and whether its newest fetch failed.
    pub last_fetch_utc: Option<DateTime<Utc>>,
    pub last_fetch_failed: bool,
}

/// `POST /api/v1/earnings`: a date you enter or correct, with its timing.
#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "types.gen.ts")]
pub struct NewEarnings {
    pub instrument_id: Uuid,
    #[ts(type = "string")]
    pub date: NaiveDate,
    pub timing: EarningsTiming,
}

/// A split or a dividend (Doc 9, 9.7), entered by hand.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "UPPERCASE")]
#[ts(export, export_to = "types.gen.ts")]
pub enum ActionKind {
    Split,
    Dividend,
}

impl ActionKind {
    pub const fn db_name(self) -> &'static str {
        match self {
            ActionKind::Split => "SPLIT",
            ActionKind::Dividend => "DIVIDEND",
        }
    }

    pub fn from_db(s: &str) -> Option<ActionKind> {
        match s {
            "SPLIT" => Some(ActionKind::Split),
            "DIVIDEND" => Some(ActionKind::Dividend),
            _ => None,
        }
    }
}

/// `trd.CorporateAction`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct CorporateAction {
    pub action_id: Uuid,
    pub stock: Stock,
    pub kind: ActionKind,
    #[ts(type = "string")]
    pub ex_date: NaiveDate,
    #[ts(type = "string | null")]
    pub pay_date: Option<NaiveDate>,
    /// New shares for each old one, for a split: 4 for a 4-for-1, 0.1 for a 1-for-10.
    #[ts(type = "string | null")]
    #[serde(with = "rust_decimal::serde::str_option")]
    pub split_ratio: Option<Decimal>,
    #[ts(type = "string | null")]
    #[serde(with = "rust_decimal::serde::str_option")]
    pub cash_per_share: Option<Decimal>,
    pub currency: Option<String>,
    pub source: String,
    pub recorded_utc: DateTime<Utc>,
}

/// `POST /api/v1/corporate-actions`: a split needs its ratio, a dividend its cash per share, currency and pay date.
#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "types.gen.ts")]
pub struct NewCorporateAction {
    pub instrument_id: Uuid,
    pub kind: ActionKind,
    #[ts(type = "string")]
    pub ex_date: NaiveDate,
    #[serde(default)]
    #[ts(optional, type = "string")]
    pub pay_date: Option<NaiveDate>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    #[ts(optional, type = "string")]
    pub split_ratio: Option<Decimal>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    #[ts(optional, type = "string")]
    pub cash_per_share: Option<Decimal>,
    #[serde(default)]
    #[ts(optional)]
    pub currency: Option<String>,
}

/// The scanner's filters for one environment (`$.scanner` in its settings), and the universe cap that all three share
/// (`$.universe.cap` in the GLOBAL settings, UNI-5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "types.gen.ts")]
pub struct ScannerSettings {
    pub scan_codes: Vec<String>,
    pub location: String,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub min_price_usd: Decimal,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub max_price_usd: Decimal,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub min_avg_dollar_volume_usd: Decimal,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub min_atr_pct: Decimal,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub max_atr_pct: Decimal,
    pub skip_earnings_within_days: u32,
    pub max_suggestions: u32,
    pub universe_cap: i32,
    /// Claude picks the day's stocks from the suggestions and they are approved for the day without you.
    #[serde(default)]
    pub ai_picks: bool,
    /// The most stocks Claude may pick a day.
    #[serde(default = "default_ai_max_picks")]
    pub ai_max_picks: u32,
    /// Your PIN: needed to turn `aiPicks` on in Paper or Live. Never sent back.
    #[serde(default, skip_serializing)]
    #[ts(optional)]
    pub pin: Option<String>,
}

fn default_ai_max_picks() -> u32 {
    marketdata::scanner::DEFAULT_AI_MAX_PICKS
}

/// A bot a promotion can start from, with its account (Doc 12, 12.9).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct PromotionBot {
    pub bot_id: Uuid,
    pub name: String,
    pub status: String,
    pub account_id: Uuid,
    pub account_name: String,
}

/// An account a promoted bot can go to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct PromotionTarget {
    pub account_id: Uuid,
    pub name: String,
}

/// One item of the gate check: `C1` to `C6` for both steps, `V1` for Virtual to Paper, `L1` to `L11` for Paper to
/// Live, and `F1`, `F2`, which are shown only and never block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct GateItem {
    pub id: String,
    /// Whether the item must pass. An item that isn't hard is a figure to look at.
    pub hard: bool,
    pub passed: bool,
    /// The figures behind it, in words.
    pub detail: String,
}

/// `GET /api/v1/promotions/check`: the verdict for promoting a bot one step. Also the body of a refused promotion
/// (409), with every reason at once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct PromotionCheck {
    pub from: Env,
    pub to: Env,
    /// The bot the verdict is about; none when there is none to promote, or several and none was chosen.
    pub bot: Option<PromotionBot>,
    /// Every bot of the environment the promotion starts from.
    pub bots: Vec<PromotionBot>,
    /// The active accounts the bot can go to.
    pub targets: Vec<PromotionTarget>,
    /// True only when every hard item passed and nothing else is in the way.
    pub allowed: bool,
    /// What is in the way besides the gate's items, such as no account to promote into.
    pub problems: Vec<String>,
    pub items: Vec<GateItem>,
    /// Trips and sessions count from here (Doc 12, 12.9).
    pub counted_from_utc: Option<DateTime<Utc>>,
    pub checked_utc: DateTime<Utc>,
}

/// `POST /api/v1/promotions`: promote the bot one step. The PIN is always needed.
#[derive(Debug, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "types.gen.ts")]
pub struct PromotionRequest {
    /// `virtual` or `paper`.
    pub from: String,
    #[serde(default)]
    #[ts(optional)]
    pub bot_id: Option<Uuid>,
    #[serde(default)]
    #[ts(optional)]
    pub to_account_id: Option<Uuid>,
    /// The new bot's name; the old name with the new environment after it when left out.
    #[serde(default)]
    #[ts(optional)]
    pub bot_name: Option<String>,
    #[serde(default)]
    #[ts(optional)]
    pub note: Option<String>,
    #[serde(default)]
    #[ts(optional)]
    pub pin: Option<String>,
}

/// What a promotion made (201).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct PromotionDone {
    pub promotion_id: Uuid,
    pub bot_id: Uuid,
    pub bot_name: String,
    pub from: Env,
    pub to: Env,
    pub to_account_id: Uuid,
    /// How many strategy assignments and universe entries the new bot was given.
    pub assignments: i32,
    pub universe_entries: i32,
}

/// One stock of a backtest: its symbol, the strategy's code (`ORB`, `VWAP_RECLAIM`…) and the parameters that differ
/// from the strategy's defaults.
#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "types.gen.ts")]
pub struct BacktestStockRequest {
    pub symbol: String,
    pub strategy: String,
    #[serde(default)]
    #[ts(optional, type = "Record<string, string>")]
    pub params: std::collections::BTreeMap<String, Decimal>,
}

/// `POST /api/v1/backtests`: run the stored 1-minute bars of `from` to `to` (dates, both included) through the
/// engine with AI off (BT-1 to BT-3).
#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "types.gen.ts")]
pub struct BacktestRequest {
    #[ts(type = "string")]
    pub from: NaiveDate,
    #[ts(type = "string")]
    pub to: NaiveDate,
    #[ts(type = "string")]
    pub starting_capital_cad: Decimal,
    /// One USD.CAD rate for every session: no rate history is stored.
    #[ts(type = "string")]
    pub usd_cad: Decimal,
    /// Half the bid-ask spread of the made-up quotes, in USD; 0.01 when left out.
    #[serde(default)]
    #[ts(optional, type = "string")]
    pub half_spread: Option<Decimal>,
    pub stocks: Vec<BacktestStockRequest>,
}

/// What a backtest had to work with for one stock.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct BacktestStock {
    pub symbol: String,
    pub strategy: String,
    pub strategy_version: u32,
    /// 1-minute bars in the sessions run.
    pub bars: u32,
    /// Daily bars before the first session, of the 60 the strategies look back on.
    pub daily_bars: u32,
    /// Sessions with no 1-minute bar at all: the stock could not trade on them.
    #[ts(type = "string[]")]
    pub missing_sessions: Vec<NaiveDate>,
}

/// The account after one session of a backtest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct BacktestDay {
    #[ts(type = "string")]
    pub date: NaiveDate,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub equity_cad: Decimal,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub trading_pnl_cad: Decimal,
    pub open_positions: u32,
}

/// One side of the comparison: the figures of its closed trades, and the sessions they closed in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct BacktestSide {
    pub stats: Stats,
    #[ts(type = "string | null")]
    pub first: Option<NaiveDate>,
    #[ts(type = "string | null")]
    pub last: Option<NaiveDate>,
}

/// BT-4: one strategy version's results in this backtest, and in the Virtual and Paper journals (every closed trade
/// of that version there, whatever its dates).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct BacktestComparison {
    pub strategy: String,
    pub version: u32,
    pub backtest: BacktestSide,
    #[serde(rename = "virtual")]
    pub virtual_env: BacktestSide,
    pub paper: BacktestSide,
}

/// A backtest's result. Nothing is stored: the same request over the same stored bars gives the same result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct BacktestResult {
    #[ts(type = "string")]
    pub from: NaiveDate,
    #[ts(type = "string")]
    pub to: NaiveDate,
    pub sessions: u32,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub starting_capital_cad: Decimal,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub ending_equity_cad: Decimal,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub usd_cad: Decimal,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub half_spread: Decimal,
    pub stocks: Vec<BacktestStock>,
    /// The closed trades, in the journal's order and shape.
    pub trades: Vec<TradeRow>,
    /// Trades still open after the last session: they are in the ending equity at the last close, not in `trades`.
    pub open_trades: u32,
    pub stats: Stats,
    pub days: Vec<BacktestDay>,
    pub comparison: Vec<BacktestComparison>,
    /// What to keep in mind reading the result: AI off, the made-up quotes, survivorship, missing data.
    pub notes: Vec<String>,
    /// What the engine alerted on during the run, the first 50.
    pub alerts: Vec<String>,
}

/// One parameter of a strategy, with the range a value must be in and on whose steps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct StrategyParam {
    pub name: String,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub min: Decimal,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub max: Decimal,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub step: Decimal,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub default: Decimal,
    /// 0 is allowed too, and turns the feature off.
    pub zero_means_off: bool,
}

/// One strategy a backtest can run: this build's version of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct StrategyChoice {
    pub code: String,
    pub version: u32,
    /// `INTRADAY` or `MULTIDAY`.
    pub horizon: String,
    pub description: String,
    pub params: Vec<StrategyParam>,
}

/// `GET /api/v1/backtests/strategies`: the strategies that trade, and the most a backtest runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct BacktestChoices {
    pub strategies: Vec<StrategyChoice>,
    pub max_stocks: u32,
    pub max_sessions: u32,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub default_half_spread: Decimal,
}

/// A set of measurements in short: how many, the middle one, the smallest and the largest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct SpreadView {
    pub count: u32,
    /// The middle value; for an even count, the mean of the two middle values.
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub median: Decimal,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub min: Decimal,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub max: Decimal,
}

/// The orders the shadow simulator predicted a fill for by one rule (Doc 9, 9.4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct CalibrationBasis {
    /// `Marketable`, `PriceCame`, `TradeThrough`, `Queue` or `Stop`.
    pub basis: String,
    pub predicted: u32,
    /// Of those, the ones IBKR filled too.
    pub both: u32,
    pub late_ms: Option<SpreadView>,
    pub worse_per_share: Option<SpreadView>,
}

/// The week's orders predicted by one simulator version.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct CalibrationVersion {
    pub version: String,
    /// The version in force now.
    pub current: bool,
    pub orders: u32,
    pub both: u32,
    pub sim_only: u32,
    pub broker_only: u32,
    pub neither: u32,
    /// Over the orders both filled: IBKR's first fill minus the predicted one, in milliseconds.
    pub late_ms: Option<SpreadView>,
    /// Over the orders both filled: how much worse a share IBKR's price was; negative is better.
    pub worse_per_share: Option<SpreadView>,
    /// That, times the shares IBKR filled, added up.
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub worse_usd: Decimal,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub predicted_shares: Decimal,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub actual_shares: Decimal,
    pub by_basis: Vec<CalibrationBasis>,
}

/// What the week's measurements say about one simulator setting. Nothing here changes the setting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct CalibrationTuning {
    /// `arrival_ms` or `stop_ms`.
    pub setting: String,
    pub now_ms: i32,
    /// For `arrival_ms`, the times from sending an order to IBKR's acknowledgement; for `stop_ms`, what the stops'
    /// fills were late by.
    pub measured: Option<SpreadView>,
    /// `null` with fewer than `needed` measurements.
    pub suggested_ms: Option<i32>,
    pub needed: u32,
}

/// `GET /api/v1/env/{env}/calibration?to=`: the shadow simulator's predictions next to IBKR's fills for the seven
/// New York days from `from` to `to` (Doc 9, 9.10).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct CalibrationView {
    pub env: Env,
    #[ts(type = "string")]
    pub from: NaiveDate,
    #[ts(type = "string")]
    pub to: NaiveDate,
    #[ts(type = "string")]
    pub today: NaiveDate,
    /// The simulator version in force now.
    pub sim_model_version: String,
    /// The version in force first.
    pub versions: Vec<CalibrationVersion>,
    pub arrival: CalibrationTuning,
    pub stop: CalibrationTuning,
}

// ---- The reconciliation screen (Doc 5, 5.3; Doc 8, 8.8) -------------------------------------------------------------

/// The account a reconciliation screen is about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct ReconAccount {
    pub account_id: Uuid,
    pub name: String,
    /// IBKR's code for it.
    pub broker_code: Option<String>,
}

/// One check of the account against IBKR (`trd.ReconciliationRun`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct ReconCheck {
    pub run_id: Uuid,
    /// `STARTUP`, `RECONNECT`, `PERIODIC`, `EOD`, `RESUME` or `MANUAL`.
    pub trigger: String,
    pub started_utc: DateTime<Utc>,
    pub finished_utc: Option<DateTime<Utc>>,
    /// `OK`, `MISMATCH` or `FAILED`.
    pub result: Option<String>,
    pub diff_count: i32,
}

/// A difference nobody has resolved yet (`trd.ReconciliationDiff`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct ReconDifference {
    pub diff_id: Uuid,
    pub run_id: Uuid,
    pub trigger: String,
    pub found_utc: DateTime<Utc>,
    /// `POSITION`, `CASH`, `OPEN_ORDER`, `EXECUTION` or `PROTECTION`.
    pub kind: String,
    pub symbol: Option<String>,
    /// What the books say.
    pub expected: String,
    /// What IBKR says.
    pub actual: String,
}

/// Shares you hold yourself in the bot's account (`trd.ManualHolding`): the bot leaves them alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct ReconHolding {
    pub symbol: String,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub qty: Decimal,
    pub marked_by: String,
    pub note: Option<String>,
    pub marked_utc: DateTime<Utc>,
}

/// `GET /api/v1/env/{env}/reconciliation`, and the answer of each of its actions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct ReconciliationView {
    pub env: Env,
    /// `null` while the environment has no account.
    pub account: Option<ReconAccount>,
    /// Whether the environment's trading day is running: without it nothing can be checked against IBKR.
    pub running: bool,
    /// Whether the bot waits for you because a check found a difference.
    pub mismatch: bool,
    /// Whether the bot waits for you because a check found a position or a fill no order of its own explains.
    pub unexpected: bool,
    /// The stocks whose entries wait because IBKR holds an order of yours for them.
    pub blocked_by_your_orders: Vec<String>,
    /// The open differences, oldest first.
    pub differences: Vec<ReconDifference>,
    pub holdings: Vec<ReconHolding>,
    /// The last 20 checks, newest first.
    pub checks: Vec<ReconCheck>,
}

/// The cash plan's Settings amount for Paper or Live (Doc 8, 8.10): the USD the account should hold before the
/// open. 0 is off.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct CashPlanView {
    pub env: Env,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub usd_amount: Decimal,
}

/// `PUT /api/v1/env/{env}/cash-plan`.
#[derive(Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "types.gen.ts")]
pub struct CashPlanRequest {
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub usd_amount: Decimal,
    #[serde(default)]
    #[ts(optional)]
    pub pin: Option<String>,
}

/// IBKR's two price plans for US stocks (Doc 9, 9.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "UPPERCASE")]
#[ts(export, export_to = "types.gen.ts")]
pub enum PricePlan {
    Fixed,
    Tiered,
}

/// `GET /api/v1/simulator`, and the answer of its `PUT`: the simulator's settings in force (Doc 9, 9.10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct SimulatorView {
    /// `sim-2` for the built-in defaults, `sim-1` for the same on the Fixed plan, else `sim-` and eight hex digits.
    pub version: String,
    pub is_default: bool,
    #[ts(type = "number")]
    pub arrival_ms: i64,
    #[ts(type = "number")]
    pub stop_ms: i64,
    pub impact_ticks: u32,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub queue_fraction: Decimal,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub sec_rate: Decimal,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub taf_per_share: Decimal,
    /// `null`: no cap a trade.
    #[ts(type = "string | null")]
    #[serde(with = "rust_decimal::serde::str_option")]
    pub taf_max: Option<Decimal>,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub cat_per_share: Decimal,
    /// What Virtual's commissions and every environment's cost check count on.
    pub plan: PricePlan,
}

/// `PUT /api/v1/simulator`.
#[derive(Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "types.gen.ts")]
pub struct SimulatorRequest {
    #[ts(type = "number")]
    pub arrival_ms: i64,
    #[ts(type = "number")]
    pub stop_ms: i64,
    pub impact_ticks: u32,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub queue_fraction: Decimal,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub sec_rate: Decimal,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub taf_per_share: Decimal,
    #[ts(type = "string | null")]
    #[serde(with = "rust_decimal::serde::str_option")]
    pub taf_max: Option<Decimal>,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub cat_per_share: Decimal,
    pub plan: PricePlan,
    #[serde(default)]
    #[ts(optional)]
    pub pin: Option<String>,
}

/// `GET /api/v1/env/{env}/holds`, and the answer of `.../holds/clear`: the holds raised now that only you can clear
/// and that have no screen of their own (Doc 5, 5.3). A reconciliation's are on its screen, a halt is on the halt
/// bar, and a disarmed Live is armed on the Live page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "types.gen.ts")]
pub struct HoldsView {
    pub env: Env,
    /// Whether the environment's trading day is running: a hold is cleared in it, so none can be while it isn't.
    pub running: bool,
    /// By their codes: `DRAWDOWN`, `STOP_UNCONFIRMED` or `ACTOR_FAULT`.
    pub holds: Vec<String>,
}

/// `POST /api/v1/env/{env}/holds/clear`: you looked into the hold, and the bot may run again.
#[derive(Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "types.gen.ts")]
pub struct ClearHoldRequest {
    #[serde(default)]
    #[ts(optional)]
    pub pin: Option<String>,
    /// The hold's code, as [`HoldsView::holds`] gives it.
    pub hold: String,
}

/// The body of an action that takes the PIN and nothing else: `.../reconciliation/cash` and `.../resume`.
#[derive(Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "types.gen.ts")]
pub struct ReconPinRequest {
    #[serde(default)]
    #[ts(optional)]
    pub pin: Option<String>,
}

/// `POST .../reconciliation/differences/{id}/resolve`.
#[derive(Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "types.gen.ts")]
pub struct ResolveDifferenceRequest {
    #[serde(default)]
    #[ts(optional)]
    pub pin: Option<String>,
    /// What you found and did about it, kept with the difference.
    pub note: String,
}

/// `POST .../reconciliation/holdings`: `qty` shares of `symbol` are yours; zero says none any more.
#[derive(Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "types.gen.ts")]
pub struct MarkHoldingRequest {
    #[serde(default)]
    #[ts(optional)]
    pub pin: Option<String>,
    pub symbol: String,
    #[ts(type = "string")]
    #[serde(with = "rust_decimal::serde::str")]
    pub qty: Decimal,
    #[serde(default)]
    #[ts(optional)]
    pub note: Option<String>,
}

/// `POST .../reconciliation/order-block/clear`: the order of yours is gone, so the stock's entries may start again.
#[derive(Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "types.gen.ts")]
pub struct ClearOrderBlockRequest {
    #[serde(default)]
    #[ts(optional)]
    pub pin: Option<String>,
    pub symbol: String,
}
