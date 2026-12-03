use crate::fault::{FaultPoint, Faults, NoFaults};
use crate::outbox::{IntentState, MemOutbox, Outbox, OutboxError};
use domain::{AccountId, Env, EnvKind, IntentId, OrderIntent, Purpose, Side, Symbol};
use ports::{
    AdapterError, BracketAdapter, BrokerEvent, BrokerStatus, Execution, ExecutionAdapter, SubmitAck,
};
use rust_decimal::Decimal;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot, watch};

/// Entries waiting for the actor (Doc 2). When it is full an entry is refused as [`PlaceError::Busy`] and the bot
/// tries again on the next bar.
pub const ENTRY_INBOX: usize = 256;
/// Exits, stops, halts and resumes: read before any entry, and the sender waits rather than drop one.
pub const PRIORITY_INBOX: usize = 256;
/// Fills and status changes from the adapter, which waits rather than drop one.
pub const BROKER_INBOX: usize = 4096;

/// Why an order wasn't sent, or wasn't accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaceError<E: EnvKind> {
    /// The order is for another account of the same environment. It never reaches the adapter.
    WrongAccount {
        actor: AccountId<E>,
        intent: AccountId<E>,
    },
    /// Entries are halted for this account.
    Halted,
    /// The entry inbox is full.
    Busy,
    /// The account's actor has stopped: the account is suspended until it is reconciled (Doc 2, Supervision).
    Suspended,
    /// The intent couldn't be committed, so nothing was sent.
    Outbox(OutboxError),
    /// The adapter refused it, or couldn't be reached.
    Adapter(AdapterError),
}

impl<E: EnvKind> fmt::Display for PlaceError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlaceError::WrongAccount { actor, intent } => write!(
                f,
                "the order is for {} account {intent}, but this actor sends for {actor}",
                E::ENV
            ),
            PlaceError::Halted => write!(f, "entries are halted for this account"),
            PlaceError::Busy => write!(f, "the account's entry inbox is full"),
            PlaceError::Suspended => write!(f, "the account is suspended"),
            PlaceError::Outbox(e) => write!(f, "{e}; nothing was sent"),
            PlaceError::Adapter(e) => write!(f, "{e}"),
        }
    }
}

impl<E: EnvKind> std::error::Error for PlaceError<E> {}

/// What a restart found and did (Doc 2, "save before acting"; Stage 4, S4.5).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Recovery {
    /// Saved before the crash and found at the broker: tracked, not sent again.
    pub adopted: Vec<IntentId>,
    /// Saved before the crash and unknown to the broker: marked never sent, and never resent.
    pub never_sent: Vec<IntentId>,
    /// Fills the broker reported that weren't recorded yet.
    pub fills_applied: usize,
    /// Fills the broker reported again that were already recorded: not applied a second time.
    pub fills_already_applied: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoverError {
    Outbox(OutboxError),
    Adapter(AdapterError),
}

impl fmt::Display for RecoverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RecoverError::Outbox(e) => write!(f, "{e}"),
            RecoverError::Adapter(e) => write!(f, "the broker couldn't be asked: {e}"),
        }
    }
}

impl std::error::Error for RecoverError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpawnError {
    /// A build with the fault-injection feature never trades Live (Doc 13, 13.7).
    FaultInjectionBuild,
}

impl fmt::Display for SpawnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SpawnError::FaultInjectionBuild => {
                write!(
                    f,
                    "this is a fault-injection build, which refuses to start Live"
                )
            }
        }
    }
}

impl std::error::Error for SpawnError {}

/// The single sender of orders for one account, and the only writer of its orders and positions (Doc 2). The bound
/// `A: ExecutionAdapter<E>` is what keeps environments apart: an actor can only be built with an adapter for its
/// own environment.
///
/// Every intent is committed to the outbox before the adapter sees it, and every execution before positions
/// change, so after a crash [`AccountActor::recover`] never sends an entry twice or applies a fill twice.
pub struct AccountActor<
    E: EnvKind,
    A: ExecutionAdapter<E>,
    O: Outbox<E> = MemOutbox<E>,
    F: Faults = NoFaults,
> {
    account: AccountId<E>,
    adapter: A,
    outbox: O,
    faults: F,
    intents: HashMap<IntentId, (OrderIntent<E>, IntentState)>,
    filled: HashMap<IntentId, Decimal>,
    positions: BTreeMap<Symbol, Decimal>,
    applied: HashSet<String>,
    unknown_fills: usize,
    halted: bool,
    first_fill_seen: bool,
}

impl<E: EnvKind, A: ExecutionAdapter<E>, O: Outbox<E>, F: Faults> fmt::Debug
    for AccountActor<E, A, O, F>
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccountActor")
            .field("env", &E::ENV)
            .field("account", &self.account)
            .field("halted", &self.halted)
            .field("positions", &self.positions)
            .finish_non_exhaustive()
    }
}

impl<E: EnvKind, A: ExecutionAdapter<E>> AccountActor<E, A> {
    /// An actor with an in-memory outbox and no crash points.
    pub fn new(account: AccountId<E>, adapter: A) -> Self {
        AccountActor {
            account,
            adapter,
            outbox: MemOutbox::new(),
            faults: NoFaults,
            intents: HashMap::new(),
            filled: HashMap::new(),
            positions: BTreeMap::new(),
            applied: HashSet::new(),
            unknown_fills: 0,
            halted: false,
            first_fill_seen: false,
        }
    }
}

impl<E: EnvKind, A: ExecutionAdapter<E>, O: Outbox<E>, F: Faults> AccountActor<E, A, O, F> {
    /// At a start, for an account whose books are kept elsewhere than in this actor's outbox: the shares the
    /// books hold, the orders still open with what each has filled, and the ids of every execution the books
    /// have. From then on a fill of one of those orders moves the position, and an execution the books have
    /// already is not applied again when the broker reports it once more. Use it before the first order.
    pub fn resume_with(
        &mut self,
        positions: BTreeMap<Symbol, Decimal>,
        open: impl IntoIterator<Item = (OrderIntent<E>, Decimal)>,
        applied: impl IntoIterator<Item = String>,
    ) {
        self.positions = positions;
        self.positions.retain(|_, q| !q.is_zero());
        for (intent, filled) in open {
            if !filled.is_zero() {
                self.filled.insert(intent.id, filled);
            }
            self.intents.insert(intent.id, (intent, IntentState::Sent));
        }
        self.applied.extend(applied);
    }

    /// The same actor with another outbox. Use it before the first order.
    pub fn with_outbox<O2: Outbox<E>>(self, outbox: O2) -> AccountActor<E, A, O2, F> {
        AccountActor {
            account: self.account,
            adapter: self.adapter,
            outbox,
            faults: self.faults,
            intents: self.intents,
            filled: self.filled,
            positions: self.positions,
            applied: self.applied,
            unknown_fills: self.unknown_fills,
            halted: self.halted,
            first_fill_seen: self.first_fill_seen,
        }
    }

    /// The same actor with another crash-point hook.
    pub fn with_faults<F2: Faults>(self, faults: F2) -> AccountActor<E, A, O, F2> {
        AccountActor {
            account: self.account,
            adapter: self.adapter,
            outbox: self.outbox,
            faults,
            intents: self.intents,
            filled: self.filled,
            positions: self.positions,
            applied: self.applied,
            unknown_fills: self.unknown_fills,
            halted: self.halted,
            first_fill_seen: self.first_fill_seen,
        }
    }

    pub fn account(&self) -> AccountId<E> {
        self.account
    }

    pub fn env(&self) -> Env {
        E::ENV
    }

    pub fn adapter(&self) -> &A {
        &self.adapter
    }

    pub fn outbox(&self) -> &O {
        &self.outbox
    }

    /// Shares held, by stock, from the executions applied.
    pub fn positions(&self) -> &BTreeMap<Symbol, Decimal> {
        &self.positions
    }

    pub fn state(&self, id: IntentId) -> Option<IntentState> {
        self.intents.get(&id).map(|(_, s)| *s)
    }

    pub fn halted(&self) -> bool {
        self.halted
    }

    /// Fills for orders this account never saved; reconciliation looks at them (Doc 8).
    pub fn unknown_fills(&self) -> usize {
        self.unknown_fills
    }

    /// Sends one order: committed to the outbox first, then handed to the adapter. An order for another
    /// environment doesn't compile; one for another account of the same environment is refused here.
    pub async fn place(&mut self, intent: &OrderIntent<E>) -> Result<SubmitAck, PlaceError<E>> {
        if intent.account != self.account {
            return Err(PlaceError::WrongAccount {
                actor: self.account,
                intent: intent.account,
            });
        }
        if self.halted && intent.spec.purpose() == Purpose::Entry {
            return Err(PlaceError::Halted);
        }
        self.outbox.save(intent).await.map_err(PlaceError::Outbox)?;
        self.intents
            .insert(intent.id, (intent.clone(), IntentState::Saved));
        self.faults.at(FaultPoint::AfterOutboxCommit);
        match self.adapter.submit(intent).await {
            Ok(ack) => {
                self.faults.at(FaultPoint::AfterHandOff);
                // The order is at the broker whatever the outbox says now. If the state can't be committed,
                // entries halt; the next restart finds the order at the broker and adopts it.
                if self.set_state(intent.id, IntentState::Sent).await.is_err() {
                    self.halted = true;
                }
                Ok(ack)
            }
            Err(e) => {
                let _ = self.set_state(intent.id, IntentState::Rejected).await;
                Err(PlaceError::Adapter(e))
            }
        }
    }

    /// Sends an entry with its take-profit and stop as one bracket, at a broker that takes one. All three are
    /// committed to the outbox before the adapter sees any, and all three end the same way: sent, or refused and
    /// never sent again.
    pub async fn place_bracket(
        &mut self,
        entry: &OrderIntent<E>,
        target: &OrderIntent<E>,
        stop: &OrderIntent<E>,
    ) -> Result<[SubmitAck; 3], PlaceError<E>>
    where
        A: BracketAdapter<E>,
    {
        let legs = [entry, target, stop];
        if let Some(other) = legs.iter().find(|i| i.account != self.account) {
            return Err(PlaceError::WrongAccount {
                actor: self.account,
                intent: other.account,
            });
        }
        if self.halted {
            return Err(PlaceError::Halted);
        }
        for leg in legs {
            self.outbox.save(leg).await.map_err(PlaceError::Outbox)?;
            self.intents
                .insert(leg.id, (leg.clone(), IntentState::Saved));
        }
        self.faults.at(FaultPoint::AfterOutboxCommit);
        match self.adapter.submit_bracket(entry, target, stop).await {
            Ok(acks) => {
                self.faults.at(FaultPoint::AfterHandOff);
                for leg in legs {
                    if self.set_state(leg.id, IntentState::Sent).await.is_err() {
                        self.halted = true;
                    }
                }
                Ok(acks)
            }
            Err(e) => {
                for leg in legs {
                    let _ = self.set_state(leg.id, IntentState::Rejected).await;
                }
                Err(PlaceError::Adapter(e))
            }
        }
    }

    async fn set_state(&mut self, id: IntentId, state: IntentState) -> Result<(), OutboxError> {
        if let Some((_, s)) = self.intents.get_mut(&id) {
            *s = state;
        }
        self.outbox.set_state(id, state).await
    }

    /// A fill or a status change from the adapter. A fill is committed before positions change, and a fill seen
    /// before (by exec id) is not applied again. If the outbox can't commit a fill, entries halt; the broker
    /// reports the fill again at the next restart.
    pub async fn on_event(&mut self, event: BrokerEvent) {
        match event {
            BrokerEvent::Fill(e) => {
                if self.applied.contains(&e.exec_id) {
                    return;
                }
                match self.outbox.record_execution(&e).await {
                    Ok(true) => {
                        if !self.first_fill_seen {
                            self.first_fill_seen = true;
                            self.faults.at(FaultPoint::AfterFirstFill);
                        }
                        self.apply(&e).await;
                    }
                    Ok(false) => {
                        self.applied.insert(e.exec_id.clone());
                    }
                    Err(_) => self.halted = true,
                }
            }
            BrokerEvent::Status { intent, status } => {
                if status == BrokerStatus::Cancelled
                    && self.state(intent).is_some_and(IntentState::working)
                {
                    let _ = self.set_state(intent, IntentState::Cancelled).await;
                }
            }
            // Positions and intent states don't depend on what a fill cost: the ledger books it (B62).
            BrokerEvent::Commission(_) => {}
        }
    }

    /// Positions follow a committed execution, once.
    async fn apply(&mut self, e: &Execution) {
        if !self.applied.insert(e.exec_id.clone()) {
            return;
        }
        let Some((intent, _)) = self.intents.get(&e.intent) else {
            self.unknown_fills += 1;
            return;
        };
        let (symbol, side, qty) = (intent.symbol.clone(), intent.spec.side(), intent.spec.qty());
        let held = self.positions.entry(symbol).or_insert(Decimal::ZERO);
        match side {
            Side::Buy => *held += e.qty,
            Side::Sell => *held -= e.qty,
        }
        let done = self.filled.entry(e.intent).or_insert(Decimal::ZERO);
        *done += e.qty;
        if *done >= qty {
            let _ = self.set_state(e.intent, IntentState::Filled).await;
        }
    }

    /// Halts entries and asks the broker to cancel every entry still working (Doc 7, 7.6). Exits and stops carry on.
    pub async fn halt(&mut self) -> Vec<IntentId> {
        self.halted = true;
        let mut working: Vec<IntentId> = self
            .intents
            .iter()
            .filter(|(_, (i, s))| i.spec.purpose() == Purpose::Entry && *s == IntentState::Sent)
            .map(|(id, _)| *id)
            .collect();
        working.sort();
        let mut asked = Vec::new();
        for id in working {
            if self.adapter.cancel(id).await.is_ok() {
                asked.push(id);
            }
        }
        asked
    }

    pub fn resume(&mut self) {
        self.halted = false;
    }

    /// After a restart: reads the outbox back, rebuilds positions from its executions, then asks the broker what
    /// happened. A saved intent the broker has is adopted; one it doesn't have is marked never sent, and never sent
    /// again. Fills the broker reports are applied once each, by exec id.
    pub async fn recover(&mut self) -> Result<Recovery, RecoverError> {
        let saved = self.outbox.load().await.map_err(RecoverError::Outbox)?;
        for (intent, state) in saved.intents {
            self.intents.insert(intent.id, (intent, state));
        }
        for e in &saved.executions {
            self.apply(e).await;
        }
        let at_broker: HashMap<IntentId, BrokerStatus> = self
            .adapter
            .orders()
            .await
            .map_err(RecoverError::Adapter)?
            .into_iter()
            .map(|o| (o.intent, o.status))
            .collect();
        let mut report = Recovery::default();
        let mut ids: Vec<IntentId> = self.intents.keys().copied().collect();
        ids.sort();
        for id in ids {
            let state = self.intents[&id].1;
            let next = match (state, at_broker.get(&id)) {
                (IntentState::Saved, Some(BrokerStatus::Cancelled)) => {
                    report.adopted.push(id);
                    Some(IntentState::Cancelled)
                }
                (IntentState::Saved, Some(_)) => {
                    report.adopted.push(id);
                    Some(IntentState::Sent)
                }
                (IntentState::Saved, None) => {
                    report.never_sent.push(id);
                    Some(IntentState::NeverSent)
                }
                (IntentState::Sent, Some(BrokerStatus::Cancelled)) => Some(IntentState::Cancelled),
                _ => None,
            };
            if let Some(next) = next {
                self.set_state(id, next)
                    .await
                    .map_err(RecoverError::Outbox)?;
            }
        }
        for e in self
            .adapter
            .executions()
            .await
            .map_err(RecoverError::Adapter)?
        {
            if self.applied.contains(&e.exec_id) {
                report.fills_already_applied += 1;
                continue;
            }
            match self.outbox.record_execution(&e).await {
                Ok(_) => {
                    self.apply(&e).await;
                    report.fills_applied += 1;
                }
                Err(err) => return Err(RecoverError::Outbox(err)),
            }
        }
        Ok(report)
    }

    fn view(&self, status: Status) -> AccountView {
        AccountView {
            status,
            positions: self.positions.clone(),
        }
    }

    fn status(&self) -> Status {
        if self.halted {
            Status::Halted
        } else {
            Status::Running
        }
    }

    /// Starts the actor as a Tokio task, reading `events` from its adapter. If the task panics, only this account
    /// is suspended: its handle refuses new orders and its view says why (Doc 2, Supervision).
    pub fn spawn(self, events: mpsc::Receiver<BrokerEvent>) -> Result<Handle<E>, SpawnError> {
        if crate::fault::fault_injection_build() && E::ENV == Env::Live {
            return Err(SpawnError::FaultInjectionBuild);
        }
        let (entries_tx, entries_rx) = mpsc::channel(ENTRY_INBOX);
        let (priority_tx, priority_rx) = mpsc::channel(PRIORITY_INBOX);
        let view = Arc::new(watch::Sender::new(self.view(self.status())));
        let view_rx = view.subscribe();
        let account = self.account;
        let task = tokio::spawn(self.run(entries_rx, priority_rx, events, Arc::clone(&view)));
        tokio::spawn(async move {
            let end = match task.await {
                Ok(()) => Status::Stopped,
                Err(e) if e.is_panic() => {
                    let p = e.into_panic();
                    let why = p
                        .downcast_ref::<&str>()
                        .map(|s| s.to_string())
                        .or_else(|| p.downcast_ref::<String>().cloned())
                        .unwrap_or_else(|| "a panic".to_string());
                    Status::Suspended(why)
                }
                Err(_) => Status::Suspended("the task was cancelled".to_string()),
            };
            view.send_modify(|v| v.status = end);
        });
        Ok(Handle {
            account,
            entries: entries_tx,
            priority: priority_tx,
            view: view_rx,
        })
    }

    async fn run(
        mut self,
        mut entries: mpsc::Receiver<EntryMsg<E>>,
        mut priority: mpsc::Receiver<PriorityMsg<E>>,
        mut events: mpsc::Receiver<BrokerEvent>,
        view: Arc<watch::Sender<AccountView>>,
    ) {
        loop {
            tokio::select! {
                // Exits, stops and halts first, then the broker's news, then entries.
                biased;
                Some(m) = priority.recv() => match m {
                    PriorityMsg::Order(intent, reply) => {
                        let r = self.place(&intent).await;
                        let _ = reply.send(r);
                    }
                    PriorityMsg::Halt(reply) => {
                        let asked = self.halt().await;
                        let _ = reply.send(asked);
                    }
                    PriorityMsg::Resume(reply) => {
                        self.resume();
                        let _ = reply.send(());
                    }
                    PriorityMsg::Settle(reply) => {
                        while let Ok(e) = events.try_recv() {
                            self.on_event(e).await;
                        }
                        let _ = reply.send(self.view(self.status()));
                    }
                },
                Some(e) = events.recv() => self.on_event(e).await,
                Some(EntryMsg(intent, reply)) = entries.recv() => {
                    let r = self.place(&intent).await;
                    let _ = reply.send(r);
                }
                else => break,
            }
            let now = self.view(self.status());
            view.send_if_modified(|v| {
                let changed = *v != now;
                *v = now;
                changed
            });
        }
    }
}

type Reply<E> = oneshot::Sender<Result<SubmitAck, PlaceError<E>>>;

struct EntryMsg<E: EnvKind>(OrderIntent<E>, Reply<E>);

enum PriorityMsg<E: EnvKind> {
    Order(OrderIntent<E>, Reply<E>),
    Halt(oneshot::Sender<Vec<IntentId>>),
    Resume(oneshot::Sender<()>),
    Settle(oneshot::Sender<AccountView>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Running,
    /// Entries halted; exits and stops still go.
    Halted,
    /// The actor panicked; nothing is sent until the account is reconciled.
    Suspended(String),
    /// Every handle and the adapter's event stream are gone.
    Stopped,
}

/// What the dashboard and the bot can read without asking the actor (Doc 2, watch channels).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountView {
    pub status: Status,
    pub positions: BTreeMap<Symbol, Decimal>,
}

/// An entry waiting in the actor's inbox.
#[derive(Debug)]
pub struct Pending<E: EnvKind>(oneshot::Receiver<Result<SubmitAck, PlaceError<E>>>);

impl<E: EnvKind> Pending<E> {
    pub async fn reply(self) -> Result<SubmitAck, PlaceError<E>> {
        self.0.await.unwrap_or(Err(PlaceError::Suspended))
    }
}

/// How the bot, the API and the tests reach a running account actor.
#[derive(Debug, Clone)]
pub struct Handle<E: EnvKind> {
    account: AccountId<E>,
    entries: mpsc::Sender<EntryMsg<E>>,
    priority: mpsc::Sender<PriorityMsg<E>>,
    view: watch::Receiver<AccountView>,
}

impl<E: EnvKind> Handle<E> {
    pub fn account(&self) -> AccountId<E> {
        self.account
    }

    pub fn view(&self) -> AccountView {
        self.view.borrow().clone()
    }

    /// The account's view as a stream, for the dashboard. Unlike a handle, it doesn't keep the actor running.
    pub fn watch(&self) -> watch::Receiver<AccountView> {
        self.view.clone()
    }

    /// Waits until the view satisfies `f`, and returns it.
    pub async fn wait_for(&mut self, f: impl FnMut(&AccountView) -> bool) -> AccountView {
        let seen = self.view.wait_for(f).await.map(|v| v.clone());
        seen.unwrap_or_else(|_| self.view.borrow().clone())
    }

    fn suspended(&self) -> bool {
        matches!(self.view.borrow().status, Status::Suspended(_))
    }

    /// Puts an entry in the inbox without waiting: refused as busy when the inbox is full.
    pub fn queue_entry(&self, intent: OrderIntent<E>) -> Result<Pending<E>, PlaceError<E>> {
        if self.suspended() {
            return Err(PlaceError::Suspended);
        }
        let (tx, rx) = oneshot::channel();
        match self.entries.try_send(EntryMsg(intent, tx)) {
            Ok(()) => Ok(Pending(rx)),
            Err(mpsc::error::TrySendError::Full(_)) => Err(PlaceError::Busy),
            Err(mpsc::error::TrySendError::Closed(_)) => Err(PlaceError::Suspended),
        }
    }

    /// Sends an order and waits for the answer. Entries go through the entry inbox; exits, stops, targets and
    /// flattens through the priority inbox, waiting for room rather than being dropped.
    pub async fn send(&self, intent: OrderIntent<E>) -> Result<SubmitAck, PlaceError<E>> {
        if intent.spec.purpose() == Purpose::Entry {
            return self.queue_entry(intent)?.reply().await;
        }
        if self.suspended() {
            return Err(PlaceError::Suspended);
        }
        let (tx, rx) = oneshot::channel();
        self.priority
            .send(PriorityMsg::Order(intent, tx))
            .await
            .map_err(|_| PlaceError::Suspended)?;
        rx.await.unwrap_or(Err(PlaceError::Suspended))
    }

    /// Halts entries, ahead of any entry already queued. Returns the working entries it asked to cancel.
    pub async fn halt(&self) -> Result<Vec<IntentId>, PlaceError<E>> {
        let (tx, rx) = oneshot::channel();
        self.priority
            .send(PriorityMsg::Halt(tx))
            .await
            .map_err(|_| PlaceError::Suspended)?;
        rx.await.map_err(|_| PlaceError::Suspended)
    }

    pub async fn resume(&self) -> Result<(), PlaceError<E>> {
        let (tx, rx) = oneshot::channel();
        self.priority
            .send(PriorityMsg::Resume(tx))
            .await
            .map_err(|_| PlaceError::Suspended)?;
        rx.await.map_err(|_| PlaceError::Suspended)
    }

    /// Applies every broker event already in the actor's inbox, then returns the view. A Virtual run calls it after
    /// each step of market data, so the bot sees that step's fills before it decides anything (Doc 9: a replay gives
    /// the same result every time).
    pub async fn settle(&self) -> Result<AccountView, PlaceError<E>> {
        let (tx, rx) = oneshot::channel();
        self.priority
            .send(PriorityMsg::Settle(tx))
            .await
            .map_err(|_| PlaceError::Suspended)?;
        rx.await.map_err(|_| PlaceError::Suspended)
    }
}
