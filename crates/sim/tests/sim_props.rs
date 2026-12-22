//! Property tests for the simulator: random market streams and orders, checked against
//! rules written out independently of the engine.

use proptest::prelude::*;
use rust_decimal::Decimal;
use sim::bars::{Bar, BarBracket, BarFill, BarParams};
use sim::costs::{Plan, Schedule, Segment};
use sim::engine::{
    Basis, Input, Kind, Ms, Order, OrderId, Output, Params, Quote, Side, Sim, Tif, Why,
};
use std::collections::{HashMap, VecDeque};

fn px(cents: i64) -> Decimal {
    Decimal::new(cents, 2)
}

#[derive(Clone, Debug)]
enum Ev {
    /// A new quote: `jump` sets the bid anywhere, otherwise it moves a few ticks from the last.
    Quote {
        jump: Option<i64>,
        step: i64,
        spread: i64,
        bid_lots: u32,
        ask_lots: u32,
    },
    Trade {
        price: i64,
        size: u32,
        add: u32,
        reset: bool,
    },
    /// A print at the last quote's bid or ask, where resting orders queue.
    TouchTrade {
        at_bid: bool,
        size: u32,
        add: u32,
    },
    /// A limit order joining the last quote's bid (a buy) or ask (a sell).
    Join {
        buy: bool,
        lots: u32,
        slot: u64,
    },
    Single {
        buy: bool,
        stop: bool,
        price: i64,
        lots: u32,
        day: bool,
        slot: u64,
    },
    Bracket {
        entry: i64,
        up: i64,
        down: i64,
        lots: u32,
        slot: u64,
    },
    Modify {
        pick: usize,
        price: i64,
    },
    Cancel {
        pick: usize,
    },
    Close,
    Open,
    Wait(i64),
    /// The single order of the top-of-book comparison: id 1, GTC.
    One {
        buy: bool,
        price: i64,
        lots: u32,
    },
}

fn market_ev() -> impl Strategy<Value = Ev> {
    prop_oneof![
        5 => (prop::option::weighted(0.2, 970i64..1030), -2i64..3, -1i64..4, 0u32..20, 0u32..20)
            .prop_map(|(jump, step, spread, bid_lots, ask_lots)| Ev::Quote { jump, step, spread, bid_lots, ask_lots }),
        2 => (965i64..1035, 1u32..500, 0u32..1000, prop::bool::weighted(0.03))
            .prop_map(|(price, size, add, reset)| Ev::Trade { price, size, add, reset }),
        6 => (any::<bool>(), 1u32..500, 0u32..1000).prop_map(|(at_bid, size, add)| Ev::TouchTrade { at_bid, size, add }),
        3 => (1i64..400).prop_map(Ev::Wait),
    ]
}

fn any_ev() -> impl Strategy<Value = Ev> {
    prop_oneof![
        13 => market_ev(),
        2 => (any::<bool>(), prop::bool::weighted(0.3), 970i64..1030, 1u32..10, any::<bool>(), 0u64..4)
            .prop_map(|(buy, stop, price, lots, day, slot)| Ev::Single { buy, stop, price, lots, day, slot }),
        2 => (any::<bool>(), 1u32..10, 0u64..4).prop_map(|(buy, lots, slot)| Ev::Join { buy, lots, slot }),
        2 => (975i64..1025, 1i64..40, 1i64..40, 1u32..10, 0u64..3)
            .prop_map(|(entry, up, down, lots, slot)| Ev::Bracket { entry, up, down, lots, slot }),
        2 => (0usize..32, 965i64..1035).prop_map(|(pick, price)| Ev::Modify { pick, price }),
        1 => (0usize..32).prop_map(|pick| Ev::Cancel { pick }),
        1 => Just(Ev::Close),
        1 => Just(Ev::Open),
    ]
}

const IDS: [u64; 13] = [100, 101, 102, 103, 10, 11, 12, 20, 21, 22, 30, 31, 32];

/// Turns events into time-ordered inputs, starting with the open.
fn inputs(evs: &[Ev]) -> Vec<Input> {
    let mut t: Ms = 0;
    let mut total: u32 = 10_000;
    let (mut bid, mut ask) = (1000i64, 1001i64);
    let mut out = vec![Input::Open { t }];
    for e in evs {
        t += 1;
        out.push(match e.clone() {
            Ev::Quote {
                jump,
                step,
                spread,
                bid_lots,
                ask_lots,
            } => {
                bid = jump.unwrap_or((bid + step).clamp(960, 1040));
                ask = bid + spread;
                Input::Quote {
                    t,
                    q: Quote {
                        bid: px(bid),
                        ask: px(ask),
                        bid_size: Decimal::from(bid_lots * 100),
                        ask_size: Decimal::from(ask_lots * 100),
                    },
                }
            }
            Ev::TouchTrade { at_bid, size, add } => {
                total += add;
                let price = if at_bid { bid } else { ask };
                Input::Trade {
                    t,
                    price: px(price),
                    size: Decimal::from(size),
                    total: Decimal::from(total),
                }
            }
            Ev::Join { buy, lots, slot } => Input::Submit {
                t,
                order: Order {
                    id: OrderId(100 + slot),
                    side: if buy { Side::Buy } else { Side::Sell },
                    kind: Kind::Limit(px(if buy { bid } else { ask })),
                    qty: Decimal::from(lots * 100),
                    tif: Tif::Gtc,
                },
            },
            Ev::Trade {
                price,
                size,
                add,
                reset,
            } => {
                total = if reset { total / 2 } else { total + add };
                Input::Trade {
                    t,
                    price: px(price),
                    size: Decimal::from(size),
                    total: Decimal::from(total),
                }
            }
            Ev::Single {
                buy,
                stop,
                price,
                lots,
                day,
                slot,
            } => Input::Submit {
                t,
                order: Order {
                    id: OrderId(100 + slot),
                    side: if buy && !stop { Side::Buy } else { Side::Sell },
                    kind: if stop {
                        Kind::Stop(px(price))
                    } else {
                        Kind::Limit(px(price))
                    },
                    qty: Decimal::from(lots * 100),
                    tif: if day { Tif::Day } else { Tif::Gtc },
                },
            },
            Ev::Bracket {
                entry,
                up,
                down,
                lots,
                slot,
            } => {
                let base = 10 * (slot + 1);
                let qty = Decimal::from(lots * 100);
                Input::Bracket {
                    t,
                    entry: Order {
                        id: OrderId(base),
                        side: Side::Buy,
                        kind: Kind::Limit(px(entry)),
                        qty,
                        tif: Tif::Day,
                    },
                    take_profit: Order {
                        id: OrderId(base + 1),
                        side: Side::Sell,
                        kind: Kind::Limit(px(entry + up)),
                        qty,
                        tif: Tif::Gtc,
                    },
                    stop: Order {
                        id: OrderId(base + 2),
                        side: Side::Sell,
                        kind: Kind::Stop(px(entry - down)),
                        qty,
                        tif: Tif::Gtc,
                    },
                }
            }
            Ev::Modify { pick, price } => Input::Modify {
                t,
                id: OrderId(IDS[pick % IDS.len()]),
                price: px(price),
            },
            Ev::Cancel { pick } => Input::Cancel {
                t,
                id: OrderId(IDS[pick % IDS.len()]),
            },
            Ev::One { buy, price, lots } => Input::Submit {
                t,
                order: Order {
                    id: OrderId(1),
                    side: if buy { Side::Buy } else { Side::Sell },
                    kind: Kind::Limit(px(price)),
                    qty: Decimal::from(lots * 100),
                    tif: Tif::Gtc,
                },
            },
            Ev::Close => Input::Close { t },
            Ev::Open => Input::Open { t },
            Ev::Wait(n) => {
                t += n;
                Input::Clock { t }
            }
        });
    }
    out.push(Input::Clock { t: t + 10_000 });
    out
}

#[derive(Clone, Copy, PartialEq)]
enum Pend {
    Modify(Decimal),
    Cancel,
}

struct Known {
    side: Side,
    price: Decimal,
    stop: bool,
    qty: Decimal,
    filled: Decimal,
    over: bool,
    entry: Option<u64>,
    pending: VecDeque<Pend>,
}

/// Rules written out separately from the engine, checked on every output.
#[derive(Default)]
struct Checker {
    known: HashMap<u64, Known>,
    in_session: bool,
    session_prints: Vec<(Ms, Decimal)>,
}

impl Checker {
    fn register(&mut self, o: &Order, entry: Option<u64>) {
        let (price, stop) = match o.kind {
            Kind::Limit(p) => (p, false),
            Kind::Stop(p) => (p, true),
        };
        self.known.insert(
            o.id.0,
            Known {
                side: o.side,
                price,
                stop,
                qty: o.qty,
                filled: Decimal::ZERO,
                over: false,
                entry,
                pending: VecDeque::new(),
            },
        );
    }

    fn before(&mut self, input: &Input) {
        if let Input::Modify { id, price, .. } = input
            && let Some(k) = self.known.get_mut(&id.0)
        {
            k.pending.push_back(Pend::Modify(*price));
        }
        if let Input::Cancel { id, .. } = input
            && let Some(k) = self.known.get_mut(&id.0)
        {
            k.pending.push_back(Pend::Cancel);
        }
    }

    fn after(&mut self, input: &Input, outs: &[Output]) -> Result<(), String> {
        let rejected = |id: OrderId| {
            outs.iter()
                .any(|o| matches!(o, Output::Rejected { id: r, .. } if *r == id))
        };
        // Commands taking effect run before the input itself, in the session state before it.
        let was_in_session = self.in_session;
        for o in outs {
            self.check(o, was_in_session)?;
        }
        match input {
            Input::Submit { order, .. } => {
                if !self.known.contains_key(&order.id.0) && !rejected(order.id) {
                    self.register(order, None);
                }
            }
            Input::Bracket {
                entry,
                take_profit,
                stop,
                ..
            } => {
                let fresh = [entry, take_profit, stop]
                    .iter()
                    .all(|o| !self.known.contains_key(&o.id.0));
                if fresh && !rejected(entry.id) {
                    self.register(entry, None);
                    self.register(take_profit, Some(entry.id.0));
                    self.register(stop, Some(entry.id.0));
                }
            }
            Input::Trade { t, price, .. } if self.in_session => {
                self.session_prints.push((*t, *price))
            }
            Input::Open { .. } => self.in_session = true,
            Input::Close { .. } => self.in_session = false,
            _ => {}
        }
        Ok(())
    }

    fn check(&mut self, o: &Output, fills_allowed: bool) -> Result<(), String> {
        match o {
            Output::Fill {
                t,
                id,
                qty,
                price,
                basis,
                ..
            } => {
                if !fills_allowed {
                    return Err(format!("fill outside regular hours: {o:?}"));
                }
                let entry_filled = self
                    .known
                    .get(&id.0)
                    .and_then(|k| k.entry)
                    .map(|e| self.known[&e].filled);
                let prints = &self.session_prints;
                let k = self
                    .known
                    .get_mut(&id.0)
                    .ok_or(format!("fill for an unknown order: {o:?}"))?;
                if k.over {
                    return Err(format!("fill after the order ended: {o:?}"));
                }
                if *qty <= Decimal::ZERO || !qty.fract().is_zero() || *price <= Decimal::ZERO {
                    return Err(format!("bad quantity or price: {o:?}"));
                }
                if k.filled + qty > k.qty {
                    return Err(format!("overfilled: {o:?}"));
                }
                if k.stop {
                    if *basis != Basis::Stop {
                        return Err(format!("a stop filled without triggering: {o:?}"));
                    }
                    if !prints.iter().any(|(pt, pp)| pt <= t && *pp <= k.price) {
                        return Err(format!("a stop filled with no print at or below it: {o:?}"));
                    }
                } else {
                    let ok = match k.side {
                        Side::Buy => *price <= k.price,
                        Side::Sell => *price >= k.price,
                    };
                    if !ok {
                        return Err(format!("limit violated, limit {}: {o:?}", k.price));
                    }
                }
                if let Some(ef) = entry_filled
                    && ef <= Decimal::ZERO
                {
                    return Err(format!("a child filled before its entry: {o:?}"));
                }
                k.filled += qty;
                if k.filled == k.qty {
                    k.over = true;
                }
                if let Some(e) = k.entry {
                    let sold: Decimal = self
                        .known
                        .values()
                        .filter(|c| c.entry == Some(e))
                        .map(|c| c.filled)
                        .sum();
                    if sold > self.known[&e].filled {
                        return Err(format!(
                            "sold {sold} of {} bought: {o:?}",
                            self.known[&e].filled
                        ));
                    }
                }
            }
            Output::Modified { id, .. } => {
                let k = self
                    .known
                    .get_mut(&id.0)
                    .ok_or("modified an unknown order")?;
                match k.pending.pop_front() {
                    Some(Pend::Modify(p)) => k.price = p,
                    other => {
                        return Err(format!(
                            "Modified without a pending modify: {:?}",
                            other.is_some()
                        ));
                    }
                }
            }
            Output::Cancelled { id, why, .. } => {
                let k = self
                    .known
                    .get_mut(&id.0)
                    .ok_or("cancelled an unknown order")?;
                if k.over {
                    return Err(format!("cancelled twice: {o:?}"));
                }
                k.over = true;
                if *why == Why::Requested && k.pending.pop_front() != Some(Pend::Cancel) {
                    return Err(format!(
                        "a requested cancel that was not pending first: {o:?}"
                    ));
                }
            }
            Output::Rejected { id, why, .. } => {
                if matches!(
                    *why,
                    "order is no longer working" | "the stop has already triggered"
                ) {
                    let k = self
                        .known
                        .get_mut(&id.0)
                        .ok_or("rejected an unknown order")?;
                    k.pending
                        .pop_front()
                        .ok_or("a rejection with nothing pending")?;
                }
            }
            Output::Accepted { .. } => {}
        }
        Ok(())
    }
}

fn run(p: Params, ins: &[Input]) -> Vec<Vec<Output>> {
    let mut sim = Sim::new(p);
    ins.iter().map(|i| sim.step(i.clone())).collect()
}

fn filled_by_step(outs: &[Vec<Output>], id: OrderId) -> Vec<Decimal> {
    let mut sum = Decimal::ZERO;
    outs.iter()
        .map(|step| {
            for o in step {
                if let Output::Fill { id: f, qty, .. } = o
                    && *f == id
                {
                    sum += qty;
                }
            }
            sum
        })
        .collect()
}

fn vwap(outs: &[Vec<Output>], id: OrderId) -> Option<Decimal> {
    let (mut q, mut v) = (Decimal::ZERO, Decimal::ZERO);
    for o in outs.iter().flatten() {
        if let Output::Fill {
            id: f, qty, price, ..
        } = o
            && *f == id
        {
            q += qty;
            v += qty * price;
        }
    }
    (q > Decimal::ZERO).then(|| v / q)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2_000))]

    #[test]
    fn every_fill_follows_the_rules_and_brackets_never_sell_short(evs in prop::collection::vec(any_ev(), 1..160)) {
        let ins = inputs(&evs);
        let mut sim = Sim::new(Params::default());
        let mut chk = Checker::default();
        let mut all = Vec::new();
        for i in &ins {
            chk.before(i);
            let outs = sim.step(i.clone());
            if let Err(e) = chk.after(i, &outs) {
                prop_assert!(false, "{}", e);
            }
            all.push(outs);
        }
        // The same inputs give the same outputs.
        prop_assert_eq!(all, run(Params::default(), &ins));
    }

    #[test]
    fn top_of_book_fills_never_come_later_or_cheaper_than_ours(
        mut evs in prop::collection::vec(market_ev(), 1..150),
        at in any::<prop::sample::Index>(),
        buy in any::<bool>(),
        price in 980i64..1020,
        lots in 1u32..20,
    ) {
        // One session, one order, sent at a random point of the stream.
        let k = at.index(evs.len() + 1);
        evs.insert(k, Ev::One { buy, price, lots });
        let ins = inputs(&evs);
        let ours = run(Params::default(), &ins);
        let top = run(Params::top_of_book(), &ins);
        let (a, b) = (filled_by_step(&ours, OrderId(1)), filled_by_step(&top, OrderId(1)));
        for (x, y) in a.iter().zip(&b) {
            prop_assert!(x <= y, "ours filled {} before top-of-book's {}", x, y);
        }
        if let (Some(v_ours), Some(v_top)) = (vwap(&ours, OrderId(1)), vwap(&top, OrderId(1))) {
            if buy {
                prop_assert!(v_ours >= v_top, "bought cheaper: {} < {}", v_ours, v_top);
            } else {
                prop_assert!(v_ours <= v_top, "sold dearer: {} > {}", v_ours, v_top);
            }
        }
    }

    #[test]
    fn bar_fills_respect_their_prices_and_never_sell_short(
        entry in 980i64..1020,
        up in 1i64..60,
        down in 1i64..60,
        lots in 1u32..30,
        bars in prop::collection::vec((950i64..1050, 950i64..1050, 0i64..40, 0i64..40, 0u32..20_000), 1..40),
    ) {
        let p = BarParams::default();
        let mut b = BarBracket::new(px(entry), px(entry + up), px(entry - down), Decimal::from(lots * 100));
        for (open, close, hi, lo, volume) in bars {
            let bar = Bar {
                open: px(open),
                close: px(close),
                high: px(open.max(close) + hi),
                low: px((open.min(close) - lo).max(1)),
                volume: Decimal::from(volume),
            };
            for f in b.step(&bar, &p) {
                match f {
                    BarFill::Entry { qty, price } => {
                        prop_assert!(price <= px(entry) && qty <= (bar.volume * p.participation).floor());
                    }
                    BarFill::TakeProfit { qty, price } => {
                        prop_assert!(price >= px(entry + up) && qty <= (bar.volume * p.participation).floor());
                    }
                    BarFill::Stop { price, .. } => prop_assert!(price <= px(entry - down) && price >= p.tick),
                }
            }
            prop_assert!(b.sold <= b.bought && b.bought <= b.qty);
        }
    }

    #[test]
    fn partial_fills_add_up_to_the_whole_orders_commission(execs in prop::collection::vec((1u32..2_000, 1i64..50_000), 1..12), tiered in any::<bool>()) {
        let f = Schedule::of(if tiered { Plan::Tiered } else { Plan::Fixed });
        let mut seg = Segment::default();
        let (mut qty, mut value) = (Decimal::ZERO, Decimal::ZERO);
        let mut paid = Decimal::ZERO;
        for (q, cents) in execs {
            let (q, price) = (Decimal::from(q), px(cents));
            let c = seg.execution(&f, q, price);
            prop_assert!(c >= Decimal::ZERO);
            paid += c;
            qty += q;
            value += q * price;
        }
        prop_assert_eq!(paid, f.order(qty, value));
    }
}
