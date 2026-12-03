//! The seam between the adapter and IB Gateway.
//!
//! [`Gateway`] is everything the adapter asks of a Gateway connection, in ibapi's own types, so the adapter's
//! decisions (which order id, which status, which fill, whether entries may go) are tested against a scripted
//! Gateway, and the one production implementation, [`crate::live_gateway::IbapiGateway`], stays a thin
//! translation onto `ibapi::Client` that is tested against a stand-in Gateway speaking IBKR's wire protocol
//! (`tests/wire_gateway.rs`).
//!
//! Events the Gateway pushes (order statuses, fills, commission reports, message codes) arrive as [`Update`]s on
//! the channel the connection was opened with.

use crate::connect::Hello;
use ibapi::accounts::Position;
use ibapi::config::Config;
use ibapi::contracts::Contract;
use ibapi::orders::{CommissionReport, ExecutionData, Order, OrderData, OrderStatus};
use std::fmt;
use std::future::Future;

/// A request the Gateway didn't answer as expected: not connected, a timeout, or a reply ibapi couldn't read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatewayError(pub String);

impl fmt::Display for GatewayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "IB Gateway: {}", self.0)
    }
}

impl std::error::Error for GatewayError {}

/// One row of the account summary's `$LEDGER` rows: a cash figure of one account in one currency.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LedgerRow {
    pub account: String,
    /// IBKR's name for the figure, such as `CashBalance`.
    pub tag: String,
    pub currency: String,
    /// The figure as IBKR printed it.
    pub value: String,
}

/// Something the Gateway pushed without being asked. Large variants stay unboxed: an update is moved once, from
/// the reader to the adapter.
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum Update {
    /// An order's status changed.
    Status(OrderStatus),
    /// An order IBKR knows, as it is now (sent after a placement or a modification).
    Open(OrderData),
    /// A full or partial fill.
    Fill(ExecutionData),
    /// The commission for a fill, by execution id (8.7).
    Commission(CommissionReport),
    /// A message code: connection, data farm, pacing, an order's rejection (8.9). `order_id` is set when the
    /// code is about one order.
    Code {
        code: i32,
        text: String,
        order_id: Option<i32>,
    },
}

/// One open connection to one Gateway, on this environment's order client id.
pub trait Gateway: Send + Sync + 'static {
    /// What the Gateway said when the connection opened: the server version, the accounts and the next order id.
    /// A reconnect may change it, so it is read again after one.
    fn hello(&self) -> impl Future<Output = Hello> + Send;

    /// Gateway's own settings (8.3).
    fn config(&self) -> impl Future<Output = Result<Config, GatewayError>> + Send;

    /// Sends one order. Done when the order has left: its acknowledgement comes as an [`Update`].
    fn place(
        &self,
        order_id: i32,
        contract: &Contract,
        order: &Order,
    ) -> impl Future<Output = Result<(), GatewayError>> + Send;

    /// Asks IBKR to cancel one order; never the global cancel, which would cancel your own orders too (8.6).
    fn cancel(&self, order_id: i32) -> impl Future<Output = Result<(), GatewayError>> + Send;

    /// Every open order in the account, the ones you placed by hand included (8.2).
    fn open_orders(&self) -> impl Future<Output = Result<Vec<OrderData>, GatewayError>> + Send;

    /// Every completed order of the day, not only the API's (8.8).
    fn completed_orders(&self)
    -> impl Future<Output = Result<Vec<OrderData>, GatewayError>> + Send;

    /// The day's executions (8.7).
    fn executions(&self) -> impl Future<Output = Result<Vec<ExecutionData>, GatewayError>> + Send;

    /// The commission reports IBKR sends with the day's executions (8.7): what the update stream would have
    /// carried had the adapter been listening when each fill happened.
    fn commissions(
        &self,
    ) -> impl Future<Output = Result<Vec<CommissionReport>, GatewayError>> + Send;

    /// Every position the login holds.
    fn positions(&self) -> impl Future<Output = Result<Vec<Position>, GatewayError>> + Send;

    /// The account summary's `$LEDGER:USD` and `$LEDGER:CAD` rows, asked for afresh: a subscription's first
    /// reply carries every row (8.8).
    fn ledger(&self) -> impl Future<Output = Result<Vec<LedgerRow>, GatewayError>> + Send;

    /// USD.CAD's price increment, from IBKR's contract details (8.10).
    fn usd_cad_tick(&self) -> impl Future<Output = Result<f64, GatewayError>> + Send;
}

/// A shared connection is still the same connection: the order adapter and the market data feed (B51) may share
/// one Gateway login.
impl<G: Gateway> Gateway for std::sync::Arc<G> {
    fn hello(&self) -> impl Future<Output = Hello> + Send {
        (**self).hello()
    }

    fn config(&self) -> impl Future<Output = Result<Config, GatewayError>> + Send {
        (**self).config()
    }

    fn place(
        &self,
        order_id: i32,
        contract: &Contract,
        order: &Order,
    ) -> impl Future<Output = Result<(), GatewayError>> + Send {
        (**self).place(order_id, contract, order)
    }

    fn cancel(&self, order_id: i32) -> impl Future<Output = Result<(), GatewayError>> + Send {
        (**self).cancel(order_id)
    }

    fn open_orders(&self) -> impl Future<Output = Result<Vec<OrderData>, GatewayError>> + Send {
        (**self).open_orders()
    }

    fn completed_orders(
        &self,
    ) -> impl Future<Output = Result<Vec<OrderData>, GatewayError>> + Send {
        (**self).completed_orders()
    }

    fn executions(&self) -> impl Future<Output = Result<Vec<ExecutionData>, GatewayError>> + Send {
        (**self).executions()
    }

    fn commissions(
        &self,
    ) -> impl Future<Output = Result<Vec<CommissionReport>, GatewayError>> + Send {
        (**self).commissions()
    }

    fn positions(&self) -> impl Future<Output = Result<Vec<Position>, GatewayError>> + Send {
        (**self).positions()
    }

    fn ledger(&self) -> impl Future<Output = Result<Vec<LedgerRow>, GatewayError>> + Send {
        (**self).ledger()
    }

    fn usd_cad_tick(&self) -> impl Future<Output = Result<f64, GatewayError>> + Send {
        (**self).usd_cad_tick()
    }
}
