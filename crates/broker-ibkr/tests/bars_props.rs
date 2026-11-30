//! Property tests for the 5-second and 1-minute bar builders.
//!
//! In-order ticks are checked against a direct oracle (group the ticks by 5-second bucket and
//! compute each bar by hand). Ticks that arrive late, clock calls and feed gaps are checked
//! against invariants: bars are aligned and contiguous, prices are sane, and every share of
//! volume is either in a bar or counted outside bars.

use broker_ibkr::bars::Bar;
use broker_ibkr::bars::{BAR_MS, BarBuilder, GRACE_MS, MINUTE_MS, MinuteBuilder};
use broker_ibkr::ticks::Trade;
use proptest::prelude::*;
use rust_decimal::Decimal;
use std::collections::BTreeMap;

/// 2026-12-01 14:30:00 UTC, a minute boundary.
const T0: i64 = 1_796_135_400_000;

fn trade(time_ms: i64, price: Option<Decimal>, total_volume: Decimal) -> Trade {
    Trade {
        price,
        size: Decimal::ONE,
        time_ms,
        total_volume,
        vwap: None,
        single_market_maker: false,
    }
}

#[derive(Debug, Clone)]
struct Step {
    /// The feed reports a gap just before this tick (in-order test only).
    gap_before: bool,
    /// Milliseconds after the previous tick.
    dt: i64,
    price: Option<Decimal>,
    /// Shares added to the day's total, or `None` for a total that went down.
    added: Option<u32>,
}

fn price() -> impl Strategy<Value = Decimal> {
    (100i64..=50_000).prop_map(|c| Decimal::new(c, 2))
}

fn step() -> impl Strategy<Value = Step> {
    (
        prop::bool::weighted(0.04),
        prop_oneof![4 => 0i64..=2_000, 1 => 0i64..=16_000],
        prop_oneof![9 => price().prop_map(Some), 1 => Just(None)],
        prop_oneof![19 => (0u32..=500).prop_map(Some), 1 => Just(None)],
    )
        .prop_map(|(gap_before, dt, price, added)| Step {
            gap_before,
            dt,
            price,
            added,
        })
}

/// Turns steps into ticks: times from `T0 + offset`, totals that rise except where a step asks
/// for a drop.
fn ticks(offset: i64, steps: &[Step]) -> Vec<Trade> {
    let mut t = T0 + offset;
    let mut total = Decimal::from(10_000);
    steps
        .iter()
        .map(|s| {
            t += s.dt;
            total = match s.added {
                Some(a) => total + Decimal::from(a),
                None => (total / Decimal::TWO).floor(),
            };
            trade(t, s.price, total)
        })
        .collect()
}

/// Shares a correct builder attributes: the rise since the previous tick, nothing for the first
/// tick or a tick whose total went down. Gaps (`None`) forget the previous total.
fn attributed(events: &[Option<&Trade>]) -> (Decimal, Vec<Decimal>, u64) {
    let mut prev: Option<Decimal> = None;
    let mut sum = Decimal::ZERO;
    let mut per_tick = Vec::new();
    let mut resets = 0;
    for e in events {
        match e {
            None => prev = None,
            Some(t) => {
                let d = match prev {
                    Some(p) if t.total_volume >= p => t.total_volume - p,
                    Some(_) => {
                        resets += 1;
                        Decimal::ZERO
                    }
                    None => Decimal::ZERO,
                };
                per_tick.push(d);
                sum += d;
                prev = Some(t.total_volume);
            }
        }
    }
    (sum, per_tick, resets)
}

fn flush(b: &mut BarBuilder, last_ms: i64) -> Vec<Bar> {
    b.on_clock(last_ms + BAR_MS + GRACE_MS)
}

fn check_shape(bars: &[Bar]) -> Result<(), TestCaseError> {
    for bar in bars {
        prop_assert_eq!(bar.start_ms.rem_euclid(BAR_MS), 0, "aligned");
        prop_assert!(
            bar.low <= bar.open && bar.open <= bar.high,
            "open inside the range"
        );
        prop_assert!(
            bar.low <= bar.close && bar.close <= bar.high,
            "close inside the range"
        );
        prop_assert!(bar.volume >= Decimal::ZERO);
    }
    for w in bars.windows(2) {
        prop_assert_eq!(w[1].start_ms, w[0].start_ms + BAR_MS, "contiguous");
    }
    Ok(())
}

/// The expected bars for in-order ticks and no clock calls before the flush. `gap_before[i]`
/// says the feed reported a gap just before tick `i`; `gap_after_last` one after the last tick.
/// Volume between the last tick before a gap and the first after it is unknown, so every bar
/// from the one holding the tick before the gap to the one holding the tick after it is
/// incomplete.
fn oracle(
    ticks: &[Trade],
    deltas: &[Decimal],
    gap_before: &[bool],
    gap_after_last: bool,
) -> (Vec<Bar>, Decimal) {
    let bucket = |t: &Trade| t.time_ms.div_euclid(BAR_MS) * BAR_MS;
    let mut unknown: Vec<(i64, i64)> = Vec::new();
    for i in 1..ticks.len() {
        if gap_before[i] {
            unknown.push((bucket(&ticks[i - 1]), bucket(&ticks[i])));
        }
    }
    if gap_after_last {
        let b = bucket(ticks.last().unwrap());
        unknown.push((b, b));
    }
    let in_gap = |start: i64| unknown.iter().any(|(a, z)| *a <= start && start <= *z);

    let Some(first_priced) = ticks.iter().position(|t| t.price.is_some()) else {
        return (Vec::new(), deltas.iter().copied().sum());
    };
    let outside: Decimal = deltas[..first_priced].iter().copied().sum();
    let first_bucket = ticks[first_priced].time_ms.div_euclid(BAR_MS) * BAR_MS;
    let last_bucket = ticks.last().unwrap().time_ms.div_euclid(BAR_MS) * BAR_MS;

    let mut by_bucket: BTreeMap<i64, Vec<usize>> = BTreeMap::new();
    for (i, t) in ticks.iter().enumerate().skip(first_priced) {
        by_bucket
            .entry(t.time_ms.div_euclid(BAR_MS) * BAR_MS)
            .or_default()
            .push(i);
    }

    let mut bars = Vec::new();
    let mut prev_close: Option<Decimal> = None;
    let mut start = first_bucket;
    while start <= last_bucket {
        let bar = match by_bucket.get(&start) {
            None => {
                let c = prev_close.unwrap();
                Bar {
                    start_ms: start,
                    open: c,
                    high: c,
                    low: c,
                    close: c,
                    volume: Decimal::ZERO,
                    trades: 0,
                    complete: !in_gap(start),
                }
            }
            Some(idx) => {
                let open = ticks[idx[0]].price.or(prev_close).unwrap();
                let priced: Vec<Decimal> = idx.iter().filter_map(|&i| ticks[i].price).collect();
                let reset = idx.iter().any(|&i| {
                    i > 0 && !gap_before[i] && ticks[i].total_volume < ticks[i - 1].total_volume
                });
                Bar {
                    start_ms: start,
                    open,
                    high: priced.iter().copied().fold(open, Decimal::max),
                    low: priced.iter().copied().fold(open, Decimal::min),
                    close: priced.last().copied().unwrap_or(open),
                    volume: idx.iter().map(|&i| deltas[i]).sum(),
                    trades: priced.len() as u32,
                    complete: start != first_bucket && !reset && !in_gap(start),
                }
            }
        };
        prev_close = Some(bar.close);
        bars.push(bar);
        start += BAR_MS;
    }
    (bars, outside)
}

#[derive(Debug, Clone)]
enum Event {
    /// A tick whose time is `lateness` ms before the feed's current time.
    Tick {
        step: Step,
        lateness: i64,
    },
    /// The clock, `ahead` ms after the feed's current time.
    Clock {
        ahead: i64,
    },
    Gap,
}

fn event() -> impl Strategy<Value = Event> {
    prop_oneof![
        12 => (step(), prop_oneof![3 => Just(0i64), 1 => 0i64..=7_000])
            .prop_map(|(step, lateness)| Event::Tick { step, lateness }),
        3 => (0i64..=6_000).prop_map(|ahead| Event::Clock { ahead }),
        1 => Just(Event::Gap),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2_000))]

    /// In-order ticks, with feed gaps between some of them, give exactly the bars the oracle
    /// computes.
    #[test]
    fn in_order_ticks_match_the_oracle(
        offset in 0i64..BAR_MS,
        steps in prop::collection::vec(step(), 1..120),
        gap_after_last in prop::bool::weighted(0.1),
    ) {
        let ticks = ticks(offset, &steps);
        let gap_before: Vec<bool> = steps.iter().map(|s| s.gap_before).collect();
        let mut events: Vec<Option<&Trade>> = Vec::new();
        for (t, g) in ticks.iter().zip(&gap_before) {
            if *g {
                events.push(None);
            }
            events.push(Some(t));
        }
        let (total, deltas, resets) = attributed(&events);

        let mut b = BarBuilder::new();
        let mut bars = Vec::new();
        for (t, g) in ticks.iter().zip(&gap_before) {
            if *g {
                b.on_gap();
            }
            bars.extend(b.on_trade(t));
        }
        if gap_after_last {
            b.on_gap();
        }
        bars.extend(flush(&mut b, ticks.last().unwrap().time_ms));

        check_shape(&bars)?;
        let (expected, outside) = oracle(&ticks, &deltas, &gap_before, gap_after_last);
        prop_assert_eq!(&bars, &expected);
        prop_assert_eq!(b.stats.volume_outside_bars, outside);
        prop_assert_eq!(b.stats.late_trades, 0);
        prop_assert_eq!(b.stats.volume_resets, resets);
        let in_bars: Decimal = bars.iter().map(|x| x.volume).sum();
        prop_assert_eq!(in_bars + outside, total);
    }

    /// Late ticks, clock calls and gaps never lose volume or break the bar sequence, and every
    /// bar published during a gap is marked incomplete.
    #[test]
    fn disorder_keeps_volume_and_shape(events in prop::collection::vec(event(), 1..200)) {
        let mut b = BarBuilder::new();
        let mut bars = Vec::new();
        let mut now = T0;
        let mut total = Decimal::from(10_000);
        let mut applied: Vec<Trade> = Vec::new();
        let mut order: Vec<Option<usize>> = Vec::new();
        let mut gap = false;
        let mut latest = T0;

        for e in &events {
            match e {
                Event::Tick { step, lateness } => {
                    now += step.dt;
                    total = match step.added {
                        Some(a) => total + Decimal::from(a),
                        None => (total / Decimal::TWO).floor(),
                    };
                    let t = trade(now - lateness, step.price, total);
                    let out = b.on_trade(&t);
                    if gap {
                        prop_assert!(out.iter().all(|x| !x.complete), "published during a gap");
                    }
                    bars.extend(out);
                    order.push(Some(applied.len()));
                    applied.push(t);
                    gap = false;
                }
                Event::Clock { ahead } => {
                    let out = b.on_clock(now + ahead);
                    latest = latest.max(now + ahead);
                    if gap {
                        prop_assert!(out.iter().all(|x| !x.complete), "published during a gap");
                    }
                    bars.extend(out);
                }
                Event::Gap => {
                    b.on_gap();
                    order.push(None);
                    gap = true;
                }
            }
        }
        bars.extend(flush(&mut b, latest.max(now)));

        check_shape(&bars)?;
        let events: Vec<Option<&Trade>> = order.iter().map(|o| o.map(|i| &applied[i])).collect();
        let (total_attributed, _, resets) = attributed(&events);
        let in_bars: Decimal = bars.iter().map(|x| x.volume).sum();
        prop_assert_eq!(in_bars + b.stats.volume_outside_bars, total_attributed, "volume kept");
        prop_assert_eq!(b.stats.volume_resets, resets);

        let priced: Vec<Decimal> = applied.iter().filter_map(|t| t.price).collect();
        let trades: u32 = bars.iter().map(|x| x.trades).sum();
        prop_assert!(trades as usize <= priced.len());
        if let (Some(lo), Some(hi)) = (priced.iter().min(), priced.iter().max()) {
            for x in &bars {
                prop_assert!(*lo <= x.low && x.high <= *hi, "prices come from ticks");
            }
        }
    }

    /// Minute bars sum their 5-second bars and are complete only with twelve complete,
    /// contiguous bars of one minute.
    #[test]
    fn minutes_are_made_of_their_bars(
        offset in 0i64..BAR_MS,
        steps in prop::collection::vec(step(), 1..300),
        drop_one in any::<prop::sample::Index>(),
        drop in any::<bool>(),
    ) {
        let ticks = ticks(offset, &steps);
        let mut b = BarBuilder::new();
        let mut bars = Vec::new();
        for t in &ticks {
            bars.extend(b.on_trade(t));
        }
        bars.extend(flush(&mut b, ticks.last().unwrap().time_ms));
        if drop && !bars.is_empty() {
            bars.remove(drop_one.index(bars.len()));
        }

        let mut m = MinuteBuilder::new();
        let mut minutes = Vec::new();
        for x in &bars {
            minutes.extend(m.push(x.clone()));
        }
        // A bar far in the future flushes the last minute; it stays inside the builder.
        let mut sentinel = bars.last().cloned().unwrap_or(Bar {
            start_ms: T0,
            open: Decimal::ONE,
            high: Decimal::ONE,
            low: Decimal::ONE,
            close: Decimal::ONE,
            volume: Decimal::ZERO,
            trades: 0,
            complete: true,
        });
        sentinel.start_ms += 10 * MINUTE_MS;
        minutes.extend(m.push(sentinel));

        let in_minutes: Decimal = minutes.iter().map(|x| x.volume).sum();
        let in_bars: Decimal = bars.iter().map(|x| x.volume).sum();
        prop_assert_eq!(in_minutes, in_bars);
        for w in minutes.windows(2) {
            prop_assert!(w[0].start_ms < w[1].start_ms);
        }
        for minute in &minutes {
            prop_assert_eq!(minute.start_ms.rem_euclid(MINUTE_MS), 0);
            let parts: Vec<&Bar> = bars
                .iter()
                .filter(|x| x.start_ms.div_euclid(MINUTE_MS) * MINUTE_MS == minute.start_ms)
                .collect();
            prop_assert!(!parts.is_empty());
            prop_assert_eq!(minute.open, parts[0].open);
            prop_assert_eq!(minute.close, parts[parts.len() - 1].close);
            prop_assert_eq!(minute.high, parts.iter().map(|x| x.high).max().unwrap());
            prop_assert_eq!(minute.low, parts.iter().map(|x| x.low).min().unwrap());
            let all_there = parts.len() == 12
                && parts.iter().all(|x| x.complete)
                && parts.windows(2).all(|w| w[1].start_ms == w[0].start_ms + BAR_MS);
            prop_assert_eq!(minute.complete, all_there);
        }
    }
}
