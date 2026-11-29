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
