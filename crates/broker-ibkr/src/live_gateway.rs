//! [`Gateway`] on a real `ibapi::Client` (ibapi 5.8.0, async), connected to IB Gateway on this PC.
//!
//! Kept thin on purpose: each method is one ibapi call and a collection of its replies. What the replies mean is
//! decided in [`crate::adapter`], which is tested against a scripted Gateway; this file is tested against a
//! stand-in Gateway that speaks IBKR's wire protocol on 127.0.0.1 (`tests/wire_gateway.rs`), so the calls, the
//! frames and the end-of-list handling are exercised by the real client.

use crate::connect::Hello;
use crate::env::IbkrEnv;
use crate::gateway::{Gateway, GatewayError, LedgerRow, Update};
use futures_util::StreamExt;
use ibapi::accounts::types::AccountGroup;
use ibapi::accounts::{AccountSummaryResult, Position, PositionUpdate};
use ibapi::config::Config;
use ibapi::contracts::Contract;
use ibapi::orders::{
    CommissionReport, ExecutionData, ExecutionFilter, Executions, Order, OrderData, OrderUpdate,
    Orders,
};
use ibapi::subscriptions::SubscriptionItem;
use ibapi::{Client, RateLimiter};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

/// Messages a second to one Gateway, below IBKR's 50 at 100 market data lines (8.5). Every client on the same
/// Gateway shares one limiter, made by [`rate_limiter`].
pub const MESSAGES_PER_SECOND: u32 = 40;

/// The cash rows the adapter reads (8.8).
const LEDGER_TAGS: &[&str] = &["$LEDGER:USD", "$LEDGER:CAD"];
/// How long a request that returns a list may take, end marker included.
pub const LIST_TIMEOUT: Duration = Duration::from_secs(30);

/// How many pushed updates may wait for the adapter before the oldest are dropped by ibapi, which then reports
/// the gap as code -6 or -7 (a reconciliation follows).
const UPDATE_QUEUE: usize = 4096;

/// The limiter every client of one Gateway shares (8.5).
pub fn rate_limiter() -> RateLimiter {
    RateLimiter::per_second(MESSAGES_PER_SECOND)
}

fn gw(e: impl std::fmt::Display) -> GatewayError {
    GatewayError(e.to_string())
}

/// One connection to IB Gateway.
#[derive(Clone)]
pub struct IbapiGateway {
    client: Arc<Client>,
    list_timeout: Duration,
}

impl IbapiGateway {
    /// Connects to this environment's Gateway on this PC, on its order client id (8.2).
    pub async fn connect<E: IbkrEnv>(
        limiter: RateLimiter,
    ) -> Result<(Self, mpsc::Receiver<Update>), GatewayError> {
        Self::connect_to(
            &format!("127.0.0.1:{}", E::PORT),
            E::ORDER_CLIENT_ID,
            limiter,
        )
        .await
    }

    /// Resolves once ibapi has given up reconnecting this connection, or it was shut down: from then on every
    /// request fails, so the service opens a new one (Doc 8, 8.9). A drop that ibapi repairs on its own never
    /// resolves it.
    pub async fn ended(&self) -> String {
        loop {
            match self.client.wait_connected().await {
                Err(e) => return e.to_string(),
                // Connected: look again in a second, as ibapi has no signal for a connection that drops.
                Ok(()) => tokio::time::sleep(Duration::from_secs(1)).await,
            }
        }
    }

    /// Connects to a Gateway at `address`. The tests point it at a stand-in.
    pub async fn connect_to(
        address: &str,
        client_id: i32,
        limiter: RateLimiter,
    ) -> Result<(Self, mpsc::Receiver<Update>), GatewayError> {
        let (client, mut notices) = Client::builder()
            .address(address)
            .client_id(client_id)
            .rate_limiter(limiter)
            .one_shot_timeout(LIST_TIMEOUT)
            .connect_with_notice_stream()
            .await
            .map_err(gw)?;
        let client = Arc::new(client);
        let (tx, rx) = mpsc::channel(UPDATE_QUEUE);

        // Codes that aren't about one request: connection, farms, ibapi's own (8.9).
        let codes = tx.clone();
        tokio::spawn(async move {
            while let Some(n) = notices.next().await {
                let u = Update::Code {
                    code: n.code,
                    text: n.message,
                    order_id: n.request_id,
                };
                if codes.send(u).await.is_err() {
                    break;
                }
            }
        });

        // Order statuses, open orders, fills and commissions for every order on this connection, and the codes
        // about one order (a rejection, an off-tick price).
        let mut stream = client.order_update_stream().await.map_err(gw)?;
        tokio::spawn(async move {
            while let Some(item) = stream.next().await {
                let u = match item {
                    Ok(SubscriptionItem::Data(OrderUpdate::OrderStatus(s))) => Update::Status(s),
                    Ok(SubscriptionItem::Data(OrderUpdate::OpenOrder(o))) => Update::Open(o),
                    Ok(SubscriptionItem::Data(OrderUpdate::ExecutionData(e))) => Update::Fill(e),
                    Ok(SubscriptionItem::Data(OrderUpdate::CommissionReport(c))) => {
                        Update::Commission(c)
                    }
                    Ok(SubscriptionItem::Data(_)) => continue,
                    Ok(SubscriptionItem::Notice(n)) => Update::Code {
                        code: n.code,
                        text: n.message,
                        order_id: n.request_id,
                    },
                    Err(e) => Update::Code {
                        code: 0,
                        text: format!("order update stream: {e}"),
                        order_id: None,
                    },
                };
                if tx.send(u).await.is_err() {
                    break;
                }
            }
        });
        Ok((
            IbapiGateway {
                client,
                list_timeout: LIST_TIMEOUT,
            },
            rx,
        ))
    }

    /// The same connection with another limit on list requests; the tests shorten it.
    pub fn with_list_timeout(mut self, t: Duration) -> Self {
        self.list_timeout = t;
        self
    }

    /// The client, for the market data feed on the same connection (B51).
    pub fn client(&self) -> &Arc<Client> {
        &self.client
    }
}

fn orders(items: Vec<Orders>) -> Vec<OrderData> {
    items
        .into_iter()
        .filter_map(|o| match o {
            Orders::OrderData(d) => Some(d),
            Orders::OrderStatus(_) => None,
        })
        .collect()
}

impl Gateway for IbapiGateway {
    async fn hello(&self) -> Hello {
        let accounts = match self.client.managed_accounts().await {
            Ok(list) => list,
            Err(_) => self.client.handshake_managed_accounts().to_vec(),
        };
        let next_order_id = match self.client.next_valid_order_id().await {
            Ok(id) => id,
            Err(_) => self.client.next_order_id(),
        };
        Hello {
            server_version: self.client.server_version(),
            accounts,
            next_order_id,
        }
    }

    async fn config(&self) -> Result<Config, GatewayError> {
        self.client.config().await.map_err(gw)
    }

    async fn place(
        &self,
        order_id: i32,
        contract: &Contract,
        order: &Order,
    ) -> Result<(), GatewayError> {
        self.client
            .submit_order(order_id, contract, order)
            .await
            .map_err(gw)
    }

    async fn cancel(&self, order_id: i32) -> Result<(), GatewayError> {
        // The confirmation comes as a status on the update stream; this subscription is not needed.
        self.client
            .cancel_order(order_id, "")
            .await
            .map(drop)
            .map_err(gw)
    }

    async fn open_orders(&self) -> Result<Vec<OrderData>, GatewayError> {
        let mut s = self.client.all_open_orders().await.map_err(gw)?;
        Ok(orders(
            s.collect_to_end_within(self.list_timeout)
                .await
                .map_err(gw)?,
        ))
    }

    async fn completed_orders(&self) -> Result<Vec<OrderData>, GatewayError> {
        // Not only the API's: orders you placed by hand count too (8.8).
        let mut s = self.client.completed_orders(false).await.map_err(gw)?;
        Ok(orders(
            s.collect_to_end_within(self.list_timeout)
                .await
                .map_err(gw)?,
        ))
    }

    async fn executions(&self) -> Result<Vec<ExecutionData>, GatewayError> {
        let mut s = self
            .client
            .executions(ExecutionFilter::default())
            .await
            .map_err(gw)?;
        let items = s
            .collect_to_end_within(self.list_timeout)
            .await
            .map_err(gw)?;
        Ok(items
            .into_iter()
            .filter_map(|e| match e {
                Executions::ExecutionData(d) => Some(d),
                Executions::CommissionReport(_) => None,
            })
            .collect())
    }

    async fn commissions(&self) -> Result<Vec<CommissionReport>, GatewayError> {
        let mut s = self
            .client
            .executions(ExecutionFilter::default())
            .await
            .map_err(gw)?;
        let items = s
            .collect_to_end_within(self.list_timeout)
            .await
            .map_err(gw)?;
        Ok(items
            .into_iter()
            .filter_map(|e| match e {
                Executions::CommissionReport(c) => Some(c),
                Executions::ExecutionData(_) => None,
            })
            .collect())
    }

    async fn positions(&self) -> Result<Vec<Position>, GatewayError> {
        // Positions stream on after their first dump, so the dump ends at its end marker, not at the stream's
        // end; a dump without the marker is incomplete and is not used.
        let mut s = self.client.positions().await.map_err(gw)?;
        let items = s
            .collect_until(self.list_timeout, |rows| {
                matches!(rows.last(), Some(PositionUpdate::PositionEnd))
            })
            .await;
        if !matches!(items.last(), Some(PositionUpdate::PositionEnd)) {
            return Err(GatewayError("positions: no end marker in time".into()));
        }
        Ok(items
            .into_iter()
            .filter_map(|p| match p {
                PositionUpdate::Position(p) => Some(p),
                PositionUpdate::PositionEnd => None,
            })
            .collect())
    }

    async fn ledger(&self) -> Result<Vec<LedgerRow>, GatewayError> {
        // The rows stream on after the first reply, so the reply ends at its end marker; one without the
        // marker is incomplete and is not used. Dropping the subscription cancels it.
        let mut s = self
            .client
            .account_summary(&AccountGroup("All".into()), LEDGER_TAGS)
            .await
            .map_err(gw)?;
        let items = s
            .collect_until(self.list_timeout, |rows| {
                matches!(rows.last(), Some(AccountSummaryResult::End))
            })
            .await;
        if !matches!(items.last(), Some(AccountSummaryResult::End)) {
            return Err(GatewayError(
                "account summary: no end marker in time".into(),
            ));
        }
        Ok(items
            .into_iter()
            .filter_map(|r| match r {
                AccountSummaryResult::Summary(a) => Some(LedgerRow {
                    account: a.account,
                    tag: a.tag,
                    currency: a.currency,
                    value: a.value,
                }),
                AccountSummaryResult::End => None,
            })
            .collect())
    }

    async fn usd_cad_tick(&self) -> Result<f64, GatewayError> {
        let contract = Contract::forex("USD", "CAD").build();
        let mut s = self
            .client
            .contract_details_stream(&contract)
            .subscribe()
            .await
            .map_err(gw)?;
        let details = s
            .collect_to_end_within(self.list_timeout)
            .await
            .map_err(gw)?;
        details
            .first()
            .map(|d| d.min_tick)
            .ok_or_else(|| GatewayError("contract details: IBKR lists no USD.CAD".into()))
    }
}
