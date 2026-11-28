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
