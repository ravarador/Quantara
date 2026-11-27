//! Synthetic market days (Doc 13, 13.5): bars and quotes made from a seed, the same every time and on every
//! machine. Integer arithmetic only, with a random generator of its own, so no floating point and no library
//! update can change a day once a test depends on it.

use chrono::{DateTime, Duration, Utc};
use domain::{Bar, MarketEvent, PriceLabel, Quote, Symbol};
use rust_decimal::Decimal;

/// Prices stay below $10,000,000, so the arithmetic can't overflow however long the day.
const MAX_CENTS: i64 = 1_000_000_000;
/// Each bar is four random steps, which gives it a high and a low apart from its open and close.
const STEPS_PER_BAR: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolSpec {
    pub symbol: Symbol,
    /// The first bar's open, in cents.
    pub open_cents: i64,
    /// The largest move of one step, in basis points of the price.
    pub volatility_bp: u32,
    /// The typical shares traded in one bar; each bar trades 50% to 150% of it.
    pub volume: u32,
    /// The quoted spread, in cents: at least 1.
    pub spread_cents: u32,
    /// When the stock doesn't trade, as in a halt or after it stops trading: no bar or quote overlaps these.
    pub halts: Vec<(DateTime<Utc>, DateTime<Utc>)>,
}

impl SymbolSpec {
    /// A stock moving up to 0.2% a step, trading about 10,000 shares a bar with a 2-cent spread.
    pub fn new(symbol: &str, open_cents: i64) -> Self {
        SymbolSpec {
            symbol: Symbol::new(symbol).expect("a valid symbol"),
            open_cents,
            volatility_bp: 20,
            volume: 10_000,
            spread_cents: 2,
            halts: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaySpec {
    /// The session's open and close, in UTC. The calendar works these out for a date (Stage 5's B21); a day
    /// that closes early just has an earlier close.
    pub open: DateTime<Utc>,
    pub close: DateTime<Utc>,
    pub bar_seconds: u32,
    pub seed: u64,
    pub symbols: Vec<SymbolSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuiltDay {
    /// In the order a feed sends them: by time, then in the spec's symbol order, each bar before its quote.
    pub events: Vec<MarketEvent>,
}

impl BuiltDay {
    pub fn bars(&self) -> impl Iterator<Item = &Bar> {
        self.events.iter().filter_map(|e| match e {
            MarketEvent::Bar(b) => Some(b),
            _ => None,
        })
    }

    pub fn quotes(&self) -> impl Iterator<Item = &Quote> {
        self.events.iter().filter_map(|e| match e {
            MarketEvent::Quote(q) => Some(q),
            _ => None,
        })
    }
}

impl DaySpec {
    /// The day's bars, whole bars only from the open, each followed by a quote at its close. Panics on a spec
    /// that can't make a day, which would be a mistake in the test.
    pub fn build(&self) -> BuiltDay {
        assert!(self.bar_seconds > 0, "bar_seconds must be above zero");
        assert!(
            self.open < self.close,
            "the open {} must be before the close {}",
            self.open,
            self.close
        );
        for s in &self.symbols {
            assert!(
                s.open_cents > 0 && s.open_cents <= MAX_CENTS,
                "{}: open_cents {} out of range",
                s.symbol,
                s.open_cents
            );
            assert!(
                s.spread_cents >= 1,
                "{}: spread_cents must be at least 1",
                s.symbol
            );
        }
        let step = Duration::seconds(i64::from(self.bar_seconds));
        let bars = (self.close - self.open).num_seconds() / i64::from(self.bar_seconds);
        let mut state: Vec<(Rng, i64)> = self
            .symbols
            .iter()
            .map(|s| {
                (
                    Rng(self.seed ^ fnv1a(s.symbol.as_str().as_bytes())),
                    s.open_cents,
                )
            })
            .collect();
        let mut events = Vec::new();
        for i in 0..bars {
            let start = self.open + step * i as i32;
            let end = start + step;
            for (s, (rng, price)) in self.symbols.iter().zip(state.iter_mut()) {
                if s.halts.iter().any(|(from, to)| *from < end && start < *to) {
                    continue;
                }
                let open = *price;
                let (mut high, mut low, mut p) = (open, open, open);
                for _ in 0..STEPS_PER_BAR {
                    let bp = rng.signed(s.volatility_bp);
                    let moved = i128::from(p) + i128::from(p) * i128::from(bp) / 10_000;
                    p = moved.clamp(1, i128::from(MAX_CENTS)) as i64;
                    high = high.max(p);
                    low = low.min(p);
                }
                *price = p;
                let volume = u64::from(s.volume) * (50 + rng.below(101)) / 100;
                events.push(MarketEvent::Bar(Bar {
                    symbol: s.symbol.clone(),
                    start,
                    seconds: self.bar_seconds,
                    open: cents(open),
                    high: cents(high),
                    low: cents(low),
                    close: cents(p),
                    volume: Decimal::from(volume),
                    label: PriceLabel::Simulated,
                }));
                let spread = i64::from(s.spread_cents);
                let bid = (p - spread / 2).max(1);
                events.push(MarketEvent::Quote(Quote {
                    symbol: s.symbol.clone(),
                    bid: cents(bid),
                    ask: cents(bid + spread),
                    bid_size: Decimal::from(100 * (1 + rng.below(10))),
                    ask_size: Decimal::from(100 * (1 + rng.below(10))),
                    last: Some(cents(p)),
                    at: end,
                    label: PriceLabel::Simulated,
                }));
            }
        }
        BuiltDay { events }
    }
}

fn cents(c: i64) -> Decimal {
    Decimal::new(c, 2)
}

/// FNV-1a, so each symbol gets its own stream of numbers: adding a stock to a day doesn't change the others.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// SplitMix64: small, fast, and fixed, unlike a library's generator, which may change between versions.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// 0 to `n - 1`.
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    /// `-max` to `max`.
    fn signed(&mut self, max: u32) -> i64 {
        let max = i64::from(max);
        self.below(2 * max as u64 + 1) as i64 - max
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_generator_is_splitmix64() {
        // SplitMix64's published first outputs for a state of 0.
        let mut r = Rng(0);
        assert_eq!(r.next(), 0xe220_a839_7b1d_cdaf);
        assert_eq!(r.next(), 0x6e78_9e6a_a1b9_65f4);
        let mut r = Rng(7);
        assert!((0..1000).all(|_| (-3..=3).contains(&r.signed(3))));
        assert!((0..1000).map(|_| r.signed(0)).all(|v| v == 0));
    }

    #[test]
    fn fnv1a_matches_its_reference_values() {
        assert_eq!(fnv1a(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a(b"a"), 0xaf63_dc4c_8601_ec8c);
    }
}
