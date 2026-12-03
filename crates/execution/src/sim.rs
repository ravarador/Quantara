use domain::{IntentId, OrderIntent, OrderType, Side, Symbol, TimeInForce, Virtual};
use ports::{
    AdapterError, BrokerEvent, BrokerOrder, BrokerStatus, Execution, ExecutionAdapter, SubmitAck,
};
use rust_decimal::Decimal;
use sim::engine::{self, Input, Kind, Ms, Order, OrderId, Output, Params, Sim, Tif};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Mutex;
use tokio::sync::mpsc::{self, error::TrySendError};

/// The simulator's adapter, for Virtual accounts only: there is no `ExecutionAdapter<Paper>` or
/// `ExecutionAdapter<Live>` for it, so a Paper or Live account can't be given it.
///
/// It runs one [`Sim`] per stock (Doc 9). The market data hub feeds it every quote and trade print in order with
/// [`SimAdapter::market`], and it reports fills and cancels to the account actor as [`BrokerEvent`]s, the way a
/// broker would. A market order becomes a limit far through the book, which the simulator walks level by level;
/// stop-limit orders are refused, because the simulator has none.
///
/// Submit and cancel are called by the actor itself, so they never wait for room in its inbox: what doesn't fit
/// waits, in order, for the next market input, which does wait (Doc 2: the adapter waits rather than drop one).
pub struct SimAdapter {
    state: Mutex<State>,
    events: Option<mpsc::Sender<BrokerEvent>>,
}

struct State {
    params: Params,
    books: BTreeMap<Symbol, Sim>,
    /// The latest market time seen: orders arrive then.
    now: Ms,
    next_order: u64,
    next_exec: u64,
    orders: HashMap<OrderId, IntentId>,
    intents: HashMap<IntentId, (Symbol, OrderId)>,
    statuses: BTreeMap<IntentId, BrokerStatus>,
    sent: Vec<OrderIntent<Virtual>>,
    executions: Vec<Execution>,
    open: bool,
    /// Events not yet in the actor's inbox, oldest first.
    undelivered: VecDeque<BrokerEvent>,
}

/// A market order's limit: far enough through any book that the walk sets the price.
const FAR_BUY: Decimal = Decimal::from_parts(1_000_000, 0, 0, false, 0);
const FAR_SELL: Decimal = Decimal::from_parts(1, 0, 0, false, 2);

impl std::fmt::Debug for SimAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let st = self.state.lock().unwrap();
        f.debug_struct("SimAdapter")
            .field("stocks", &st.books.keys().collect::<Vec<_>>())
            .field("sent", &st.sent.len())
            .field("executions", &st.executions.len())
            .finish_non_exhaustive()
    }
}

impl Default for SimAdapter {
    fn default() -> Self {
        SimAdapter::with_params(Params::default(), None)
    }
}

impl SimAdapter {
    /// With the default settings and no event stream: fills are kept for [`ExecutionAdapter::executions`] only.
    pub fn new() -> Self {
        Self::default()
    }

    /// Reports to `events`, the account actor's broker-event inbox.
    pub fn with_events(events: mpsc::Sender<BrokerEvent>) -> Self {
        SimAdapter::with_params(Params::default(), Some(events))
    }

    /// The settings in use.
    pub fn params(&self) -> Params {
        self.state.lock().unwrap().params.clone()
    }

    /// New settings for every stock's simulator from now on (Doc 9, 9.10).
    pub fn set_params(&self, params: Params) {
        let mut st = self.state.lock().unwrap();
        for s in st.books.values_mut() {
            s.set_params(params.clone());
        }
        st.params = params;
    }

    pub fn with_params(params: Params, events: Option<mpsc::Sender<BrokerEvent>>) -> Self {
        SimAdapter {
            state: Mutex::new(State {
                params,
                books: BTreeMap::new(),
                now: Ms::MIN,
                next_order: 0,
                next_exec: 0,
                orders: HashMap::new(),
                intents: HashMap::new(),
                statuses: BTreeMap::new(),
                sent: Vec::new(),
                executions: Vec::new(),
                open: false,
                undelivered: VecDeque::new(),
            }),
            events,
        }
    }

    /// Every order it accepted, in order.
    pub fn sent(&self) -> Vec<OrderIntent<Virtual>> {
        self.state.lock().unwrap().sent.clone()
    }

    /// One market input for one stock, in time order: a quote, a trade print, the open, the close or the clock.
    /// Orders don't come this way. The open, the close and the clock apply to every stock the simulator knows, so
    /// an order for a quiet stock still arrives on time; a stock first met after the open starts in session.
    pub async fn market(&self, symbol: &Symbol, input: Input) -> Result<(), AdapterError> {
        {
            let mut st = self.state.lock().unwrap();
            let outputs = st.market(symbol, input)?;
            let events = st.events(outputs);
            self.queue(&mut st, events);
        }
        let Some(tx) = &self.events else {
            return Ok(());
        };
        // Waits for room, one event at a time, taking each from the front so nothing overtakes.
        loop {
            if self.state.lock().unwrap().undelivered.is_empty() {
                return Ok(());
            }
            let Ok(permit) = tx.reserve().await else {
                self.state.lock().unwrap().undelivered.clear();
                return Ok(());
            };
            let mut st = self.state.lock().unwrap();
            if let Some(e) = st.undelivered.pop_front() {
                permit.send(e);
            }
            Self::flush(&mut st, tx);
        }
    }

    /// Adds events behind any still waiting and delivers what fits now, without waiting.
    fn queue(&self, st: &mut State, events: Vec<BrokerEvent>) {
        match &self.events {
            Some(tx) => {
                st.undelivered.extend(events);
                Self::flush(st, tx);
            }
            None => st.undelivered.clear(),
        }
    }

    fn flush(st: &mut State, tx: &mpsc::Sender<BrokerEvent>) {
        while let Some(e) = st.undelivered.pop_front() {
            match tx.try_send(e) {
                Ok(()) => {}
                Err(TrySendError::Full(e)) => {
                    st.undelivered.push_front(e);
                    return;
                }
                Err(TrySendError::Closed(_)) => {
                    st.undelivered.clear();
                    return;
                }
            }
        }
    }
}

impl State {
    fn book(&mut self, symbol: &Symbol) -> &mut Sim {
        let (params, open, now) = (self.params.clone(), self.open, self.now);
        self.books.entry(symbol.clone()).or_insert_with(|| {
            let mut s = Sim::new(params);
            if open {
                s.step(Input::Open { t: now.max(0) });
            }
            s
        })
    }

    fn market(&mut self, symbol: &Symbol, input: Input) -> Result<Vec<Output>, AdapterError> {
        let t = input.time();
        if t < self.now {
            return Err(AdapterError::Unavailable(format!(
                "market data out of order: {t} ms after {} ms",
                self.now
            )));
        }
        match input {
            Input::Submit { .. }
            | Input::Bracket { .. }
            | Input::Modify { .. }
            | Input::Cancel { .. } => {
                return Err(AdapterError::Unavailable(
                    "orders go through submit and cancel".into(),
                ));
            }
            Input::Open { .. } | Input::Close { .. } | Input::Clock { .. } => {
                self.now = t;
                match input {
                    Input::Open { .. } => self.open = true,
                    Input::Close { .. } => self.open = false,
                    _ => {}
                }
                // Every stock, so a stock without news still opens, sees its orders arrive and expires its Day orders.
                self.book(symbol);
                let mut out = Vec::new();
                for sim in self.books.values_mut() {
                    out.extend(sim.step(input.clone()));
                }
                return Ok(out);
            }
            _ => {}
        }
        self.now = t;
        Ok(self.book(symbol).step(input))
    }

    fn events(&mut self, outputs: Vec<Output>) -> Vec<BrokerEvent> {
        let mut events = Vec::new();
        for o in outputs {
            match o {
                Output::Fill { id, qty, price, .. } => {
                    let Some(&intent) = self.orders.get(&id) else {
                        continue;
                    };
                    self.next_exec += 1;
                    let e = Execution {
                        exec_id: format!("SIM-{:010}", self.next_exec),
                        intent,
                        qty,
                        price,
                    };
                    self.executions.push(e.clone());
                    let done = self
                        .executions
                        .iter()
                        .filter(|x| x.intent == intent)
                        .map(|x| x.qty)
                        .sum::<Decimal>();
                    let wanted = self
                        .sent
                        .iter()
                        .find(|i| i.id == intent)
                        .map(|i| i.spec.qty());
                    events.push(BrokerEvent::Fill(e));
                    if wanted.is_some_and(|q| done >= q) {
                        self.statuses.insert(intent, BrokerStatus::Filled);
                        events.push(BrokerEvent::Status {
                            intent,
                            status: BrokerStatus::Filled,
                        });
                    }
                }
                Output::Cancelled { id, .. } | Output::Rejected { id, .. } => {
                    if let Some(&intent) = self.orders.get(&id) {
                        self.statuses.insert(intent, BrokerStatus::Cancelled);
                        events.push(BrokerEvent::Status {
                            intent,
                            status: BrokerStatus::Cancelled,
                        });
                    }
                }
                Output::Accepted { .. } | Output::Modified { .. } => {}
            }
        }
        events
    }

    fn order(&mut self, intent: &OrderIntent<Virtual>) -> Result<Order, AdapterError> {
        let side = match intent.spec.side() {
            Side::Buy => engine::Side::Buy,
            Side::Sell => engine::Side::Sell,
        };
        let kind = match intent.spec.order_type() {
            OrderType::Limit { limit } => Kind::Limit(limit),
            OrderType::Stop { stop } => Kind::Stop(stop),
            OrderType::Market => Kind::Limit(match side {
                engine::Side::Buy => FAR_BUY,
                engine::Side::Sell => FAR_SELL,
            }),
            OrderType::StopLimit { .. } => {
                return Err(AdapterError::Rejected {
                    code: 0,
                    message: "the simulator takes market, limit and stop orders".into(),
                });
            }
        };
        self.next_order += 1;
        Ok(Order {
            id: OrderId(self.next_order),
            side,
            kind,
            qty: intent.spec.qty(),
            tif: match intent.spec.tif() {
                TimeInForce::Day => Tif::Day,
                TimeInForce::Gtc => Tif::Gtc,
            },
        })
    }
}

impl ExecutionAdapter<Virtual> for SimAdapter {
    async fn submit(&self, intent: &OrderIntent<Virtual>) -> Result<SubmitAck, AdapterError> {
        let mut st = self.state.lock().unwrap();
        if st.intents.contains_key(&intent.id) {
            return Err(AdapterError::Rejected {
                code: 0,
                message: format!("intent {} was sent already", intent.id),
            });
        }
        let order = st.order(intent)?;
        let id = order.id;
        let t = st.now.max(0);
        let out = st.book(&intent.symbol).step(Input::Submit { t, order });
        // The step may also carry news of earlier orders that fell due at the same moment.
        let refused = out.iter().find_map(|o| match o {
            Output::Rejected { id: r, why, .. } if *r == id => Some(*why),
            _ => None,
        });
        if refused.is_none() {
            st.orders.insert(id, intent.id);
            st.intents.insert(intent.id, (intent.symbol.clone(), id));
            st.statuses.insert(intent.id, BrokerStatus::Working);
            st.sent.push(intent.clone());
        }
        let events = st.events(out);
        self.queue(&mut st, events);
        match refused {
            Some(why) => Err(AdapterError::Rejected {
                code: 0,
                message: why.to_string(),
            }),
            None => Ok(SubmitAck {
                env: domain::Env::Virtual,
                intent: intent.id,
            }),
        }
    }

    async fn cancel(&self, intent: IntentId) -> Result<(), AdapterError> {
        let mut st = self.state.lock().unwrap();
        let Some((symbol, id)) = st.intents.get(&intent).cloned() else {
            return Err(AdapterError::Rejected {
                code: 0,
                message: format!("no order for intent {intent}"),
            });
        };
        let t = st.now.max(0);
        let out = st.book(&symbol).step(Input::Cancel { t, id });
        let events = st.events(out);
        self.queue(&mut st, events);
        Ok(())
    }

    async fn orders(&self) -> Result<Vec<BrokerOrder>, AdapterError> {
        let st = self.state.lock().unwrap();
        Ok(st
            .statuses
            .iter()
            .map(|(&intent, &status)| BrokerOrder { intent, status })
            .collect())
    }

    async fn executions(&self) -> Result<Vec<Execution>, AdapterError> {
        Ok(self.state.lock().unwrap().executions.clone())
    }
}
