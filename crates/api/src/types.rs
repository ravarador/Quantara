//! What travels between the dashboard and the API (Doc 4, 4.1): camelCase names, decimals as strings, times as ISO
//! 8601 UTC, ids as UUID strings. `cargo test -p api` writes these types to `ui/src/api/types.gen.ts` (Doc 14, 14.6),
//! and check.ps1 fails when that file differs from the one committed.

use chrono::{DateTime, Utc};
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
