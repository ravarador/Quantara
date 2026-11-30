//! The IBKR adapter: [`ports::ExecutionAdapter`] for Paper and Live on one Gateway connection (Doc 8; Doc 2).
//!
//! * **At connect** it checks the hello (server version, account) and refuses a wrong one outright, and checks
//!   Gateway's settings; a settings difference keeps entries suspended until it is fixed (8.3). Both are checked
//!   again after every reconnect.
//! * **Order ids** start at the larger of the Gateway's next valid id and the last saved id plus one, and each id
//!   is handed to the save hook, with its intent, before the order is sent (8.6). An intent that already has an
//!   order id is never sent again.
//! * **Every leg carries its intent id as `orderRef`**, so after a restart the adapter maps IBKR's orders back to
//!   their intents from the snapshots alone, since IBKR does not replay events (8.8).
//! * **Statuses** map through [`crate::reconcile::status_of`], which is exhaustive over ibapi's statuses; a
//!   status it can't read counts as live.
//! * **Fills** are reported once per execution id, and only for this account's orders with one of our refs.
//! * **Message codes** update [`Health`] (8.9): a lost link stops everything, an order bug stops entries.
//!
//! What to do with a reconciliation (re-create stops, suspend on a mismatch) is the engine's, in B62; the adapter
//! gives it the [`Snapshot`] and counts in [`Health::reconcile_requests`] each time one is due.

use crate::codes;
use crate::connect::{self, Refusal};
use crate::env::IbkrEnv;
use crate::gateway::{Gateway, GatewayError, Update};
use crate::health::{Health, Then};
use crate::orders::{self, from_wire};
use crate::reconcile::{self, List, Snapshot, Status};
use domain::{IntentId, OrderIntent, Purpose};
use ibapi::orders::{Action, ExecutionData, ExecutionSide, OrderData};
use ports::{
    AdapterError, BrokerEvent, BrokerOrder, BrokerStatus, Execution, ExecutionAdapter, SubmitAck,
};
use rust_decimal::Decimal;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::marker::PhantomData;
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, watch};

/// The code an [`AdapterError::Rejected`] carries when the adapter itself refused the order, before anything was
/// sent: off the tick, part shares, or an intent that was sent before. IBKR's own codes are all zero or above,
/// and ibapi's own go down to -8.
pub const REFUSED_BEFORE_SENDING: i32 = -100;
/// The code for a cancel of an intent the adapter has no IBKR order for.
pub const NO_SUCH_ORDER: i32 = -101;

/// Saves an order id with its intent, before the order is sent (8.6). An error stops the order.
pub type SaveOrderId = Box<dyn Fn(IntentId, i32) -> Result<(), String> + Send + Sync>;

/// Milliseconds since the Unix epoch, for the snapshot's start time.
pub type ClockMs = Box<dyn Fn() -> i64 + Send + Sync>;

pub struct Options {
    /// The IBKR account code this environment trades, such as `DU1234567`.
    pub account: String,
    /// The largest order id saved before this start, if any (8.6).
    pub last_saved_order_id: Option<i32>,
    pub save_order_id: SaveOrderId,
    pub clock_ms: ClockMs,
}

impl Options {
    /// Options with the system clock.
    pub fn new(
        account: impl Into<String>,
        last_saved_order_id: Option<i32>,
        save_order_id: SaveOrderId,
    ) -> Self {
        Options {
            account: account.into(),
            last_saved_order_id,
            save_order_id,
            clock_ms: Box::new(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
            }),
        }
    }
}

/// Why the adapter didn't start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectError {
    Refused(Refusal),
    Gateway(GatewayError),
}

impl fmt::Display for ConnectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConnectError::Refused(r) => write!(f, "connection refused: {r}"),
            ConnectError::Gateway(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for ConnectError {}

#[derive(Default)]
struct Book {
    next_id: i32,
    by_intent: HashMap<IntentId, i32>,
    by_order: HashMap<i32, IntentId>,
    /// Every intent IBKR has an order for, with an order id or not: ibapi lists a completed order with order id
    /// -1, and IBKR may give it none, so an intent is known by its `orderRef` alone (8.8).
    at_ibkr: HashSet<IntentId>,
    /// Execution ids already reported, so a fill seen twice is reported once.
    reported: HashSet<String>,
}

impl Book {
    fn learn(&mut self, intent: IntentId, order_id: Option<i32>) {
        self.at_ibkr.insert(intent);
        if let Some(order_id) = order_id {
            self.by_intent.insert(intent, order_id);
            self.by_order.insert(order_id, intent);
            self.next_id = self.next_id.max(order_id.saturating_add(1));
        }
    }
}

/// An order's IBKR order id, if it has one: ibapi gives a completed order -1 at the top, so the order's own id is
/// read too, and neither counts unless it is above zero.
pub fn order_id_of_data(o: &OrderData) -> Option<i32> {
    [o.order_id, o.order.order_id]
        .into_iter()
        .find(|&id| id > 0)
}

pub struct IbkrAdapter<E: IbkrEnv, G: Gateway> {
    gw: G,
    account: String,
    book: Mutex<Book>,
    health: watch::Sender<Health>,
    save_order_id: SaveOrderId,
    clock_ms: ClockMs,
    _env: PhantomData<E>,
}

impl<E: IbkrEnv, G: Gateway> IbkrAdapter<E, G> {
    /// Checks the connection, learns IBKR's orders, and starts reading `updates`; fills and statuses of our
    /// orders go to `events`, the account actor's broker-event inbox.
    pub async fn start(
        gw: G,
        opts: Options,
        updates: mpsc::Receiver<Update>,
        events: mpsc::Sender<BrokerEvent>,
    ) -> Result<(Arc<Self>, tokio::task::JoinHandle<()>), ConnectError> {
        let hello = gw.hello().await;
        connect::check_hello::<E>(&opts.account, &hello).map_err(ConnectError::Refused)?;
        let config = gw.config().await.ok();
        let problems = connect::check_settings::<E>(config.as_ref());
        let first = opts
            .last_saved_order_id
            .map_or(0, |id| id.saturating_add(1));
        let adapter = Arc::new(IbkrAdapter {
            gw,
            account: opts.account,
            book: Mutex::new(Book {
                next_id: hello.next_order_id.max(first),
                ..Book::default()
            }),
            health: watch::Sender::new(Health::connected(problems)),
            save_order_id: opts.save_order_id,
            clock_ms: opts.clock_ms,
            _env: PhantomData,
        });
        adapter.learn().await.map_err(ConnectError::Gateway)?;
        let pump = tokio::spawn(adapter.clone().pump(updates, events));
        Ok((adapter, pump))
    }

    /// The adapter's view of its Gateway, as it changes.
    pub fn health(&self) -> watch::Receiver<Health> {
        self.health.subscribe()
    }

    /// The order id the next order will get.
    pub fn next_order_id(&self) -> i32 {
        self.book.lock().unwrap().next_id
    }

    /// IBKR's order id for an intent, if it has one.
    pub fn order_id_of(&self, intent: IntentId) -> Option<i32> {
        self.book.lock().unwrap().by_intent.get(&intent).copied()
    }

    /// Our intent for an IBKR order, if it is ours.
    fn intent_of_order(&self, o: &OrderData) -> Option<IntentId> {
        if o.order.account != self.account {
            return None;
        }
        IntentId::parse(&o.order.order_ref).ok()
    }

    fn intent_of_execution(&self, e: &ExecutionData) -> Option<IntentId> {
        if e.execution.account_number != self.account {
            return None;
        }
        IntentId::parse(&e.execution.order_reference).ok()
    }

    /// Maps IBKR's orders back to their intents from the snapshots, and marks the day's executions as reported:
    /// the actor asks for those itself after a restart ([`ExecutionAdapter::executions`]).
    async fn learn(&self) -> Result<(), GatewayError> {
        let open = self.gw.open_orders().await?;
        let completed = self.gw.completed_orders().await?;
        let executions = self.gw.executions().await?;
        let mut book = self.book.lock().unwrap();
        for o in completed.iter().chain(&open) {
            if let Some(i) = self.intent_of_order(o) {
                book.learn(i, order_id_of_data(o));
            }
        }
        for e in &executions {
            if self.intent_of_execution(e).is_some() {
                book.reported.insert(e.execution.execution_id.clone());
            }
        }
        Ok(())
    }

    /// Reads the hello and the settings again, after a reconnect (8.3). A refused hello stops everything until
    /// the next successful check.
    async fn recheck(&self) {
        let hello = self.gw.hello().await;
        let refusal = connect::check_hello::<E>(&self.account, &hello).err();
        let config = self.gw.config().await.ok();
        let problems = connect::check_settings::<E>(config.as_ref());
        {
            let mut book = self.book.lock().unwrap();
            book.next_id = book.next_id.max(hello.next_order_id);
        }
        let _ = self.learn().await;
        self.health.send_modify(|h| {
            h.settings = problems;
            h.refused = refusal;
        });
    }

    /// The snapshot a reconciliation matches the saved intents against (8.8): open orders first, then completed
    /// orders, executions and positions, each for this account only.
    pub async fn snapshot(&self) -> Result<Snapshot, GatewayError> {
        let started_ms = (self.clock_ms)();
        let open = self.gw.open_orders().await?;
        let completed = self.gw.completed_orders().await?;
        let executions = self.gw.executions().await?;
        let positions = self.gw.positions().await?;
        let mine = |o: &&OrderData| o.order.account == self.account;
        let mut by_symbol: HashMap<String, Decimal> = HashMap::new();
        for p in positions.iter().filter(|p| p.account == self.account) {
            let qty = from_wire(p.position)
                .ok_or_else(|| GatewayError(format!("unreadable position {}", p.position)))?;
            *by_symbol.entry(p.contract.symbol.to_string()).or_default() += qty;
        }
        Ok(Snapshot {
            open: open
                .iter()
                .filter(mine)
                .map(|o| snapshot_order(o, List::Open))
                .collect::<Result<_, _>>()?,
            completed: completed
                .iter()
                .filter(mine)
                .map(|o| snapshot_order(o, List::Completed))
                .collect::<Result<_, _>>()?,
            executions: executions
                .iter()
                .filter(|e| e.execution.account_number == self.account)
                .map(snapshot_execution)
                .collect::<Result<_, _>>()?,
            positions: by_symbol,
            started_ms,
        })
    }

    async fn pump(
        self: Arc<Self>,
        mut updates: mpsc::Receiver<Update>,
        events: mpsc::Sender<BrokerEvent>,
    ) {
        while let Some(u) = updates.recv().await {
            let event = match u {
                Update::Status(s) => {
                    let intent = self.book.lock().unwrap().by_order.get(&s.order_id).copied();
                    intent.map(|intent| BrokerEvent::Status {
                        intent,
                        status: broker_status(status_of(&s.status, List::Open)),
                    })
                }
                Update::Open(o) => {
                    if let Some(i) = self.intent_of_order(&o) {
                        self.book.lock().unwrap().learn(i, order_id_of_data(&o));
                    }
                    None
                }
                Update::Fill(e) => match (self.intent_of_execution(&e), execution(&e)) {
                    (Some(intent), Some(fill)) => {
                        let new = self
                            .book
                            .lock()
                            .unwrap()
                            .reported
                            .insert(fill.exec_id.clone());
                        new.then_some(BrokerEvent::Fill(Execution { intent, ..fill }))
                    }
                    (Some(_), None) => {
                        // A fill we can't read: the next reconciliation fetches it again.
                        self.health.send_modify(|h| h.reconcile_requests += 1);
                        None
                    }
                    (None, _) => None,
                },
                // Commissions are attached to their fills by the ledger (8.7), in B61.
                Update::Commission(_) => None,
                Update::Code { code, text, .. } => {
                    let then = {
                        let mut then = Then::Nothing;
                        self.health
                            .send_modify(|h| then = h.apply(code, codes::classify(code, &text)));
                        then
                    };
                    if then == Then::Recheck {
                        self.recheck().await;
                    }
                    None
                }
            };
            if let Some(e) = event
                && events.send(e).await.is_err()
            {
                break;
            }
        }
    }
}

/// Our status for one of ibapi's, through the exhaustive map in [`reconcile::status_of`].
pub fn status_of(kind: &ibapi::orders::OrderStatusKind, list: List) -> Status {
    reconcile::status_of(kind, list)
}

/// The account actor's coarser status. A rejected or inactive order is no longer live, so it ends like a
/// cancelled one; the reconciliation keeps the difference (8.8).
pub fn broker_status(s: Status) -> BrokerStatus {
    match s {
        Status::Working => BrokerStatus::Working,
        Status::Filled => BrokerStatus::Filled,
        Status::Cancelled | Status::Inactive => BrokerStatus::Cancelled,
        Status::Unknown => BrokerStatus::Unknown,
    }
}

fn side_of(a: &Action) -> reconcile::Side {
    match a {
        Action::Buy => reconcile::Side::Buy,
        Action::Sell | Action::SellShort | Action::SellLong => reconcile::Side::Sell,
    }
}

fn number(what: &str, f: f64) -> Result<Decimal, GatewayError> {
    from_wire(f).ok_or_else(|| GatewayError(format!("unreadable {what} {f}")))
}

/// One of IBKR's orders as the reconciliation reads it.
pub fn snapshot_order(o: &OrderData, list: List) -> Result<reconcile::BrokerOrder, GatewayError> {
    Ok(reconcile::BrokerOrder {
        order_id: order_id_of_data(o).unwrap_or(0),
        order_ref: o.order.order_ref.clone(),
        symbol: o.contract.symbol.to_string(),
        side: side_of(&o.order.action),
        order_type: o.order.order_type.clone(),
        status: status_of(&o.order_state.status, list),
        total_quantity: number("quantity", o.order.total_quantity)?,
        filled: number("filled quantity", o.order.filled_quantity)?,
        parent_id: (o.order.parent_id != 0).then_some(o.order.parent_id),
    })
}

pub fn snapshot_execution(e: &ExecutionData) -> Result<reconcile::BrokerExecution, GatewayError> {
    Ok(reconcile::BrokerExecution {
        exec_id: e.execution.execution_id.clone(),
        order_ref: e.execution.order_reference.clone(),
        symbol: e.contract.symbol.to_string(),
        side: match e.execution.side {
            ExecutionSide::Bought => reconcile::Side::Buy,
            ExecutionSide::Sold => reconcile::Side::Sell,
        },
        shares: number("shares", e.execution.shares)?,
    })
}

/// A fill for the actor, without its intent (the caller knows it). `None` when a number can't be read.
fn execution(e: &ExecutionData) -> Option<Execution> {
    Some(Execution {
        exec_id: e.execution.execution_id.clone(),
        intent: IntentId::from_u128(0),
        qty: from_wire(e.execution.shares)?,
        price: from_wire(e.execution.price)?,
    })
}

fn unavailable(e: GatewayError) -> AdapterError {
    AdapterError::Unavailable(e.to_string())
}

impl<E: IbkrEnv, G: Gateway> ExecutionAdapter<E> for IbkrAdapter<E, G> {
    async fn submit(&self, intent: &OrderIntent<E>) -> Result<SubmitAck, AdapterError> {
        {
            let h = self.health.borrow();
            if intent.spec.purpose() == Purpose::Entry {
                if let Some(why) = h.why_no_entries() {
                    return Err(AdapterError::Unavailable(format!(
                        "entries suspended: {why}"
                    )));
                }
            } else if let Some(why) = h.why_no_exits() {
                return Err(AdapterError::Unavailable(why));
            }
        }
        let order_id = {
            let mut book = self.book.lock().unwrap();
            if book.at_ibkr.contains(&intent.id) {
                return Err(AdapterError::Rejected {
                    code: REFUSED_BEFORE_SENDING,
                    message: format!(
                        "intent {} was sent before; it is never sent again",
                        intent.id
                    ),
                });
            }
            let id = book.next_id;
            let (contract, order) =
                orders::single_order(id, &self.account, intent).map_err(|e| {
                    AdapterError::Rejected {
                        code: REFUSED_BEFORE_SENDING,
                        message: format!("{e:?}"),
                    }
                })?;
            book.next_id = id.saturating_add(1);
            (id, contract, order)
        };
        let (id, contract, order) = order_id;
        (self.save_order_id)(intent.id, id).map_err(|e| {
            AdapterError::Unavailable(format!(
                "the order id wasn't saved, so the order wasn't sent: {e}"
            ))
        })?;
        self.book.lock().unwrap().learn(intent.id, Some(id));
        self.gw
            .place(id, &contract, &order)
            .await
            .map_err(unavailable)?;
        Ok(SubmitAck {
            env: E::ENV,
            intent: intent.id,
        })
    }

    async fn cancel(&self, intent: IntentId) -> Result<(), AdapterError> {
        if let Some(why) = self.health.borrow().why_no_exits() {
            return Err(AdapterError::Unavailable(why));
        }
        let Some(id) = self.order_id_of(intent) else {
            return Err(AdapterError::Rejected {
                code: NO_SUCH_ORDER,
                message: format!("no IBKR order for intent {intent}"),
            });
        };
        self.gw.cancel(id).await.map_err(unavailable)
    }

    async fn orders(&self) -> Result<Vec<BrokerOrder>, AdapterError> {
        let open = self.gw.open_orders().await.map_err(unavailable)?;
        let completed = self.gw.completed_orders().await.map_err(unavailable)?;
        // An open order wins over a completed one with the same ref (8.8).
        let mut by_intent: HashMap<IntentId, BrokerStatus> = HashMap::new();
        let mut order: Vec<IntentId> = Vec::new();
        for (list, items) in [(List::Completed, &completed), (List::Open, &open)] {
            for o in items {
                if let Some(i) = self.intent_of_order(o) {
                    if by_intent
                        .insert(i, broker_status(status_of(&o.order_state.status, list)))
                        .is_none()
                    {
                        order.push(i);
                    }
                    self.book.lock().unwrap().learn(i, order_id_of_data(o));
                }
            }
        }
        Ok(order
            .into_iter()
            .map(|intent| BrokerOrder {
                intent,
                status: by_intent[&intent],
            })
            .collect())
    }

    async fn executions(&self) -> Result<Vec<Execution>, AdapterError> {
        let all = self.gw.executions().await.map_err(unavailable)?;
        let mut out = Vec::new();
        for e in &all {
            let Some(intent) = self.intent_of_execution(e) else {
                continue;
            };
            let fill = execution(e).ok_or_else(|| {
                AdapterError::Unavailable(format!(
                    "execution {} has a number that can't be read",
                    e.execution.execution_id
                ))
            })?;
            self.book
                .lock()
                .unwrap()
                .reported
                .insert(fill.exec_id.clone());
            out.push(Execution { intent, ..fill });
        }
        Ok(out)
    }
}
