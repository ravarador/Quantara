//! Where a desk's orders go: the simulator for Virtual, IBKR for Paper and Live (Doc 2, ENV-1 to ENV-3).
//!
//! The desk is the same for every environment. What differs between them is here: who fills the orders, what a
//! fill costs and when that is known, and how the money for an entry is set aside.

use crate::desk::Booked;
use crate::reconciler::Seen;
use crate::shadow::{Row, Shadow};
use broker_ibkr::adapter::IbkrAdapter;
use broker_ibkr::env::IbkrEnv;
use broker_ibkr::fx::FxOrder;
use broker_ibkr::gateway::Gateway;
use chrono::{DateTime, Utc};
use domain::{AccountId, BrokerEnv, Env, EnvKind, IntentId, OrderIntent, Side, Symbol, Virtual};
use execution::ledger::{
    BrokerConversion, Budget, DEFAULT_FX_FEE_RATE, FxQuote, Ledger, LedgerError, Reservation,
};
use execution::{AccountActor, PlaceError, SimAdapter};
use ports::{AdapterError, BracketAdapter, BrokerEvent, ExecutionAdapter};
use rust_decimal::{Decimal, RoundingStrategy};
use sim::costs::{Plan, RegFees, Schedule, Segment, reg_fees};
use sim::engine::{Input, Ms, Params};
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::sync::Arc;
use tokio::sync::mpsc;

/// Where a broker's link stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Standing {
    /// The link to the broker is up and its connection check passed: orders can go and it can be read.
    pub link_up: bool,
    /// The adapter's count of events that made the order state uncertain.
    pub reconcile_requests: u64,
}

/// What one reconciliation reads from the broker: its orders, fills, positions and cash, and the day's fills
/// and commissions in full, for a fill the desk never heard of.
#[derive(Debug, Clone)]
pub struct Look {
    pub seen: Seen,
    pub fills: Vec<ports::Execution>,
    pub commissions: Vec<ports::Commission>,
}

/// A broker a desk can trade through and be reconciled with.
pub trait Broker<E: BrokerEnv>: BracketAdapter<E> {
    fn look(&self) -> impl Future<Output = Look> + Send;
    fn standing(&self) -> Standing;
    /// The cash plan's conversion order (Doc 8, 8.10): the pair's tick, the order as the broker has it now, and
    /// what the plan may do with it. Errors are text, for you to be told.
    fn fx_tick(&self) -> impl Future<Output = Result<Decimal, String>> + Send;
    fn fx_order(&self, reference: &str) -> Option<FxOrder>;
    fn fx_submit(
        &self,
        reference: &str,
        usd: Decimal,
        limit: Decimal,
        tick: Decimal,
    ) -> impl Future<Output = Result<(), String>> + Send;
    fn fx_reprice(
        &self,
        reference: &str,
        limit: Decimal,
        tick: Decimal,
    ) -> impl Future<Output = Result<(), String>> + Send;
    fn fx_cancel(&self, reference: &str) -> impl Future<Output = Result<(), String>> + Send;
    /// Reads the broker's lists for the conversion order again.
    fn fx_refresh(&self) -> impl Future<Output = Result<(), String>> + Send;
}

impl<E: IbkrEnv, G: Gateway> Broker<E> for Arc<IbkrAdapter<E, G>> {
    async fn look(&self) -> Look {
        let seen = crate::reconciler::look(self).await;
        let fills = ExecutionAdapter::executions(&**self)
            .await
            .unwrap_or_default();
        let commissions = self.commissions().await.unwrap_or_default();
        Look {
            seen,
            fills,
            commissions,
        }
    }

    fn standing(&self) -> Standing {
        let health = self.health();
        let h = health.borrow();
        Standing {
            link_up: h.exits_allowed(),
            reconcile_requests: h.reconcile_requests,
        }
    }

    async fn fx_tick(&self) -> Result<Decimal, String> {
        IbkrAdapter::fx_tick(self).await.map_err(|e| e.to_string())
    }

    fn fx_order(&self, reference: &str) -> Option<FxOrder> {
        IbkrAdapter::fx_order(self, reference)
    }

    async fn fx_submit(
        &self,
        reference: &str,
        usd: Decimal,
        limit: Decimal,
        tick: Decimal,
    ) -> Result<(), String> {
        self.submit_fx(reference, usd, limit, tick)
            .await
            .map_err(|e| e.to_string())
    }

    async fn fx_reprice(
        &self,
        reference: &str,
        limit: Decimal,
        tick: Decimal,
    ) -> Result<(), String> {
        self.reprice_fx(reference, limit, tick)
            .await
            .map_err(|e| e.to_string())
    }

    async fn fx_cancel(&self, reference: &str) -> Result<(), String> {
        self.cancel_fx(reference).await.map_err(|e| e.to_string())
    }

    async fn fx_refresh(&self) -> Result<(), String> {
        IbkrAdapter::fx_refresh(self)
            .await
            .map_err(|e| e.to_string())
    }
}

/// What a venue without a broker answers to the cash plan.
const NO_BROKER: &str = "this venue has no broker, so no conversion order";

pub trait Venue: Send + 'static {
    type Env: EnvKind;
    type Adapter: ExecutionAdapter<Self::Env>;
    const ENV: Env;

    /// The account's single sender of orders.
    fn actor(&self) -> &AccountActor<Self::Env, Self::Adapter>;
    fn actor_mut(&mut self) -> &mut AccountActor<Self::Env, Self::Adapter>;

    /// A quote, a print, the open or the close, as the desk saw it. The simulator fills from it.
    fn market(
        &mut self,
        symbol: &Symbol,
        input: Input,
    ) -> impl Future<Output = Result<(), String>> + Send;

    /// What a fill cost, where the venue knows it with the fill. A broker reports it afterwards, so its venue
    /// answers zero and the commission is booked when it arrives.
    fn cost(&mut self, intent: IntentId, side: Side, qty: Decimal, price: Decimal) -> Decimal;

    /// Sets the money for an entry aside, all or nothing.
    fn reserve(
        ledger: &mut Ledger<Self::Env>,
        intent: IntentId,
        r: Reservation,
        budget: Budget,
        fx: FxQuote,
        now: DateTime<Utc>,
    ) -> Result<(), LedgerError>;

    /// What the venue's own record of fills comes to, shares bought less shares sold by stock, and a line for each
    /// fill of an order it was never sent. `None` where the venue keeps no record of its own.
    fn fills(
        &self,
    ) -> impl Future<Output = Option<(BTreeMap<Symbol, Decimal>, Vec<String>)>> + Send {
        async { None }
    }

    /// Where the venue's link stands, for the reconciliation's timetable. `None` where nothing is reconciled with
    /// a broker.
    fn standing(&self) -> Option<Standing> {
        None
    }

    /// Reads the broker for one reconciliation.
    fn look(&self) -> impl Future<Output = Option<Look>> + Send {
        async { None }
    }

    /// A broker account's first cash, taken from the broker's own balance when its books hold none yet.
    fn opening_cash(
        _ledger: &mut Ledger<Self::Env>,
        _usd: Decimal,
        _at: DateTime<Utc>,
    ) -> Result<(), LedgerError> {
        Ok(())
    }

    /// A broker account's books made to match the broker's balance, by `change_usd`.
    fn sync_cash(
        _ledger: &mut Ledger<Self::Env>,
        _change_usd: Decimal,
        _at: DateTime<Utc>,
    ) -> Result<(), LedgerError> {
        Ok(())
    }

    /// The cash plan's conversion order at a broker (Doc 8, 8.10; [`Broker`]). A venue without a broker has
    /// none: Virtual converts at each entry (CAP-3).
    fn fx_tick(&self) -> impl Future<Output = Result<Decimal, String>> + Send {
        async { Err(NO_BROKER.to_string()) }
    }

    fn fx_order(&self, _reference: &str) -> Option<FxOrder> {
        None
    }

    fn fx_submit(
        &self,
        _reference: &str,
        _usd: Decimal,
        _limit: Decimal,
        _tick: Decimal,
    ) -> impl Future<Output = Result<(), String>> + Send {
        async { Err(NO_BROKER.to_string()) }
    }

    fn fx_reprice(
        &self,
        _reference: &str,
        _limit: Decimal,
        _tick: Decimal,
    ) -> impl Future<Output = Result<(), String>> + Send {
        async { Err(NO_BROKER.to_string()) }
    }

    fn fx_cancel(&self, _reference: &str) -> impl Future<Output = Result<(), String>> + Send {
        async { Err(NO_BROKER.to_string()) }
    }

    fn fx_refresh(&self) -> impl Future<Output = Result<(), String>> + Send {
        async { Err(NO_BROKER.to_string()) }
    }

    /// Books the cash plan's conversion once its order has ended.
    fn book_conversion(
        _ledger: &mut Ledger<Self::Env>,
        _c: BrokerConversion,
    ) -> Result<u64, LedgerError> {
        Err(LedgerError::Rule(NO_BROKER.to_string()))
    }

    /// One order, through the account's actor.
    fn place(
        &mut self,
        intent: &OrderIntent<Self::Env>,
    ) -> impl Future<Output = Result<(), PlaceError<Self::Env>>> + Send {
        async move { self.actor_mut().place(intent).await.map(drop) }
    }

    /// Asks for an order's cancel. It is cancelled when its status says so.
    fn cancel(
        &mut self,
        intent: IntentId,
    ) -> impl Future<Output = Result<(), AdapterError>> + Send {
        async move { self.actor().adapter().cancel(intent).await }
    }

    /// A fill the desk booked, at `at_ms` on the clock of the market inputs.
    fn filled(&mut self, _intent: IntentId, _at_ms: Ms, _qty: Decimal, _price: Decimal) {}

    /// The venue said the order has ended: filled whole or cancelled.
    fn ended(&mut self, _intent: IntentId) {}

    /// Writes rows down before the orders among them are sent. A venue that keeps no such record takes them as
    /// written.
    fn commit(
        &mut self,
        _rows: &[Booked<Self::Env>],
    ) -> impl Future<Output = Result<(), String>> + Send {
        async { Ok(()) }
    }

    /// At a start, what the account's books hold that this venue never saw happen: the shares, the orders still
    /// open with what each has filled, and the executions already booked.
    fn resume(
        &mut self,
        positions: BTreeMap<Symbol, Decimal>,
        open: Vec<(OrderIntent<Self::Env>, Decimal)>,
        applied: Vec<String>,
    ) {
        self.actor_mut().resume_with(positions, open, applied);
    }

    /// The shadow simulator's rows that are due, or every ended order's row at a shutdown. A venue with no
    /// shadow has none.
    fn take_shadow_rows(&mut self, _all: bool) -> Vec<Row> {
        Vec::new()
    }

    /// The simulator's settings from now on (Doc 9, 9.10): Virtual's fills and costs, or a broker's shadow.
    fn set_model(&mut self, model: &sim::model::Model);

    /// What the venue couldn't do beside the orders themselves since the last call, one line each.
    fn take_faults(&mut self) -> Vec<String> {
        Vec::new()
    }

    /// A broker: it holds an entry's take-profit and stop itself, as a bracket, changes a working order in
    /// place, says with a status of its own that it has an order, and reports a fill's commission afterwards
    /// (Doc 8). The simulator's venue is none: it takes single orders, and the desk links them.
    const BROKER: bool = false;

    /// An entry with its take-profit and stop, as one bracket.
    fn bracket(
        &mut self,
        _entry: &OrderIntent<Self::Env>,
        _target: &OrderIntent<Self::Env>,
        _stop: &OrderIntent<Self::Env>,
    ) -> impl Future<Output = Result<(), PlaceError<Self::Env>>> + Send {
        async { Err(PlaceError::Adapter(single_orders_only())) }
    }

    /// Moves a working stop up, in place.
    fn raise_stop(
        &mut self,
        _intent: IntentId,
        _to: Decimal,
    ) -> impl Future<Output = Result<(), AdapterError>> + Send {
        async { Err(single_orders_only()) }
    }

    /// Moves a working take-profit to another limit, in place.
    fn reprice_target(
        &mut self,
        _intent: IntentId,
        _to: Decimal,
    ) -> impl Future<Output = Result<(), AdapterError>> + Send {
        async { Err(single_orders_only()) }
    }

    /// Makes a working stop or take-profit smaller, in place.
    fn resize(
        &mut self,
        _intent: IntentId,
        _qty: Decimal,
    ) -> impl Future<Output = Result<(), AdapterError>> + Send {
        async { Err(single_orders_only()) }
    }

    /// Books a commission the venue reported after its fill. True if it was booked now.
    fn commission(
        _ledger: &mut Ledger<Self::Env>,
        _exec_id: &str,
        _usd: Decimal,
        _at: DateTime<Utc>,
    ) -> Result<bool, LedgerError> {
        Ok(false)
    }
}

fn single_orders_only() -> AdapterError {
    AdapterError::Unavailable("this venue takes single orders only".into())
}

/// The simulator: every order is a single order, filled from the market data the desk feeds it, at Virtual's
/// costs (Doc 9).
pub struct SimVenue {
    pub(crate) actor: AccountActor<Virtual, SimAdapter>,
    segments: HashMap<IntentId, Segment>,
    plan: Plan,
    schedule: Schedule,
    reg: RegFees,
}

impl SimVenue {
    /// A simulator of its own for `account`, reporting to `events`.
    pub fn new(account: AccountId<Virtual>, events: mpsc::Sender<BrokerEvent>) -> SimVenue {
        SimVenue {
            actor: AccountActor::new(account, SimAdapter::with_events(events)),
            segments: HashMap::new(),
            plan: Plan::default(),
            schedule: Schedule::of(Plan::default()),
            reg: RegFees::default(),
        }
    }

    /// The simulator's settings in use: its fill model, its regulatory fee rates and its price plan.
    pub fn model(&self) -> sim::model::Model {
        sim::model::Model {
            params: self.actor.adapter().params(),
            reg: self.reg.clone(),
            plan: self.plan,
        }
    }
}

impl Venue for SimVenue {
    type Env = Virtual;
    type Adapter = SimAdapter;
    const ENV: Env = Env::Virtual;

    fn actor(&self) -> &AccountActor<Virtual, SimAdapter> {
        &self.actor
    }

    fn actor_mut(&mut self) -> &mut AccountActor<Virtual, SimAdapter> {
        &mut self.actor
    }

    fn set_model(&mut self, model: &sim::model::Model) {
        self.reg = model.reg.clone();
        self.plan = model.plan;
        self.schedule = Schedule::of(model.plan);
        self.actor.adapter().set_params(model.params.clone());
    }

    async fn market(&mut self, symbol: &Symbol, input: Input) -> Result<(), String> {
        self.actor
            .adapter()
            .market(symbol, input)
            .await
            .map_err(|e| format!("the simulator refused market data: {e}"))
    }

    async fn fills(&self) -> Option<(BTreeMap<Symbol, Decimal>, Vec<String>)> {
        let sent: HashMap<IntentId, (Symbol, Side)> = self
            .actor
            .adapter()
            .sent()
            .iter()
            .map(|i| (i.id, (i.symbol.clone(), i.spec.side())))
            .collect();
        let mut held: BTreeMap<Symbol, Decimal> = BTreeMap::new();
        let mut unknown = Vec::new();
        for x in ExecutionAdapter::executions(self.actor.adapter())
            .await
            .unwrap_or_default()
        {
            match sent.get(&x.intent) {
                Some((s, Side::Buy)) => *held.entry(s.clone()).or_default() += x.qty,
                Some((s, Side::Sell)) => *held.entry(s.clone()).or_default() -= x.qty,
                None => unknown.push(format!("a fill for an order nobody sent: {}", x.exec_id)),
            }
        }
        Some((held, unknown))
    }

    fn cost(&mut self, intent: IntentId, side: Side, qty: Decimal, price: Decimal) -> Decimal {
        let seg = self.segments.entry(intent).or_default();
        let sim_side = match side {
            Side::Buy => sim::engine::Side::Buy,
            Side::Sell => sim::engine::Side::Sell,
        };
        (seg.execution(&self.schedule, qty, price) + reg_fees(&self.reg, sim_side, qty, price))
            .round_dp_with_strategy(4, RoundingStrategy::ToPositiveInfinity)
    }

    /// Buys the USD the entry lacks with CAD at the live ask, fee included, and then reserves it (Doc 9, 9.7).
    fn reserve(
        ledger: &mut Ledger<Virtual>,
        intent: IntentId,
        r: Reservation,
        budget: Budget,
        fx: FxQuote,
        now: DateTime<Utc>,
    ) -> Result<(), LedgerError> {
        ledger
            .reserve_entry(intent, r, budget, fx, DEFAULT_FX_FEE_RATE, now)
            .map(drop)
    }
}

/// IBKR, for Paper or Live: the account's actor on a broker adapter (Doc 8). The money for an entry must be in
/// the account as USD already; nothing is converted on the way.
///
/// Every order that goes to the broker also goes to the account's shadow simulator, with the market the desk
/// sees and each fill the broker reports (Doc 9, 9.10). The shadow decides nothing: what it refuses is kept in
/// [`BrokerVenue::take_shadow_faults`] and trading goes on.
pub struct BrokerVenue<E: BrokerEnv, A: Broker<E>> {
    actor: AccountActor<E, A>,
    shadow: Shadow<E>,
    shadow_faults: Vec<String>,
    journal: Option<Box<dyn Journal<E>>>,
    /// Orders an earlier run sent, taken back at this start. This run's shadow never saw them placed, so it
    /// can't follow them and isn't asked to: they get no comparison row.
    earlier: std::collections::HashSet<IntentId>,
}

/// Where a broker account's orders are written down before they are sent: the service gives one that saves to
/// the database. `commit` returns once the rows are safe, or says why they aren't.
pub trait Journal<E: EnvKind>: Send + Sync + 'static {
    fn commit<'a>(
        &'a mut self,
        rows: &'a [Booked<E>],
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>>;
}

impl<E: BrokerEnv, A: Broker<E>> BrokerVenue<E, A> {
    /// `adapter` reports its fills, statuses and commissions on the channel the desk reads.
    pub fn new(account: AccountId<E>, adapter: A) -> Self {
        Self::with_shadow(account, adapter, Params::default())
    }

    /// The same, with the shadow simulator's settings given.
    pub fn with_shadow(account: AccountId<E>, adapter: A, shadow: Params) -> Self {
        BrokerVenue {
            actor: AccountActor::new(account, adapter),
            shadow: Shadow::new(shadow),
            shadow_faults: Vec::new(),
            journal: None,
            earlier: std::collections::HashSet::new(),
        }
    }

    /// Every order is written to `journal` before it is sent.
    pub fn with_journal(mut self, journal: impl Journal<E>) -> Self {
        self.journal = Some(Box::new(journal));
        self
    }

    /// The shadow's rows that are due: one for each order the broker ended a while ago.
    pub fn take_shadow(&mut self) -> Vec<Row> {
        self.shadow.take()
    }

    /// Every ended order's row, due or not, for a shutdown.
    pub fn take_all_shadow(&mut self) -> Vec<Row> {
        self.shadow.take_all()
    }

    /// What the shadow couldn't follow since the last call, one line each.
    pub fn take_shadow_faults(&mut self) -> Vec<String> {
        std::mem::take(&mut self.shadow_faults)
    }

    fn shadowed<T, X: std::fmt::Display>(&mut self, what: &str, r: Result<T, X>) {
        if let Err(e) = r {
            self.shadow_faults.push(format!("{what}: {e}"));
        }
    }
}

impl<E: BrokerEnv, A: Broker<E>> Venue for BrokerVenue<E, A> {
    type Env = E;
    type Adapter = A;
    const ENV: Env = E::ENV;
    const BROKER: bool = true;

    fn actor(&self) -> &AccountActor<E, A> {
        &self.actor
    }

    fn actor_mut(&mut self) -> &mut AccountActor<E, A> {
        &mut self.actor
    }

    fn standing(&self) -> Option<Standing> {
        Some(self.actor.adapter().standing())
    }

    fn resume(
        &mut self,
        positions: BTreeMap<Symbol, Decimal>,
        open: Vec<(OrderIntent<E>, Decimal)>,
        applied: Vec<String>,
    ) {
        self.earlier.extend(open.iter().map(|(i, _)| i.id));
        self.actor.resume_with(positions, open, applied);
    }

    fn set_model(&mut self, model: &sim::model::Model) {
        self.shadow
            .set_params(model.params.clone(), model.version());
    }

    fn take_shadow_rows(&mut self, all: bool) -> Vec<Row> {
        if all {
            self.shadow.take_all()
        } else {
            self.shadow.take()
        }
    }

    fn take_faults(&mut self) -> Vec<String> {
        std::mem::take(&mut self.shadow_faults)
    }

    async fn commit(&mut self, rows: &[Booked<E>]) -> Result<(), String> {
        match &mut self.journal {
            Some(j) => j.commit(rows).await,
            None => Ok(()),
        }
    }

    async fn look(&self) -> Option<Look> {
        Some(self.actor.adapter().look().await)
    }

    fn opening_cash(
        ledger: &mut Ledger<E>,
        usd: Decimal,
        at: DateTime<Utc>,
    ) -> Result<(), LedgerError> {
        ledger.broker_sync(
            domain::Currency::Usd,
            usd,
            "IBKR's USD balance when the account's books were opened",
            at,
        )
    }

    fn sync_cash(
        ledger: &mut Ledger<E>,
        change_usd: Decimal,
        at: DateTime<Utc>,
    ) -> Result<(), LedgerError> {
        ledger.broker_sync(
            domain::Currency::Usd,
            change_usd,
            "IBKR's USD balance, taken on the reconciliation screen",
            at,
        )
    }

    async fn fx_tick(&self) -> Result<Decimal, String> {
        self.actor.adapter().fx_tick().await
    }

    fn fx_order(&self, reference: &str) -> Option<FxOrder> {
        self.actor.adapter().fx_order(reference)
    }

    async fn fx_submit(
        &self,
        reference: &str,
        usd: Decimal,
        limit: Decimal,
        tick: Decimal,
    ) -> Result<(), String> {
        self.actor
            .adapter()
            .fx_submit(reference, usd, limit, tick)
            .await
    }

    async fn fx_reprice(
        &self,
        reference: &str,
        limit: Decimal,
        tick: Decimal,
    ) -> Result<(), String> {
        self.actor
            .adapter()
            .fx_reprice(reference, limit, tick)
            .await
    }

    async fn fx_cancel(&self, reference: &str) -> Result<(), String> {
        self.actor.adapter().fx_cancel(reference).await
    }

    async fn fx_refresh(&self) -> Result<(), String> {
        self.actor.adapter().fx_refresh().await
    }

    fn book_conversion(ledger: &mut Ledger<E>, c: BrokerConversion) -> Result<u64, LedgerError> {
        ledger.record_broker_conversion(c)
    }

    async fn market(&mut self, symbol: &Symbol, input: Input) -> Result<(), String> {
        let r = self.shadow.market(symbol, input);
        self.shadowed("market data", r);
        Ok(())
    }

    async fn place(&mut self, intent: &OrderIntent<E>) -> Result<(), PlaceError<E>> {
        self.actor.place(intent).await?;
        let r = self.shadow.submit(intent);
        self.shadowed("an order", r);
        Ok(())
    }

    async fn cancel(&mut self, intent: IntentId) -> Result<(), AdapterError> {
        self.actor.adapter().cancel(intent).await?;
        if !self.earlier.contains(&intent) {
            let r = self.shadow.cancel(intent);
            self.shadowed("a cancel", r);
        }
        Ok(())
    }

    fn filled(&mut self, intent: IntentId, at_ms: Ms, qty: Decimal, price: Decimal) {
        self.shadow.fill(intent, at_ms, qty, price);
    }

    fn ended(&mut self, intent: IntentId) {
        self.shadow.ended(intent);
    }

    fn cost(&mut self, _intent: IntentId, _side: Side, _qty: Decimal, _price: Decimal) -> Decimal {
        Decimal::ZERO
    }

    fn reserve(
        ledger: &mut Ledger<E>,
        intent: IntentId,
        r: Reservation,
        budget: Budget,
        _fx: FxQuote,
        _now: DateTime<Utc>,
    ) -> Result<(), LedgerError> {
        ledger.reserve(intent, r, budget)
    }

    async fn bracket(
        &mut self,
        entry: &OrderIntent<E>,
        target: &OrderIntent<E>,
        stop: &OrderIntent<E>,
    ) -> Result<(), PlaceError<E>> {
        self.actor.place_bracket(entry, target, stop).await?;
        let r = self.shadow.bracket(entry, target, stop);
        self.shadowed("a bracket", r);
        Ok(())
    }

    async fn raise_stop(&mut self, intent: IntentId, to: Decimal) -> Result<(), AdapterError> {
        self.actor.adapter().raise_stop(intent, to).await?;
        if !self.earlier.contains(&intent) {
            let r = self.shadow.modify(intent, to);
            self.shadowed("a stop's new price", r);
        }
        Ok(())
    }

    async fn reprice_target(&mut self, intent: IntentId, to: Decimal) -> Result<(), AdapterError> {
        self.actor.adapter().reprice_target(intent, to).await?;
        if !self.earlier.contains(&intent) {
            let r = self.shadow.modify(intent, to);
            self.shadowed("a take-profit's new price", r);
        }
        Ok(())
    }

    async fn resize(&mut self, intent: IntentId, qty: Decimal) -> Result<(), AdapterError> {
        self.actor.adapter().resize(intent, qty).await
    }

    fn commission(
        ledger: &mut Ledger<E>,
        exec_id: &str,
        usd: Decimal,
        at: DateTime<Utc>,
    ) -> Result<bool, LedgerError> {
        ledger.record_commission(exec_id, usd, at)
    }
}
