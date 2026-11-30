//! 5-second bars built from trade ticks, and 1-minute bars built from twelve of them.
//!
//! A bar covers `[start, start + 5 s)`. Its volume is the change in the day's cumulative volume,
//! so it stays exact even though IBKR samples stock prices about every 250 ms. Its prices come from
//! the sampled trades, so a very short spike can be missing from the high or low.
//!
//! A bar is marked incomplete when part of it may be missing: the first bar after subscribing
//! (trades before the first tick are unknown), every bar during a feed gap, the first bar after
//! one, and a bar in which the cumulative volume went down.

use crate::ticks::Trade;
use rust_decimal::Decimal;

pub const BAR_MS: i64 = 5_000;
pub const MINUTE_MS: i64 = 60_000;
pub const BARS_PER_MINUTE: usize = 12;
/// A bar is published by the clock this long after it ends, so a tick that arrives a little late
/// still lands in it.
pub const GRACE_MS: i64 = 1_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bar {
    pub start_ms: i64,
    pub open: Decimal,
    pub high: Decimal,
    pub low: Decimal,
    pub close: Decimal,
    pub volume: Decimal,
    /// Priced trade ticks that fell in this bar; 0 for a bar with no trades.
    pub trades: u32,
    pub complete: bool,
}

impl Bar {
    fn flat(start_ms: i64, price: Decimal, complete: bool) -> Self {
        Bar {
            start_ms,
            open: price,
            high: price,
            low: price,
            close: price,
            volume: Decimal::ZERO,
            trades: 0,
            complete,
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Stats {
    /// Ticks whose time fell in a bar already published; their volume goes to the open bar.
    pub late_trades: u64,
    /// Volume that arrived before any price was known, so no bar could hold it.
    pub volume_outside_bars: Decimal,
    /// Times the cumulative volume went down; the change is not attributed to any bar.
    pub volume_resets: u64,
}

/// Start of the 5-second bar that contains `time_ms`.
pub fn bucket(time_ms: i64) -> i64 {
    time_ms.div_euclid(BAR_MS) * BAR_MS
}

enum Volume {
    Delta(Decimal),
    /// The first tick, the first after a gap, or one after the total went down: the volume
    /// before it is unknown, so nothing is attributed.
    Baseline,
}

/// Builds 5-second bars for one stock.
#[derive(Debug, Default)]
pub struct BarBuilder {
    /// The bar being filled. When set, its start equals `next_start`.
    open: Option<Bar>,
    /// Start of the next bar to publish.
    next_start: Option<i64>,
    last_close: Option<Decimal>,
    last_total: Option<Decimal>,
    /// Between a gap and the next tick: bars published now are incomplete.
    gap: bool,
    /// Shares were counted outside any bar, so the next bar opened is incomplete.
    taint_next: bool,
    pub stats: Stats,
}

impl BarBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds one tick and returns the bars it completes, oldest first.
    pub fn on_trade(&mut self, t: &Trade) -> Vec<Bar> {
        let mut out = Vec::new();
        let b = bucket(t.time_ms);
        let volume = self.volume(t.total_volume);
        let baseline = matches!(volume, Volume::Baseline);
        let shares = match volume {
            Volume::Delta(v) => v,
            Volume::Baseline => Decimal::ZERO,
        };

        match self.next_start {
            Some(ns) if b < ns => {
                // Its bar is already published. Keep the shares in the open bar so none are lost.
                self.stats.late_trades += 1;
                match self.open.as_mut() {
                    Some(o) => {
                        o.volume += shares;
                        if baseline {
                            o.complete = false;
                        }
                    }
                    None => self.stats.volume_outside_bars += shares,
                }
                if baseline {
                    self.gap = false;
                }
                return out;
            }
            Some(_) => self.close_before(b, &mut out),
            None => self.next_start = Some(b),
        }

        match self.open.as_mut() {
            Some(o) => {
                if let Some(p) = t.price {
                    o.high = o.high.max(p);
                    o.low = o.low.min(p);
                    o.close = p;
                    o.trades += 1;
                }
                o.volume += shares;
                if baseline {
                    o.complete = false;
                }
            }
            None => match t.price.or(self.last_close) {
                Some(p) => {
                    let mut bar = Bar::flat(b, p, !self.gap && !baseline && !self.taint_next);
                    self.taint_next = false;
                    bar.volume = shares;
                    if t.price.is_some() {
                        bar.trades = 1;
                    }
                    self.open = Some(bar);
                }
                None => {
                    self.stats.volume_outside_bars += shares;
                    self.taint_next = true;
                }
            },
        }
        if baseline {
            self.gap = false;
        }
        out
    }

    /// Publishes every bar that ended at least `GRACE_MS` before `now_ms`, including flat bars
    /// for 5-second periods with no trades.
    pub fn on_clock(&mut self, now_ms: i64) -> Vec<Bar> {
        let mut out = Vec::new();
        self.close_before(bucket(now_ms - GRACE_MS), &mut out);
        out
    }

    /// The feed lost data (an IBKR 1101, a reconnect, or a stale stream).
    pub fn on_gap(&mut self) {
        self.gap = true;
        self.last_total = None;
        if let Some(o) = self.open.as_mut() {
            o.complete = false;
        }
    }

    fn volume(&mut self, total: Decimal) -> Volume {
        let v = match self.last_total {
            Some(prev) if total >= prev => Volume::Delta(total - prev),
            Some(_) => {
                self.stats.volume_resets += 1;
                Volume::Baseline
            }
            None => Volume::Baseline,
        };
        self.last_total = Some(total);
        v
    }

    /// Publishes every bar that starts before `start`, oldest first.
    fn close_before(&mut self, start: i64, out: &mut Vec<Bar>) {
        while let Some(ns) = self.next_start {
            if ns >= start {
                break;
            }
            let bar = match self.open.take() {
                Some(o) => o,
                None => match self.last_close {
                    Some(c) => Bar::flat(ns, c, !self.gap),
                    None => {
                        // No price yet, so there is nothing to publish.
                        self.next_start = Some(start);
                        break;
                    }
                },
            };
            debug_assert_eq!(bar.start_ms, ns);
            self.last_close = Some(bar.close);
            out.push(bar);
            self.next_start = Some(ns + BAR_MS);
        }
    }
}

/// Builds 1-minute bars from consecutive 5-second bars.
#[derive(Debug, Default)]
pub struct MinuteBuilder {
    bars: Vec<Bar>,
}

impl MinuteBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a 5-second bar; returns a 1-minute bar when the twelfth one of a minute arrives, or
    /// an incomplete one when a new minute starts before the last one had all twelve.
    pub fn push(&mut self, bar: Bar) -> Vec<Bar> {
        let mut out = Vec::new();
        let minute = bar.start_ms.div_euclid(MINUTE_MS);
        if self
            .bars
            .first()
            .is_some_and(|f| f.start_ms.div_euclid(MINUTE_MS) != minute)
        {
            out.extend(self.finish());
        }
        self.bars.push(bar);
        if self.bars.len() == BARS_PER_MINUTE {
            out.extend(self.finish());
        }
        out
    }

    fn finish(&mut self) -> Option<Bar> {
        let bars = std::mem::take(&mut self.bars);
        let first = bars.first()?;
        let last = bars.last()?;
        Some(Bar {
            start_ms: first.start_ms.div_euclid(MINUTE_MS) * MINUTE_MS,
            open: first.open,
            high: bars.iter().map(|b| b.high).max()?,
            low: bars.iter().map(|b| b.low).min()?,
            close: last.close,
            volume: bars.iter().map(|b| b.volume).sum(),
            trades: bars.iter().map(|b| b.trades).sum(),
            complete: bars.len() == BARS_PER_MINUTE
                && bars.iter().all(|b| b.complete)
                && bars
                    .windows(2)
                    .all(|w| w[1].start_ms == w[0].start_ms + BAR_MS),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    const T0: i64 = 1_796_000_040_000; // a multiple of 5 seconds and of 1 minute

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn tick(ms: i64, price: &str, total: u64) -> Trade {
        Trade {
            price: Some(d(price)),
            size: Decimal::ONE,
            time_ms: T0 + ms,
            total_volume: Decimal::from(total),
            vwap: None,
            single_market_maker: false,
        }
    }

    #[test]
    fn t0_is_aligned() {
        assert_eq!(T0 % MINUTE_MS, 0);
    }

    #[test]
    fn a_bar_is_published_when_a_later_bar_starts() {
        let mut b = BarBuilder::new();
        assert!(b.on_trade(&tick(4_000, "10.00", 1_000)).is_empty()); // baseline, previous bar
        let first = b.on_trade(&tick(5_100, "10.05", 1_100));
        assert_eq!(first.len(), 1);
        assert!(
            !first[0].complete,
            "the first bar after subscribing is incomplete"
        );
        assert!(b.on_trade(&tick(6_000, "9.98", 1_250)).is_empty());
        assert!(b.on_trade(&tick(9_999, "10.01", 1_300)).is_empty());
        let out = b.on_trade(&tick(10_000, "10.02", 1_310));
        assert_eq!(out.len(), 1);
        let bar = &out[0];
        assert_eq!(bar.start_ms, T0 + 5_000);
        assert_eq!(
            (bar.open, bar.high, bar.low, bar.close),
            (d("10.05"), d("10.05"), d("9.98"), d("10.01"))
        );
        assert_eq!(bar.volume, d("300"));
        assert_eq!(bar.trades, 3);
        assert!(bar.complete);
    }

    #[test]
    fn quiet_periods_give_flat_complete_bars() {
        let mut b = BarBuilder::new();
        let mut out = b.on_trade(&tick(0, "10.00", 100));
        out.extend(b.on_trade(&tick(5_000, "10.10", 150)));
        out.extend(b.on_trade(&tick(21_000, "10.20", 175)));
        let starts: Vec<i64> = out.iter().map(|x| x.start_ms - T0).collect();
        assert_eq!(starts, vec![0, 5_000, 10_000, 15_000]);
        for flat in &out[2..] {
            assert_eq!(
                (flat.open, flat.close, flat.volume, flat.trades),
                (d("10.10"), d("10.10"), Decimal::ZERO, 0)
            );
            assert!(flat.complete);
        }
        // The 25 shares traded since 5 s land in the bar of the tick that reported them.
        let rest = b.on_clock(T0 + 25_000 + GRACE_MS);
        assert_eq!(rest.len(), 1);
        assert_eq!(rest[0].volume, d("25"));
    }

    #[test]
    fn the_clock_waits_for_the_grace_period() {
        let mut b = BarBuilder::new();
        b.on_trade(&tick(0, "10.00", 100));
        b.on_trade(&tick(5_000, "10.00", 110));
        assert!(
            b.on_clock(T0 + 10_000 + GRACE_MS - 1).is_empty(),
            "the 5 s bar is still inside its grace period"
        );
        b.on_trade(&tick(9_900, "10.30", 120)); // arrives late but inside the grace period
        let out = b.on_clock(T0 + 10_000 + GRACE_MS);
        assert_eq!(out.len(), 1);
        assert_eq!(
            (out[0].high, out[0].volume, out[0].trades),
            (d("10.30"), d("20"), 2)
        );
        assert_eq!(b.stats.late_trades, 0);
    }

    #[test]
    fn a_tick_for_a_published_bar_is_late_and_keeps_its_volume() {
        let mut b = BarBuilder::new();
        b.on_trade(&tick(0, "10.00", 100));
        b.on_trade(&tick(5_000, "10.00", 110));
        b.on_clock(T0 + 10_000 + GRACE_MS);
        b.on_trade(&tick(11_000, "10.10", 120));
        b.on_trade(&tick(9_000, "10.90", 125)); // its bar is already out
        assert_eq!(b.stats.late_trades, 1);
        let out = b.on_clock(T0 + 15_000 + GRACE_MS);
        assert_eq!((out[0].high, out[0].volume), (d("10.10"), d("15")));
    }

    #[test]
    fn a_gap_marks_bars_incomplete_until_the_next_tick() {
        let mut b = BarBuilder::new();
        b.on_trade(&tick(0, "10.00", 100));
        b.on_trade(&tick(5_000, "10.00", 110));
        b.on_gap();
        let out = b.on_trade(&tick(26_000, "10.50", 900)); // volume across the gap is unknown
        let complete: Vec<bool> = out.iter().map(|x| x.complete).collect();
        assert_eq!(complete, vec![false, false, false, false]); // 5 s (gap inside), then 10, 15 and 20 s during the gap
        b.on_trade(&tick(29_000, "10.40", 950));
        let out = b.on_trade(&tick(31_000, "10.45", 960));
        assert_eq!(out.len(), 1);
        assert!(
            !out[0].complete,
            "the bar holding the first tick after the gap"
        );
        assert_eq!(out[0].volume, d("50"));
        let out = b.on_trade(&tick(36_000, "10.45", 970));
        assert!(out[0].complete);
    }

    #[test]
    fn a_late_first_tick_after_a_gap_still_ends_the_gap() {
        // After a reconnect IBKR sends the last trade again, usually with an old time.
        let mut b = BarBuilder::new();
        b.on_trade(&tick(1_000, "10.00", 1_000));
        b.on_trade(&tick(5_500, "10.10", 1_100));
        b.on_clock(T0 + 10_000 + GRACE_MS);
        b.on_gap();
        assert!(
            b.on_clock(T0 + 15_000 + GRACE_MS)
                .iter()
                .all(|x| !x.complete)
        );
        assert!(b.on_trade(&tick(9_000, "10.20", 1_500)).is_empty());
        assert_eq!(b.stats.late_trades, 1);
        let out = b.on_clock(T0 + 25_000 + GRACE_MS);
        assert_eq!(out.len(), 2);
        assert!(
            out.iter().all(|x| x.complete),
            "the late tick set a new baseline, so later bars are whole"
        );
    }

    #[test]
    fn a_falling_total_is_not_attributed() {
        let mut b = BarBuilder::new();
        b.on_trade(&tick(0, "10.00", 100));
        b.on_trade(&tick(5_000, "10.00", 110));
        b.on_trade(&tick(6_000, "10.00", 50)); // the feed restarted its count
        b.on_trade(&tick(7_000, "10.00", 60));
        let out = b.on_trade(&tick(10_000, "10.00", 70));
        assert_eq!(b.stats.volume_resets, 1);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].volume, d("20"));
        assert!(!out[0].complete);
    }

    #[test]
    fn a_volume_only_update_before_any_price_is_counted_outside_bars() {
        let mut b = BarBuilder::new();
        let mut t = tick(0, "10.00", 100);
        t.price = None;
        b.on_trade(&t);
        let mut t = tick(1_000, "10.00", 130);
        t.price = None;
        b.on_trade(&t);
        assert_eq!(b.stats.volume_outside_bars, d("30"));
        b.on_trade(&tick(2_000, "10.00", 140));
        let out = b.on_clock(T0 + 5_000 + GRACE_MS);
        assert_eq!(out[0].volume, d("10"));
        assert!(
            !out[0].complete,
            "30 shares in this bar were counted outside it"
        );
    }

    #[test]
    fn twelve_bars_make_a_minute() {
        let mut m = MinuteBuilder::new();
        let mut out = Vec::new();
        for i in 0..12 {
            let p = Decimal::from(10 + i);
            let bar = Bar {
                start_ms: T0 + i * BAR_MS,
                open: p,
                high: p + Decimal::ONE,
                low: p - Decimal::ONE,
                close: p,
                volume: Decimal::from(100),
                trades: 2,
                complete: true,
            };
            out.extend(m.push(bar));
        }
        assert_eq!(out.len(), 1);
        let bar = &out[0];
        assert_eq!(bar.start_ms, T0);
        assert_eq!(
            (bar.open, bar.high, bar.low, bar.close),
            (d("10"), d("22"), d("9"), d("21"))
        );
        assert_eq!(
            (bar.volume, bar.trades, bar.complete),
            (d("1200"), 24, true)
        );
    }

    #[test]
    fn a_repeated_bar_makes_the_minute_incomplete() {
        let mut m = MinuteBuilder::new();
        let mut out = Vec::new();
        for i in [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 10] {
            out.extend(m.push(Bar::flat(T0 + i * BAR_MS, d("10"), true)));
        }
        assert_eq!(out.len(), 1);
        assert!(!out[0].complete, "bar 55 s is missing and 50 s came twice");
    }

    #[test]
    fn a_short_minute_is_published_incomplete() {
        let mut m = MinuteBuilder::new();
        let bar = |ms: i64| Bar::flat(T0 + ms, d("10"), true);
        assert!(m.push(bar(50_000)).is_empty());
        assert!(m.push(bar(55_000)).is_empty());
        let out = m.push(bar(60_000));
        assert_eq!(out.len(), 1);
        assert!(!out[0].complete);
        assert_eq!(out[0].start_ms, T0);
    }
}
