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
//! * **Statuses** map through [`crate::snapshot::status_of`], which is exhaustive over ibapi's statuses; a
//!   status it can't read counts as live.
//! * **Fills** are reported once per execution id, and only for this account's orders with one of our refs.
//! * **Message codes** update [`Health`] (8.9): a lost link stops everything, an order bug stops entries.
//!
//! Stage 5's Paper orders (B61) added:
//!
//! * **The account check before every order** (Doc 2): the account codes the Gateway reports are read again
//!   before each order, each change and each cancel. A different login sets [`Health::refused`] and nothing goes.
//! * **The entry bracket** ([`IbkrAdapter::submit_bracket`]): three order ids are saved before any leg goes, and
//!   the legs go entry, take-profit, stop with transmit off, off, on, so IBKR acts on none before it has all
//!   three (8.6). A bracket that stops part way is cancelled and none of its legs is ever sent again.
//! * **Changes** ([`IbkrAdapter::raise_stop`], [`IbkrAdapter::reprice_target`]): the same order id goes again
//!   with one price different. A stop only goes up.
//! * **Commissions** reach the actor once per execution id and never before their fill (8.7). A corrected
//!   execution is not reported as a second fill: it asks for a reconciliation, which replaces the original.
//! * **Catching up**: IBKR does not replay events, so after a reconnect (1101, 1102, 1300, -8), a stream that
//!   fell behind (-6, -7) or a code about one order, the adapter reads the lists again and reports the fills,
//!   commissions and status changes it has not reported yet.
//! * **A code about one of our orders** (201, 399, and the order bug codes) is recorded in
//!   [`Health::rejections`]; the order is reported cancelled only if IBKR no longer lists it, because the same
//!   codes also answer a change IBKR refused, which leaves the order working.
//!
//! The cash plan's conversion (part 6 of the Paper desk; Doc 8, 8.10):
//!
//! * **The conversion order** ([`IbkrAdapter::submit_fx`]) is one BUY on USD.CAD, known by a reference of its
//!   own ([`crate::fx`]). The adapter keeps its status, fills and commissions and tells the actor nothing of
//!   it; [`IbkrAdapter::fx_order`] reads them. A reference is sent once, ever.
//! * **Currency rows stay out of the stock reconciliation**: a USD.CAD order, fill or position, the cash plan's
//!   or one you placed, is not in the [`Snapshot`]. Cash is compared on its own.
//!
//! What to do with a reconciliation (re-create stops, suspend on a mismatch) is the engine's, in B62; the adapter
//! gives it the [`Snapshot`] and counts in [`Health::reconcile_requests`] each time one is due.

use crate::codes;
use crate::codes::Response;
use crate::connect::{self, Refusal};
use crate::env::IbkrEnv;
use crate::fx::{self, FxCommission, FxFill, FxOrder};
use crate::gateway::{Gateway, GatewayError, Update};
use crate::health::{Health, Rejection, Then};
use crate::orders::{self, BracketPlan, FxPlan, OrderError, from_wire};
use crate::snapshot::{self as reconcile, List, Snapshot, Status, exec_base};
use domain::{IntentId, OrderIntent, OrderType, Purpose, TimeInForce};
use ibapi::contracts::{Contract, SecurityType};
use ibapi::orders::{Action, CommissionReport, ExecutionData, ExecutionSide, Order, OrderData};
use ports::{
    AdapterError, BrokerEvent, BrokerOrder, BrokerStatus, Commission, Execution, ExecutionAdapter,
    SubmitAck,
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

/// How many commission reports are held for fills that have not arrived yet. The order client is the Gateway's
/// master client, so it also hears the commissions of orders placed by hand, which never get a fill of ours.
pub const EARLY_COMMISSIONS_HELD: usize = 1024;

/// The row of the account summary's `$LEDGER` rows read as a currency's cash. IBKR's pages name it; which rows
/// IB Canada really sends is on Doc 8's Paper test list (8.14 #21).
pub const CASH_TAG: &str = "CashBalance";

/// IBKR's cash in this account, as its `$LEDGER:USD` and `$LEDGER:CAD` rows report it (8.8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Balances {
    pub usd: Decimal,
    /// `None` when IBKR sent no CAD row.
    pub cad: Option<Decimal>,
    /// When IBKR answered, in milliseconds since the Unix epoch.
    pub at_ms: i64,
}

/// Saves an order id with its intent, before the order is sent (8.6). An error stops the order.
pub type SaveOrderId = Box<dyn Fn(IntentId, i32) -> Result<(), String> + Send + Sync>;

/// Milliseconds since the Unix epoch, for the snapshot's start time.
pub type ClockMs = Box<dyn Fn() -> i64 + Send + Sync>;

pub struct Options {
    /// The IBKR account code this environment trades, such as `DU1234567`.
    pub account: String,
    /// The largest order id saved before this start, if any (8.6).
    pub last_saved_order_id: Option<i32>,
    /// Every intent that has a saved order id from before this start. Each is treated as sent, whether IBKR
    /// lists it or not: an order whose id was saved may have left, so it is never sent again (8.6).
    pub sent_before: Vec<IntentId>,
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
            sent_before: Vec::new(),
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
    /// -1, and IBKR may give it none, so an intent is known by its `orderRef` alone (8.8). Also every intent
    /// whose order id was saved, in this run or an earlier one.
    at_ibkr: HashSet<IntentId>,
    /// Execution ids already seen, so a fill seen twice is reported once.
    reported: HashSet<String>,
    /// The execution id first seen for each base (the id before its final period). Another id with the same
    /// base is a correction (8.7), not a new fill.
    bases: HashMap<String, String>,
    /// Execution ids whose commission was passed on.
    commissioned: HashSet<String>,
    /// Commission reports that came before their fill.
    early: HashMap<String, Commission>,
    /// Each order as it stands at IBKR, as far as the adapter knows: what a change starts from.
    standing: HashMap<i32, (Contract, Order)>,
    /// The last status reported, or learned at the start, for each intent.
    last_status: HashMap<IntentId, BrokerStatus>,
    /// The conversion orders, by their reference (8.10), and each one's order id.
    fx: HashMap<String, FxOrder>,
    fx_by_order: HashMap<i32, String>,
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
                at_ibkr: opts.sent_before.iter().copied().collect(),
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
        for (intent, status) in self.statuses(&open, &completed) {
            self.book.lock().unwrap().last_status.insert(intent, status);
        }
        self.fx_absorb(&open, &completed, &executions);
        if self.fx_lacks_commissions() {
            // Without the reports the fills are still known; whoever books them estimates what is missing.
            let reports = self.gw.commissions().await.unwrap_or_default();
            self.fx_commissions(&reports);
        }
        let mut book = self.book.lock().unwrap();
        for e in &executions {
            if self.intent_of_execution(e).is_some() {
                let id = &e.execution.execution_id;
                book.reported.insert(id.clone());
                book.bases
                    .entry(exec_base(id).to_string())
                    .or_insert_with(|| id.clone());
            }
        }
        Ok(())
    }

    /// Our orders in IBKR's two lists, each with its status, in the order first seen. An open order wins over a
    /// completed one with the same ref (8.8). Each is learned on the way, and an open one is kept as it stands.
    fn statuses(
        &self,
        open: &[OrderData],
        completed: &[OrderData],
    ) -> Vec<(IntentId, BrokerStatus)> {
        let mut by_intent: HashMap<IntentId, BrokerStatus> = HashMap::new();
        let mut order: Vec<IntentId> = Vec::new();
        let mut book = self.book.lock().unwrap();
        for (list, items) in [(List::Completed, completed), (List::Open, open)] {
            for o in items {
                let Some(i) = self.intent_of_order(o) else {
                    continue;
                };
                if by_intent
                    .insert(i, broker_status(status_of(&o.order_state.status, list)))
                    .is_none()
                {
                    order.push(i);
                }
                let id = order_id_of_data(o);
                book.learn(i, id);
                if let (List::Open, Some(id)) = (list, id) {
                    book.standing
                        .insert(id, (o.contract.clone(), orders::as_sent(id, &o.order)));
                }
            }
        }
        order.into_iter().map(|i| (i, by_intent[&i])).collect()
    }

    /// One of our fills, as the events it becomes: nothing if it was seen before, nothing but a reconciliation
    /// request if it corrects an earlier one, otherwise the fill and, if it came first, its commission.
    fn take_fill(&self, e: &ExecutionData) -> Vec<BrokerEvent> {
        let Some(intent) = self.intent_of_execution(e) else {
            return Vec::new();
        };
        let Some(fill) = execution(e) else {
            // A fill we can't read: the next reconciliation fetches it again.
            self.health.send_modify(|h| h.reconcile_requests += 1);
            return Vec::new();
        };
        let mut book = self.book.lock().unwrap();
        if !book.reported.insert(fill.exec_id.clone()) {
            return Vec::new();
        }
        let base = exec_base(&fill.exec_id).to_string();
        if book.bases.contains_key(&base) {
            // A correction: the reconciliation replaces the original with it (8.7). Reported as a fill it would
            // be counted on top of the one it corrects.
            drop(book);
            self.health.send_modify(|h| h.reconcile_requests += 1);
            return Vec::new();
        }
        book.bases.insert(base, fill.exec_id.clone());
        let mut out = Vec::new();
        let early = book.early.remove(&fill.exec_id);
        if early.is_some() {
            book.commissioned.insert(fill.exec_id.clone());
        }
        out.push(BrokerEvent::Fill(Execution { intent, ..fill }));
        out.extend(early.map(BrokerEvent::Commission));
        out
    }

    /// A commission report, as the event it becomes: passed on once if its fill was reported, held if the fill
    /// has not come yet and `hold` is set, and dropped if it belongs to a correction or to nothing of ours.
    fn take_commission(&self, c: &CommissionReport, hold: bool) -> Vec<BrokerEvent> {
        let id = &c.execution_id;
        let Some(amount) = from_wire(c.commission) else {
            self.health.send_modify(|h| h.reconcile_requests += 1);
            return Vec::new();
        };
        let commission = Commission {
            exec_id: id.clone(),
            amount,
            currency: c.currency.clone(),
            realized_pnl: c.realized_pnl.and_then(from_wire),
        };
        let mut book = self.book.lock().unwrap();
        if book.commissioned.contains(id) {
            return Vec::new();
        }
        if book.bases.get(exec_base(id)) == Some(id) {
            book.commissioned.insert(id.clone());
            return vec![BrokerEvent::Commission(commission)];
        }
        if hold && !book.reported.contains(id) {
            if book.early.len() >= EARLY_COMMISSIONS_HELD {
                book.early.clear();
            }
            book.early.insert(id.clone(), commission);
        }
        Vec::new()
    }

    /// Reads IBKR's lists again and returns what the actor has not been told: fills, their commissions, and each
    /// order whose status differs from the last one reported. Also returns the intents IBKR lists. IBKR does not
    /// replay events, so this is how anything that happened while the adapter wasn't listening arrives (8.8).
    async fn catch_up(&self) -> Result<(Vec<BrokerEvent>, HashSet<IntentId>), GatewayError> {
        let open = self.gw.open_orders().await?;
        let completed = self.gw.completed_orders().await?;
        let executions = self.gw.executions().await?;
        // Without the reports the fills still arrive; a missing commission is estimated after 60 seconds (8.7).
        let commissions = self.gw.commissions().await.unwrap_or_default();
        let mut out = Vec::new();
        for e in &executions {
            out.extend(self.take_fill(e));
        }
        for c in &commissions {
            out.extend(self.take_commission(c, false));
        }
        self.fx_absorb(&open, &completed, &executions);
        self.fx_commissions(&commissions);
        let mut listed = HashSet::new();
        for (intent, status) in self.statuses(&open, &completed) {
            listed.insert(intent);
            let before = self.book.lock().unwrap().last_status.insert(intent, status);
            // An order first seen working is no news: the actor sent it.
            let first_seen_working = before.is_none() && status == BrokerStatus::Working;
            if before != Some(status) && !first_seen_working {
                out.push(BrokerEvent::Status { intent, status });
            }
        }
        Ok((out, listed))
    }

    /// Reads the hello and the settings again, after a reconnect (8.3), then catches up. A refused hello stops
    /// everything until a later check passes.
    async fn recheck(&self) -> Vec<BrokerEvent> {
        let hello = self.gw.hello().await;
        let refusal = connect::check_hello::<E>(&self.account, &hello).err();
        let config = self.gw.config().await.ok();
        let problems = connect::check_settings::<E>(config.as_ref());
        {
            let mut book = self.book.lock().unwrap();
            book.next_id = book.next_id.max(hello.next_order_id);
        }
        let events = self.catch_up().await.map(|(e, _)| e).unwrap_or_default();
        self.health.send_modify(|h| {
            h.settings = problems;
            h.refused = refusal;
        });
        events
    }

    /// Reads the account codes the Gateway reports and refuses unless ours is among them (Doc 2: "again before
    /// every order"). A failed check stops everything; a later one that passes lets orders go again.
    async fn check_account(&self) -> Result<(), AdapterError> {
        let hello = self.gw.hello().await;
        match connect::check_hello::<E>(&self.account, &hello) {
            Ok(()) => {
                self.health.send_if_modified(|h| h.refused.take().is_some());
                Ok(())
            }
            Err(r) => {
                let why = format!("the account check failed, so nothing was sent: {r}");
                self.health.send_modify(|h| h.refused = Some(r));
                Err(AdapterError::Unavailable(why))
            }
        }
    }

    /// Sends an entry with its take-profit and stop as one IBKR bracket (8.6). All three order ids are saved
    /// before the first leg goes. The entry and the take-profit go with transmit off and the stop with it on, so
    /// IBKR acts on none of them before it has all three. If a leg can't be sent, it and the legs already sent
    /// are cancelled, a reconciliation is asked for, and none of the three intents is ever sent again.
    pub async fn submit_bracket(
        &self,
        entry: &OrderIntent<E>,
        target: &OrderIntent<E>,
        stop: &OrderIntent<E>,
    ) -> Result<[SubmitAck; 3], AdapterError> {
        self.check_account().await?;
        if let Some(why) = self.health.borrow().why_no_entries() {
            return Err(AdapterError::Unavailable(format!(
                "entries suspended: {why}"
            )));
        }
        let (entry_limit, take_profit, stop_price) = bracket_prices(entry, target, stop)?;
        let intents = [entry.id, target.id, stop.id];
        let refs = intents.map(|i| i.to_string());
        let legs = {
            let mut book = self.book.lock().unwrap();
            if let Some(i) = intents.iter().find(|i| book.at_ibkr.contains(i)) {
                return Err(refused(format!(
                    "intent {i} was sent before; it is never sent again"
                )));
            }
            let legs = orders::entry_bracket(&BracketPlan {
                first_order_id: book.next_id,
                account: &self.account,
                intent_ids: [&refs[0], &refs[1], &refs[2]],
                qty: entry.spec.qty(),
                entry_limit,
                take_profit,
                stop: stop_price,
            })
            .map_err(|e| refused(format!("{e:?}")))?;
            book.next_id = book.next_id.saturating_add(3);
            legs
        };
        let contract = Contract::stock(entry.symbol.as_str()).build();
        for (intent, leg) in intents.iter().zip(&legs) {
            (self.save_order_id)(*intent, leg.order_id).map_err(|e| {
                AdapterError::Unavailable(format!(
                    "an order id wasn't saved, so no leg of the bracket was sent: {e}"
                ))
            })?;
            self.book.lock().unwrap().learn(*intent, Some(leg.order_id));
        }
        for (k, leg) in legs.iter().enumerate() {
            // The first leg follows the check above; each later one gets its own.
            if k > 0
                && let Err(e) = self.check_account().await
            {
                // Another login now: a cancel would go to the wrong account, so nothing more is sent.
                self.forget_standing(&legs);
                self.health.send_modify(|h| h.reconcile_requests += 1);
                return Err(e);
            }
            if let Err(e) = self.gw.place(leg.order_id, &contract, leg).await {
                // The failed leg too: it may have left all the same.
                for sent in &legs[..=k] {
                    let _ = self.gw.cancel(sent.order_id).await;
                }
                self.forget_standing(&legs);
                self.health.send_modify(|h| h.reconcile_requests += 1);
                return Err(AdapterError::Unavailable(format!(
                    "leg {} of 3 of the bracket wasn't sent ({e}); it and the legs before it were cancelled and \
                     none is sent again",
                    k + 1
                )));
            }
            self.book
                .lock()
                .unwrap()
                .standing
                .insert(leg.order_id, (contract.clone(), leg.clone()));
        }
        Ok(intents.map(|intent| SubmitAck {
            env: E::ENV,
            intent,
        }))
    }

    /// A bracket that stopped part way has no order a change could start from: to IBKR, a leg's order id sent
    /// again after its cancel would be a new order. If IBKR lists a leg after all, it is learned from the list.
    fn forget_standing(&self, legs: &[Order]) {
        let mut book = self.book.lock().unwrap();
        for leg in legs {
            book.standing.remove(&leg.order_id);
        }
    }

    /// Moves a working stop up: the same order id goes again with the new stop price (8.6). A lower stop is
    /// refused before anything is sent (Doc 5).
    pub async fn raise_stop(
        &self,
        intent: IntentId,
        new_stop: Decimal,
    ) -> Result<(), AdapterError> {
        self.change(intent, |o| orders::raise_stop(o, new_stop))
            .await
    }

    /// Moves a working take-profit to another limit price, for the exit that re-prices it towards the bid (8.6).
    /// Its type stays a limit.
    pub async fn reprice_target(
        &self,
        intent: IntentId,
        new_limit: Decimal,
    ) -> Result<(), AdapterError> {
        self.change(intent, |o| orders::reprice_limit(o, new_limit))
            .await
    }

    /// Makes a working stop or take-profit smaller, for an entry that filled only in part (Doc 5). The same
    /// order id goes again with the new quantity and nothing else changed (8.6). A larger size is refused before
    /// anything is sent.
    pub async fn resize(&self, intent: IntentId, new_qty: Decimal) -> Result<(), AdapterError> {
        self.change(intent, |o| orders::resize(o, new_qty)).await
    }

    async fn change(
        &self,
        intent: IntentId,
        f: impl FnOnce(&Order) -> Result<Order, OrderError>,
    ) -> Result<(), AdapterError> {
        self.check_account().await?;
        if let Some(why) = self.health.borrow().why_no_exits() {
            return Err(AdapterError::Unavailable(why));
        }
        let (id, contract, order) = {
            let book = self.book.lock().unwrap();
            let no_order = |why: &str| AdapterError::Rejected {
                code: NO_SUCH_ORDER,
                message: format!("intent {intent} {why}"),
            };
            let id = *book
                .by_intent
                .get(&intent)
                .ok_or_else(|| no_order("has no IBKR order"))?;
            if matches!(
                book.last_status.get(&intent),
                Some(BrokerStatus::Filled | BrokerStatus::Cancelled)
            ) {
                return Err(no_order("is no longer working at IBKR"));
            }
            let (contract, current) = book
                .standing
                .get(&id)
                .ok_or_else(|| no_order("has an order the adapter has not seen open"))?;
            let order = f(current).map_err(|e| refused(format!("{e:?}")))?;
            (id, contract.clone(), order)
        };
        if let Err(e) = self.gw.place(id, &contract, &order).await {
            // It may have left all the same: the next reconciliation says where the order stands.
            self.health.send_modify(|h| h.reconcile_requests += 1);
            return Err(unavailable(e));
        }
        self.book
            .lock()
            .unwrap()
            .standing
            .insert(id, (contract, order));
        Ok(())
    }

    /// The commissions IBKR reports for our fills of the day, for the actor to attach after a restart, as it
    /// asks for the day's executions ([`ExecutionAdapter::executions`]). One per execution id.
    pub async fn commissions(&self) -> Result<Vec<Commission>, AdapterError> {
        // The fills first, so a report is matched to its own fill.
        let ours: HashSet<String> = self
            .executions()
            .await?
            .into_iter()
            .map(|e| e.exec_id)
            .collect();
        let reports = self.gw.commissions().await.map_err(unavailable)?;
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for c in reports {
            if !ours.contains(&c.execution_id) || !seen.insert(c.execution_id.clone()) {
                continue;
            }
            let amount = from_wire(c.commission).ok_or_else(|| {
                AdapterError::Unavailable(format!(
                    "the commission for {} can't be read",
                    c.execution_id
                ))
            })?;
            self.book
                .lock()
                .unwrap()
                .commissioned
                .insert(c.execution_id.clone());
            out.push(Commission {
                exec_id: c.execution_id,
                amount,
                currency: c.currency,
                realized_pnl: c.realized_pnl.and_then(from_wire),
            });
        }
        Ok(out)
    }

    /// A message code about one order. For one of ours that IBKR rejected or called malformed, the code is
    /// recorded and the lists are read: the order is reported cancelled only when IBKR no longer lists it, since
    /// the same codes answer a refused change, which leaves the order working.
    async fn order_code(&self, order_id: i32, code: i32, text: &str) -> Vec<BrokerEvent> {
        let Some(intent) = self.book.lock().unwrap().by_order.get(&order_id).copied() else {
            return Vec::new();
        };
        self.health.send_modify(|h| {
            h.reconcile_requests += 1;
            h.reject(Rejection {
                intent,
                order_id,
                code,
                text: text.to_string(),
            });
        });
        let Ok((mut events, listed)) = self.catch_up().await else {
            return Vec::new();
        };
        if !listed.contains(&intent) {
            let status = BrokerStatus::Cancelled;
            if self.book.lock().unwrap().last_status.insert(intent, status) != Some(status) {
                events.push(BrokerEvent::Status { intent, status });
            }
        }
        events
    }

    /// The snapshot a reconciliation matches the saved intents against (8.8): open orders first, then completed
    /// orders, executions and positions, each for this account only.
    pub async fn snapshot(&self) -> Result<Snapshot, GatewayError> {
        let started_ms = (self.clock_ms)();
        let open = self.gw.open_orders().await?;
        let completed = self.gw.completed_orders().await?;
        let executions = self.gw.executions().await?;
        let positions = self.gw.positions().await?;
        // Currency rows are not stocks: a conversion changes cash, which is compared on its own (8.10).
        let mine = |o: &&OrderData| o.order.account == self.account && !is_currency(&o.contract);
        let mut by_symbol: HashMap<String, Decimal> = HashMap::new();
        for p in positions
            .iter()
            .filter(|p| p.account == self.account && !is_currency(&p.contract))
        {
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
                .filter(|e| e.execution.account_number == self.account && !is_currency(&e.contract))
                .map(snapshot_execution)
                .collect::<Result<_, _>>()?,
            positions: by_symbol,
            started_ms,
        })
    }

    /// IBKR's cash for this account, asked for now. Entries spend the lower of this and the ledger, and nothing
    /// when it can't be read (Doc 7, R20; 8.8). Asked for afresh each time rather than kept as an open
    /// subscription: a subscription's first reply carries every row, so the figure is never older than its reply.
    pub async fn cash(&self) -> Result<Balances, GatewayError> {
        let rows = self.gw.ledger().await?;
        let at_ms = (self.clock_ms)();
        let of = |currency: &str| -> Result<Option<Decimal>, GatewayError> {
            rows.iter()
                .find(|r| r.account == self.account && r.tag == CASH_TAG && r.currency == currency)
                .map(|r| {
                    r.value.trim().parse::<Decimal>().map_err(|_| {
                        GatewayError(format!("unreadable {currency} cash {:?}", r.value))
                    })
                })
                .transpose()
        };
        let usd = of("USD")?
            .ok_or_else(|| GatewayError("IBKR sent no USD cash row for this account".into()))?;
        Ok(Balances {
            usd,
            cad: of("CAD")?,
            at_ms,
        })
    }

    // ------------------------------------------------------------------ the conversion order (8.10)

    /// USD.CAD's price increment, from IBKR's contract details.
    pub async fn fx_tick(&self) -> Result<Decimal, AdapterError> {
        let tick = self.gw.usd_cad_tick().await.map_err(unavailable)?;
        from_wire(tick)
            .filter(|t| *t > Decimal::ZERO)
            .ok_or_else(|| {
                AdapterError::Unavailable(format!("IBKR's USD.CAD tick {tick} can't be used"))
            })
    }

    /// A conversion order as the adapter knows it now, by its reference.
    pub fn fx_order(&self, reference: &str) -> Option<FxOrder> {
        self.book.lock().unwrap().fx.get(reference).cloned()
    }

    /// Sends the conversion: a Day BUY limit of `usd` on USD.CAD at `limit` CAD for one USD (8.10). The account
    /// is checked first, as before every order, and nothing goes while entries are suspended. A reference that
    /// was sent before, in this run or as IBKR lists it, is never sent again.
    pub async fn submit_fx(
        &self,
        reference: &str,
        usd: Decimal,
        limit: Decimal,
        tick: Decimal,
    ) -> Result<(), AdapterError> {
        if !fx::is_fx_ref(reference) {
            return Err(refused(format!(
                "{reference} is not a conversion's reference"
            )));
        }
        self.check_account().await?;
        if let Some(why) = self.health.borrow().why_no_entries() {
            return Err(AdapterError::Unavailable(format!(
                "entries suspended: {why}"
            )));
        }
        let (id, contract, order) = {
            let mut book = self.book.lock().unwrap();
            if book.fx.contains_key(reference) {
                return Err(refused(format!(
                    "the conversion {reference} was sent before; it is never sent again"
                )));
            }
            let id = book.next_id;
            let (contract, order) = orders::buy_usd(&FxPlan {
                order_id: id,
                account: &self.account,
                intent_id: reference,
                usd,
                limit_cad_per_usd: limit,
                tick,
            })
            .map_err(|e| refused(format!("{e:?}")))?;
            book.next_id = id.saturating_add(1);
            // Known before it goes: whatever happens to the send, this reference is not sent again.
            let mut o = FxOrder::new(reference);
            o.order_id = Some(id);
            o.status = BrokerStatus::Working;
            o.usd = Some(usd);
            o.limit = Some(limit);
            book.fx.insert(reference.to_string(), o);
            book.fx_by_order.insert(id, reference.to_string());
            (id, contract, order)
        };
        if let Err(e) = self.gw.place(id, &contract, &order).await {
            // It may have left all the same: a cancel follows it, and the lists say what became of it.
            let _ = self.gw.cancel(id).await;
            let mut book = self.book.lock().unwrap();
            if let Some(o) = book.fx.get_mut(reference) {
                o.cancel_asked = true;
                o.rejected = Some(format!("it wasn't sent: {e}"));
            }
            return Err(unavailable(e));
        }
        self.book
            .lock()
            .unwrap()
            .standing
            .insert(id, (contract, order));
        Ok(())
    }

    /// Sends the conversion again with another limit: the same order id, so IBKR changes the order (8.6).
    pub async fn reprice_fx(
        &self,
        reference: &str,
        limit: Decimal,
        tick: Decimal,
    ) -> Result<(), AdapterError> {
        self.check_account().await?;
        if let Some(why) = self.health.borrow().why_no_exits() {
            return Err(AdapterError::Unavailable(why));
        }
        let (id, contract, order) = {
            let book = self.book.lock().unwrap();
            let Some(o) = book.fx.get(reference) else {
                return Err(AdapterError::Rejected {
                    code: NO_SUCH_ORDER,
                    message: format!("no conversion {reference}"),
                });
            };
            if o.ended() || o.cancel_asked {
                return Err(refused(format!(
                    "the conversion {reference} is over; its price can't change"
                )));
            }
            let standing = o
                .order_id
                .and_then(|id| book.standing.get(&id).map(|s| (id, s)));
            let Some((id, (contract, sent))) = standing else {
                return Err(AdapterError::Rejected {
                    code: NO_SUCH_ORDER,
                    message: format!("no order to change for the conversion {reference}"),
                });
            };
            let wire = orders::fx_limit(limit, tick).map_err(|e| refused(format!("{e:?}")))?;
            let order = Order {
                limit_price: Some(wire),
                transmit: true,
                ..sent.clone()
            };
            (id, contract.clone(), order)
        };
        self.gw
            .place(id, &contract, &order)
            .await
            .map_err(unavailable)?;
        let mut book = self.book.lock().unwrap();
        book.standing.insert(id, (contract, order));
        if let Some(o) = book.fx.get_mut(reference) {
            o.limit = Some(limit);
        }
        Ok(())
    }

    /// Asks IBKR to cancel the conversion. Done only when its status says so.
    pub async fn cancel_fx(&self, reference: &str) -> Result<(), AdapterError> {
        self.check_account().await?;
        if let Some(why) = self.health.borrow().why_no_exits() {
            return Err(AdapterError::Unavailable(why));
        }
        let id = {
            let book = self.book.lock().unwrap();
            book.fx.get(reference).and_then(|o| o.order_id)
        };
        let Some(id) = id else {
            return Err(AdapterError::Rejected {
                code: NO_SUCH_ORDER,
                message: format!("no IBKR order for the conversion {reference}"),
            });
        };
        self.gw.cancel(id).await.map_err(unavailable)?;
        if let Some(o) = self.book.lock().unwrap().fx.get_mut(reference) {
            o.cancel_asked = true;
        }
        Ok(())
    }

    /// Reads IBKR's lists for the conversion orders: their status, fills and commissions. IBKR does not replay
    /// events, so this is how a conversion that changed while nobody listened is known again. An order that was
    /// rejected or cancelled and is in neither list any more has ended.
    pub async fn fx_refresh(&self) -> Result<(), GatewayError> {
        let open = self.gw.open_orders().await?;
        let completed = self.gw.completed_orders().await?;
        let executions = self.gw.executions().await?;
        self.fx_absorb(&open, &completed, &executions);
        if self.fx_lacks_commissions() {
            let reports = self.gw.commissions().await?;
            self.fx_commissions(&reports);
        }
        let listed: HashSet<&str> = open
            .iter()
            .chain(&completed)
            .filter(|o| self.is_our_fx(&o.order.account, &o.order.order_ref))
            .map(|o| o.order.order_ref.as_str())
            .collect();
        let mut book = self.book.lock().unwrap();
        for o in book.fx.values_mut() {
            if !o.ended()
                && (o.cancel_asked || o.rejected.is_some())
                && !listed.contains(o.reference.as_str())
            {
                o.status = BrokerStatus::Cancelled;
            }
        }
        Ok(())
    }

    fn is_our_fx(&self, account: &str, order_ref: &str) -> bool {
        account == self.account && fx::is_fx_ref(order_ref)
    }

    /// One of IBKR's orders, if it is a conversion of this account: its id, status, size and limit. An open
    /// order wins over a completed one, as for the desk's own orders (8.8).
    fn fx_listed(&self, o: &OrderData, list: List) {
        if !self.is_our_fx(&o.order.account, &o.order.order_ref) {
            return;
        }
        let mut book = self.book.lock().unwrap();
        let id = order_id_of_data(o);
        if let Some(id) = id {
            book.next_id = book.next_id.max(id.saturating_add(1));
            book.fx_by_order.insert(id, o.order.order_ref.clone());
            if list == List::Open {
                book.standing
                    .insert(id, (o.contract.clone(), orders::as_sent(id, &o.order)));
            }
        }
        let entry = book
            .fx
            .entry(o.order.order_ref.clone())
            .or_insert_with(|| FxOrder::new(&o.order.order_ref));
        entry.order_id = id.or(entry.order_id);
        entry.status = broker_status(status_of(&o.order_state.status, list));
        // A completed order lists its unfilled part as the total (8.8), so only an open one says the size.
        if list == List::Open {
            entry.usd = from_wire(o.order.total_quantity).or(entry.usd);
        }
        entry.limit = o.order.limit_price.and_then(from_wire).or(entry.limit);
    }

    /// One of IBKR's fills, if it is a conversion's: kept once per execution, a correction in place of the fill
    /// it corrects (8.7). True when it was a conversion's, read or not.
    fn fx_fill(&self, e: &ExecutionData) -> bool {
        let x = &e.execution;
        if !self.is_our_fx(&x.account_number, &x.order_reference) {
            return false;
        }
        let (Some(usd), Some(rate)) = (from_wire(x.shares), from_wire(x.price)) else {
            // Unreadable: the next read of the lists brings it again.
            return true;
        };
        let mut book = self.book.lock().unwrap();
        let early = book.early.remove(&x.execution_id).map(|c| FxCommission {
            amount: c.amount,
            currency: c.currency,
        });
        let o = book
            .fx
            .entry(x.order_reference.clone())
            .or_insert_with(|| FxOrder::new(&x.order_reference));
        let base = exec_base(&x.execution_id);
        match o.fills.iter_mut().find(|f| exec_base(&f.exec_id) == base) {
            Some(f) if f.exec_id.as_str() >= x.execution_id.as_str() => {}
            Some(f) => {
                *f = FxFill {
                    exec_id: x.execution_id.clone(),
                    usd,
                    rate,
                    commission: early,
                };
            }
            None => o.fills.push(FxFill {
                exec_id: x.execution_id.clone(),
                usd,
                rate,
                commission: early,
            }),
        }
        true
    }

    fn fx_absorb(&self, open: &[OrderData], completed: &[OrderData], executions: &[ExecutionData]) {
        for o in completed {
            self.fx_listed(o, List::Completed);
        }
        for o in open {
            self.fx_listed(o, List::Open);
        }
        for e in executions {
            self.fx_fill(e);
        }
    }

    fn fx_lacks_commissions(&self) -> bool {
        let book = self.book.lock().unwrap();
        book.fx.values().any(|o| !o.commissions_in())
    }

    /// Commission reports, each given to the conversion fill it is for, if there is one.
    fn fx_commissions(&self, reports: &[CommissionReport]) {
        let mut book = self.book.lock().unwrap();
        for c in reports {
            let Some(amount) = from_wire(c.commission) else {
                continue;
            };
            if let Some(f) = book
                .fx
                .values_mut()
                .flat_map(|o| o.fills.iter_mut())
                .find(|f| f.exec_id == c.execution_id)
            {
                f.commission = Some(FxCommission {
                    amount,
                    currency: c.currency.clone(),
                });
            }
        }
    }

    /// IBKR's words about a conversion it rejected, or a change to one. True when the order is a conversion.
    fn fx_rejected(&self, order_id: i32, code: i32, text: &str) -> bool {
        let mut book = self.book.lock().unwrap();
        let Some(reference) = book.fx_by_order.get(&order_id).cloned() else {
            return false;
        };
        if let Some(o) = book.fx.get_mut(&reference) {
            o.rejected = Some(format!("{code}: {text}"));
        }
        true
    }

    async fn pump(
        self: Arc<Self>,
        mut updates: mpsc::Receiver<Update>,
        events: mpsc::Sender<BrokerEvent>,
    ) {
        while let Some(u) = updates.recv().await {
            let out = match u {
                Update::Status(s) => {
                    let mut book = self.book.lock().unwrap();
                    if let Some(reference) = book.fx_by_order.get(&s.order_id).cloned()
                        && let Some(o) = book.fx.get_mut(&reference)
                    {
                        o.status = broker_status(status_of(&s.status, List::Open));
                    }
                    let intent = book.by_order.get(&s.order_id).copied();
                    intent
                        .map(|intent| {
                            let status = broker_status(status_of(&s.status, List::Open));
                            book.last_status.insert(intent, status);
                            BrokerEvent::Status { intent, status }
                        })
                        .into_iter()
                        .collect()
                }
                Update::Open(o) => {
                    self.fx_listed(&o, List::Open);
                    if let Some(i) = self.intent_of_order(&o) {
                        let id = order_id_of_data(&o);
                        let mut book = self.book.lock().unwrap();
                        book.learn(i, id);
                        if let Some(id) = id {
                            book.standing
                                .insert(id, (o.contract.clone(), orders::as_sent(id, &o.order)));
                        }
                    }
                    Vec::new()
                }
                Update::Fill(e) => {
                    if !self.fx_fill(&e) {
                        self.take_fill(&e)
                    } else {
                        Vec::new()
                    }
                }
                Update::Commission(c) => {
                    // A report that comes before its fill is held, a conversion's too.
                    self.fx_commissions(std::slice::from_ref(&c));
                    self.take_commission(&c, true)
                }
                Update::Code {
                    code,
                    text,
                    order_id,
                } => {
                    let response = codes::classify(code, &text);
                    let mut then = Then::Nothing;
                    self.health.send_modify(|h| then = h.apply(code, response));
                    match (then, response, order_id) {
                        (Then::Recheck, _, _) => self.recheck().await,
                        (Then::Reconcile | Then::ReconcileOrder, _, _) => {
                            self.catch_up().await.map(|(e, _)| e).unwrap_or_default()
                        }
                        (Then::Nothing, Response::OrderRejected | Response::OrderBug, Some(id)) => {
                            if self.fx_rejected(id, code, &text) {
                                let _ = self.fx_refresh().await;
                            }
                            self.order_code(id, code, &text).await
                        }
                        (Then::Nothing, _, _) => Vec::new(),
                    }
                }
            };
            for e in out {
                if events.send(e).await.is_err() {
                    return;
                }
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

/// A currency pair, such as USD.CAD: not a stock, so not part of the stock reconciliation.
pub fn is_currency(c: &Contract) -> bool {
    c.security_type == SecurityType::ForexPair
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

fn refused(message: String) -> AdapterError {
    AdapterError::Rejected {
        code: REFUSED_BEFORE_SENDING,
        message,
    }
}

/// The entry limit, the take-profit and the stop of three intents that make one bracket: a Day limit entry, and
/// a GTC limit take-profit and a GTC stop for the same stock and the same shares. Anything else is refused, so
/// what IBKR receives is what was saved.
fn bracket_prices<E: domain::EnvKind>(
    entry: &OrderIntent<E>,
    target: &OrderIntent<E>,
    stop: &OrderIntent<E>,
) -> Result<(Decimal, Decimal, Decimal), AdapterError> {
    let no = |why: &str| Err(refused(format!("not a bracket: {why}")));
    if entry.id == target.id || entry.id == stop.id || target.id == stop.id {
        return no("two legs share an intent");
    }
    if target.symbol != entry.symbol || stop.symbol != entry.symbol {
        return no("the legs are for different stocks");
    }
    if target.spec.qty() != entry.spec.qty() || stop.spec.qty() != entry.spec.qty() {
        return no("the legs are for different numbers of shares");
    }
    let leg = |i: &OrderIntent<E>, purpose, tif| i.spec.purpose() == purpose && i.spec.tif() == tif;
    if !leg(entry, Purpose::Entry, TimeInForce::Day)
        || !leg(target, Purpose::Target, TimeInForce::Gtc)
        || !leg(stop, Purpose::Stop, TimeInForce::Gtc)
    {
        return no("it needs a Day entry, a GTC take-profit and a GTC stop, in that order");
    }
    match (
        entry.spec.order_type(),
        target.spec.order_type(),
        stop.spec.order_type(),
    ) {
        (
            OrderType::Limit { limit: entry },
            OrderType::Limit { limit: target },
            OrderType::Stop { stop },
        ) => Ok((entry, target, stop)),
        _ => no("it needs a limit entry, a limit take-profit and a stop"),
    }
}

impl<E: IbkrEnv, G: Gateway> ports::BracketAdapter<E> for IbkrAdapter<E, G> {
    async fn submit_bracket(
        &self,
        entry: &OrderIntent<E>,
        target: &OrderIntent<E>,
        stop: &OrderIntent<E>,
    ) -> Result<[SubmitAck; 3], AdapterError> {
        IbkrAdapter::submit_bracket(self, entry, target, stop).await
    }

    async fn raise_stop(&self, intent: IntentId, new_stop: Decimal) -> Result<(), AdapterError> {
        IbkrAdapter::raise_stop(self, intent, new_stop).await
    }

    async fn reprice_target(
        &self,
        intent: IntentId,
        new_limit: Decimal,
    ) -> Result<(), AdapterError> {
        IbkrAdapter::reprice_target(self, intent, new_limit).await
    }

    async fn resize(&self, intent: IntentId, new_qty: Decimal) -> Result<(), AdapterError> {
        IbkrAdapter::resize(self, intent, new_qty).await
    }
}

impl<E: IbkrEnv, G: Gateway> ExecutionAdapter<E> for IbkrAdapter<E, G> {
    async fn submit(&self, intent: &OrderIntent<E>) -> Result<SubmitAck, AdapterError> {
        self.check_account().await?;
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
        // Only an order that left can be changed: sent again after a failed send, its id would be a new order.
        self.book
            .lock()
            .unwrap()
            .standing
            .insert(id, (contract, order));
        Ok(SubmitAck {
            env: E::ENV,
            intent: intent.id,
        })
    }

    async fn cancel(&self, intent: IntentId) -> Result<(), AdapterError> {
        self.check_account().await?;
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
        Ok(self
            .statuses(&open, &completed)
            .into_iter()
            .map(|(intent, status)| BrokerOrder { intent, status })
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
            let first = {
                let mut book = self.book.lock().unwrap();
                book.reported.insert(fill.exec_id.clone());
                book.bases
                    .entry(exec_base(&fill.exec_id).to_string())
                    .or_insert_with(|| fill.exec_id.clone())
                    == &fill.exec_id
            };
            // A correction is not a second fill (8.7): the reconciliation replaces the original with it.
            if first {
                out.push(Execution { intent, ..fill });
            }
        }
        Ok(out)
    }
}
