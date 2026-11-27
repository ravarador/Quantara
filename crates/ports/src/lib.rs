//! The traits the adapters implement (Doc 2; Doc 14, 14.2): where orders go, where prices come from, and where
//! AI answers come from. Separate from `domain` because the price feed hands back a Tokio channel, which the pure
//! crates must not reach (Doc 14, 14.3).
//!
//! Each trait has a production adapter and a test stand-in: the simulator and IBKR for orders, IBKR and a
//! scripted feed for prices, Claude and wiremock for the AI (Doc 13, 13.5).

use domain::{Env, EnvKind, IntentId, MarketEvent, OrderIntent, Symbol};
use std::fmt;
use std::future::Future;
use tokio::sync::mpsc;

/// The broker, or the simulator, accepted an order for sending.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmitAck {
    pub env: Env,
    pub intent: IntentId,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdapterError {
    /// Refused, with the broker's code and message (Doc 8, 8.9).
    Rejected { code: i32, message: String },
    /// Not connected, or connected to an account other than the one expected (Doc 2's runtime check).
    Unavailable(String),
}

impl fmt::Display for AdapterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AdapterError::Rejected { code, message } => {
                write!(f, "rejected with code {code}: {message}")
            }
            AdapterError::Unavailable(why) => write!(f, "unavailable: {why}"),
        }
    }
}

impl std::error::Error for AdapterError {}

/// Where an account's orders go. The simulator implements it for `Virtual` only, and the IBKR adapter for
/// `E: BrokerEnv` only, so an account actor for one environment can't hold the adapter of another
/// (Doc 2, ENV-1 to ENV-3; the compile-fail tests in `execution`).
pub trait ExecutionAdapter<E: EnvKind>: Send + Sync + 'static {
    fn submit(
        &self,
        intent: &OrderIntent<E>,
    ) -> impl Future<Output = Result<SubmitAck, AdapterError>> + Send;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedError(pub String);

impl fmt::Display for FeedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "price feed: {}", self.0)
    }
}

impl std::error::Error for FeedError {}

/// Where prices come from: IBKR in production, a scripted feed in the tests.
pub trait MarketDataFeed: Send + Sync + 'static {
    fn subscribe(
        &self,
        symbol: &Symbol,
    ) -> impl Future<Output = Result<mpsc::Receiver<MarketEvent>, FeedError>> + Send;
    fn unsubscribe(&self, symbol: &Symbol) -> impl Future<Output = ()> + Send;
}

/// One question to the AI (Doc 6).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct AiRequest {
    pub purpose: &'static str,
    pub system: String,
    pub user_json: serde_json::Value,
    pub schema: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AiResponse {
    pub model: String,
    pub stop_reason: String,
    pub json: Option<serde_json::Value>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AiError {
    Http(u16),
    Timeout,
    Refusal,
    InvalidJson(String),
    BudgetExceeded,
}

impl fmt::Display for AiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AiError::Http(status) => write!(f, "the AI answered with HTTP {status}"),
            AiError::Timeout => f.write_str("the AI didn't answer in time"),
            AiError::Refusal => f.write_str("the AI declined to answer"),
            AiError::InvalidJson(why) => write!(f, "the AI's answer isn't valid: {why}"),
            AiError::BudgetExceeded => f.write_str("the AI budget for the day is spent"),
        }
    }
}

impl std::error::Error for AiError {}

/// Where AI answers come from: Claude in production, wiremock in the tests (Doc 6).
pub trait AiProvider: Send + Sync + 'static {
    fn evaluate(
        &self,
        request: &AiRequest,
    ) -> impl Future<Output = Result<AiResponse, AiError>> + Send;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_say_what_happened() {
        let r = AdapterError::Rejected {
            code: 201,
            message: "Order rejected".into(),
        };
        assert_eq!(r.to_string(), "rejected with code 201: Order rejected");
        assert_eq!(
            AdapterError::Unavailable("no Gateway".into()).to_string(),
            "unavailable: no Gateway"
        );
        assert_eq!(
            FeedError("unknown symbol".into()).to_string(),
            "price feed: unknown symbol"
        );
        assert_eq!(
            AiError::Http(529).to_string(),
            "the AI answered with HTTP 529"
        );
        assert_eq!(
            AiError::BudgetExceeded.to_string(),
            "the AI budget for the day is spent"
        );
    }

    #[test]
    fn a_request_serializes_with_its_schema() {
        let r = AiRequest {
            purpose: "morning",
            system: "s".into(),
            user_json: serde_json::json!({"a": 1}),
            schema: serde_json::json!({"type": "object"}),
        };
        let v = serde_json::to_value(&r).unwrap();
        assert_eq!(v["purpose"], "morning");
        assert_eq!(v["schema"]["type"], "object");
    }
}
