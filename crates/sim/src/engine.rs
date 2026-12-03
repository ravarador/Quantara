//! Live Virtual fills from IBKR's quotes and trade prints (Doc 9).
//!
//! One `Sim` per stock, fed in time order. It is pure: the same inputs always give the same
//! outputs. Orders, modifications and cancels take effect `arrival_ms` after they are sent, so a
//! fill can beat a cancel, as at a real broker. Prices only ever come from what IBKR showed:
//! the best bid and ask with their sizes, and the trade prints of generic tick 375.

use rust_decimal::Decimal;
use std::collections::BTreeMap;

/// Milliseconds since the Unix epoch.
pub type Ms = i64;

/// A marketable order that walks this many price levels takes whatever is left at the last one.
const MAX_LEVELS: u32 = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OrderId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Buy,
    Sell,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Limit(Decimal),
    /// A sell stop: when a trade prints at or below the price it becomes a market order
    /// (IBKR's default "Last" trigger for stocks).
    Stop(Decimal),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tif {
    Day,
    Gtc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Order {
    pub id: OrderId,
    pub side: Side,
    pub kind: Kind,
    pub qty: Decimal,
    pub tif: Tif,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Quote {
    pub bid: Decimal,
    pub ask: Decimal,
    pub bid_size: Decimal,
    pub ask_size: Decimal,
}

impl Quote {
    /// A quote the simulator will trade against: both sides priced and sized, and not crossed.
    pub fn usable(&self) -> bool {
        self.bid > Decimal::ZERO
            && self.ask >= self.bid
            && self.bid_size > Decimal::ZERO
            && self.ask_size > Decimal::ZERO
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Input {
    Quote {
        t: Ms,
        q: Quote,
    },
    /// A tick-375 print: the last trade's price and size, and the day's running volume.
    Trade {
        t: Ms,
        price: Decimal,
        size: Decimal,
        total: Decimal,
    },
    Submit {
        t: Ms,
        order: Order,
    },
    /// An entry bracket sent together: BUY LMT entry, SELL LMT take-profit, SELL STP stop.
    Bracket {
        t: Ms,
        entry: Order,
        take_profit: Order,
        stop: Order,
    },
    /// A new limit or stop price for a working order.
    Modify {
        t: Ms,
        id: OrderId,
        price: Decimal,
    },
    Cancel {
        t: Ms,
        id: OrderId,
    },
    /// Regular trading hours begin.
    Open {
        t: Ms,
    },
    /// Regular trading hours end; Day orders expire.
    Close {
        t: Ms,
    },
    Clock {
        t: Ms,
    },
}

impl Input {
    pub fn time(&self) -> Ms {
        match self {
            Input::Quote { t, .. }
            | Input::Trade { t, .. }
            | Input::Submit { t, .. }
            | Input::Bracket { t, .. }
            | Input::Modify { t, .. }
            | Input::Cancel { t, .. }
            | Input::Open { t }
            | Input::Close { t }
            | Input::Clock { t } => *t,
        }
    }
}

/// Why a fill happened, kept with the fill so Virtual results can be explained and calibrated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Basis {
    /// Took the displayed bid or ask, walking further levels for a larger order.
    Marketable,
    /// The other side moved to our resting price.
    PriceCame,
    /// A trade printed through our resting price.
    TradeThrough,
    /// Enough shares traded at our price to clear the queue assumed ahead of us.
    Queue,
    /// A triggered stop's market order.
    Stop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    Requested,
    Expired,
    /// The bracket's position is closed, or its entry ended without a fill.
    BracketDone,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Output {
    Accepted {
        t: Ms,
        id: OrderId,
    },
    Fill {
        t: Ms,
        id: OrderId,
        /// Starts at 0 and rises with each modification; with the trading day it marks a new
        /// order for IBKR's commission minimum.
        version: u32,
        qty: Decimal,
        price: Decimal,
        basis: Basis,
        bid: Option<Decimal>,
        ask: Option<Decimal>,
    },
    Modified {
        t: Ms,
        id: OrderId,
        version: u32,
    },
    Cancelled {
        t: Ms,
        id: OrderId,
        why: Why,
    },
    Rejected {
        t: Ms,
        id: OrderId,
        why: &'static str,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Params {
    /// From sending an order, modification or cancel to it taking effect.
    pub arrival_ms: Ms,
    /// From a stop's trigger to its market order taking effect.
    pub stop_ms: Ms,
    /// How many ticks worse each further displayed size costs a marketable order.
    pub impact_ticks: u32,
    /// The share of the displayed size at our price assumed to be ahead of us when we join it.
    pub queue_fraction: Decimal,
    pub tick: Decimal,
}

impl Default for Params {
    fn default() -> Self {
        Params {
            arrival_ms: 300,
            stop_ms: 250,
            impact_ticks: 1,
            queue_fraction: Decimal::ONE,
            tick: Decimal::new(1, 2),
        }
    }
}

impl Params {
    /// What IBKR documents for paper trading: fills from the top of the book, nobody ahead of us.
    pub fn top_of_book() -> Self {
        Params {
            impact_ticks: 0,
            queue_fraction: Decimal::ZERO,
            ..Params::default()
        }
    }
}

#[derive(Clone, Debug)]
struct Working {
    order: Order,
    arrived: bool,
    done: bool,
    filled: Decimal,
    version: u32,
    /// For a take-profit or stop: its bracket's entry.
    child_of: Option<OrderId>,
    /// Shares assumed ahead of us at our price, once we know.
    queue_ahead: Option<Decimal>,
    /// The other side's price and size we last took from, so one displayed size is used once.
    used: Option<(Decimal, Decimal)>,
    /// Checked against a usable quote this session; until then a quote is a chance to take it.
    checked: bool,
    /// A stop that has triggered.
    fired: bool,
    /// The triggered stop's market order has taken effect and fills at the next usable quote.
    market: bool,
}

#[derive(Clone, Copy, Debug)]
struct Bracket {
    entry: OrderId,
    take_profit: OrderId,
    stop: OrderId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Cmd {
    Arrive(OrderId),
    Modify(OrderId, Decimal),
    Cancel(OrderId),
    Fire(OrderId),
}

pub struct Sim {
    p: Params,
    orders: BTreeMap<OrderId, Working>,
    brackets: Vec<Bracket>,
    pending: BTreeMap<(Ms, u64), Cmd>,
    seq: u64,
    quote: Option<Quote>,
    last_total: Option<Decimal>,
    in_session: bool,
    now: Ms,
}

impl Sim {
    pub fn new(p: Params) -> Self {
        Sim {
            p,
            orders: BTreeMap::new(),
            brackets: Vec::new(),
            pending: BTreeMap::new(),
            seq: 0,
            quote: None,
            last_total: None,
            in_session: false,
            now: Ms::MIN,
        }
    }

    /// New settings from now on, for the orders working too (Doc 9, 9.10).
    pub fn set_params(&mut self, p: Params) {
        self.p = p;
    }

    /// Shares filled so far for an order, if the simulator knows it.
    pub fn filled(&self, id: OrderId) -> Option<Decimal> {
        self.orders.get(&id).map(|w| w.filled)
    }

    /// Applies one input and returns what a broker would report. Inputs must come in time order.
    pub fn step(&mut self, input: Input) -> Vec<Output> {
        let t = input.time();
        assert!(t >= self.now, "inputs must come in time order");
        let mut out = Vec::new();
        self.run_due(t, &mut out);
        self.now = t;
        match input {
            Input::Quote { q, .. } => self.on_quote(t, q, &mut out),
            Input::Trade {
                price, size, total, ..
            } => self.on_trade(t, price, size, total, &mut out),
            Input::Submit { order, .. } => self.submit(t, order, &mut out),
            Input::Bracket {
                entry,
                take_profit,
                stop,
                ..
            } => self.submit_bracket(t, entry, take_profit, stop, &mut out),
            Input::Modify { id, price, .. } => {
                self.request(t, id, Cmd::Modify(id, price), &mut out)
            }
            Input::Cancel { id, .. } => self.request(t, id, Cmd::Cancel(id), &mut out),
            Input::Open { .. } => {
                // Every resting order is checked again against the session's first usable quote.
                self.in_session = true;
                for w in self.orders.values_mut() {
                    w.checked = false;
                    w.used = None;
                }
            }
            Input::Close { .. } => self.on_close(t, &mut out),
            Input::Clock { .. } => {}
        }
        out
    }

    fn run_due(&mut self, t: Ms, out: &mut Vec<Output>) {
        while let Some((&key, &cmd)) = self.pending.first_key_value() {
            if key.0 > t {
                break;
            }
            self.pending.remove(&key);
            let due = key.0;
            self.now = due;
            match cmd {
                Cmd::Arrive(id) => self.arrive(due, id, out),
                Cmd::Modify(id, price) => self.modify(due, id, price, out),
                Cmd::Cancel(id) => self.cancel(due, id, Why::Requested, out),
                Cmd::Fire(id) => {
                    if !self.orders[&id].done {
                        self.execute_market(due, id, out);
                    }
                }
            }
        }
    }

    fn schedule(&mut self, due: Ms, cmd: Cmd) {
        self.seq += 1;
        self.pending.insert((due, self.seq), cmd);
    }

    fn ids(&self) -> Vec<OrderId> {
        self.orders.keys().copied().collect()
    }

    // ---------------------------------------------------------------- orders in

    fn check(&self, o: &Order) -> Option<&'static str> {
        if self.orders.contains_key(&o.id) {
            return Some("duplicate order id");
        }
        if o.qty <= Decimal::ZERO || !o.qty.fract().is_zero() {
            return Some("quantity must be whole shares");
        }
        let (Kind::Limit(price) | Kind::Stop(price)) = o.kind;
        if price <= Decimal::ZERO {
            return Some("price must be positive");
        }
        if matches!(o.kind, Kind::Stop(_)) && o.side == Side::Buy {
            return Some("only sell stops are supported");
        }
        None
    }

    fn submit(&mut self, t: Ms, order: Order, out: &mut Vec<Output>) {
        if let Some(why) = self.check(&order) {
            out.push(Output::Rejected {
                t,
                id: order.id,
                why,
            });
            return;
        }
        let id = order.id;
        self.insert(order, None);
        self.schedule(t + self.p.arrival_ms, Cmd::Arrive(id));
    }

    fn check_bracket(&self, e: &Order, tp: &Order, s: &Order) -> Option<&'static str> {
        for o in [e, tp, s] {
            if let Some(why) = self.check(o) {
                return Some(why);
            }
        }
        if e.id == tp.id || e.id == s.id || tp.id == s.id {
            return Some("duplicate order id");
        }
        match (e.side, e.kind, tp.side, tp.kind, s.side, s.kind) {
            (
                Side::Buy,
                Kind::Limit(entry),
                Side::Sell,
                Kind::Limit(target),
                Side::Sell,
                Kind::Stop(stop),
            ) => {
                if !(stop < entry && entry < target) {
                    return Some(
                        "the stop must be below the entry, and the entry below the target",
                    );
                }
            }
            _ => return Some("a bracket is a buy limit, a sell limit and a sell stop"),
        }
        if tp.qty != e.qty || s.qty != e.qty {
            return Some("every leg needs the entry's quantity");
        }
        None
    }

    fn submit_bracket(
        &mut self,
        t: Ms,
        entry: Order,
        take_profit: Order,
        stop: Order,
        out: &mut Vec<Output>,
    ) {
        if let Some(why) = self.check_bracket(&entry, &take_profit, &stop) {
            for id in [entry.id, take_profit.id, stop.id] {
                out.push(Output::Rejected { t, id, why });
            }
            return;
        }
        let b = Bracket {
            entry: entry.id,
            take_profit: take_profit.id,
            stop: stop.id,
        };
        self.insert(entry, None);
        self.insert(take_profit, Some(b.entry));
        self.insert(stop, Some(b.entry));
        self.brackets.push(b);
        for id in [b.entry, b.take_profit, b.stop] {
            self.schedule(t + self.p.arrival_ms, Cmd::Arrive(id));
        }
    }

    fn insert(&mut self, order: Order, child_of: Option<OrderId>) {
        self.orders.insert(
            order.id,
            Working {
                order,
                arrived: false,
                done: false,
                filled: Decimal::ZERO,
                version: 0,
                child_of,
                queue_ahead: None,
                used: None,
                checked: false,
                fired: false,
                market: false,
            },
        );
    }

    fn request(&mut self, t: Ms, id: OrderId, cmd: Cmd, out: &mut Vec<Output>) {
        if !self.orders.contains_key(&id) {
            out.push(Output::Rejected {
                t,
                id,
                why: "unknown order",
            });
            return;
        }
        self.schedule(t + self.p.arrival_ms, cmd);
    }

    // ---------------------------------------------------------------- order state

    fn bracket_of(&self, id: OrderId) -> Option<Bracket> {
        self.brackets
            .iter()
            .copied()
            .find(|b| b.entry == id || b.take_profit == id || b.stop == id)
    }

    /// Shares the bracket holds: bought by the entry, less what its children sold.
    fn position(&self, b: Bracket) -> Decimal {
        self.orders[&b.entry].filled
            - self.orders[&b.take_profit].filled
            - self.orders[&b.stop].filled
    }

    /// Shares the order may still fill. A child never sells more than the bracket holds.
    fn remaining(&self, id: OrderId) -> Decimal {
        let w = &self.orders[&id];
        let own = w.order.qty - w.filled;
        match w.child_of {
            Some(_) => {
                let b = self.bracket_of(id).expect("a child belongs to a bracket");
                own.min(self.position(b))
            }
            None => own,
        }
    }

    /// Children wait for their entry's first fill.
    fn active(&self, id: OrderId) -> bool {
        match self.orders[&id].child_of {
            Some(entry) => self.orders[&entry].filled > Decimal::ZERO,
            None => true,
        }
    }

    fn live(&self, id: OrderId) -> bool {
        let w = &self.orders[&id];
        w.arrived && !w.done && self.active(id)
    }

    fn is_limit(&self, id: OrderId) -> bool {
        matches!(self.orders[&id].order.kind, Kind::Limit(_))
    }

    // ---------------------------------------------------------------- commands taking effect

    fn arrive(&mut self, t: Ms, id: OrderId, out: &mut Vec<Output>) {
        let w = self.orders.get_mut(&id).expect("known order");
        if w.done {
            return;
        }
        w.arrived = true;
        out.push(Output::Accepted { t, id });
        if self.in_session && self.active(id) && self.is_limit(id) {
            self.take(t, id, out);
            self.init_queue(id);
        }
    }

    fn modify(&mut self, t: Ms, id: OrderId, price: Decimal, out: &mut Vec<Output>) {
        let w = self.orders.get_mut(&id).expect("known order");
        if w.done {
            out.push(Output::Rejected {
                t,
                id,
                why: "order is no longer working",
            });
            return;
        }
        if w.fired {
            out.push(Output::Rejected {
                t,
                id,
                why: "the stop has already triggered",
            });
            return;
        }
        w.order.kind = match w.order.kind {
            Kind::Limit(_) => Kind::Limit(price),
            Kind::Stop(_) => Kind::Stop(price),
        };
        // A new price loses the order's place in the queue. The displayed size the order
        // already took stays taken.
        w.version += 1;
        w.queue_ahead = None;
        w.checked = false;
        out.push(Output::Modified {
            t,
            id,
            version: w.version,
        });
        if self.in_session && self.live(id) && self.is_limit(id) {
            self.take(t, id, out);
            self.init_queue(id);
        }
    }

    fn cancel(&mut self, t: Ms, id: OrderId, why: Why, out: &mut Vec<Output>) {
        let w = self.orders.get_mut(&id).expect("known order");
        if w.done {
            if why == Why::Requested {
                out.push(Output::Rejected {
                    t,
                    id,
                    why: "order is no longer working",
                });
            }
            return;
        }
        w.done = true;
        out.push(Output::Cancelled { t, id, why });
        if let Some(b) = self.bracket_of(id)
            && id == b.entry
        {
            self.settle(t, b, out);
        }
    }

    fn on_close(&mut self, t: Ms, out: &mut Vec<Output>) {
        self.in_session = false;
        for id in self.ids() {
            let w = &self.orders[&id];
            if !w.done && w.order.tif == Tif::Day {
                self.cancel(t, id, Why::Expired, out);
            }
        }
    }

    // ---------------------------------------------------------------- market data in

    fn on_quote(&mut self, t: Ms, q: Quote, out: &mut Vec<Output>) {
        self.quote = Some(q);
        if !self.in_session {
            return;
        }
        for id in self.ids() {
            if !self.live(id) {
                continue;
            }
            let w = &self.orders[&id];
            if w.market {
                self.execute_market(t, id, out);
            } else if let Kind::Limit(limit) = w.order.kind {
                if w.checked {
                    self.price_came(t, id, limit, q, out);
                } else {
                    self.take(t, id, out);
                }
                self.init_queue(id);
            }
        }
    }

    fn on_trade(
        &mut self,
        t: Ms,
        price: Decimal,
        size: Decimal,
        total: Decimal,
        out: &mut Vec<Output>,
    ) {
        // The day's running volume makes the volume exact even though prints are sampled.
        let vol = match self.last_total {
            Some(prev) if total >= prev => total - prev,
            _ => size,
        };
        self.last_total = Some(total);
        if !self.in_session {
            return;
        }
        for id in self.ids() {
            if !self.live(id) {
                continue;
            }
            let w = &self.orders[&id];
            match w.order.kind {
                Kind::Stop(stop) => {
                    if !w.fired && price <= stop {
                        self.orders.get_mut(&id).expect("known order").fired = true;
                        self.schedule(t + self.p.stop_ms, Cmd::Fire(id));
                    }
                }
                Kind::Limit(limit) => {
                    if vol > Decimal::ZERO {
                        self.print(t, id, limit, price, vol, out);
                    }
                }
            }
        }
    }

    // ---------------------------------------------------------------- fill rules

    /// The other side of the book for an order: the ask for a buy, the bid for a sell.
    fn opposite(side: Side, q: Quote) -> (Decimal, Decimal) {
        match side {
            Side::Buy => (q.ask, q.ask_size),
            Side::Sell => (q.bid, q.bid_size),
        }
    }

    /// The displayed size we may still take at a price: one displayed size is used once.
    fn available(&self, id: OrderId, price: Decimal, size: Decimal) -> Decimal {
        match self.orders[&id].used {
            Some((p, s)) if p == price => (size - s).max(Decimal::ZERO),
            _ => size,
        }
    }

    /// A limit order at or through the other side takes it.
    fn take(&mut self, t: Ms, id: OrderId, out: &mut Vec<Output>) {
        let Some(q) = self.quote.filter(Quote::usable) else {
            return;
        };
        let w = self.orders.get_mut(&id).expect("known order");
        let Kind::Limit(limit) = w.order.kind else {
            return;
        };
        w.checked = true;
        let (touch, _) = Self::opposite(w.order.side, q);
        let marketable = match w.order.side {
            Side::Buy => limit >= touch,
            Side::Sell => limit <= touch,
        };
        if marketable {
            self.walk(t, id, Some(limit), Basis::Marketable, out);
        }
    }

    /// Takes the displayed size at the touch, then one more displayed size per level, each
    /// level `impact_ticks` worse, never past the limit.
    fn walk(
        &mut self,
        t: Ms,
        id: OrderId,
        limit: Option<Decimal>,
        basis: Basis,
        out: &mut Vec<Output>,
    ) {
        let Some(q) = self.quote.filter(Quote::usable) else {
            return;
        };
        let side = self.orders[&id].order.side;
        let (touch, size) = Self::opposite(side, q);
        let first = self.available(id, touch, size);
        self.orders.get_mut(&id).expect("known order").used = Some((touch, size));
        let step = self.p.tick * Decimal::from(self.p.impact_ticks);
        for level in 0..MAX_LEVELS {
            let left = self.remaining(id);
            if left <= Decimal::ZERO || self.orders[&id].done {
                break;
            }
            let offset = step * Decimal::from(level);
            let price = match side {
                Side::Buy => touch + offset,
                Side::Sell => (touch - offset).max(self.p.tick),
            };
            let within = match (side, limit) {
                (_, None) => true,
                (Side::Buy, Some(l)) => price <= l,
                (Side::Sell, Some(l)) => price >= l,
            };
            if !within {
                break;
            }
            let chunk = if level + 1 == MAX_LEVELS {
                left
            } else if level == 0 {
                first
            } else {
                size
            };
            let f = left.min(chunk);
            if f > Decimal::ZERO {
                self.fill(t, id, f, price, basis, out);
            }
        }
    }

    /// A resting limit fills at its own price when the other side comes to it.
    fn price_came(&mut self, t: Ms, id: OrderId, limit: Decimal, q: Quote, out: &mut Vec<Output>) {
        if !q.usable() {
            return;
        }
        let side = self.orders[&id].order.side;
        let (touch, size) = Self::opposite(side, q);
        let came = match side {
            Side::Buy => touch <= limit,
            Side::Sell => touch >= limit,
        };
        if !came {
            return;
        }
        let f = self.remaining(id).min(self.available(id, touch, size));
        self.orders.get_mut(&id).expect("known order").used = Some((touch, size));
        if f > Decimal::ZERO {
            self.fill(t, id, f, limit, Basis::PriceCame, out);
        }
    }

    /// Where a resting limit stands in the queue at its price.
    fn init_queue(&mut self, id: OrderId) {
        let Some(q) = self.quote.filter(Quote::usable) else {
            return;
        };
        let fraction = self.p.queue_fraction;
        let w = self.orders.get_mut(&id).expect("known order");
        let Kind::Limit(limit) = w.order.kind else {
            return;
        };
        let (same, size, alone) = match w.order.side {
            Side::Buy => (q.bid == limit, q.bid_size, q.bid < limit),
            Side::Sell => (q.ask == limit, q.ask_size, q.ask > limit),
        };
        if alone {
            // Better than anything displayed: nobody is ahead of us.
            w.queue_ahead = Some(Decimal::ZERO);
        } else if same && w.queue_ahead.is_none() {
            w.queue_ahead = Some(size * fraction);
        }
    }

    /// A trade print against a resting limit.
    fn print(
        &mut self,
        t: Ms,
        id: OrderId,
        limit: Decimal,
        price: Decimal,
        vol: Decimal,
        out: &mut Vec<Output>,
    ) {
        let left = self.remaining(id);
        if left <= Decimal::ZERO {
            return;
        }
        let w = self.orders.get_mut(&id).expect("known order");
        let through = match w.order.side {
            Side::Buy => price < limit,
            Side::Sell => price > limit,
        };
        if through {
            w.queue_ahead = Some(Decimal::ZERO);
            self.fill(t, id, left.min(vol), limit, Basis::TradeThrough, out);
            return;
        }
        if price != limit {
            return;
        }
        match w.queue_ahead {
            Some(ahead) if vol > ahead => {
                w.queue_ahead = Some(Decimal::ZERO);
                self.fill(t, id, left.min(vol - ahead), limit, Basis::Queue, out);
            }
            Some(ahead) => w.queue_ahead = Some(ahead - vol),
            None => {}
        }
    }

    /// A triggered stop sells at the bid, walking down for size, with no limit.
    fn execute_market(&mut self, t: Ms, id: OrderId, out: &mut Vec<Output>) {
        self.orders.get_mut(&id).expect("known order").market = true;
        if !self.in_session {
            return;
        }
        self.walk(t, id, None, Basis::Stop, out);
    }

    fn fill(
        &mut self,
        t: Ms,
        id: OrderId,
        qty: Decimal,
        price: Decimal,
        basis: Basis,
        out: &mut Vec<Output>,
    ) {
        let (bid, ask) = (self.quote.map(|q| q.bid), self.quote.map(|q| q.ask));
        let w = self.orders.get_mut(&id).expect("known order");
        w.filled += qty;
        if w.child_of.is_none() && w.filled >= w.order.qty {
            w.done = true;
        }
        out.push(Output::Fill {
            t,
            id,
            version: w.version,
            qty,
            price,
            basis,
            bid,
            ask,
        });
        let Some(b) = self.bracket_of(id) else {
            return;
        };
        if id == b.entry {
            // The children start protecting the shares as soon as the entry fills.
            if self.in_session {
                for child in [b.take_profit, b.stop] {
                    if self.live(child) && self.is_limit(child) {
                        self.take(t, child, out);
                        self.init_queue(child);
                    }
                }
            }
        } else {
            self.settle(t, b, out);
        }
    }

    /// When the bracket holds nothing and its entry is finished, the children are finished too.
    fn settle(&mut self, t: Ms, b: Bracket, out: &mut Vec<Output>) {
        if self.position(b) > Decimal::ZERO || !self.orders[&b.entry].done {
            return;
        }
        for child in [b.take_profit, b.stop] {
            let w = self.orders.get_mut(&child).expect("known order");
            if w.done {
                continue;
            }
            w.done = true;
            if w.filled < w.order.qty {
                out.push(Output::Cancelled {
                    t,
                    id: child,
                    why: Why::BracketDone,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        s.parse().expect("decimal")
    }

    fn quote(t: Ms, bid: &str, ask: &str, bid_size: u32, ask_size: u32) -> Input {
        Input::Quote {
            t,
            q: Quote {
                bid: d(bid),
                ask: d(ask),
                bid_size: Decimal::from(bid_size),
                ask_size: Decimal::from(ask_size),
            },
        }
    }

    fn trade(t: Ms, price: &str, size: u32, total: u32) -> Input {
        Input::Trade {
            t,
            price: d(price),
            size: Decimal::from(size),
            total: Decimal::from(total),
        }
    }

    fn limit(id: u64, side: Side, price: &str, qty: u32, tif: Tif) -> Order {
        Order {
            id: OrderId(id),
            side,
            kind: Kind::Limit(d(price)),
            qty: Decimal::from(qty),
            tif,
        }
    }

    fn bracket(t: Ms, qty: u32, entry: &str, target: &str, stop: &str) -> Input {
        Input::Bracket {
            t,
            entry: limit(1, Side::Buy, entry, qty, Tif::Day),
            take_profit: limit(2, Side::Sell, target, qty, Tif::Gtc),
            stop: Order {
                id: OrderId(3),
                side: Side::Sell,
                kind: Kind::Stop(d(stop)),
                qty: Decimal::from(qty),
                tif: Tif::Gtc,
            },
        }
    }

    /// Runs the inputs and returns every fill as (time, id, qty, price, basis).
    fn fills(sim: &mut Sim, inputs: Vec<Input>) -> Vec<(Ms, u64, Decimal, Decimal, Basis)> {
        let mut all = Vec::new();
        for i in inputs {
            for o in sim.step(i) {
                if let Output::Fill {
                    t,
                    id,
                    qty,
                    price,
                    basis,
                    ..
                } = o
                {
                    all.push((t, id.0, qty, price, basis));
                }
            }
        }
        all
    }

    fn open_sim() -> Sim {
        let mut sim = Sim::new(Params::default());
        sim.step(Input::Open { t: 0 });
        sim
    }

    #[test]
    fn a_marketable_buy_takes_the_ask_then_walks_one_tick_per_displayed_size() {
        let mut sim = open_sim();
        let f = fills(
            &mut sim,
            vec![
                quote(10, "9.99", "10.00", 100, 100),
                Input::Submit {
                    t: 20,
                    order: limit(7, Side::Buy, "10.02", 250, Tif::Day),
                },
                Input::Clock { t: 320 },
            ],
        );
        assert_eq!(
            f,
            vec![
                (320, 7, d("100"), d("10.00"), Basis::Marketable),
                (320, 7, d("100"), d("10.01"), Basis::Marketable),
                (320, 7, d("50"), d("10.02"), Basis::Marketable),
            ]
        );
    }

    #[test]
    fn a_remainder_rests_at_the_limit_and_takes_only_new_size() {
        let mut sim = open_sim();
        let f = fills(
            &mut sim,
            vec![
                quote(10, "9.99", "10.00", 100, 100),
                Input::Submit {
                    t: 20,
                    order: limit(7, Side::Buy, "10.01", 350, Tif::Day),
                },
                Input::Clock { t: 320 },
                // The same displayed size again: already used.
                quote(400, "9.99", "10.00", 100, 100),
                // More size at the same price: only the new 200 is ours.
                quote(500, "9.99", "10.00", 100, 300),
            ],
        );
        assert_eq!(
            f,
            vec![
                (320, 7, d("100"), d("10.00"), Basis::Marketable),
                (320, 7, d("100"), d("10.01"), Basis::Marketable),
                (500, 7, d("150"), d("10.01"), Basis::PriceCame),
            ]
        );
    }

    #[test]
    fn an_order_uses_the_quote_at_its_arrival_not_at_its_sending() {
        let mut sim = open_sim();
        let f = fills(
            &mut sim,
            vec![
                quote(10, "9.99", "10.00", 100, 100),
                Input::Submit {
                    t: 20,
                    order: limit(7, Side::Buy, "10.02", 100, Tif::Day),
                },
                quote(100, "10.04", "10.05", 100, 100),
                Input::Clock { t: 320 },
            ],
        );
        assert!(f.is_empty());
    }

    #[test]
    fn a_resting_buy_waits_for_the_queue_ahead_of_it() {
        let mut sim = open_sim();
        let f = fills(
            &mut sim,
            vec![
                quote(10, "9.99", "10.00", 500, 100),
                trade(15, "10.00", 100, 10_000),
                Input::Submit {
                    t: 20,
                    order: limit(7, Side::Buy, "9.99", 100, Tif::Day),
                },
                Input::Clock { t: 320 },
                trade(400, "9.99", 100, 10_300),
                trade(500, "9.99", 100, 10_600),
            ],
        );
        // 500 shares were ahead of us; 600 have now traded at our price.
        assert_eq!(f, vec![(500, 7, d("100"), d("9.99"), Basis::Queue)]);
    }

    #[test]
    fn a_trade_through_the_limit_fills_at_the_limit() {
        let mut sim = open_sim();
        let f = fills(
            &mut sim,
            vec![
                quote(10, "9.99", "10.00", 500, 100),
                trade(15, "10.00", 100, 10_000),
                Input::Submit {
                    t: 20,
                    order: limit(7, Side::Buy, "9.99", 300, Tif::Day),
                },
                Input::Clock { t: 320 },
                trade(400, "9.98", 50, 10_200),
            ],
        );
        assert_eq!(f, vec![(400, 7, d("200"), d("9.99"), Basis::TradeThrough)]);
    }

    #[test]
    fn a_price_better_than_the_bid_is_first_in_line() {
        let mut sim = open_sim();
        let f = fills(
            &mut sim,
            vec![
                quote(10, "9.98", "10.00", 500, 100),
                trade(15, "10.00", 100, 10_000),
                Input::Submit {
                    t: 20,
                    order: limit(7, Side::Buy, "9.99", 100, Tif::Day),
                },
                Input::Clock { t: 320 },
                trade(400, "9.99", 40, 10_040),
            ],
        );
        assert_eq!(f, vec![(400, 7, d("40"), d("9.99"), Basis::Queue)]);
    }

    #[test]
    fn the_bracket_protects_only_what_was_bought_and_never_sells_short() {
        let mut sim = open_sim();
        let f = fills(
            &mut sim,
            vec![
                quote(10, "9.99", "10.00", 1000, 100),
                trade(15, "10.00", 100, 10_000),
                bracket(20, 100, "10.00", "10.50", "9.80"),
                Input::Clock { t: 320 },
                quote(400, "10.49", "10.50", 100, 100),
                // The take-profit rests at 10.50 behind the 100 shown; 150 trade there.
                trade(500, "10.50", 150, 10_150),
                // A sharp drop: the stop triggers on the print, then sells at the bid.
                quote(600, "9.70", "9.72", 1000, 1000),
                trade(610, "9.75", 100, 10_250),
                Input::Clock { t: 900 },
            ],
        );
        assert_eq!(
            f,
            vec![
                (320, 1, d("100"), d("10.00"), Basis::Marketable),
                (500, 2, d("50"), d("10.50"), Basis::Queue),
                (860, 3, d("50"), d("9.70"), Basis::Stop),
            ]
        );
        assert_eq!(
            sim.filled(OrderId(2)).unwrap() + sim.filled(OrderId(3)).unwrap(),
            d("100")
        );
    }

    #[test]
    fn a_stop_ignores_quotes_and_prints_outside_regular_hours() {
        let mut sim = Sim::new(Params::default());
        let mut f = fills(
            &mut sim,
            vec![
                Input::Open { t: 0 },
                quote(10, "9.99", "10.00", 1000, 1000),
                trade(15, "10.00", 100, 10_000),
                bracket(20, 100, "10.00", "10.50", "9.80"),
                Input::Clock { t: 320 },
                Input::Close { t: 1_000 },
                // After hours: a print below the stop does nothing.
                trade(2_000, "9.50", 100, 10_200),
                quote(3_000, "9.40", "9.45", 1000, 1000),
            ],
        );
        assert_eq!(f.len(), 1, "only the entry filled: {f:?}");
        // Next morning the first print below the stop triggers it.
        f = fills(
            &mut sim,
            vec![
                Input::Open { t: 10_000 },
                quote(10_001, "9.30", "9.35", 1000, 1000),
                trade(10_002, "9.32", 500, 10_800),
                Input::Clock { t: 10_300 },
            ],
        );
        assert_eq!(f, vec![(10_252, 3, d("100"), d("9.30"), Basis::Stop)]);
    }

    #[test]
    fn a_fill_can_beat_a_cancel() {
        let mut sim = open_sim();
        let mut outputs = Vec::new();
        for i in [
            quote(10, "9.99", "10.00", 500, 100),
            trade(15, "10.00", 100, 10_000),
            Input::Submit {
                t: 20,
                order: limit(7, Side::Buy, "9.99", 100, Tif::Day),
            },
            Input::Clock { t: 320 },
            Input::Cancel {
                t: 400,
                id: OrderId(7),
            },
            trade(500, "9.98", 300, 10_300),
            Input::Clock { t: 800 },
        ] {
            outputs.extend(sim.step(i));
        }
        assert!(
            outputs
                .iter()
                .any(|o| matches!(o, Output::Fill { t: 500, .. }))
        );
        assert!(outputs.contains(&Output::Rejected {
            t: 700,
            id: OrderId(7),
            why: "order is no longer working",
        }));
    }

    #[test]
    fn a_day_entry_expires_at_the_close_and_its_children_keep_protecting_the_shares() {
        let mut sim = open_sim();
        let mut outputs = Vec::new();
        for i in [
            quote(10, "9.99", "10.00", 1000, 100),
            trade(15, "10.00", 100, 10_000),
            bracket(20, 300, "10.00", "10.50", "9.80"),
            Input::Clock { t: 320 },
            Input::Close { t: 1_000 },
        ] {
            outputs.extend(sim.step(i));
        }
        assert!(outputs.contains(&Output::Cancelled {
            t: 1_000,
            id: OrderId(1),
            why: Why::Expired,
        }));
        assert!(!outputs.iter().any(|o| matches!(
            o,
            Output::Cancelled {
                id: OrderId(2) | OrderId(3),
                ..
            }
        )));
    }

    #[test]
    fn an_entry_that_ends_unfilled_takes_its_children_with_it() {
        let mut sim = open_sim();
        let mut outputs = Vec::new();
        for i in [
            quote(10, "10.09", "10.10", 1000, 100),
            bracket(20, 300, "10.00", "10.50", "9.80"),
            Input::Clock { t: 320 },
            Input::Cancel {
                t: 400,
                id: OrderId(1),
            },
            Input::Clock { t: 800 },
        ] {
            outputs.extend(sim.step(i));
        }
        for (id, why) in [
            (1, Why::Requested),
            (2, Why::BracketDone),
            (3, Why::BracketDone),
        ] {
            assert!(outputs.contains(&Output::Cancelled {
                t: 700,
                id: OrderId(id),
                why,
            }));
        }
    }

    #[test]
    fn a_new_price_loses_the_place_in_the_queue_and_counts_as_a_new_version() {
        let mut sim = open_sim();
        let mut outputs = Vec::new();
        for i in [
            quote(10, "9.99", "10.00", 100, 100),
            trade(15, "10.00", 100, 10_000),
            Input::Submit {
                t: 20,
                order: limit(7, Side::Buy, "9.98", 100, Tif::Day),
            },
            Input::Clock { t: 320 },
            Input::Modify {
                t: 400,
                id: OrderId(7),
                price: d("9.99"),
            },
            Input::Clock { t: 700 },
            trade(800, "9.99", 150, 10_150),
        ] {
            outputs.extend(sim.step(i));
        }
        assert!(outputs.contains(&Output::Modified {
            t: 700,
            id: OrderId(7),
            version: 1,
        }));
        assert!(outputs.iter().any(|o| matches!(
            o,
            Output::Fill { t: 800, version: 1, basis: Basis::Queue, qty, .. } if *qty == d("50")
        )));
    }

    #[test]
    fn a_new_price_starts_a_new_place_in_the_queue() {
        let mut sim = open_sim();
        let f = fills(
            &mut sim,
            vec![
                quote(10, "9.99", "10.00", 500, 100),
                trade(15, "10.00", 100, 10_000),
                Input::Submit {
                    t: 20,
                    order: limit(7, Side::Buy, "9.99", 100, Tif::Day),
                },
                Input::Clock { t: 320 },
                quote(330, "9.98", "10.00", 100, 100),
                Input::Modify {
                    t: 400,
                    id: OrderId(7),
                    price: d("9.98"),
                },
                Input::Clock { t: 700 },
                trade(800, "9.98", 150, 10_150),
            ],
        );
        // 100 were ahead at 9.98, not the 500 that were ahead at 9.99.
        assert_eq!(f, vec![(800, 7, d("50"), d("9.98"), Basis::Queue)]);
    }

    #[test]
    fn a_resting_buy_takes_the_opening_ask_after_a_gap_down() {
        let mut sim = open_sim();
        let f = fills(
            &mut sim,
            vec![
                quote(10, "10.09", "10.10", 100, 100),
                Input::Submit {
                    t: 20,
                    order: limit(7, Side::Buy, "10.00", 100, Tif::Gtc),
                },
                Input::Clock { t: 320 },
                Input::Close { t: 1_000 },
                quote(5_000, "9.40", "9.50", 100, 100),
                Input::Open { t: 10_000 },
                quote(10_001, "9.49", "9.50", 100, 100),
            ],
        );
        assert_eq!(f, vec![(10_001, 7, d("100"), d("9.50"), Basis::Marketable)]);
    }

    #[test]
    fn the_queue_fraction_sets_how_much_of_the_displayed_size_is_ahead() {
        let mut sim = Sim::new(Params {
            queue_fraction: d("0.5"),
            ..Params::default()
        });
        sim.step(Input::Open { t: 0 });
        let f = fills(
            &mut sim,
            vec![
                quote(10, "9.99", "10.00", 500, 100),
                trade(15, "10.00", 100, 10_000),
                Input::Submit {
                    t: 20,
                    order: limit(7, Side::Buy, "9.99", 100, Tif::Day),
                },
                Input::Clock { t: 320 },
                trade(400, "9.99", 300, 10_300),
            ],
        );
        assert_eq!(f, vec![(400, 7, d("50"), d("9.99"), Basis::Queue)]);
    }

    #[test]
    fn a_take_profit_already_below_the_bid_sells_as_soon_as_the_entry_fills() {
        let mut sim = open_sim();
        let f = fills(
            &mut sim,
            vec![
                quote(10, "10.03", "10.05", 1000, 1000),
                trade(15, "10.04", 100, 10_000),
                bracket(20, 100, "10.00", "10.02", "9.80"),
                Input::Clock { t: 320 },
                // A print through the entry while the quote still shows 10.03 bid.
                trade(400, "9.99", 200, 10_200),
            ],
        );
        assert_eq!(
            f,
            vec![
                (400, 1, d("100"), d("10.00"), Basis::TradeThrough),
                (400, 2, d("100"), d("10.03"), Basis::Marketable),
            ]
        );
    }

    #[test]
    fn a_marketable_order_waits_for_a_usable_quote() {
        let mut sim = open_sim();
        let f = fills(
            &mut sim,
            vec![
                // Crossed, then no size on the ask.
                quote(10, "10.01", "10.00", 100, 100),
                Input::Submit {
                    t: 20,
                    order: limit(7, Side::Buy, "10.05", 100, Tif::Day),
                },
                Input::Clock { t: 320 },
                quote(400, "9.99", "10.00", 100, 0),
                quote(500, "9.99", "10.00", 100, 100),
            ],
        );
        assert_eq!(f, vec![(500, 7, d("100"), d("10.00"), Basis::Marketable)]);
    }

    #[test]
    fn bad_orders_are_rejected() {
        let mut sim = open_sim();
        let mut half = limit(7, Side::Buy, "10.00", 1, Tif::Day);
        half.qty = d("0.5");
        let buy_stop = Order {
            id: OrderId(8),
            side: Side::Buy,
            kind: Kind::Stop(d("10.00")),
            qty: Decimal::from(100),
            tif: Tif::Gtc,
        };
        let mut out = sim.step(Input::Submit { t: 1, order: half });
        out.extend(sim.step(Input::Submit {
            t: 2,
            order: buy_stop,
        }));
        out.extend(sim.step(bracket(3, 100, "10.00", "9.90", "9.80")));
        let whys: Vec<&str> = out
            .iter()
            .filter_map(|o| match o {
                Output::Rejected { why, .. } => Some(*why),
                _ => None,
            })
            .collect();
        assert_eq!(
            whys,
            vec![
                "quantity must be whole shares",
                "only sell stops are supported",
                "the stop must be below the entry, and the entry below the target",
                "the stop must be below the entry, and the entry below the target",
                "the stop must be below the entry, and the entry below the target",
            ]
        );
    }
    #[test]
    fn a_print_that_adds_no_day_volume_is_not_counted() {
        let mut sim = open_sim();
        let f = fills(
            &mut sim,
            vec![
                quote(10, "9.99", "10.00", 500, 100),
                trade(15, "10.00", 100, 10_000),
                Input::Submit {
                    t: 20,
                    order: limit(7, Side::Buy, "9.99", 100, Tif::Day),
                },
                Input::Clock { t: 320 },
                // A repeat of the last print: the day's volume did not move.
                trade(400, "9.99", 300, 10_000),
                // Exactly the 500 ahead of us trade: nothing is left for us yet.
                trade(500, "9.99", 500, 10_500),
                trade(600, "9.99", 100, 10_600),
            ],
        );
        assert_eq!(f, vec![(600, 7, d("100"), d("9.99"), Basis::Queue)]);
    }

    #[test]
    fn a_print_exactly_at_the_stop_triggers_it() {
        let mut sim = open_sim();
        let f = fills(
            &mut sim,
            vec![
                quote(10, "9.85", "9.86", 100, 100),
                trade(15, "9.85", 100, 10_000),
                Input::Submit {
                    t: 20,
                    order: Order {
                        id: OrderId(9),
                        side: Side::Sell,
                        kind: Kind::Stop(d("9.80")),
                        qty: Decimal::from(100),
                        tif: Tif::Gtc,
                    },
                },
                Input::Clock { t: 320 },
                trade(400, "9.80", 100, 10_100),
                quote(410, "9.79", "9.81", 100, 100),
                Input::Clock { t: 700 },
            ],
        );
        assert_eq!(f, vec![(650, 9, d("100"), d("9.79"), Basis::Stop)]);
    }

    #[test]
    fn a_cancel_that_arrives_before_the_stop_sells_wins() {
        let mut sim = open_sim();
        let mut out = Vec::new();
        for i in [
            quote(10, "9.85", "9.86", 100, 100),
            trade(15, "9.85", 100, 10_000),
            Input::Submit {
                t: 20,
                order: Order {
                    id: OrderId(9),
                    side: Side::Sell,
                    kind: Kind::Stop(d("9.80")),
                    qty: Decimal::from(100),
                    tif: Tif::Gtc,
                },
            },
            Input::Clock { t: 320 },
            // Takes effect at 680, before the triggered stop would sell at 750.
            Input::Cancel {
                t: 380,
                id: OrderId(9),
            },
            trade(500, "9.79", 100, 10_100),
            quote(510, "9.78", "9.80", 100, 100),
            Input::Clock { t: 1_000 },
        ] {
            out.extend(sim.step(i));
        }
        assert!(out.contains(&Output::Cancelled {
            t: 680,
            id: OrderId(9),
            why: Why::Requested,
        }));
        assert!(
            !out.iter().any(|o| matches!(o, Output::Fill { .. })),
            "{out:?}"
        );
    }

    #[test]
    fn a_modified_order_does_not_take_the_same_displayed_size_twice() {
        let mut sim = open_sim();
        let f = fills(
            &mut sim,
            vec![
                quote(10, "9.99", "10.00", 100, 100),
                Input::Submit {
                    t: 20,
                    order: limit(7, Side::Buy, "10.00", 300, Tif::Day),
                },
                Input::Clock { t: 320 },
                Input::Modify {
                    t: 400,
                    id: OrderId(7),
                    price: d("10.01"),
                },
                Input::Clock { t: 700 },
            ],
        );
        // The 100 shown at 10.00 were taken already, so the new price takes the next level.
        assert_eq!(
            f,
            vec![
                (320, 7, d("100"), d("10.00"), Basis::Marketable),
                (700, 7, d("100"), d("10.01"), Basis::Marketable),
            ]
        );
    }

    #[test]
    fn a_modified_order_waiting_for_a_quote_takes_the_touch_when_it_comes() {
        let mut sim = open_sim();
        let f = fills(
            &mut sim,
            vec![
                quote(10, "9.98", "10.00", 100, 100),
                Input::Submit {
                    t: 20,
                    order: limit(7, Side::Buy, "9.95", 100, Tif::Day),
                },
                Input::Clock { t: 320 },
                // The quote goes away, as in a trading halt.
                quote(350, "0", "0", 0, 0),
                Input::Modify {
                    t: 400,
                    id: OrderId(7),
                    price: d("10.05"),
                },
                Input::Clock { t: 700 },
                quote(800, "10.01", "10.02", 100, 100),
            ],
        );
        assert_eq!(f, vec![(800, 7, d("100"), d("10.02"), Basis::Marketable)]);
    }

    #[test]
    fn a_sell_limit_at_the_bid_takes_it_at_once() {
        let mut sim = open_sim();
        let f = fills(
            &mut sim,
            vec![
                quote(10, "10.00", "10.02", 100, 100),
                Input::Submit {
                    t: 20,
                    order: limit(7, Side::Sell, "10.00", 100, Tif::Day),
                },
                Input::Clock { t: 320 },
            ],
        );
        assert_eq!(f, vec![(320, 7, d("100"), d("10.00"), Basis::Marketable)]);
    }

    #[test]
    fn a_marketable_sell_walks_down_to_its_limit_and_no_further() {
        let mut sim = open_sim();
        let f = fills(
            &mut sim,
            vec![
                quote(10, "10.00", "10.01", 100, 100),
                Input::Submit {
                    t: 20,
                    order: limit(7, Side::Sell, "9.98", 400, Tif::Day),
                },
                Input::Clock { t: 320 },
            ],
        );
        assert_eq!(
            f,
            vec![
                (320, 7, d("100"), d("10.00"), Basis::Marketable),
                (320, 7, d("100"), d("9.99"), Basis::Marketable),
                (320, 7, d("100"), d("9.98"), Basis::Marketable),
            ]
        );
        assert_eq!(sim.filled(OrderId(7)), Some(d("300")));
    }

    #[test]
    fn the_queue_keeps_its_progress_when_the_quote_changes() {
        let mut sim = open_sim();
        let f = fills(
            &mut sim,
            vec![
                quote(10, "9.99", "10.00", 500, 100),
                trade(15, "10.00", 100, 10_000),
                Input::Submit {
                    t: 20,
                    order: limit(7, Side::Buy, "9.99", 100, Tif::Day),
                },
                Input::Clock { t: 320 },
                trade(400, "9.99", 300, 10_300),
                // Others join behind us: they are not ahead of us.
                quote(450, "9.99", "10.00", 800, 100),
                trade(500, "9.99", 300, 10_600),
            ],
        );
        assert_eq!(f, vec![(500, 7, d("100"), d("9.99"), Basis::Queue)]);
    }

    #[test]
    fn the_open_forgets_the_size_taken_the_day_before() {
        let mut sim = open_sim();
        let f = fills(
            &mut sim,
            vec![
                quote(10, "9.99", "10.00", 100, 100),
                Input::Submit {
                    t: 20,
                    order: limit(7, Side::Buy, "10.00", 200, Tif::Gtc),
                },
                Input::Clock { t: 320 },
                Input::Close { t: 1_000 },
                Input::Open { t: 2_000 },
                quote(2_100, "9.99", "10.00", 100, 100),
            ],
        );
        assert_eq!(
            f,
            vec![
                (320, 7, d("100"), d("10.00"), Basis::Marketable),
                (2_100, 7, d("100"), d("10.00"), Basis::Marketable),
            ]
        );
    }

    #[test]
    fn a_locked_quote_is_usable() {
        let mut sim = open_sim();
        let f = fills(
            &mut sim,
            vec![
                quote(10, "10.00", "10.00", 100, 100),
                Input::Submit {
                    t: 20,
                    order: limit(7, Side::Buy, "10.00", 100, Tif::Day),
                },
                Input::Clock { t: 320 },
            ],
        );
        assert_eq!(f, vec![(320, 7, d("100"), d("10.00"), Basis::Marketable)]);
    }

    #[test]
    fn the_children_stay_while_the_entry_can_still_buy() {
        let mut sim = open_sim();
        let f = fills(
            &mut sim,
            vec![
                quote(10, "9.99", "10.00", 100, 50),
                trade(15, "10.00", 100, 10_000),
                bracket(20, 100, "10.00", "10.50", "9.80"),
                // The entry takes the 50 shown at 10.00 and rests for the other 50.
                Input::Clock { t: 320 },
                // Through the target: the 50 held are sold, and nothing is held for a moment.
                trade(400, "10.51", 100, 10_100),
                // Through the entry: it buys the other 50, which the children must protect.
                trade(500, "9.99", 100, 10_200),
                trade(600, "9.79", 100, 10_300),
                quote(610, "9.78", "9.80", 100, 100),
                Input::Clock { t: 900 },
            ],
        );
        assert_eq!(
            f,
            vec![
                (320, 1, d("50"), d("10.00"), Basis::Marketable),
                (400, 2, d("50"), d("10.50"), Basis::TradeThrough),
                (500, 1, d("50"), d("10.00"), Basis::TradeThrough),
                (850, 3, d("50"), d("9.78"), Basis::Stop),
            ]
        );
    }

    #[test]
    fn a_bracket_needs_the_same_quantity_on_every_leg() {
        let mut sim = open_sim();
        let mut small_target = bracket(1, 100, "10.00", "10.50", "9.80");
        if let Input::Bracket { take_profit, .. } = &mut small_target {
            take_profit.qty = d("50");
        }
        let mut small_stop = bracket(2, 100, "10.00", "10.50", "9.80");
        if let Input::Bracket { stop, .. } = &mut small_stop {
            stop.qty = d("50");
        }
        let mut out = sim.step(small_target);
        out.extend(sim.step(small_stop));
        let whys: Vec<&str> = out
            .iter()
            .filter_map(|o| match o {
                Output::Rejected { why, .. } => Some(*why),
                _ => None,
            })
            .collect();
        assert_eq!(whys, vec!["every leg needs the entry's quantity"; 6]);
    }
    #[test]
    fn a_resting_buy_fills_at_its_limit_once_per_displayed_size() {
        let mut sim = open_sim();
        let f = fills(
            &mut sim,
            vec![
                quote(10, "9.99", "10.01", 100, 100),
                Input::Submit {
                    t: 20,
                    order: limit(7, Side::Buy, "10.00", 300, Tif::Day),
                },
                Input::Clock { t: 320 },
                // The ask comes down to our limit.
                quote(400, "9.99", "10.00", 100, 100),
                // The same 100 again: nothing new to take.
                quote(500, "9.99", "10.00", 100, 100),
                // 50 more appear.
                quote(600, "9.99", "10.00", 100, 150),
            ],
        );
        assert_eq!(
            f,
            vec![
                (400, 7, d("100"), d("10.00"), Basis::PriceCame),
                (600, 7, d("50"), d("10.00"), Basis::PriceCame),
            ]
        );
    }

    #[test]
    fn a_resting_sell_fills_at_its_limit_when_the_bid_comes_to_it() {
        let mut sim = open_sim();
        let f = fills(
            &mut sim,
            vec![
                quote(10, "10.40", "10.45", 100, 100),
                Input::Submit {
                    t: 20,
                    order: limit(7, Side::Sell, "10.50", 100, Tif::Day),
                },
                Input::Clock { t: 320 },
                quote(400, "10.50", "10.52", 100, 100),
            ],
        );
        assert_eq!(f, vec![(400, 7, d("100"), d("10.50"), Basis::PriceCame)]);
    }

    #[test]
    fn a_sell_better_than_the_ask_is_first_in_line() {
        let mut sim = open_sim();
        let f = fills(
            &mut sim,
            vec![
                quote(10, "10.00", "10.05", 100, 500),
                trade(15, "10.02", 100, 10_000),
                Input::Submit {
                    t: 20,
                    order: limit(7, Side::Sell, "10.03", 100, Tif::Day),
                },
                Input::Clock { t: 320 },
                trade(400, "10.03", 60, 10_060),
            ],
        );
        assert_eq!(f, vec![(400, 7, d("60"), d("10.03"), Basis::Queue)]);
    }
    #[test]
    fn a_stop_never_sells_below_one_cent() {
        let mut sim = open_sim();
        let f = fills(
            &mut sim,
            vec![
                quote(10, "0.03", "0.04", 100, 100),
                trade(15, "0.03", 100, 10_000),
                Input::Submit {
                    t: 20,
                    order: Order {
                        id: OrderId(9),
                        side: Side::Sell,
                        kind: Kind::Stop(d("0.03")),
                        qty: Decimal::from(400),
                        tif: Tif::Gtc,
                    },
                },
                Input::Clock { t: 320 },
                trade(400, "0.03", 100, 10_100),
                quote(410, "0.02", "0.03", 100, 100),
                Input::Clock { t: 700 },
            ],
        );
        assert_eq!(
            f,
            vec![
                (650, 9, d("100"), d("0.02"), Basis::Stop),
                (650, 9, d("100"), d("0.01"), Basis::Stop),
                (650, 9, d("100"), d("0.01"), Basis::Stop),
                (650, 9, d("100"), d("0.01"), Basis::Stop),
            ]
        );
    }

    #[test]
    fn a_marketable_order_takes_the_rest_at_the_twentieth_level() {
        let mut sim = open_sim();
        let f = fills(
            &mut sim,
            vec![
                quote(10, "9.99", "10.00", 100, 100),
                Input::Submit {
                    t: 20,
                    order: limit(7, Side::Buy, "11.00", 2_500, Tif::Day),
                },
                Input::Clock { t: 320 },
            ],
        );
        assert_eq!(f.len(), 20);
        assert_eq!(f[0], (320, 7, d("100"), d("10.00"), Basis::Marketable));
        assert_eq!(f[18], (320, 7, d("100"), d("10.18"), Basis::Marketable));
        assert_eq!(f[19], (320, 7, d("600"), d("10.19"), Basis::Marketable));
    }

    fn rejections(out: &[Output]) -> Vec<(u64, &'static str)> {
        out.iter()
            .filter_map(|o| match o {
                Output::Rejected { id, why, .. } => Some((id.0, *why)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_zero_quantity_or_price_is_rejected() {
        let mut sim = open_sim();
        let none = limit(7, Side::Buy, "10.00", 0, Tif::Day);
        let free = limit(8, Side::Buy, "0", 100, Tif::Day);
        let stop_at_zero = Order {
            id: OrderId(9),
            side: Side::Sell,
            kind: Kind::Stop(d("0")),
            qty: Decimal::from(100),
            tif: Tif::Gtc,
        };
        let mut out = Vec::new();
        for (t, order) in [(1, none), (2, free), (3, stop_at_zero)] {
            out.extend(sim.step(Input::Submit { t, order }));
        }
        assert_eq!(
            rejections(&out),
            vec![
                (7, "quantity must be whole shares"),
                (8, "price must be positive"),
                (9, "price must be positive"),
            ]
        );
    }

    #[test]
    fn a_bracket_that_repeats_a_leg_id_is_rejected() {
        let mut sim = open_sim();
        // The stop shares the entry's id, then the take-profit shares the stop's.
        let mut stop_as_entry = bracket(1, 100, "10.00", "10.50", "9.80");
        if let Input::Bracket { stop, .. } = &mut stop_as_entry {
            stop.id = OrderId(1);
        }
        let mut target_as_stop = bracket(2, 100, "10.00", "10.50", "9.80");
        if let Input::Bracket { take_profit, .. } = &mut target_as_stop {
            take_profit.id = OrderId(3);
        }
        let mut out = sim.step(stop_as_entry);
        out.extend(sim.step(target_as_stop));
        assert_eq!(
            rejections(&out),
            vec![
                (1, "duplicate order id"),
                (2, "duplicate order id"),
                (1, "duplicate order id"),
                (1, "duplicate order id"),
                (3, "duplicate order id"),
                (3, "duplicate order id"),
            ]
        );
        assert_eq!(sim.filled(OrderId(1)), None, "nothing was kept");
    }

    #[test]
    fn a_filled_or_cancelled_order_cannot_be_modified() {
        let mut sim = open_sim();
        let mut out = Vec::new();
        for i in [
            quote(10, "9.99", "10.00", 100, 100),
            Input::Submit {
                t: 20,
                order: limit(7, Side::Buy, "10.00", 100, Tif::Day),
            },
            Input::Submit {
                t: 30,
                order: limit(8, Side::Buy, "9.50", 100, Tif::Day),
            },
            Input::Cancel {
                t: 40,
                id: OrderId(8),
            },
            Input::Clock { t: 400 },
            Input::Modify {
                t: 500,
                id: OrderId(7),
                price: d("10.05"),
            },
            Input::Modify {
                t: 510,
                id: OrderId(8),
                price: d("9.60"),
            },
            Input::Clock { t: 900 },
        ] {
            out.extend(sim.step(i));
        }
        assert_eq!(sim.filled(OrderId(7)), Some(d("100")));
        assert_eq!(
            rejections(&out),
            vec![
                (7, "order is no longer working"),
                (8, "order is no longer working"),
            ]
        );
        assert!(
            !out.iter().any(|o| matches!(o, Output::Modified { .. })),
            "{out:?}"
        );
    }

    #[test]
    fn a_fill_records_the_bid_and_ask_at_that_moment() {
        let mut sim = open_sim();
        let mut out = Vec::new();
        for i in [
            quote(10, "9.98", "10.00", 100, 100),
            Input::Submit {
                t: 20,
                order: limit(7, Side::Buy, "10.00", 100, Tif::Day),
            },
            Input::Clock { t: 320 },
        ] {
            out.extend(sim.step(i));
        }
        assert!(
            out.contains(&Output::Fill {
                t: 320,
                id: OrderId(7),
                version: 0,
                qty: d("100"),
                price: d("10.00"),
                basis: Basis::Marketable,
                bid: Some(d("9.98")),
                ask: Some(d("10.00")),
            }),
            "{out:?}"
        );
    }
}
