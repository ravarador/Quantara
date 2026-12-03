//! Whole broker sessions against a stand-in IBKR (Stage 5, B61; here since B62 moved the reconciliation rules
//! into the engine): "Against scripted broker sessions, including
//! codes 1100, 1101 and 10197, every order is matched after a restart and none is sent twice."
//!
//! [`Ibkr`] behaves like IBKR as far as Doc 8 describes it: it holds a bracket's legs until the transmitting one
//! arrives, changes an order sent again under the same id, cancels a bracket's children with their parent and one
//! child when the other fills, lists a completed order without its order id and with its unfilled part as the
//! total, sends each fill with a commission report, and never replays an event the adapter wasn't listening for.
//! [`World`] plays the account actor and its database: it saves intents and order ids, applies each fill once by
//! execution id, and after a restart asks the adapter for the day's orders, fills and commissions.
//!
//! One modelling choice is mine, because IBKR's pages don't say: a leg sent with transmit off is not in the open
//! order list until its bracket is transmitted. Whether Paper lists it is on the PC test list.
//!
//! Each session ends with the checks in [`World::finish`]. Nothing here can reach IBKR.

#[path = "../../broker-ibkr/tests/support/mod.rs"]
mod support;

use broker_ibkr::adapter::{IbkrAdapter, Options};
use broker_ibkr::connect::Hello;
use broker_ibkr::gateway::{Gateway, GatewayError, LedgerRow, Update};
use domain::{
    AccountId, IntentId, OrderIntent, OrderSpec, OrderType, Paper, Purpose, RiskDecisionId, Symbol,
    TimeInForce,
};
use engine::reconcile::{self, Ledger, Saved, Verdict};
use ibapi::accounts::Position;
use ibapi::config::Config;
use ibapi::contracts::Contract;
use ibapi::orders::{
    Action, CommissionReport, ExecutionData, ExecutionSide, Order, OrderData, OrderState,
    OrderStatusKind as K,
};
use ports::{AdapterError, BrokerEvent, BrokerStatus, ExecutionAdapter};
use proptest::prelude::*;
use rust_decimal::Decimal;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use support::{PAPER_ACCOUNT, commission, exec_data, good_config, position, status};
use tokio::sync::mpsc;

type Adapter = IbkrAdapter<Paper, Arc<Ibkr>>;

fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}

fn dec(f: f64) -> Decimal {
    broker_ibkr::orders::from_wire(f).unwrap()
}

/// What the account starts with at IBKR, in USD.
const START_USD: Decimal = Decimal::from_parts(100_000, 0, 0, false, 0);

// ---- The stand-in IBKR ------------------------------------------------------------------------------------------

#[derive(Clone)]
struct Held {
    contract: Contract,
    order: Order,
    /// Its bracket was transmitted: IBKR acts on it and lists it.
    transmitted: bool,
    status: K,
    filled: f64,
}

impl Held {
    fn live(&self) -> bool {
        !matches!(self.status, K::Filled | K::Cancelled)
    }

    fn left(&self) -> f64 {
        self.order.total_quantity - self.filled
    }
}

#[derive(Default)]
struct Book {
    orders: BTreeMap<i32, Held>,
    executions: Vec<ExecutionData>,
    commissions: Vec<CommissionReport>,
    shares: f64,
    /// USD cash, moved by every fill and its commission.
    usd: Decimal,
    next_exec: u32,
    /// Gateway is connected to IBKR's servers. While it isn't, nothing can be sent or listed.
    link_up: bool,
    /// The adapter's stream is being read. While it isn't, what IBKR pushes is lost: it is never sent again.
    hearing: bool,
    stream: Option<mpsc::Sender<Update>>,
    /// Every order that arrived, new or changed: (order id, orderRef, new).
    arrived: Vec<(i32, String, bool)>,
    /// How many requests to send an order were made, arrived or not.
    place_calls: usize,
    /// The place with this number fails. With `true` the order arrives all the same and only the reply is lost.
    place_fails: Option<(usize, bool)>,
    /// What went wrong on IBKR's side of the story: a stop that went down, an order acted on while held.
    broken: Vec<String>,
}

struct Ibkr {
    b: Mutex<Book>,
}

impl Ibkr {
    fn new() -> Arc<Self> {
        Arc::new(Ibkr {
            b: Mutex::new(Book {
                link_up: true,
                hearing: true,
                usd: START_USD,
                ..Book::default()
            }),
        })
    }

    fn with<T>(&self, f: impl FnOnce(&mut Book) -> T) -> T {
        f(&mut self.b.lock().unwrap())
    }

    /// A message code on the stream, heard or not.
    fn code(&self, code: i32, order_id: Option<i32>) {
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
    fn fill(&self, order_id: i32, shares: f64) -> Option<String> {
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
            let price = o.order.limit_price.or(o.order.aux_price).unwrap();
            let e = exec_data(
                &exec_id,
                PAPER_ACCOUNT,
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
            let c = commission(&exec_id, 1.0, (!buy).then_some(12.5));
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
            b.push(Update::Commission(c));
            b.push(Update::Status(status(order_id, now)));
            if done && parent != 0 {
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

    /// IBKR corrects an execution: the same one again under an id that differs after the last period (8.7).
    fn correct(&self, exec_id: &str) -> String {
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
    fn push(&mut self, u: Update) {
        if self.hearing
            && let Some(tx) = &self.stream
        {
            tx.try_send(u).expect("the stream has room");
        }
    }

    fn as_listed(&self, id: i32) -> OrderData {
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
    fn end(&mut self, id: i32) {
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

    fn down(&self) -> Result<(), GatewayError> {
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
            accounts: vec![PAPER_ACCOUNT.to_string()],
            next_order_id: b.orders.keys().max().map_or(1, |m| m + 1),
        })
    }

    async fn config(&self) -> Result<Config, GatewayError> {
        Ok(good_config(4002, 11))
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
            if order.account != PAPER_ACCOUNT {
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
                    || order.total_quantity != o.order.total_quantity
                    || order.parent_id != o.order.parent_id
                    || order.tif != o.order.tif
                {
                    b.broken
                        .push(format!("a change to {order_id} changed more than a price"));
                }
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
                support::ledger_row(PAPER_ACCOUNT, "CashBalance", "USD", &b.usd.to_string()),
                support::ledger_row(PAPER_ACCOUNT, "CashBalance", "CAD", "0"),
            ])
        })
    }

    async fn positions(&self) -> Result<Vec<Position>, GatewayError> {
        self.with(|b| {
            b.down()?;
            Ok(vec![position(PAPER_ACCOUNT, "AAPL", b.shares)])
        })
    }
}

// ---- The account actor and its database -------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Leg {
    Entry,
    Target,
    Stop,
}

#[derive(Default)]
struct Db {
    /// Every (intent, order id) saved, in order. It outlives a restart.
    saved: Vec<(IntentId, i32)>,
    /// The next save with this number fails.
    save_fails: Option<usize>,
    save_calls: usize,
    /// Every intent saved before it was handed to the adapter: (intent, leg, bracket, acknowledged).
    intents: Vec<(IntentId, Leg, usize, bool)>,
    /// Executions applied, once each by id: id to (intent, shares).
    applied: BTreeMap<String, (IntentId, Decimal)>,
    commissions: BTreeMap<String, Decimal>,
    last_status: HashMap<IntentId, BrokerStatus>,
}

fn intent_id(bracket: usize, leg: Leg) -> IntentId {
    IntentId::from_u128(
        0x0197_a1b2_0000_7000_8000_0000_0000_0000 + (bracket as u128) * 16 + leg as u128 + 1,
    )
}

fn leg_intent(bracket: usize, leg: Leg) -> OrderIntent<Paper> {
    let (purpose, ty, tif) = match leg {
        Leg::Entry => (
            Purpose::Entry,
            OrderType::Limit { limit: d("100.00") },
            TimeInForce::Day,
        ),
        Leg::Target => (
            Purpose::Target,
            OrderType::Limit { limit: d("105.00") },
            TimeInForce::Gtc,
        ),
        Leg::Stop => (
            Purpose::Stop,
            OrderType::Stop { stop: d("95.00") },
            TimeInForce::Gtc,
        ),
    };
    OrderIntent {
        id: intent_id(bracket, leg),
        account: AccountId::from_u128(1),
        bot: None,
        symbol: Symbol::new("AAPL").unwrap(),
        spec: OrderSpec::new(purpose, d("10"), ty, tif).unwrap(),
        risk_decision: RiskDecisionId::from_u128(2),
    }
}

struct World {
    ibkr: Arc<Ibkr>,
    db: Arc<Mutex<Db>>,
    adapter: Arc<Adapter>,
    pump: tokio::task::JoinHandle<()>,
    events: mpsc::Receiver<BrokerEvent>,
    /// What this run of the adapter told the actor, to catch the same thing told twice.
    run_fills: HashSet<String>,
    run_commissions: HashSet<String>,
    brackets: usize,
    /// Where each bracket's stop was last put by the actor.
    stops: HashMap<usize, Decimal>,
    wrong: Vec<String>,
}

async fn start_adapter(
    ibkr: &Arc<Ibkr>,
    db: &Arc<Mutex<Db>>,
) -> (
    Arc<Adapter>,
    tokio::task::JoinHandle<()>,
    mpsc::Receiver<BrokerEvent>,
) {
    let (utx, urx) = mpsc::channel(4096);
    let (etx, erx) = mpsc::channel(4096);
    ibkr.with(|b| {
        b.stream = Some(utx);
        b.hearing = true;
    });
    let (last, sent_before) = {
        let db = db.lock().unwrap();
        (
            db.saved.iter().map(|s| s.1).max(),
            db.saved.iter().map(|s| s.0).collect(),
        )
    };
    let store = db.clone();
    let mut o = Options::new(
        PAPER_ACCOUNT,
        last,
        Box::new(move |intent, id| {
            let mut db = store.lock().unwrap();
            db.save_calls += 1;
            if db.save_fails == Some(db.save_calls) {
                db.save_fails = None;
                return Err("the database is down".into());
            }
            db.saved.push((intent, id));
            Ok(())
        }),
    );
    o.sent_before = sent_before;
    o.clock_ms = Box::new(|| 1_000_000);
    let (adapter, pump) = Adapter::start(ibkr.clone(), o, urx, etx)
        .await
        .expect("the adapter starts");
    (adapter, pump, erx)
}

impl World {
    async fn new() -> Self {
        let ibkr = Ibkr::new();
        let db: Arc<Mutex<Db>> = Arc::default();
        let (adapter, pump, events) = start_adapter(&ibkr, &db).await;
        World {
            ibkr,
            db,
            adapter,
            pump,
            events,
            run_fills: HashSet::new(),
            run_commissions: HashSet::new(),
            brackets: 0,
            stops: HashMap::new(),
            wrong: Vec::new(),
        }
    }

    /// Lets the adapter take everything IBKR pushed so far, and the actor everything the adapter then said. The
    /// two farm codes change nothing about orders: when the second one shows, all before it was taken.
    async fn settle(&mut self) {
        if self.ibkr.with(|b| b.hearing) {
            let mut h = self.adapter.health();
            for (code, up) in [(2103, false), (2104, true)] {
                self.ibkr.code(code, None);
                tokio::time::timeout(Duration::from_secs(5), h.wait_for(|h| h.data_farm_up == up))
                    .await
                    .expect("the adapter took the updates")
                    .unwrap();
            }
        }
        while let Ok(e) = self.events.try_recv() {
            self.on_event(e);
        }
    }

    /// What the account actor does with the adapter's news: a fill is applied once by execution id.
    fn on_event(&mut self, e: BrokerEvent) {
        let mut db = self.db.lock().unwrap();
        match e {
            BrokerEvent::Fill(x) => {
                if !self.run_fills.insert(x.exec_id.clone()) {
                    self.wrong
                        .push(format!("fill {} was reported twice", x.exec_id));
                }
                db.applied.entry(x.exec_id).or_insert((x.intent, x.qty));
            }
            BrokerEvent::Commission(c) => {
                if !self.run_commissions.insert(c.exec_id.clone()) {
                    self.wrong
                        .push(format!("commission {} was reported twice", c.exec_id));
                }
                if !db.applied.contains_key(&c.exec_id) {
                    self.wrong
                        .push(format!("commission {} came before its fill", c.exec_id));
                }
                db.commissions.entry(c.exec_id).or_insert(c.amount);
            }
            BrokerEvent::Status { intent, status } => {
                db.last_status.insert(intent, status);
            }
        }
    }

    /// The actor saves three intents and hands them over as a bracket. Returns the bracket's number.
    async fn bracket(&mut self) -> (usize, Result<(), AdapterError>) {
        let n = self.brackets;
        self.brackets += 1;
        {
            let mut db = self.db.lock().unwrap();
            for leg in [Leg::Entry, Leg::Target, Leg::Stop] {
                db.intents.push((intent_id(n, leg), leg, n, false));
            }
        }
        self.stops.insert(n, d("95.00"));
        let r = self.send(n).await;
        (n, r)
    }

    /// Hands bracket `n` to the adapter, for the first time or again.
    async fn send(&mut self, n: usize) -> Result<(), AdapterError> {
        let r = self
            .adapter
            .submit_bracket(
                &leg_intent(n, Leg::Entry),
                &leg_intent(n, Leg::Target),
                &leg_intent(n, Leg::Stop),
            )
            .await;
        if r.is_ok() {
            let mut db = self.db.lock().unwrap();
            for i in db.intents.iter_mut().filter(|i| i.2 == n) {
                i.3 = true;
            }
        }
        self.settle().await;
        r.map(drop)
    }

    fn order_id(&self, n: usize, leg: Leg) -> Option<i32> {
        let want = intent_id(n, leg);
        self.db
            .lock()
            .unwrap()
            .saved
            .iter()
            .find(|s| s.0 == want)
            .map(|s| s.1)
    }

    /// IBKR fills part of a leg, if it can.
    async fn fill(&mut self, n: usize, leg: Leg, shares: f64) -> Option<String> {
        let id = self.order_id(n, leg)?;
        let exec = self.ibkr.fill(id, shares);
        self.settle().await;
        exec
    }

    async fn raise_stop(&mut self, n: usize, by: &str) -> Result<(), AdapterError> {
        let new = self.stops[&n] + d(by);
        let r = self.adapter.raise_stop(intent_id(n, Leg::Stop), new).await;
        if r.is_ok() {
            self.stops.insert(n, new);
        }
        self.settle().await;
        r
    }

    async fn code(&mut self, code: i32) {
        match code {
            1100 => {
                self.ibkr.code(1100, None);
                self.ibkr.with(|b| b.link_up = false);
            }
            // Back: the link first, then the code that says so. A stream that was reset hears again.
            1101 | 1102 | 1300 | -8 | -6 | -7 => {
                self.ibkr.with(|b| {
                    if code > 1000 && code != 1300 {
                        b.link_up = true;
                    }
                    if b.link_up {
                        b.hearing = true;
                    }
                });
                self.ibkr.code(code, None);
            }
            other => self.ibkr.code(other, None),
        }
        self.settle().await;
    }

    /// The adapter's stream stops being read, as when ibapi's subscription falls behind or the socket drops:
    /// whatever IBKR pushes until a -6, -7, 1300 or -8 is lost.
    fn deaf(&mut self) {
        self.ibkr.with(|b| b.hearing = false);
    }

    /// The service stops and starts again: a new adapter on the same IBKR and the same database. The actor then
    /// asks what happened while it was down.
    async fn restart(&mut self) {
        self.pump.abort();
        // tradingd retries until Gateway is connected.
        self.ibkr.with(|b| b.link_up = true);
        let (adapter, pump, events) = start_adapter(&self.ibkr, &self.db).await;
        (self.adapter, self.pump, self.events) = (adapter, pump, events);
        self.run_fills.clear();
        self.run_commissions.clear();
        for o in self.adapter.orders().await.unwrap() {
            self.db
                .lock()
                .unwrap()
                .last_status
                .insert(o.intent, o.status);
        }
        for x in self.adapter.executions().await.unwrap() {
            self.db
                .lock()
                .unwrap()
                .applied
                .entry(x.exec_id)
                .or_insert((x.intent, x.qty));
        }
        for c in self.adapter.commissions().await.unwrap() {
            self.db
                .lock()
                .unwrap()
                .commissions
                .entry(c.exec_id)
                .or_insert(c.amount);
        }
        self.settle().await;
    }

    /// The verdict IBKR's own book says each intent should get.
    fn expected(&self, intent: IntentId) -> Verdict {
        self.ibkr.with(|b| {
            let Some(o) = b
                .orders
                .values()
                .find(|o| o.transmitted && o.order.order_ref == intent.to_string())
            else {
                return Verdict::NeverSent;
            };
            match (&o.status, o.filled >= 1.0) {
                (K::Filled, _) => Verdict::Filled {
                    filled: dec(o.filled),
                },
                (K::Cancelled, true) => Verdict::PartFilledThenCancelled {
                    filled: dec(o.filled),
                    ordered: dec(o.order.total_quantity),
                },
                (K::Cancelled, false) => Verdict::Cancelled,
                _ => Verdict::Working,
            }
        })
    }

    /// The end of every session. With `restart` the service restarts; otherwise the link comes back with 1101.
    /// Either way, afterwards:
    ///
    /// 1. no intent was sent under two order ids, and no order id carried two intents;
    /// 2. every intent gets the verdict IBKR's book calls for, from the snapshot alone, and none is Missing or
    ///    Unknown;
    /// 3. every fill IBKR made reached the actor exactly once, with its commission, so the actor's shares are
    ///    IBKR's, and the reconciliation finds no fill to add and no position difference;
    /// 4. the adapter never told the actor the same fill or commission twice, nor a commission before its fill;
    /// 5. IBKR saw no stop go down, no change of more than a price, and no order for another account.
    async fn finish(mut self, restart: bool) -> Result<(), String> {
        if restart {
            self.restart().await;
        } else {
            self.code(1100).await;
            self.code(1101).await;
            self.settle().await;
        }
        let mut wrong = std::mem::take(&mut self.wrong);
        wrong.extend(self.ibkr.with(|b| b.broken.clone()));

        // 1.
        let arrived = self.ibkr.with(|b| b.arrived.clone());
        let mut id_of: HashMap<&str, i32> = HashMap::new();
        let mut ref_of: HashMap<i32, &str> = HashMap::new();
        for (id, r, new) in &arrived {
            if *new && id_of.insert(r, *id).is_some() {
                wrong.push(format!("intent {r} was sent twice"));
            }
            if *ref_of.entry(*id).or_insert(r) != r.as_str() || id_of.get(r.as_str()) != Some(id) {
                wrong.push(format!("order id {id} and intent {r} don't pair up"));
            }
        }
        let snap = self.adapter.snapshot().await.map_err(|e| e.to_string())?;
        let db = self.db.lock().unwrap();
        for (id, r, _) in &arrived {
            if !db.saved.iter().any(|s| s.0.to_string() == *r && s.1 == *id) {
                wrong.push(format!(
                    "order {id} for {r} left without its id being saved"
                ));
            }
        }

        // 2.
        let entry_of = |n: usize| intent_id(n, Leg::Entry).to_string();
        let intents: Vec<reconcile::Intent> = db
            .intents
            .iter()
            .map(|(id, leg, n, acked)| reconcile::Intent {
                intent_id: id.to_string(),
                symbol: "AAPL".into(),
                side: if *leg == Leg::Entry {
                    reconcile::Side::Buy
                } else {
                    reconcile::Side::Sell
                },
                qty: d("10"),
                state: if *acked {
                    Saved::Working
                } else {
                    Saved::Unconfirmed
                },
                protective_stop: *leg == Leg::Stop,
                parent: (*leg != Leg::Entry).then(|| entry_of(*n)),
                saved_ms: 0,
            })
            .collect();
        let mut ledger = Ledger::default();
        let mut ours = Decimal::ZERO;
        for (exec, (intent, qty)) in &db.applied {
            let buy = db
                .intents
                .iter()
                .any(|i| i.0 == *intent && i.1 == Leg::Entry);
            let signed = if buy { *qty } else { -*qty };
            ours += signed;
            ledger
                .executions
                .insert(exec.clone(), ("AAPL".to_string(), signed));
        }
        ledger.positions.insert("AAPL".into(), ours);
        let report = reconcile::reconcile(&intents, &ledger, &snap);
        for (id, verdict) in &report.verdicts {
            let intent = IntentId::parse(id).unwrap();
            let want = self.expected(intent);
            if *verdict != want {
                wrong.push(format!(
                    "intent {id}: verdict {verdict:?}, IBKR's book says {want:?}"
                ));
            }
            if matches!(verdict, Verdict::Missing | Verdict::Unknown) {
                wrong.push(format!("intent {id} is {verdict:?}"));
            }
        }
        if report.verdicts.len() != db.intents.len() {
            wrong.push("an intent got no verdict".into());
        }

        // 3.
        let (made, shares) = self.ibkr.with(|b| {
            (
                b.executions
                    .iter()
                    .map(|e| e.execution.execution_id.clone())
                    .filter(|id| id.ends_with(".01"))
                    .collect::<Vec<_>>(),
                b.shares,
            )
        });
        for id in &made {
            if !db.applied.contains_key(id) {
                wrong.push(format!("fill {id} never reached the actor"));
            }
            if !db.commissions.contains_key(id) {
                wrong.push(format!("the commission for {id} never reached the actor"));
            }
        }
        if db.applied.len() != made.len() {
            wrong.push(format!(
                "the actor applied {} fills, IBKR made {}",
                db.applied.len(),
                made.len()
            ));
        }
        if ours != dec(shares) {
            wrong.push(format!("the actor holds {ours}, IBKR {shares}"));
        }
        if !report.new_executions.is_empty() {
            wrong.push(format!("fills left to add: {:?}", report.new_executions));
        }
        if !report.position_mismatches.is_empty() || !report.unknown_orders.is_empty() {
            wrong.push(format!(
                "position differences {:?}, unknown orders {:?}",
                report.position_mismatches, report.unknown_orders
            ));
        }
        if wrong.is_empty() {
            Ok(())
        } else {
            Err(wrong.join("\n"))
        }
    }
}

fn unavailable<T: std::fmt::Debug>(r: Result<T, AdapterError>) {
    assert!(matches!(r, Err(AdapterError::Unavailable(_))), "{r:?}");
}

fn refused<T: std::fmt::Debug>(r: Result<T, AdapterError>) {
    assert!(
        matches!(&r, Err(AdapterError::Rejected { message, .. }) if message.contains("never sent again")),
        "{r:?}"
    );
}

// ---- Scripted sessions ------------------------------------------------------------------------------------------

#[tokio::test]
async fn an_ordinary_day_is_matched_after_a_restart() {
    for restart in [false, true] {
        let mut w = World::new().await;
        let (a, r) = w.bracket().await;
        r.unwrap();
        assert!(w.fill(a, Leg::Entry, 4.0).await.is_some());
        assert!(w.fill(a, Leg::Entry, 6.0).await.is_some());
        w.raise_stop(a, "1.50").await.unwrap();
        assert!(w.fill(a, Leg::Target, 10.0).await.is_some());
        let (b, r) = w.bracket().await;
        r.unwrap();
        // The actor heard all of it as it happened.
        {
            let db = w.db.lock().unwrap();
            assert_eq!(db.applied.len(), 3);
            assert_eq!(db.commissions.len(), 3);
            assert_eq!(
                db.last_status[&intent_id(a, Leg::Stop)],
                BrokerStatus::Cancelled,
                "IBKR cancelled the stop when the take-profit filled"
            );
            assert_eq!(
                db.last_status[&intent_id(b, Leg::Entry)],
                BrokerStatus::Working
            );
        }
        w.finish(restart).await.unwrap();
    }
}

#[tokio::test]
async fn a_session_with_1100_and_1101_loses_no_fill_and_sends_nothing_twice() {
    for restart in [false, true] {
        let mut w = World::new().await;
        let (a, r) = w.bracket().await;
        r.unwrap();
        w.code(1100).await;
        // Nothing can go while the link is down, and IBKR hears nothing of the attempt.
        let calls = w.ibkr.with(|b| b.place_calls);
        let (b, r) = w.bracket().await;
        unavailable(r);
        unavailable(w.raise_stop(a, "1.00").await);
        unavailable(w.adapter.cancel(intent_id(a, Leg::Entry)).await);
        assert_eq!(w.ibkr.with(|b| b.place_calls), calls);
        assert!(
            w.db.lock().unwrap().saved.len() == 3,
            "no id was used for the refused bracket"
        );
        // IBKR's servers still work the order: the entry fills, in two parts, and Gateway hears of it only later.
        // IBKR does not replay it.
        w.ibkr.with(|b| b.hearing = false);
        assert!(w.fill(a, Leg::Entry, 3.0).await.is_some());
        assert!(w.fill(a, Leg::Entry, 7.0).await.is_some());
        assert!(w.db.lock().unwrap().applied.is_empty());
        w.code(1101).await;
        w.settle().await;
        {
            let db = w.db.lock().unwrap();
            assert_eq!(
                db.applied.len(),
                2,
                "both fills arrived with the link, once"
            );
            assert_eq!(db.commissions.len(), 2);
            assert_eq!(
                db.last_status[&intent_id(a, Leg::Entry)],
                BrokerStatus::Filled
            );
        }
        // The refused bracket was never sent, so it may go now. It goes once.
        w.send(b).await.unwrap();
        refused(w.send(b).await);
        w.raise_stop(a, "1.00").await.unwrap();
        w.finish(restart).await.unwrap();
    }
}

#[tokio::test]
async fn code_10197_in_a_session_changes_nothing() {
    let mut w = World::new().await;
    let (a, r) = w.bracket().await;
    r.unwrap();
    let before = w.adapter.health().borrow().clone();
    let arrived = w.ibkr.with(|b| b.arrived.len());
    w.code(10197).await;
    w.ibkr.code(10197, w.order_id(a, Leg::Entry));
    w.settle().await;
    assert_eq!(*w.adapter.health().borrow(), before);
    assert_eq!(w.ibkr.with(|b| b.arrived.len()), arrived);
    assert!(w.db.lock().unwrap().last_status[&intent_id(a, Leg::Entry)] == BrokerStatus::Working);
    // Orders, changes and fills go on as before.
    assert!(w.fill(a, Leg::Entry, 10.0).await.is_some());
    w.raise_stop(a, "2.00").await.unwrap();
    w.code(10197).await;
    let (_, r) = w.bracket().await;
    r.unwrap();
    assert_eq!(w.db.lock().unwrap().applied.len(), 1);
    w.finish(true).await.unwrap();
}

#[tokio::test]
async fn a_stop_between_saving_the_ids_and_sending_leaves_a_bracket_that_is_never_sent() {
    let mut w = World::new().await;
    // The process dies at the first leg: all three ids are saved, nothing left.
    w.ibkr.with(|b| b.place_fails = Some((1, false)));
    let (a, r) = w.bracket().await;
    unavailable(r);
    assert_eq!(w.db.lock().unwrap().saved.len(), 3);
    w.restart().await;
    // The actor finds the intents unconfirmed and tries again. Nothing goes: an order with a saved id may have
    // left.
    refused(w.send(a).await);
    for leg in [Leg::Entry, Leg::Target, Leg::Stop] {
        refused(w.adapter.submit(&leg_intent(a, leg)).await);
    }
    assert!(w.ibkr.with(|b| b.arrived.is_empty()));
    // A new bracket takes new ids, after the saved ones.
    let (b, r) = w.bracket().await;
    r.unwrap();
    assert_eq!(w.order_id(b, Leg::Entry), Some(4));
    assert_eq!(w.expected(intent_id(a, Leg::Entry)), Verdict::NeverSent);
    w.finish(true).await.unwrap();
}

#[tokio::test]
async fn a_bracket_cut_short_at_any_leg_never_trades_and_is_never_sent_again() {
    for failing in 1..=3 {
        for arrives in [false, true] {
            for restart in [false, true] {
                let mut w = World::new().await;
                w.ibkr.with(|b| b.place_fails = Some((failing, arrives)));
                let (a, r) = w.bracket().await;
                unavailable(r);
                // Whatever arrived was cancelled: nothing of the bracket can fill.
                for leg in [Leg::Entry, Leg::Target, Leg::Stop] {
                    assert!(
                        w.fill(a, leg, 10.0).await.is_none(),
                        "leg {failing}, arrives {arrives}: {leg:?} filled"
                    );
                }
                if restart {
                    w.restart().await;
                }
                refused(w.send(a).await);
                let new_orders = w.ibkr.with(|b| b.arrived.iter().filter(|a| a.2).count());
                assert_eq!(
                    new_orders,
                    if arrives { failing } else { failing - 1 },
                    "leg {failing}, arrives {arrives}"
                );
                assert!(
                    w.ibkr.with(|b| b.orders.values().all(|o| !o.live())),
                    "leg {failing}, arrives {arrives}: something is still working at IBKR"
                );
                let want = if failing == 3 && arrives {
                    // All three reached IBKR and were transmitted before the cancel: IBKR lists them cancelled.
                    Verdict::Cancelled
                } else {
                    Verdict::NeverSent
                };
                assert_eq!(w.expected(intent_id(a, Leg::Entry)), want);
                w.finish(true).await.unwrap_or_else(|e| {
                    panic!("leg {failing}, arrives {arrives}, restart {restart}:\n{e}")
                });
            }
        }
    }
}

#[tokio::test]
async fn an_id_that_was_not_saved_stops_the_bracket_before_anything_leaves() {
    for failing in 1..=3 {
        let mut w = World::new().await;
        w.db.lock().unwrap().save_fails = Some(failing);
        let (a, r) = w.bracket().await;
        unavailable(r);
        assert!(w.ibkr.with(|b| b.place_calls == 0));
        assert_eq!(w.db.lock().unwrap().saved.len(), failing - 1);
        w.restart().await;
        // The legs whose ids were saved are spent, so the bracket as a whole never goes.
        if failing > 1 {
            refused(w.send(a).await);
        }
        assert!(w.ibkr.with(|b| b.arrived.is_empty()));
        w.finish(true).await.unwrap();
    }
}

#[tokio::test]
async fn fills_missed_by_a_stream_that_fell_behind_arrive_once() {
    for code in [-6, -7, 1300, -8] {
        let mut w = World::new().await;
        let (a, r) = w.bracket().await;
        r.unwrap();
        assert!(w.fill(a, Leg::Entry, 5.0).await.is_some());
        w.deaf();
        assert!(w.fill(a, Leg::Entry, 5.0).await.is_some());
        assert!(w.fill(a, Leg::Stop, 10.0).await.is_some());
        assert_eq!(w.db.lock().unwrap().applied.len(), 1);
        w.code(code).await;
        w.settle().await;
        {
            let db = w.db.lock().unwrap();
            assert_eq!(db.applied.len(), 3, "after {code}");
            assert_eq!(db.commissions.len(), 3, "after {code}");
            assert_eq!(
                db.last_status[&intent_id(a, Leg::Stop)],
                BrokerStatus::Filled
            );
            assert_eq!(
                db.last_status[&intent_id(a, Leg::Target)],
                BrokerStatus::Cancelled
            );
        }
        // The stop is done: a change to it is refused before it is sent.
        let arrived = w.ibkr.with(|b| b.arrived.len());
        assert!(matches!(
            w.raise_stop(a, "1.00").await,
            Err(AdapterError::Rejected { .. })
        ));
        assert_eq!(w.ibkr.with(|b| b.arrived.len()), arrived);
        w.finish(code == -6).await.unwrap();
    }
}

#[tokio::test]
async fn a_cancelled_entry_takes_its_children_with_it_and_a_part_filled_one_keeps_them() {
    for restart in [false, true] {
        let mut w = World::new().await;
        let (a, r) = w.bracket().await;
        r.unwrap();
        w.adapter.cancel(intent_id(a, Leg::Entry)).await.unwrap();
        let (b, r) = w.bracket().await;
        r.unwrap();
        assert!(w.fill(b, Leg::Entry, 4.0).await.is_some());
        w.adapter.cancel(intent_id(b, Leg::Entry)).await.unwrap();
        // A cancel of something already gone: IBKR answers with a code, and nothing is reported twice.
        w.adapter
            .cancel(intent_id(a, Leg::Entry))
            .await
            .unwrap_or(());
        w.settle().await;
        for leg in [Leg::Entry, Leg::Target, Leg::Stop] {
            assert_eq!(w.expected(intent_id(a, leg)), Verdict::Cancelled);
        }
        assert_eq!(
            w.expected(intent_id(b, Leg::Entry)),
            Verdict::PartFilledThenCancelled {
                filled: d("4"),
                ordered: d("10")
            }
        );
        assert_eq!(w.expected(intent_id(b, Leg::Stop)), Verdict::Working);
        w.finish(restart).await.unwrap();
    }
}

#[tokio::test]
async fn a_corrected_execution_is_one_fill_before_and_after_a_restart() {
    let mut w = World::new().await;
    let (a, r) = w.bracket().await;
    r.unwrap();
    let first = w.fill(a, Leg::Entry, 10.0).await.unwrap();
    let before = w.adapter.health().borrow().reconcile_requests;
    let corrected = w.ibkr.correct(&first);
    w.settle().await;
    assert_ne!(first, corrected);
    assert_eq!(
        w.adapter.health().borrow().reconcile_requests,
        before + 1,
        "the correction asks for a reconciliation"
    );
    assert_eq!(
        w.db.lock().unwrap().applied.keys().collect::<Vec<_>>(),
        [&first]
    );
    // The reconciliation is what replaces the original (8.7).
    let snap = w.adapter.snapshot().await.unwrap();
    let mut ledger = Ledger::default();
    ledger
        .executions
        .insert(first.clone(), ("AAPL".into(), d("10")));
    ledger.positions.insert("AAPL".into(), d("10"));
    let report = reconcile::reconcile(&[], &ledger, &snap);
    assert_eq!(report.corrections, [(first.clone(), corrected.clone())]);
    w.finish(true).await.unwrap();
}

// ---- Random sessions --------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Step {
    Bracket,
    /// Hand an earlier bracket to the adapter again, as an actor that isn't sure it went would.
    Again(usize),
    Fill(usize, Leg, u8),
    CancelEntry(usize),
    RaiseStop(usize),
    Reprice(usize),
    /// 1100: the link to IBKR's servers is lost.
    LinkDown,
    /// 1101 or 1102: it is back.
    LinkBack(bool),
    /// The stream stops being read.
    Deaf,
    /// -6, -7, 1300 or -8.
    Heard(i32),
    Code10197,
    Restart,
    PlaceFails(usize, bool),
    SaveFails(usize),
}

fn step() -> impl Strategy<Value = Step> {
    let leg = prop_oneof![Just(Leg::Entry), Just(Leg::Target), Just(Leg::Stop)];
    prop_oneof![
        4 => Just(Step::Bracket),
        1 => (0usize..6).prop_map(Step::Again),
        6 => (0usize..6, leg, 1u8..=10).prop_map(|(n, l, s)| Step::Fill(n, l, s)),
        1 => (0usize..6).prop_map(Step::CancelEntry),
        2 => (0usize..6).prop_map(Step::RaiseStop),
        1 => (0usize..6).prop_map(Step::Reprice),
        2 => Just(Step::LinkDown),
        2 => any::<bool>().prop_map(Step::LinkBack),
        2 => Just(Step::Deaf),
        2 => prop_oneof![Just(-6), Just(-7), Just(1300), Just(-8)].prop_map(Step::Heard),
        1 => Just(Step::Code10197),
        2 => Just(Step::Restart),
        1 => (1usize..=3, any::<bool>()).prop_map(|(n, a)| Step::PlaceFails(n, a)),
        1 => (1usize..=3).prop_map(Step::SaveFails),
    ]
}

async fn play(steps: Vec<Step>, restart_at_end: bool) -> Result<(), String> {
    let mut w = World::new().await;
    for s in steps {
        let pick = |n: usize| (w.brackets > 0).then(|| n % w.brackets);
        match s {
            Step::Bracket => {
                let _ = w.bracket().await;
            }
            Step::Again(n) => {
                if let Some(n) = pick(n) {
                    let _ = w.send(n).await;
                }
            }
            Step::Fill(n, leg, shares) => {
                if let Some(n) = pick(n) {
                    w.fill(n, leg, f64::from(shares)).await;
                }
            }
            Step::CancelEntry(n) => {
                if let Some(n) = pick(n) {
                    let _ = w.adapter.cancel(intent_id(n, Leg::Entry)).await;
                    w.settle().await;
                }
            }
            Step::RaiseStop(n) => {
                if let Some(n) = pick(n) {
                    let _ = w.raise_stop(n, "0.25").await;
                }
            }
            Step::Reprice(n) => {
                if let Some(n) = pick(n) {
                    let _ = w
                        .adapter
                        .reprice_target(intent_id(n, Leg::Target), d("104.00"))
                        .await;
                    w.settle().await;
                }
            }
            Step::LinkDown => w.code(1100).await,
            Step::LinkBack(lost) => w.code(if lost { 1101 } else { 1102 }).await,
            Step::Deaf => w.deaf(),
            Step::Heard(code) => w.code(code).await,
            Step::Code10197 => w.code(10197).await,
            Step::Restart => w.restart().await,
            Step::PlaceFails(n, arrives) => {
                w.ibkr
                    .with(|b| b.place_fails = Some((b.place_calls + n, arrives)));
            }
            Step::SaveFails(n) => {
                let mut db = w.db.lock().unwrap();
                db.save_fails = Some(db.save_calls + n);
            }
        }
    }
    w.finish(restart_at_end).await
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 400, ..ProptestConfig::default() })]

    /// Any session of brackets, fills, changes, cancels, lost links, lost events, failed sends and restarts ends
    /// with every order matched and none sent twice.
    #[test]
    fn any_session_ends_matched(steps in prop::collection::vec(step(), 1..40), restart in any::<bool>()) {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let shown = format!("{steps:?}");
        if let Err(e) = rt.block_on(play(steps, restart)) {
            return Err(TestCaseError::fail(format!("{e}\nsteps: {shown}")));
        }
    }
}
