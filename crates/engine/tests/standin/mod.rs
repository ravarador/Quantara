//! A stand-in IBKR for whole sessions (Stage 5, B61), shared by the tests that run the adapter against it.
//!
//! [`Ibkr`] behaves like IBKR as far as Doc 8 describes it: it holds a bracket's legs until the transmitting one
//! arrives, changes an order sent again under the same id, cancels a bracket's children with their parent and one
//! child when the other fills, lists a completed order without its order id and with its unfilled part as the
//! total, sends each fill with a commission report, and never replays an event the adapter wasn't listening for.
//!
//! A conversion order (USD.CAD, Doc 8, 8.10) is held like any other and filled with [`Ibkr::fill_fx`]: it moves
//! USD and CAD, never shares, and IBKR then shows the pair as a currency position.
//!
//! One modelling choice is mine, because IBKR's pages don't say: a leg sent with transmit off is not in the open
//! order list until its bracket is transmitted. Whether Paper lists it is on the PC test list.
#![allow(dead_code)]

#[path = "../../../broker-ibkr/tests/support/mod.rs"]
pub mod support;

pub mod desk;

use broker_ibkr::connect::Hello;
use broker_ibkr::gateway::{Gateway, GatewayError, LedgerRow, Update};
use ibapi::accounts::Position;
use ibapi::config::Config;
use ibapi::contracts::Contract;
use ibapi::orders::{
    Action, CommissionReport, ExecutionData, ExecutionSide, Order, OrderData, OrderState,
    OrderStatusKind as K,
};
use rust_decimal::Decimal;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use support::{PAPER_ACCOUNT, commission, exec_data, good_config, position, status};

/// A live account's code: `U` and digits (Doc 8, 8.3).
pub const LIVE_ACCOUNT: &str = "U4200001";
use tokio::sync::mpsc;

pub fn dec(f: f64) -> Decimal {
    broker_ibkr::orders::from_wire(f).unwrap()
}

/// What the account starts with at IBKR, in USD.
pub const START_USD: Decimal = Decimal::from_parts(100_000, 0, 0, false, 0);

// ---- The stand-in IBKR ------------------------------------------------------------------------------------------

#[derive(Clone)]
pub struct Held {
    pub contract: Contract,
    pub order: Order,
    /// Its bracket was transmitted: IBKR acts on it and lists it.
    pub transmitted: bool,
    pub status: K,
    pub filled: f64,
}

impl Held {
    pub fn live(&self) -> bool {
        !matches!(self.status, K::Filled | K::Cancelled)
    }

    pub fn left(&self) -> f64 {
        self.order.total_quantity - self.filled
    }
}

#[derive(Default)]
pub struct Book {
    /// The IBKR account logged in, and the Gateway's port and Master API client id: the paper account's by
    /// default, a live one's with [`Ibkr::live`].
    pub account: String,
    pub port: i32,
    pub master: i32,
    pub orders: BTreeMap<i32, Held>,
    pub executions: Vec<ExecutionData>,
    pub commissions: Vec<CommissionReport>,
    pub shares: f64,
    /// USD cash, moved by every fill and its commission.
    pub usd: Decimal,
    /// CAD cash, moved by a conversion.
    pub cad: Decimal,
    /// USD bought by conversions: IBKR shows it as a USD.CAD position.
    pub fx_bought: f64,
    /// What a conversion's fill is charged, and in which currency. USD 2.00 when the test sets none.
    pub fx_commission: Option<(f64, String)>,
    /// How many times USD.CAD's contract details were asked for.
    pub tick_asked: usize,
    pub next_exec: u32,
    /// Gateway is connected to IBKR's servers. While it isn't, nothing can be sent or listed.
    pub link_up: bool,
    /// The adapter's stream is being read. While it isn't, what IBKR pushes is lost: it is never sent again.
    pub hearing: bool,
    pub stream: Option<mpsc::Sender<Update>>,
    /// Every order that arrived, new or changed: (order id, orderRef, new).
    pub arrived: Vec<(i32, String, bool)>,
    /// How many requests to send an order were made, arrived or not.
    pub place_calls: usize,
    /// The place with this number fails. With `true` the order arrives all the same and only the reply is lost.
    pub place_fails: Option<(usize, bool)>,
    /// What went wrong on IBKR's side of the story: a stop that went down, an order acted on while held.
    pub broken: Vec<String>,
    /// IBKR fails to cancel a bracket's other child when one fills.
    pub keeps_siblings: bool,
    /// Every cancel asked for, by order id.
    pub cancel_calls: Vec<i32>,
    /// The currency IBKR reports commissions in, when it isn't USD.
    pub commission_currency: Option<String>,
    /// A fill's commission report isn't pushed with the fill but kept in `late`, until
    /// [`Ibkr::send_late_commissions`]: at IBKR it can come seconds after its fill.
    pub hold_commissions: bool,
    pub late: Vec<CommissionReport>,
    /// The next this many stops IBKR holds without a word: it lists them working, and says nothing.
    pub quiet_stops: usize,
    /// The next this many stops IBKR never gets: it says nothing and doesn't know them.
    pub lost_stops: usize,
    /// IBKR's lists of open and completed orders can't be read.
    pub lists_fail: bool,
}

pub struct Ibkr {
    pub b: Mutex<Book>,
}

impl Ibkr {
    pub fn new() -> Arc<Self> {
        Arc::new(Ibkr {
            b: Mutex::new(Book {
                link_up: true,
                hearing: true,
                usd: START_USD,
                account: PAPER_ACCOUNT.to_string(),
                port: 4002,
                master: 11,
                ..Book::default()
            }),
        })
    }

    /// The same, logged in to a live account on the live Gateway (Doc 8, 8.2).
    pub fn live() -> Arc<Self> {
        let i = Ibkr::new();
        i.with(|b| {
            b.account = LIVE_ACCOUNT.to_string();
            b.port = 4001;
            b.master = 21;
        });
        i
    }

    pub fn with<T>(&self, f: impl FnOnce(&mut Book) -> T) -> T {
        f(&mut self.b.lock().unwrap())
    }

    /// A message code on the stream, heard or not.
    pub fn code(&self, code: i32, order_id: Option<i32>) {
        self.with(|b| {
            b.push(Update::Code {
                code,
                text: format!("code {code}"),
                order_id,
            })
        });
    }

    /// Fills up to `shares` of an order, if IBKR could: it is live, transmitted, and a sell has shares to sell.
    /// Returns the execution id.
    pub fn fill(&self, order_id: i32, shares: f64) -> Option<String> {
        self.fill_at(order_id, shares, None)
    }

    /// The same, at `price` when given, and otherwise at the order's own limit or stop price.
    pub fn fill_at(&self, order_id: i32, shares: f64, price: Option<f64>) -> Option<String> {
        self.with(|b| {
            let o = b.orders.get(&order_id)?.clone();
            if !o.transmitted || !o.live() {
                return None;
            }
            let buy = o.order.action == Action::Buy;
            let shares = if buy {
                shares.min(o.left())
            } else {
                shares.min(o.left()).min(b.shares)
            };
            if shares < 1.0 {
                return None;
            }
            b.next_exec += 1;
            let exec_id = format!("0000e0d5.{:08x}.01.01", b.next_exec);
            let price = price.or(o.order.limit_price).or(o.order.aux_price).unwrap();
            let e = exec_data(
                &exec_id,
                &b.account,
                &o.order.order_ref,
                "AAPL",
                if buy {
                    ExecutionSide::Bought
                } else {
                    ExecutionSide::Sold
                },
                shares,
                price,
            );
            b.executions.push(e.clone());
            let mut c = commission(&exec_id, 1.0, (!buy).then_some(12.5));
            if let Some(currency) = &b.commission_currency {
                c.currency = currency.clone();
            }
            b.commissions.push(c.clone());
            b.shares += if buy { shares } else { -shares };
            let value = dec(shares) * dec(price);
            b.usd += if buy { -value } else { value };
            b.usd -= Decimal::ONE;
            let held = b.orders.get_mut(&order_id).unwrap();
            held.filled += shares;
            let done = held.left() < 1.0;
            if done {
                held.status = K::Filled;
            }
            let (parent, now) = (held.order.parent_id, held.status.clone());
            b.push(Update::Fill(e));
            if b.hold_commissions {
                b.late.push(c);
            } else {
                b.push(Update::Commission(c));
            }
            b.push(Update::Status(status(order_id, now)));
            if done && parent != 0 && !b.keeps_siblings {
                // One child filled: IBKR cancels the other.
                let siblings: Vec<i32> = b
                    .orders
                    .iter()
                    .filter(|(id, o)| **id != order_id && o.order.parent_id == parent && o.live())
                    .map(|(id, _)| *id)
                    .collect();
                for id in siblings {
                    b.end(id);
                }
            }
            Some(exec_id)
        })
    }

    /// Fills up to `usd` of a conversion order at `rate` CAD for one USD, or at its limit. CAD pays for the USD;
    /// the commission comes out of the currency it is charged in. Returns the execution id.
    pub fn fill_fx(&self, order_id: i32, usd: f64, rate: Option<f64>) -> Option<String> {
        self.with(|b| {
            let o = b.orders.get(&order_id)?.clone();
            if !o.transmitted || !o.live() || o.order.action != Action::Buy {
                return None;
            }
            assert_eq!(
                o.contract.security_type,
                ibapi::contracts::SecurityType::ForexPair,
                "fill_fx is for a conversion order"
            );
            let usd = usd.min(o.left());
            if usd < 1.0 {
                return None;
            }
            b.next_exec += 1;
            let exec_id = format!("0000f0d5.{:08x}.01.01", b.next_exec);
            let rate = rate.or(o.order.limit_price).unwrap();
            let mut e = exec_data(
                &exec_id,
                &b.account,
                &o.order.order_ref,
                "USD",
                ExecutionSide::Bought,
                usd,
                rate,
            );
            e.contract = o.contract.clone();
            b.executions.push(e.clone());
            let (amount, currency) = b.fx_commission.clone().unwrap_or((2.0, "USD".to_string()));
            let mut c = commission(&exec_id, amount, None);
            c.currency = currency.clone();
            b.commissions.push(c.clone());
            b.usd += dec(usd);
            b.cad -= dec(usd) * dec(rate);
            match currency.as_str() {
                "USD" => b.usd -= dec(amount),
                "CAD" => b.cad -= dec(amount),
                _ => {}
            }
            b.fx_bought += usd;
            let held = b.orders.get_mut(&order_id).unwrap();
            held.filled += usd;
            if held.left() < 1.0 {
                held.status = K::Filled;
            }
            let now = held.status.clone();
            b.push(Update::Fill(e));
            if b.hold_commissions {
                b.late.push(c);
            } else {
                b.push(Update::Commission(c));
            }
            b.push(Update::Status(status(order_id, now)));
            Some(exec_id)
        })
    }

    /// IBKR rejects an order it had accepted: a 201 about it, and the order is no longer live.
    pub fn reject(&self, order_id: i32, why: &str) {
        self.with(|b| {
            if let Some(o) = b.orders.get_mut(&order_id) {
                o.status = K::Cancelled;
            }
            b.push(Update::Code {
                code: 201,
                text: format!("Order rejected - reason: {why}"),
                order_id: Some(order_id),
            });
        })
    }

    /// The conversion orders IBKR holds, live or not: (order id, order).
    pub fn fx_orders(&self) -> Vec<(i32, Held)> {
        self.with(|b| {
            b.orders
                .iter()
                .filter(|(_, o)| {
                    o.contract.security_type == ibapi::contracts::SecurityType::ForexPair
                })
                .map(|(id, o)| (*id, o.clone()))
                .collect()
        })
    }

    /// The commission reports held back so far arrive now.
    pub fn send_late_commissions(&self) {
        self.with(|b| {
            for c in std::mem::take(&mut b.late) {
                b.push(Update::Commission(c));
            }
        })
    }

    /// IBKR corrects an execution: the same one again under an id that differs after the last period (8.7).
    pub fn correct(&self, exec_id: &str) -> String {
        self.with(|b| {
            let mut e = b
                .executions
                .iter()
                .find(|e| e.execution.execution_id == exec_id)
                .unwrap()
                .clone();
            let new = format!("{}.02", exec_id.rsplit_once('.').unwrap().0);
            e.execution.execution_id = new.clone();
            b.executions.push(e.clone());
            let c = commission(&new, 1.0, None);
            b.commissions.push(c.clone());
            b.push(Update::Fill(e));
            b.push(Update::Commission(c));
            new
        })
    }
}

impl Book {
    /// A sell limit someone placed in TWS: working, with none of our references.
    pub fn by_hand(&mut self, order_id: i32, symbol: &str, shares: f64, limit: f64) {
        let template = self.orders.values().next().cloned();
        let mut contract = template
            .as_ref()
            .map(|o| o.contract.clone())
            .unwrap_or_else(|| Contract::stock(symbol).build());
        contract.symbol = ibapi::contracts::Symbol::from(symbol);
        let order = Order {
            order_id,
            action: Action::Sell,
            order_type: "LMT".into(),
            total_quantity: shares,
            limit_price: Some(limit),
            account: self.account.clone(),
            transmit: true,
            ..Order::default()
        };
        self.orders.insert(
            order_id,
            Held {
                contract,
                order,
                transmitted: true,
                status: K::Submitted,
                filled: 0.0,
            },
        );
    }

    pub fn push(&mut self, u: Update) {
        if self.hearing
            && let Some(tx) = &self.stream
        {
            tx.try_send(u).expect("the stream has room");
        }
    }

    pub fn as_listed(&self, id: i32) -> OrderData {
        let o = &self.orders[&id];
        let mut order = o.order.clone();
        order.filled_quantity = o.filled;
        OrderData {
            order_id: id,
            contract: o.contract.clone(),
            order,
            order_state: OrderState {
                status: o.status.clone(),
                ..OrderState::default()
            },
        }
    }

    /// Cancels one order and, with a parent that bought nothing, its children.
    pub fn end(&mut self, id: i32) {
        let Some(o) = self.orders.get_mut(&id) else {
            return;
        };
        if !o.live() {
            return;
        }
        if !o.transmitted {
            // Never transmitted: Gateway forgets it, and IBKR never knew it.
            self.orders.remove(&id);
            return;
        }
        o.status = K::Cancelled;
        let bought_nothing = o.order.parent_id == 0 && o.filled < 1.0;
        self.push(Update::Status(status(id, K::Cancelled)));
        if bought_nothing {
            let children: Vec<i32> = self
                .orders
                .iter()
                .filter(|(_, c)| c.order.parent_id == id && c.live())
                .map(|(c, _)| *c)
                .collect();
            for c in children {
                self.end(c);
            }
        }
    }

    pub fn down(&self) -> Result<(), GatewayError> {
        if self.link_up {
            Ok(())
        } else {
            Err(GatewayError("not connected".into()))
        }
    }
}

impl Gateway for Ibkr {
    async fn hello(&self) -> Hello {
        self.with(|b| Hello {
            server_version: 222,
            accounts: vec![b.account.clone()],
            next_order_id: b.orders.keys().max().map_or(1, |m| m + 1),
        })
    }

    async fn config(&self) -> Result<Config, GatewayError> {
        self.with(|b| Ok(good_config(b.port, b.master)))
    }

    async fn place(
        &self,
        order_id: i32,
        contract: &Contract,
        order: &Order,
    ) -> Result<(), GatewayError> {
        self.with(|b| {
            b.place_calls += 1;
            b.down()?;
            let lost = match b.place_fails {
                Some((n, arrives)) if n == b.place_calls => {
                    b.place_fails = None;
                    if !arrives {
                        return Err(GatewayError("the socket closed".into()));
                    }
                    true
                }
                _ => false,
            };
            let reply = || {
                if lost {
                    Err(GatewayError("no reply".into()))
                } else {
                    Ok(())
                }
            };
            if order.account != b.account {
                b.broken
                    .push(format!("order {order_id} for {}", order.account));
            }
            if let Some(o) = b.orders.get_mut(&order_id) {
                // The same id again: a change.
                if o.order.order_ref != order.order_ref {
                    b.broken.push(format!(
                        "order id {order_id} sent for {} and for {}",
                        o.order.order_ref, order.order_ref
                    ));
                    return reply();
                }
                b.arrived.push((order_id, order.order_ref.clone(), false));
                if !o.live() {
                    b.push(Update::Code {
                        code: 104,
                        text: "Cannot modify a filled order".into(),
                        order_id: Some(order_id),
                    });
                    return reply();
                }
                if order.order_type != o.order.order_type
                    || order.action != o.order.action
                    || order.parent_id != o.order.parent_id
                    || order.tif != o.order.tif
                {
                    b.broken.push(format!(
                        "a change to {order_id} changed more than a price or a size"
                    ));
                }
                if order.total_quantity > o.order.total_quantity {
                    b.broken.push(format!("order {order_id} was made larger"));
                }
                if order.total_quantity < o.filled {
                    b.broken
                        .push(format!("order {order_id} was made smaller than it filled"));
                }
                o.order.total_quantity = order.total_quantity;
                if order.order_type == "STP" && order.aux_price < o.order.aux_price {
                    b.broken.push(format!("stop {order_id} went down"));
                }
                o.order.aux_price = order.aux_price;
                o.order.limit_price = order.limit_price;
                let listed = b.as_listed(order_id);
                b.push(Update::Open(listed));
                return reply();
            }
            b.arrived.push((order_id, order.order_ref.clone(), true));
            b.orders.insert(
                order_id,
                Held {
                    contract: contract.clone(),
                    order: order.clone(),
                    transmitted: false,
                    status: K::PendingSubmit,
                    filled: 0.0,
                },
            );
            if order.transmit {
                // This one and, for a bracket's last leg, its parent and the parent's other children.
                let parent = order.parent_id;
                let go: Vec<i32> = b
                    .orders
                    .iter()
                    .filter(|(id, o)| {
                        **id == order_id
                            || (parent != 0 && (**id == parent || o.order.parent_id == parent))
                    })
                    .map(|(id, _)| *id)
                    .collect();
                for id in go {
                    if b.orders[&id].order.order_type == "STP" {
                        if b.lost_stops > 0 {
                            b.lost_stops -= 1;
                            b.orders.remove(&id);
                            continue;
                        }
                        if b.quiet_stops > 0 {
                            b.quiet_stops -= 1;
                            let o = b.orders.get_mut(&id).unwrap();
                            o.transmitted = true;
                            o.status = K::PreSubmitted;
                            continue;
                        }
                    }
                    let o = b.orders.get_mut(&id).unwrap();
                    o.transmitted = true;
                    // IBKR shows a stop it holds as PreSubmitted.
                    o.status = if o.order.order_type == "STP" {
                        K::PreSubmitted
                    } else {
                        K::Submitted
                    };
                    let (listed, now) = (b.as_listed(id), b.orders[&id].status.clone());
                    b.push(Update::Open(listed));
                    b.push(Update::Status(status(id, now)));
                }
            }
            reply()
        })
    }

    async fn cancel(&self, order_id: i32) -> Result<(), GatewayError> {
        self.with(|b| {
            b.down()?;
            b.cancel_calls.push(order_id);
            if b.orders.get(&order_id).is_some_and(Held::live) {
                b.end(order_id);
            } else {
                b.push(Update::Code {
                    code: 10147,
                    text: "OrderId that needs to be cancelled is not found".into(),
                    order_id: Some(order_id),
                });
            }
            Ok(())
        })
    }

    async fn open_orders(&self) -> Result<Vec<OrderData>, GatewayError> {
        self.with(|b| {
            b.down()?;
            if b.lists_fail {
                return Err(GatewayError("the open orders didn't come".into()));
            }
            Ok(b.orders
                .iter()
                .filter(|(_, o)| o.transmitted && o.live())
                .map(|(id, _)| b.as_listed(*id))
                .collect())
        })
    }

    async fn completed_orders(&self) -> Result<Vec<OrderData>, GatewayError> {
        self.with(|b| {
            b.down()?;
            Ok(b.orders
                .iter()
                .filter(|(_, o)| o.transmitted && !o.live())
                .map(|(id, o)| {
                    // As ibapi lists a completed order: no order id, and the unfilled part as the total (8.8).
                    let mut l = b.as_listed(*id);
                    l.order_id = -1;
                    l.order.order_id = 0;
                    l.order.total_quantity = o.left();
                    l
                })
                .collect())
        })
    }

    async fn executions(&self) -> Result<Vec<ExecutionData>, GatewayError> {
        self.with(|b| {
            b.down()?;
            Ok(b.executions.clone())
        })
    }

    async fn commissions(&self) -> Result<Vec<CommissionReport>, GatewayError> {
        self.with(|b| {
            b.down()?;
            Ok(b.commissions.clone())
        })
    }

    async fn ledger(&self) -> Result<Vec<LedgerRow>, GatewayError> {
        self.with(|b| {
            b.down()?;
            Ok(vec![
                support::ledger_row(&b.account, "CashBalance", "USD", &b.usd.to_string()),
                support::ledger_row(&b.account, "CashBalance", "CAD", &b.cad.to_string()),
            ])
        })
    }

    async fn usd_cad_tick(&self) -> Result<f64, GatewayError> {
        self.with(|b| {
            b.down()?;
            b.tick_asked += 1;
            Ok(0.00005)
        })
    }

    async fn positions(&self) -> Result<Vec<Position>, GatewayError> {
        self.with(|b| {
            b.down()?;
            let mut all = vec![position(&b.account, "AAPL", b.shares)];
            if b.fx_bought != 0.0 {
                // IBKR shows what a conversion bought as a position in the pair.
                let mut p = position(&b.account, "USD", b.fx_bought);
                p.contract = Contract::forex("USD", "CAD").build();
                all.push(p);
            }
            Ok(all)
        })
    }
}
