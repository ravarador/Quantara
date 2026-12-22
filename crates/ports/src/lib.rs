//! The traits the adapters implement (Doc 2; Doc 14, 14.2): where orders go, where prices come from, and where
//! AI answers come from. Separate from `domain` because the price feed hands back a Tokio channel, which the pure
//! crates must not reach (Doc 14, 14.3).
//!
//! Each trait has a production adapter and a test stand-in: the simulator and IBKR for orders, IBKR and a
//! scripted feed for prices, Claude and wiremock for the AI (Doc 13, 13.5).

use domain::{Env, EnvKind, IntentId, MarketEvent, OrderIntent, Symbol};
use rust_decimal::Decimal;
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

/// One fill, as the broker reports it. `exec_id` is unique per environment (Doc 3), so a fill reported twice, for
/// example again after a reconnect, is recognised and applied once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Execution {
    pub exec_id: String,
    /// Our intent id, which the order carried in `orderRef` (Doc 8).
    pub intent: IntentId,
    pub qty: Decimal,
    pub price: Decimal,
}

/// What the broker says about one of our orders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrokerStatus {
    Working,
    Filled,
    Cancelled,
    /// A status the adapter can't read: counted as live (Stage 4, finding 7).
    Unknown,
}

/// An order the broker knows, open or completed, found by our intent id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokerOrder {
    pub intent: IntentId,
    pub status: BrokerStatus,
}

/// What the broker charged for one fill, which it reports a moment after the fill itself, by execution id
/// (Doc 8, 8.7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commission {
    pub exec_id: String,
    pub amount: Decimal,
    pub currency: String,
    /// The broker's own realized profit or loss for the fill, kept for comparison with ours.
    pub realized_pnl: Option<Decimal>,
}

/// What an adapter reports to its account actor after sending, on the actor's broker-event inbox (Doc 2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrokerEvent {
    Fill(Execution),
    /// The commission for a fill already reported: never before its fill, and once per execution id.
    Commission(Commission),
    Status {
        intent: IntentId,
        status: BrokerStatus,
    },
}

/// Where an account's orders go. The simulator implements it for `Virtual` only, and the IBKR adapter for
/// `E: BrokerEnv` only, so an account actor for one environment can't hold the adapter of another
/// (Doc 2, ENV-1 to ENV-3; the compile-fail tests in `execution`).
///
/// Fills and status changes arrive as [`BrokerEvent`]s on the channel the adapter was built with. After a restart
/// the actor asks [`orders`](ExecutionAdapter::orders) and [`executions`](ExecutionAdapter::executions) what
/// happened while it was down.
pub trait ExecutionAdapter<E: EnvKind>: Send + Sync + 'static {
    fn submit(
        &self,
        intent: &OrderIntent<E>,
    ) -> impl Future<Output = Result<SubmitAck, AdapterError>> + Send;

    /// Asks for an order to be cancelled. Done only when a `Cancelled` status comes back.
    fn cancel(&self, intent: IntentId) -> impl Future<Output = Result<(), AdapterError>> + Send;

    /// Every order the broker knows for this account, open and completed (Doc 8).
    fn orders(&self) -> impl Future<Output = Result<Vec<BrokerOrder>, AdapterError>> + Send;

    /// Every fill of the trading day, again, as IBKR's execution request returns them (Doc 8).
    fn executions(&self) -> impl Future<Output = Result<Vec<Execution>, AdapterError>> + Send;
}

/// A broker that takes an entry with its take-profit and stop as one bracket and changes a working order in place
/// (Doc 8, 8.6). IBKR does; the simulator's adapter takes single orders only, and the desk links them itself.
pub trait BracketAdapter<E: EnvKind>: ExecutionAdapter<E> {
    /// The three legs together: the broker acts on none of them before it has all three.
    fn submit_bracket(
        &self,
        entry: &OrderIntent<E>,
        target: &OrderIntent<E>,
        stop: &OrderIntent<E>,
    ) -> impl Future<Output = Result<[SubmitAck; 3], AdapterError>> + Send;

    /// Moves a working stop up. A lower stop is refused.
    fn raise_stop(
        &self,
        intent: IntentId,
        new_stop: Decimal,
    ) -> impl Future<Output = Result<(), AdapterError>> + Send;

    /// Moves a working take-profit to another limit price.
    fn reprice_target(
        &self,
        intent: IntentId,
        new_limit: Decimal,
    ) -> impl Future<Output = Result<(), AdapterError>> + Send;

    /// Makes a working stop or take-profit smaller. A larger size is refused.
    fn resize(
        &self,
        intent: IntentId,
        new_qty: Decimal,
    ) -> impl Future<Output = Result<(), AdapterError>> + Send;
}

impl<E: EnvKind, A: BracketAdapter<E>> BracketAdapter<E> for std::sync::Arc<A> {
    fn submit_bracket(
        &self,
        entry: &OrderIntent<E>,
        target: &OrderIntent<E>,
        stop: &OrderIntent<E>,
    ) -> impl Future<Output = Result<[SubmitAck; 3], AdapterError>> + Send {
        (**self).submit_bracket(entry, target, stop)
    }

    fn raise_stop(
        &self,
        intent: IntentId,
        new_stop: Decimal,
    ) -> impl Future<Output = Result<(), AdapterError>> + Send {
        (**self).raise_stop(intent, new_stop)
    }

    fn reprice_target(
        &self,
        intent: IntentId,
        new_limit: Decimal,
    ) -> impl Future<Output = Result<(), AdapterError>> + Send {
        (**self).reprice_target(intent, new_limit)
    }

    fn resize(
        &self,
        intent: IntentId,
        new_qty: Decimal,
    ) -> impl Future<Output = Result<(), AdapterError>> + Send {
        (**self).resize(intent, new_qty)
    }
}

/// A shared adapter is still an adapter for the same environment only: the simulator's is shared by its account
/// actor and the market data hub that feeds it.
impl<E: EnvKind, A: ExecutionAdapter<E>> ExecutionAdapter<E> for std::sync::Arc<A> {
    fn submit(
        &self,
        intent: &OrderIntent<E>,
    ) -> impl Future<Output = Result<SubmitAck, AdapterError>> + Send {
        (**self).submit(intent)
    }

    fn cancel(&self, intent: IntentId) -> impl Future<Output = Result<(), AdapterError>> + Send {
        (**self).cancel(intent)
    }

    fn orders(&self) -> impl Future<Output = Result<Vec<BrokerOrder>, AdapterError>> + Send {
        (**self).orders()
    }

    fn executions(&self) -> impl Future<Output = Result<Vec<Execution>, AdapterError>> + Send {
        (**self).executions()
    }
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

/// Where the backfill's history comes from (Doc 8, 8.4 and 8.5): IBKR's 1-minute TRADES bars in production, scripted
/// bars in the tests. Bars come labelled [`domain::PriceLabel::Historical`], so they are never taken for live prices.
pub trait HistorySource: Send + Sync + 'static {
    /// The 1-minute bars, regular hours only, that start in `[from, to)`, oldest first.
    fn minute_bars(
        &self,
        symbol: &Symbol,
        from: chrono::DateTime<chrono::Utc>,
        to: chrono::DateTime<chrono::Utc>,
    ) -> impl Future<Output = Result<Vec<domain::Bar>, FeedError>> + Send;
}

impl<H: HistorySource> HistorySource for std::sync::Arc<H> {
    fn minute_bars(
        &self,
        symbol: &Symbol,
        from: chrono::DateTime<chrono::Utc>,
        to: chrono::DateTime<chrono::Utc>,
    ) -> impl Future<Output = Result<Vec<domain::Bar>, FeedError>> + Send {
        (**self).minute_bars(symbol, from, to)
    }
}

/// One session's daily bar, as IBKR's history gives it: the scanner's ATR and average volume (Doc 8, 8.5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DailyBar {
    /// The exchange's trading date.
    pub date: chrono::NaiveDate,
    pub open: Decimal,
    pub high: Decimal,
    pub low: Decimal,
    pub close: Decimal,
    /// Shares.
    pub volume: Decimal,
}

impl DailyBar {
    /// Whether the prices fit together: a positive low, open and close between the low and the high, no negative
    /// volume.
    pub fn is_consistent(&self) -> bool {
        self.low > Decimal::ZERO
            && self.low <= self.open.min(self.close)
            && self.high >= self.open.max(self.close)
            && self.volume >= Decimal::ZERO
    }
}

/// Daily bars before 9:00, for the scanner and the ATR (Doc 8, 8.5): IBKR's in production, scripted in the tests.
pub trait DailyHistory: Send + Sync + 'static {
    /// The last `sessions` complete daily TRADES bars, regular hours only, oldest first. Today's unfinished session
    /// is never one of them.
    fn daily_bars(
        &self,
        symbol: &Symbol,
        sessions: u32,
    ) -> impl Future<Output = Result<Vec<DailyBar>, FeedError>> + Send;
}

impl<H: DailyHistory> DailyHistory for std::sync::Arc<H> {
    fn daily_bars(
        &self,
        symbol: &Symbol,
        sessions: u32,
    ) -> impl Future<Output = Result<Vec<DailyBar>, FeedError>> + Send {
        (**self).daily_bars(symbol, sessions)
    }
}

/// One market scan to run (Doc 2: the scanner runs IBKR's scanners before 9:00). US stocks only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanRequest {
    /// IBKR's scan code, such as `HOT_BY_VOLUME` or `TOP_PERC_GAIN`.
    pub scan_code: String,
    /// IBKR's location code: `STK.US.MAJOR` is NYSE, Nasdaq and the other major US exchanges.
    pub location: String,
    /// At most this many rows; IBKR gives 50 at most.
    pub rows: u32,
    /// IBKR leaves out stocks priced below this, in USD.
    pub above_price: Option<Decimal>,
    /// And above this.
    pub below_price: Option<Decimal>,
    /// And those that traded fewer shares than this today.
    pub above_volume: Option<u64>,
    /// And those that trade fewer US dollars a day than this, by IBKR's own average.
    pub above_usd_volume: Option<u64>,
    /// And more than this.
    pub below_usd_volume: Option<u64>,
}

/// One row a scan gave back: where the stock ranked, and its listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanHit {
    pub scan_code: String,
    /// 0 is the top of the scan, as IBKR numbers it.
    pub rank: u32,
    pub symbol: Symbol,
    /// NYSE, NASDAQ, ARCA and so on; empty when IBKR didn't say.
    pub primary_exchange: String,
    pub currency: String,
    /// IBKR's contract id, when it gave one.
    pub con_id: Option<i64>,
}

/// Where the market scans come from: IBKR's scanner in production, a scripted one in the tests.
pub trait ScannerSource: Send + Sync + 'static {
    /// Runs one scan once and gives back its rows, best first.
    fn scan(
        &self,
        request: &ScanRequest,
    ) -> impl Future<Output = Result<Vec<ScanHit>, FeedError>> + Send;
}

impl<S: ScannerSource> ScannerSource for std::sync::Arc<S> {
    fn scan(
        &self,
        request: &ScanRequest,
    ) -> impl Future<Output = Result<Vec<ScanHit>, FeedError>> + Send {
        (**self).scan(request)
    }
}

/// Where earnings dates come from (Doc 8, 8.11): Alpha Vantage's EARNINGS_CALENDAR in production, a stand-in in
/// the tests. The answer is the calendar's CSV text as it came.
pub trait EarningsSource: Send + Sync + 'static {
    fn calendar(&self) -> impl Future<Output = Result<String, FeedError>> + Send;
}

impl<F: MarketDataFeed> MarketDataFeed for std::sync::Arc<F> {
    fn subscribe(
        &self,
        symbol: &Symbol,
    ) -> impl Future<Output = Result<mpsc::Receiver<MarketEvent>, FeedError>> + Send {
        (**self).subscribe(symbol)
    }

    fn unsubscribe(&self, symbol: &Symbol) -> impl Future<Output = ()> + Send {
        (**self).unsubscribe(symbol)
    }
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
