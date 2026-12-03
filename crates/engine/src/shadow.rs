//! The shadow simulator (Doc 9, 9.10; Stage 5, B64): every Paper order, and later every Live order, also goes to
//! a simulator fed the same quotes and prints, and what it predicts is kept next to what IBKR did.
//!
//! [`Shadow`] is for one account. Its desk gives it:
//!
//! - the market, as the Virtual simulator gets it: quotes, trade prints, the open, the close and the clock;
//! - each order as it goes to IBKR: a bracket, a single order, a new price, a cancel;
//! - each fill IBKR reports, and the moment IBKR says an order has ended.
//!
//! [`Shadow::take`] then hands back one [`Row`] an order: the prediction next to the real fill, for
//! `trd.SimShadow`. Nothing here sends anything anywhere: it holds [`sim::engine::Sim`]s, which are pure, and
//! takes `OrderIntent<E>` for a broker environment only, so a Virtual order can't be shadowed (in Virtual the
//! simulator's fill is the fill).
//!
//! Choices of mine, where the blueprint is silent:
//!
//! - **When a row is taken.** [`SETTLE_MS`] after IBKR says the order has ended, on the market's clock, so a
//!   prediction a moment later than the real fill still counts. What the simulator has filled by then is the
//!   prediction; its order is then cancelled.
//! - **Which clock times a real fill.** The moment the fill reached the desk, on the same clock as the market
//!   inputs. IBKR's own execution time has whole seconds only, which is too coarse to tune 300 ms with.
//! - **After a restart** the shadow starts empty, and orders sent before it get no row, because a prediction that
//!   missed part of the order's life would be wrong.

use domain::{BrokerEnv, IntentId, OrderIntent, OrderType, Side, Symbol, TimeInForce};
use rust_decimal::Decimal;
use sim::engine::{self, Basis, Input, Kind, Ms, Order, OrderId, Output, Params, Sim, Tif};
use std::collections::{BTreeMap, HashMap};
use std::marker::PhantomData;

/// How long after an order's end at IBKR its row is taken.
pub const SETTLE_MS: Ms = 5_000;

/// A market order's limit: far enough through any book that the walk sets the price (as the Virtual adapter).
const FAR_BUY: Decimal = Decimal::from_parts(1_000_000, 0, 0, false, 0);
const FAR_SELL: Decimal = Decimal::from_parts(1, 0, 0, false, 2);

/// One side of the comparison: when the first fill came, how many shares filled in all, and at what average.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seen {
    pub first_fill_ms: Ms,
    pub qty: Decimal,
    /// Rounded to 6 decimal places, as the table keeps it.
    pub avg_price: Decimal,
}

/// One order's prediction next to its real fill: a `trd.SimShadow` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub intent: IntentId,
    pub symbol: Symbol,
    /// `None`: the simulator predicted no fill.
    pub predicted: Option<Seen>,
    /// The rule that made the first predicted fill.
    pub basis: Option<Basis>,
    /// `None`: IBKR filled nothing.
    pub actual: Option<Seen>,
    /// When IBKR said the order had ended, on the market's clock.
    pub ended_ms: Ms,
    /// The simulator's version in force when the order was given.
    pub version: String,
}

pub use sim::calibration::basis_name;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShadowError {
    /// The intent was given before.
    Twice(IntentId),
    /// No order for this intent: never given, or its row was taken.
    Unknown(IntentId),
    /// Stop-limit orders: the simulator has none.
    Unsupported,
    /// A bracket's legs must be for one stock.
    Mixed,
    /// A market input older than the last one, or an order where a market input belongs.
    Input(String),
    /// The simulator refused the order.
    Refused(&'static str),
}

impl std::fmt::Display for ShadowError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ShadowError::Twice(i) => write!(f, "intent {i} was shadowed already"),
            ShadowError::Unknown(i) => write!(f, "no shadow order for intent {i}"),
            ShadowError::Unsupported => {
                write!(f, "the simulator takes market, limit and stop orders")
            }
            ShadowError::Mixed => write!(f, "a bracket's legs must be for one stock"),
            ShadowError::Input(why) => write!(f, "{why}"),
            ShadowError::Refused(why) => write!(f, "the simulator refused the order: {why}"),
        }
    }
}

impl std::error::Error for ShadowError {}

#[derive(Debug, Clone, Default)]
struct Tally {
    first_ms: Option<Ms>,
    qty: Decimal,
    value: Decimal,
}

impl Tally {
    fn add(&mut self, t: Ms, qty: Decimal, price: Decimal) {
        self.first_ms = Some(self.first_ms.map_or(t, |f| f.min(t)));
        self.qty += qty;
        self.value += qty * price;
    }

    fn seen(&self) -> Option<Seen> {
        let first_fill_ms = self.first_ms?;
        (self.qty > Decimal::ZERO).then(|| Seen {
            first_fill_ms,
            qty: self.qty,
            avg_price: (self.value / self.qty).round_dp(6),
        })
    }
}

#[derive(Debug, Clone)]
struct Tracked {
    symbol: Symbol,
    id: OrderId,
    predicted: Tally,
    basis: Option<Basis>,
    actual: Tally,
    /// The simulator's own order is finished: filled, cancelled or refused.
    sim_done: bool,
    ended_ms: Option<Ms>,
    /// The simulator's version in force when the order was given (`trd.SimShadow.SimModelVersion`).
    version: String,
}

/// One account's shadow simulator.
pub struct Shadow<E: BrokerEnv> {
    params: Params,
    version: String,
    books: BTreeMap<Symbol, Sim>,
    now: Ms,
    open: bool,
    next_order: u64,
    orders: HashMap<OrderId, IntentId>,
    tracked: BTreeMap<IntentId, Tracked>,
    env: PhantomData<fn() -> E>,
}

impl<E: BrokerEnv> Shadow<E> {
    /// With the settings the Virtual simulator runs on now, so the prediction is what Virtual would have done.
    pub fn new(params: Params) -> Self {
        Shadow {
            params,
            version: sim::model::DEFAULT_VERSION.to_string(),
            books: BTreeMap::new(),
            now: Ms::MIN,
            open: false,
            next_order: 0,
            orders: HashMap::new(),
            tracked: BTreeMap::new(),
            env: PhantomData,
        }
    }

    /// New settings from now on, so its predictions stay the ones Virtual would make (Doc 9, 9.10).
    /// `version`: theirs ([`sim::model::Model::version`]), which the rows of the orders given from now on carry.
    pub fn set_params(&mut self, params: Params, version: String) {
        for s in self.books.values_mut() {
            s.set_params(params.clone());
        }
        self.params = params;
        self.version = version;
    }

    /// Orders being followed: given, and their row not yet taken.
    pub fn following(&self) -> usize {
        self.tracked.len()
    }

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

    /// One market input for one stock, in time order. The open, the close and the clock go to every stock.
    pub fn market(&mut self, symbol: &Symbol, input: Input) -> Result<(), ShadowError> {
        let t = input.time();
        if t < self.now {
            return Err(ShadowError::Input(format!(
                "market data out of order: {t} ms after {} ms",
                self.now
            )));
        }
        let out = match input {
            Input::Submit { .. }
            | Input::Bracket { .. }
            | Input::Modify { .. }
            | Input::Cancel { .. } => {
                return Err(ShadowError::Input(
                    "orders go through bracket, submit, modify and cancel".into(),
                ));
            }
            Input::Open { .. } | Input::Close { .. } | Input::Clock { .. } => {
                self.now = t;
                match input {
                    Input::Open { .. } => self.open = true,
                    Input::Close { .. } => self.open = false,
                    _ => {}
                }
                self.book(symbol);
                let mut out = Vec::new();
                for sim in self.books.values_mut() {
                    out.extend(sim.step(input.clone()));
                }
                out
            }
            Input::Quote { .. } | Input::Trade { .. } => {
                self.now = t;
                self.book(symbol).step(input)
            }
        };
        self.absorb(out);
        Ok(())
    }

    fn order(&mut self, intent: &OrderIntent<E>) -> Result<Order, ShadowError> {
        if self.tracked.contains_key(&intent.id) {
            return Err(ShadowError::Twice(intent.id));
        }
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
            OrderType::StopLimit { .. } => return Err(ShadowError::Unsupported),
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

    fn track(&mut self, intent: &OrderIntent<E>, id: OrderId) {
        self.orders.insert(id, intent.id);
        self.tracked.insert(
            intent.id,
            Tracked {
                symbol: intent.symbol.clone(),
                id,
                predicted: Tally::default(),
                basis: None,
                actual: Tally::default(),
                sim_done: false,
                ended_ms: None,
                version: self.version.clone(),
            },
        );
    }

    fn refused(out: &[Output], ids: &[OrderId]) -> Option<&'static str> {
        out.iter().find_map(|o| match o {
            Output::Rejected { id, why, .. } if ids.contains(id) => Some(*why),
            _ => None,
        })
    }

    /// One order, as it goes to IBKR. It arrives at the simulator at the latest market time.
    pub fn submit(&mut self, intent: &OrderIntent<E>) -> Result<(), ShadowError> {
        let order = self.order(intent)?;
        let id = order.id;
        let t = self.now.max(0);
        let out = self.book(&intent.symbol).step(Input::Submit { t, order });
        let refused = Self::refused(&out, &[id]);
        if refused.is_none() {
            self.track(intent, id);
        }
        self.absorb(out);
        refused.map_or(Ok(()), |why| Err(ShadowError::Refused(why)))
    }

    /// An entry bracket, as it goes to IBKR: the entry, its take-profit and its stop.
    pub fn bracket(
        &mut self,
        entry: &OrderIntent<E>,
        take_profit: &OrderIntent<E>,
        stop: &OrderIntent<E>,
    ) -> Result<(), ShadowError> {
        if take_profit.symbol != entry.symbol || stop.symbol != entry.symbol {
            return Err(ShadowError::Mixed);
        }
        if take_profit.id == entry.id || stop.id == entry.id || stop.id == take_profit.id {
            return Err(ShadowError::Twice(stop.id));
        }
        let before = self.next_order;
        let legs = (|| {
            Ok::<_, ShadowError>((
                self.order(entry)?,
                self.order(take_profit)?,
                self.order(stop)?,
            ))
        })();
        let (e, tp, st) = match legs {
            Ok(l) => l,
            Err(err) => {
                self.next_order = before;
                return Err(err);
            }
        };
        let ids = [e.id, tp.id, st.id];
        let t = self.now.max(0);
        let out = self.book(&entry.symbol).step(Input::Bracket {
            t,
            entry: e,
            take_profit: tp,
            stop: st,
        });
        let refused = Self::refused(&out, &ids);
        if refused.is_none() {
            self.track(entry, ids[0]);
            self.track(take_profit, ids[1]);
            self.track(stop, ids[2]);
        }
        self.absorb(out);
        refused.map_or(Ok(()), |why| Err(ShadowError::Refused(why)))
    }

    /// A new limit or stop price, as it goes to IBKR.
    pub fn modify(&mut self, intent: IntentId, price: Decimal) -> Result<(), ShadowError> {
        let (symbol, id) = self.known(intent)?;
        let t = self.now.max(0);
        let out = self.book(&symbol).step(Input::Modify { t, id, price });
        self.absorb(out);
        Ok(())
    }

    /// A cancel, as it goes to IBKR. In the simulator, as at IBKR, a fill can still beat it.
    pub fn cancel(&mut self, intent: IntentId) -> Result<(), ShadowError> {
        let (symbol, id) = self.known(intent)?;
        let t = self.now.max(0);
        let out = self.book(&symbol).step(Input::Cancel { t, id });
        self.absorb(out);
        Ok(())
    }

    fn known(&self, intent: IntentId) -> Result<(Symbol, OrderId), ShadowError> {
        self.tracked
            .get(&intent)
            .map(|t| (t.symbol.clone(), t.id))
            .ok_or(ShadowError::Unknown(intent))
    }

    /// A fill IBKR reported, timed when it reached the desk. A fill for an order the shadow doesn't follow (sent
    /// before a restart) is not an error and changes nothing.
    pub fn fill(&mut self, intent: IntentId, at_ms: Ms, qty: Decimal, price: Decimal) {
        if let Some(t) = self.tracked.get_mut(&intent) {
            t.actual.add(at_ms, qty, price);
        }
    }

    /// IBKR says the order has ended: filled, cancelled, expired or rejected. Its row is due [`SETTLE_MS`]
    /// later. Told twice, the first time counts.
    pub fn ended(&mut self, intent: IntentId) {
        let now = self.now.max(0);
        if let Some(t) = self.tracked.get_mut(&intent) {
            t.ended_ms.get_or_insert(now);
        }
    }

    fn absorb(&mut self, out: Vec<Output>) {
        for o in out {
            match o {
                Output::Fill {
                    t,
                    id,
                    qty,
                    price,
                    basis,
                    ..
                } => {
                    let Some(tr) = self.orders.get(&id).and_then(|i| self.tracked.get_mut(i))
                    else {
                        continue;
                    };
                    tr.basis.get_or_insert(basis);
                    tr.predicted.add(t, qty, price);
                }
                Output::Cancelled { id, .. } | Output::Rejected { id, .. } => {
                    if let Some(tr) = self.orders.get(&id).and_then(|i| self.tracked.get_mut(i)) {
                        tr.sim_done = true;
                    }
                }
                Output::Accepted { .. } | Output::Modified { .. } => {}
            }
        }
    }

    /// The rows that are due: every order IBKR ended at least [`SETTLE_MS`] ago, oldest end first. Each is handed
    /// back once; its simulated order, if it is still working, is cancelled.
    pub fn take(&mut self) -> Vec<Row> {
        let now = self.now;
        self.take_where(|ended| now.saturating_sub(ended) >= SETTLE_MS)
    }

    /// Every order IBKR has ended, due or not: for a shutdown, so no finished order is left without its row.
    pub fn take_all(&mut self) -> Vec<Row> {
        self.take_where(|_| true)
    }

    fn take_where(&mut self, due: impl Fn(Ms) -> bool) -> Vec<Row> {
        let mut intents: Vec<(Ms, IntentId)> = self
            .tracked
            .iter()
            .filter_map(|(i, t)| t.ended_ms.filter(|e| due(*e)).map(|e| (e, *i)))
            .collect();
        intents.sort();
        let mut rows = Vec::new();
        for (ended_ms, intent) in intents {
            let Some(t) = self.tracked.remove(&intent) else {
                continue;
            };
            self.orders.remove(&t.id);
            let filled = t.predicted.qty;
            rows.push(Row {
                intent,
                symbol: t.symbol.clone(),
                predicted: t.predicted.seen(),
                basis: t.predicted.seen().and(t.basis),
                actual: t.actual.seen(),
                ended_ms,
                version: t.version.clone(),
            });
            // The real order is gone, so the simulated one must not keep working: a later fill would move the
            // simulator's position for its bracket without a real counterpart.
            let whole = self
                .books
                .get(&t.symbol)
                .and_then(|s| s.filled(t.id))
                .is_some_and(|f| f > filled);
            if !t.sim_done && !whole {
                let at = self.now.max(0);
                let out = self.book(&t.symbol).step(Input::Cancel { t: at, id: t.id });
                self.absorb(out);
            }
        }
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::{AccountId, OrderSpec, Paper, Purpose, RiskDecisionId};
    use sim::engine::Quote;
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn sym(s: &str) -> Symbol {
        Symbol::new(s).unwrap()
    }

    fn id(n: u128) -> IntentId {
        IntentId::from_u128(n)
    }

    fn intent(
        n: u128,
        symbol: &str,
        purpose: Purpose,
        qty: &str,
        ty: OrderType,
    ) -> OrderIntent<Paper> {
        let tif = if purpose == Purpose::Entry {
            TimeInForce::Day
        } else {
            TimeInForce::Gtc
        };
        OrderIntent {
            id: id(n),
            account: AccountId::from_u128(1),
            bot: None,
            symbol: sym(symbol),
            spec: OrderSpec::new(purpose, d(qty), ty, tif).unwrap(),
            risk_decision: RiskDecisionId::from_u128(2),
        }
    }

    fn limit(p: &str) -> OrderType {
        OrderType::Limit { limit: d(p) }
    }

    fn quote(t: Ms, bid: &str, ask: &str, size: &str) -> Input {
        Input::Quote {
            t,
            q: Quote {
                bid: d(bid),
                ask: d(ask),
                bid_size: d(size),
                ask_size: d(size),
            },
        }
    }

    fn trade(t: Ms, price: &str, size: &str, total: &str) -> Input {
        Input::Trade {
            t,
            price: d(price),
            size: d(size),
            total: d(total),
        }
    }

    /// A shadow with AAPL open at 10:00:00.000 (time 0 here) and quoted 99.99 at 100.00, 500 shares a side.
    fn open() -> Shadow<Paper> {
        let mut s = Shadow::new(Params::default());
        let a = sym("AAPL");
        s.market(&a, Input::Open { t: 0 }).unwrap();
        s.market(&a, quote(0, "99.99", "100.00", "500")).unwrap();
        s
    }

    fn bracket(s: &mut Shadow<Paper>, n: u128, qty: &str) {
        s.bracket(
            &intent(n, "AAPL", Purpose::Entry, qty, limit("100.00")),
            &intent(n + 1, "AAPL", Purpose::Target, qty, limit("101.00")),
            &intent(
                n + 2,
                "AAPL",
                Purpose::Stop,
                qty,
                OrderType::Stop { stop: d("99.00") },
            ),
        )
        .unwrap();
    }

    #[test]
    fn a_marketable_entry_is_predicted_300_ms_after_it_is_sent_next_to_the_real_fill() {
        let mut s = open();
        let a = sym("AAPL");
        s.market(&a, Input::Clock { t: 1_000 }).unwrap();
        bracket(&mut s, 10, "100");
        // IBKR filled it 120 ms after it was sent, at the ask.
        s.fill(id(10), 1_120, d("100"), d("100.00"));
        s.market(&a, Input::Clock { t: 1_300 }).unwrap();
        s.ended(id(10));
        // Not due yet: 5 seconds after the end.
        s.market(
            &a,
            Input::Clock {
                t: 1_300 + SETTLE_MS - 1,
            },
        )
        .unwrap();
        assert!(s.take().is_empty());
        s.market(
            &a,
            Input::Clock {
                t: 1_300 + SETTLE_MS,
            },
        )
        .unwrap();
        let rows = s.take();
        assert_eq!(
            rows,
            vec![Row {
                intent: id(10),
                symbol: a.clone(),
                predicted: Some(Seen {
                    first_fill_ms: 1_300,
                    qty: d("100"),
                    avg_price: d("100.00"),
                }),
                basis: Some(Basis::Marketable),
                actual: Some(Seen {
                    first_fill_ms: 1_120,
                    qty: d("100"),
                    avg_price: d("100.00"),
                }),
                ended_ms: 1_300,
                version: "sim-1".into(),
            }]
        );
        // Handed back once; the children are still followed.
        assert!(s.take().is_empty());
        assert_eq!(s.following(), 2);
    }

    #[test]
    fn each_row_carries_the_version_in_force_when_its_order_was_given() {
        let mut s = open();
        let a = sym("AAPL");
        s.market(&a, Input::Clock { t: 1_000 }).unwrap();
        bracket(&mut s, 10, "100");
        // New settings while the first order works: only the orders given from now on are of them.
        s.set_params(Params::top_of_book(), "sim-0000abcd".into());
        bracket(&mut s, 20, "100");
        for n in [10, 20] {
            s.fill(id(n), 1_120, d("100"), d("100.00"));
            s.ended(id(n));
        }
        s.market(
            &a,
            Input::Clock {
                t: 1_120 + SETTLE_MS,
            },
        )
        .unwrap();
        let rows = s.take();
        let by: Vec<(IntentId, &str)> = rows
            .iter()
            .map(|r| (r.intent, r.version.as_str()))
            .collect();
        assert_eq!(by, vec![(id(10), "sim-1"), (id(20), "sim-0000abcd")]);
    }

    #[test]
    fn partial_fills_give_the_first_time_the_total_and_the_weighted_average() {
        let mut s = open();
        let a = sym("AAPL");
        // 800 shares against 500 displayed: the simulator takes 500 at 100.00 and, one tick worse, 300 at
        // 100.01, with a limit that allows it.
        s.bracket(
            &intent(10, "AAPL", Purpose::Entry, "800", limit("100.05")),
            &intent(11, "AAPL", Purpose::Target, "800", limit("101.00")),
            &intent(
                12,
                "AAPL",
                Purpose::Stop,
                "800",
                OrderType::Stop { stop: d("99.00") },
            ),
        )
        .unwrap();
        s.market(&a, Input::Clock { t: 300 }).unwrap();
        // IBKR: 300 at 100.00, then 500 at 100.02.
        s.fill(id(10), 350, d("300"), d("100.00"));
        s.fill(id(10), 900, d("500"), d("100.02"));
        s.ended(id(10));
        s.market(&a, Input::Clock { t: 300 + SETTLE_MS }).unwrap();
        let row = s.take().remove(0);
        // (500 x 100.00 + 300 x 100.01) / 800 = 100.00375
        assert_eq!(
            row.predicted,
            Some(Seen {
                first_fill_ms: 300,
                qty: d("800"),
                avg_price: d("100.00375"),
            })
        );
        // (300 x 100.00 + 500 x 100.02) / 800 = 100.0125
        assert_eq!(
            row.actual,
            Some(Seen {
                first_fill_ms: 350,
                qty: d("800"),
                avg_price: d("100.0125"),
            })
        );
    }

    #[test]
    fn an_order_only_one_side_filled_says_so() {
        let a = sym("AAPL");
        // Only IBKR: a resting buy at the bid that IBKR filled and the simulator, at the back of the queue, didn't.
        let mut s = open();
        s.bracket(
            &intent(10, "AAPL", Purpose::Entry, "100", limit("99.99")),
            &intent(11, "AAPL", Purpose::Target, "100", limit("101.00")),
            &intent(
                12,
                "AAPL",
                Purpose::Stop,
                "100",
                OrderType::Stop { stop: d("99.00") },
            ),
        )
        .unwrap();
        s.market(&a, Input::Clock { t: 300 }).unwrap();
        s.fill(id(10), 2_000, d("100"), d("99.99"));
        s.market(&a, Input::Clock { t: 2_000 }).unwrap();
        s.ended(id(10));
        s.market(
            &a,
            Input::Clock {
                t: 2_000 + SETTLE_MS,
            },
        )
        .unwrap();
        let row = s.take().remove(0);
        assert_eq!((row.predicted, row.basis), (None, None));
        assert_eq!(row.actual.map(|x| x.qty), Some(d("100")));
        // Its simulated entry was cancelled with the row, so a later print through the price fills nothing.
        s.market(&a, trade(8_000, "99.90", "1000", "1000")).unwrap();
        s.ended(id(11));
        s.ended(id(12));
        assert!(s.take_all().iter().all(|r| r.predicted.is_none()));

        // Only the simulator: the simulator fills a marketable entry that IBKR cancelled unfilled.
        let mut s = open();
        bracket(&mut s, 20, "100");
        s.market(&a, Input::Clock { t: 300 }).unwrap();
        s.ended(id(20));
        s.market(&a, Input::Clock { t: 300 + SETTLE_MS }).unwrap();
        let row = s.take().remove(0);
        assert_eq!(row.predicted.map(|x| x.qty), Some(d("100")));
        assert_eq!(row.basis, Some(Basis::Marketable));
        assert_eq!(row.actual, None);

        // Neither: a far limit both left alone.
        let mut s = open();
        s.submit(&intent(30, "AAPL", Purpose::Entry, "100", limit("90.00")))
            .unwrap();
        s.market(&a, Input::Clock { t: 300 }).unwrap();
        s.cancel(id(30)).unwrap();
        s.ended(id(30));
        s.market(&a, Input::Clock { t: 300 + SETTLE_MS }).unwrap();
        let row = s.take().remove(0);
        assert_eq!((row.predicted, row.basis, row.actual), (None, None, None));
    }

    #[test]
    fn a_prediction_a_moment_after_the_real_end_still_counts() {
        let mut s = open();
        let a = sym("AAPL");
        bracket(&mut s, 10, "100");
        // IBKR filled and ended it at once, before the simulator's 300 ms were up.
        s.fill(id(10), 50, d("100"), d("100.00"));
        s.market(&a, Input::Clock { t: 100 }).unwrap();
        s.ended(id(10));
        s.market(&a, Input::Clock { t: 100 + SETTLE_MS }).unwrap();
        let row = s.take().remove(0);
        assert_eq!(row.predicted.map(|x| x.first_fill_ms), Some(300));
        assert_eq!(row.ended_ms, 100);
    }

    #[test]
    fn a_stop_is_predicted_250_ms_after_the_print_that_triggers_it() {
        let mut s = open();
        let a = sym("AAPL");
        bracket(&mut s, 10, "100");
        s.market(&a, Input::Clock { t: 300 }).unwrap();
        s.fill(id(10), 300, d("100"), d("100.00"));
        s.ended(id(10));
        // The market falls: quoted 98.98 at 98.99, and a print at 98.99 triggers the stop at 99.00.
        s.market(&a, quote(10_000, "98.98", "98.99", "500"))
            .unwrap();
        s.market(&a, trade(10_000, "98.99", "100", "100")).unwrap();
        s.market(&a, Input::Clock { t: 10_250 }).unwrap();
        // IBKR's stop filled 400 ms after the print, a cent lower.
        s.fill(id(12), 10_400, d("100"), d("98.97"));
        s.ended(id(12));
        // IBKR cancelled the take-profit when the stop filled.
        s.ended(id(11));
        s.market(
            &a,
            Input::Clock {
                t: 10_250 + SETTLE_MS,
            },
        )
        .unwrap();
        let rows = s.take();
        assert_eq!(rows.len(), 3);
        let stop = rows.iter().find(|r| r.intent == id(12)).unwrap();
        assert_eq!(
            stop.predicted,
            Some(Seen {
                first_fill_ms: 10_250,
                qty: d("100"),
                avg_price: d("98.98"),
            })
        );
        assert_eq!(stop.basis, Some(Basis::Stop));
        assert_eq!(
            stop.actual.map(|x| (x.first_fill_ms, x.avg_price)),
            Some((10_400, d("98.97")))
        );
        let target = rows.iter().find(|r| r.intent == id(11)).unwrap();
        assert_eq!((target.predicted, target.actual), (None, None));
        assert_eq!(s.following(), 0);
    }

    #[test]
    fn a_new_price_and_a_cancel_reach_the_simulated_order_too() {
        let mut s = open();
        let a = sym("AAPL");
        // A buy at 99.50 rests; re-priced to the ask it is marketable 300 ms later.
        s.submit(&intent(10, "AAPL", Purpose::Entry, "100", limit("99.50")))
            .unwrap();
        s.market(&a, Input::Clock { t: 300 }).unwrap();
        s.modify(id(10), d("100.00")).unwrap();
        s.market(&a, Input::Clock { t: 600 }).unwrap();
        s.ended(id(10));
        let row = s.take_all().remove(0);
        assert_eq!(
            row.predicted.map(|x| (x.first_fill_ms, x.avg_price)),
            Some((600, d("100.00")))
        );

        // A cancelled order is not filled by a later quote.
        let mut s = open();
        s.submit(&intent(20, "AAPL", Purpose::Entry, "100", limit("99.50")))
            .unwrap();
        s.market(&a, Input::Clock { t: 300 }).unwrap();
        s.cancel(id(20)).unwrap();
        s.market(&a, Input::Clock { t: 600 }).unwrap();
        s.market(&a, quote(700, "99.40", "99.45", "500")).unwrap();
        s.ended(id(20));
        assert_eq!(s.take_all().remove(0).predicted, None);
    }

    #[test]
    fn a_market_sell_walks_the_bid_as_in_virtual() {
        let mut s = open();
        let a = sym("AAPL");
        s.submit(&intent(
            10,
            "AAPL",
            Purpose::Flatten,
            "600",
            OrderType::Market,
        ))
        .unwrap();
        s.market(&a, Input::Clock { t: 300 }).unwrap();
        s.ended(id(10));
        let row = s.take_all().remove(0);
        // 500 at 99.99 and 100 one tick lower: (500 x 99.99 + 100 x 99.98) / 600 = 99.988333...
        assert_eq!(row.predicted.map(|x| x.avg_price), Some(d("99.988333")));
    }

    #[test]
    fn what_cant_be_shadowed_is_refused_and_leaves_nothing_behind() {
        let mut s = open();
        let a = sym("AAPL");
        let e = intent(10, "AAPL", Purpose::Entry, "100", limit("100.00"));
        s.submit(&e).unwrap();
        assert_eq!(s.submit(&e), Err(ShadowError::Twice(id(10))));
        assert_eq!(
            s.submit(&intent(
                11,
                "AAPL",
                Purpose::Exit,
                "100",
                OrderType::StopLimit {
                    stop: d("99"),
                    limit: d("98.90")
                }
            )),
            Err(ShadowError::Unsupported)
        );
        assert_eq!(
            s.bracket(
                &intent(20, "AAPL", Purpose::Entry, "100", limit("100.00")),
                &intent(21, "MSFT", Purpose::Target, "100", limit("101.00")),
                &intent(
                    22,
                    "AAPL",
                    Purpose::Stop,
                    "100",
                    OrderType::Stop { stop: d("99.00") }
                ),
            ),
            Err(ShadowError::Mixed)
        );
        assert_eq!(s.cancel(id(99)), Err(ShadowError::Unknown(id(99))));
        assert_eq!(s.modify(id(99), d("1")), Err(ShadowError::Unknown(id(99))));
        assert!(matches!(
            s.market(
                &a,
                Input::Cancel {
                    t: 1,
                    id: OrderId(1)
                }
            ),
            Err(ShadowError::Input(_))
        ));
        s.market(&a, Input::Clock { t: 500 }).unwrap();
        assert!(matches!(
            s.market(&a, Input::Clock { t: 499 }),
            Err(ShadowError::Input(_))
        ));
        assert_eq!(s.following(), 1);
        // A fill or an end for an order it doesn't follow changes nothing.
        s.fill(id(99), 600, d("5"), d("1"));
        s.ended(id(99));
        assert!(s.take_all().is_empty());
    }

    #[test]
    fn an_end_told_twice_counts_once_and_rows_come_oldest_end_first() {
        let mut s = open();
        let a = sym("AAPL");
        s.submit(&intent(10, "AAPL", Purpose::Entry, "100", limit("90.00")))
            .unwrap();
        s.submit(&intent(11, "AAPL", Purpose::Entry, "100", limit("90.00")))
            .unwrap();
        s.market(&a, Input::Clock { t: 1_000 }).unwrap();
        s.ended(id(11));
        s.market(&a, Input::Clock { t: 2_000 }).unwrap();
        s.ended(id(10));
        s.ended(id(11));
        s.market(
            &a,
            Input::Clock {
                t: 2_000 + SETTLE_MS,
            },
        )
        .unwrap();
        let rows = s.take();
        assert_eq!(
            rows.iter()
                .map(|r| (r.intent, r.ended_ms))
                .collect::<Vec<_>>(),
            vec![(id(11), 1_000), (id(10), 2_000)]
        );
    }

    #[test]
    fn a_second_stock_met_after_the_open_is_in_session() {
        let mut s = open();
        let m = sym("MSFT");
        s.market(&m, quote(100, "49.99", "50.00", "500")).unwrap();
        s.submit(&intent(10, "MSFT", Purpose::Entry, "100", limit("50.00")))
            .unwrap();
        s.market(&sym("AAPL"), Input::Clock { t: 400 }).unwrap();
        s.ended(id(10));
        assert_eq!(
            s.take_all()
                .remove(0)
                .predicted
                .map(|x| (x.first_fill_ms, x.avg_price)),
            Some((400, d("50.00")))
        );
    }

    #[test]
    fn the_basis_is_the_rule_of_the_first_predicted_fill() {
        let mut s = open();
        let a = sym("AAPL");
        // 800 shares at 100.00 against 500 displayed: 500 are taken at once, and the other 300 rest until a trade
        // prints through the price.
        s.submit(&intent(10, "AAPL", Purpose::Entry, "800", limit("100.00")))
            .unwrap();
        s.market(&a, Input::Clock { t: 400 }).unwrap();
        s.market(&a, trade(500, "99.99", "300", "1000")).unwrap();
        s.market(&a, Input::Clock { t: 1_000 }).unwrap();
        s.ended(id(10));
        let row = s.take_all().remove(0);
        assert_eq!(
            row.predicted,
            Some(Seen {
                first_fill_ms: 300,
                qty: d("800"),
                avg_price: d("100.00"),
            })
        );
        assert_eq!(row.basis, Some(Basis::Marketable));
    }

    #[test]
    fn once_an_entrys_row_is_taken_its_simulated_order_stops_working() {
        assert_eq!(SETTLE_MS, 5_000);
        let mut s = open();
        let a = sym("AAPL");
        // An entry resting below the market, with its bracket. IBKR cancels the entry at 1,000 ms and its
        // children 4 seconds later.
        s.bracket(
            &intent(10, "AAPL", Purpose::Entry, "100", limit("99.50")),
            &intent(11, "AAPL", Purpose::Target, "100", limit("101.00")),
            &intent(
                12,
                "AAPL",
                Purpose::Stop,
                "100",
                OrderType::Stop { stop: d("99.00") },
            ),
        )
        .unwrap();
        s.market(&a, Input::Clock { t: 1_000 }).unwrap();
        s.ended(id(10));
        s.market(&a, Input::Clock { t: 5_000 }).unwrap();
        s.ended(id(11));
        s.ended(id(12));
        // 5 seconds after the entry's end its row is taken: nothing predicted, nothing filled.
        s.market(&a, Input::Clock { t: 5_999 }).unwrap();
        assert!(s.take().is_empty());
        s.market(&a, Input::Clock { t: 6_000 }).unwrap();
        let rows = s.take();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            (rows[0].intent, rows[0].predicted, rows[0].actual),
            (id(10), None, None)
        );
        // Then the market falls through the entry's price and on through the stop's. Had the simulated entry
        // kept working it would fill now, and its stop after it, with no real order behind either.
        s.market(&a, quote(7_000, "99.40", "99.45", "500")).unwrap();
        s.market(&a, trade(7_100, "98.90", "100", "2000")).unwrap();
        s.market(&a, quote(7_200, "98.85", "98.90", "500")).unwrap();
        s.market(&a, Input::Clock { t: 10_000 }).unwrap();
        let rows = s.take();
        assert_eq!(
            rows.iter()
                .map(|r| (r.intent, r.predicted, r.actual))
                .collect::<Vec<_>>(),
            vec![(id(11), None, None), (id(12), None, None)]
        );
        assert_eq!(s.following(), 0);
    }

    #[test]
    fn the_names_the_table_keeps() {
        let all = [
            Basis::Marketable,
            Basis::PriceCame,
            Basis::TradeThrough,
            Basis::Queue,
            Basis::Stop,
        ];
        assert_eq!(
            all.map(basis_name),
            ["Marketable", "PriceCame", "TradeThrough", "Queue", "Stop"]
        );
    }
}
