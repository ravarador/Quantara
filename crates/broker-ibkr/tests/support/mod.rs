//! A scripted IB Gateway for the adapter's tests: it answers from what the test put in it, keeps every order and
//! cancel it was sent, and lists a placed order as open, like a Gateway that accepted it. Nothing leaves the
//! process.
#![allow(dead_code)]

use broker_ibkr::connect::Hello;
use broker_ibkr::gateway::{Gateway, GatewayError, LedgerRow};
use ibapi::accounts::Position;
use ibapi::config::{ApiConfig, ApiPrecautions, ApiSettings, Config};
use ibapi::contracts::Contract;
use ibapi::orders::{
    Action, CommissionReport, Execution, ExecutionData, ExecutionSide, Order, OrderData,
    OrderState, OrderStatus, OrderStatusKind,
};
use std::sync::Mutex;

pub const PAPER_ACCOUNT: &str = "DU4200002";
pub const LIVE_ACCOUNT: &str = "U4200003";

pub fn good_config(port: i32, master: i32) -> Config {
    Config {
        api: Some(ApiConfig {
            precautions: Some(ApiPrecautions {
                bypass_order_precautions: Some(true),
                ..ApiPrecautions::default()
            }),
            settings: Some(ApiSettings {
                read_only_api: Some(false),
                allow_localhost_only: Some(true),
                socket_port: Some(port),
                master_client_id: Some(master),
                reject_messages_above_max_rate: Some(false),
                maintain_and_resubmit_orders_on_reconnect: Some(true),
                ..ApiSettings::default()
            }),
        }),
        ..Config::default()
    }
}

#[derive(Default)]
pub struct Script {
    pub hello: Option<Hello>,
    pub config: Option<Result<Config, GatewayError>>,
    pub open: Vec<OrderData>,
    pub completed: Vec<OrderData>,
    pub executions: Vec<ExecutionData>,
    pub positions: Vec<Position>,
    pub commissions: Vec<CommissionReport>,
    pub ledger: Vec<LedgerRow>,
    /// Every order sent, in order.
    pub placed: Vec<(i32, Contract, Order)>,
    pub cancels: Vec<i32>,
    /// The next place fails with this.
    pub place_fails: Option<GatewayError>,
    /// The place with this number, counting from 1 over every order sent, fails.
    pub place_number_fails: Option<usize>,
    /// Once this many orders were sent, the Gateway reports another login's account.
    pub other_login_after: Option<usize>,
    /// Every list request fails while this is set.
    pub lists_fail: Option<GatewayError>,
    /// How many times the hello and the settings were read.
    pub hellos: usize,
    pub configs: usize,
    /// USD.CAD's tick as the contract details give it; half a pip when the test sets none.
    pub fx_tick: Option<Result<f64, GatewayError>>,
}

pub struct ScriptedGateway {
    pub s: Mutex<Script>,
}

impl ScriptedGateway {
    /// A paper Gateway with the right settings, logged in to [`PAPER_ACCOUNT`], next order id 1.
    pub fn paper() -> Self {
        Self::new(PAPER_ACCOUNT, 4002, 11)
    }

    pub fn live() -> Self {
        Self::new(LIVE_ACCOUNT, 4001, 21)
    }

    pub fn new(account: &str, port: i32, master: i32) -> Self {
        ScriptedGateway {
            s: Mutex::new(Script {
                hello: Some(Hello {
                    server_version: 222,
                    accounts: vec![account.to_string()],
                    next_order_id: 1,
                }),
                config: Some(Ok(good_config(port, master))),
                ..Script::default()
            }),
        }
    }

    pub fn with(&self, f: impl FnOnce(&mut Script)) -> &Self {
        f(&mut self.s.lock().unwrap());
        self
    }

    pub fn placed(&self) -> Vec<(i32, Contract, Order)> {
        self.s.lock().unwrap().placed.clone()
    }

    pub fn cancels(&self) -> Vec<i32> {
        self.s.lock().unwrap().cancels.clone()
    }

    fn list<T: Clone>(&self, pick: impl FnOnce(&Script) -> Vec<T>) -> Result<Vec<T>, GatewayError> {
        let s = self.s.lock().unwrap();
        match &s.lists_fail {
            Some(e) => Err(e.clone()),
            None => Ok(pick(&s)),
        }
    }
}

impl Gateway for ScriptedGateway {
    async fn hello(&self) -> Hello {
        let mut s = self.s.lock().unwrap();
        s.hellos += 1;
        let mut hello = s.hello.clone().expect("no hello scripted");
        if s.other_login_after.is_some_and(|n| s.placed.len() >= n) {
            hello.accounts = vec!["DU9999999".to_string()];
        }
        hello
    }

    async fn config(&self) -> Result<Config, GatewayError> {
        let mut s = self.s.lock().unwrap();
        s.configs += 1;
        s.config.clone().expect("no config scripted")
    }

    async fn place(
        &self,
        order_id: i32,
        contract: &Contract,
        order: &Order,
    ) -> Result<(), GatewayError> {
        let mut s = self.s.lock().unwrap();
        s.placed.push((order_id, contract.clone(), order.clone()));
        if let Some(e) = s.place_fails.take() {
            return Err(e);
        }
        if s.place_number_fails == Some(s.placed.len()) {
            return Err(GatewayError("the socket closed".into()));
        }
        // The same order id again changes the order; it does not add one.
        if let Some(o) = s.open.iter_mut().find(|o| o.order_id == order_id) {
            o.order = order.clone();
            return Ok(());
        }
        s.open.push(OrderData {
            order_id,
            contract: contract.clone(),
            order: order.clone(),
            order_state: OrderState {
                status: OrderStatusKind::Submitted,
                ..OrderState::default()
            },
        });
        Ok(())
    }

    async fn cancel(&self, order_id: i32) -> Result<(), GatewayError> {
        self.s.lock().unwrap().cancels.push(order_id);
        Ok(())
    }

    async fn open_orders(&self) -> Result<Vec<OrderData>, GatewayError> {
        self.list(|s| s.open.clone())
    }

    async fn completed_orders(&self) -> Result<Vec<OrderData>, GatewayError> {
        self.list(|s| s.completed.clone())
    }

    async fn executions(&self) -> Result<Vec<ExecutionData>, GatewayError> {
        self.list(|s| s.executions.clone())
    }

    async fn commissions(&self) -> Result<Vec<CommissionReport>, GatewayError> {
        self.list(|s| s.commissions.clone())
    }

    async fn positions(&self) -> Result<Vec<Position>, GatewayError> {
        self.list(|s| s.positions.clone())
    }

    async fn ledger(&self) -> Result<Vec<LedgerRow>, GatewayError> {
        self.list(|s| s.ledger.clone())
    }

    async fn usd_cad_tick(&self) -> Result<f64, GatewayError> {
        self.s
            .lock()
            .unwrap()
            .fx_tick
            .clone()
            .unwrap_or(Ok(0.00005))
    }
}

/// An order IBKR lists, for `account`, with `order_ref`.
#[allow(clippy::too_many_arguments)]
pub fn order_data(
    order_id: i32,
    account: &str,
    order_ref: &str,
    symbol: &str,
    action: Action,
    order_type: &str,
    status: OrderStatusKind,
    total: f64,
    filled: f64,
) -> OrderData {
    OrderData {
        order_id,
        contract: Contract::stock(symbol).build(),
        order: Order {
            order_id,
            action,
            order_type: order_type.to_string(),
            total_quantity: total,
            filled_quantity: filled,
            order_ref: order_ref.to_string(),
            account: account.to_string(),
            ..Order::default()
        },
        order_state: OrderState {
            status,
            ..OrderState::default()
        },
    }
}

pub fn exec_data(
    exec_id: &str,
    account: &str,
    order_ref: &str,
    symbol: &str,
    side: ExecutionSide,
    shares: f64,
    price: f64,
) -> ExecutionData {
    ExecutionData {
        request_id: 0,
        contract: Contract::stock(symbol).build(),
        execution: Execution {
            execution_id: exec_id.to_string(),
            account_number: account.to_string(),
            order_reference: order_ref.to_string(),
            side,
            shares,
            price,
            ..Execution::default()
        },
    }
}

pub fn status(order_id: i32, kind: OrderStatusKind) -> OrderStatus {
    OrderStatus {
        order_id,
        status: kind,
        ..OrderStatus::default()
    }
}

pub fn position(account: &str, symbol: &str, qty: f64) -> Position {
    Position {
        account: account.to_string(),
        contract: Contract::stock(symbol).build(),
        position: qty,
        average_cost: 0.0,
    }
}

/// A completed order as ibapi lists it: order id -1 at the top (ibapi 5.8.0's decoder), and here no id of its own
/// either, as IBKR may send it.
pub fn completed_data(
    account: &str,
    order_ref: &str,
    action: Action,
    order_type: &str,
    status: OrderStatusKind,
    total: f64,
    filled: f64,
) -> OrderData {
    let mut o = order_data(
        -1, account, order_ref, "AAPL", action, order_type, status, total, filled,
    );
    o.order.order_id = 0;
    o
}

pub fn commission(exec_id: &str, amount: f64, realized: Option<f64>) -> CommissionReport {
    CommissionReport {
        execution_id: exec_id.to_string(),
        commission: amount,
        currency: "USD".to_string(),
        realized_pnl: realized,
        ..CommissionReport::default()
    }
}

pub fn ledger_row(account: &str, tag: &str, currency: &str, value: &str) -> LedgerRow {
    LedgerRow {
        account: account.to_string(),
        tag: tag.to_string(),
        currency: currency.to_string(),
        value: value.to_string(),
    }
}
