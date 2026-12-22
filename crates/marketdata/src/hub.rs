//! The market data hub's decisions (Doc 8, 8.4; Doc 5, 5.3; Doc 7, R13), pure: every input carries its time, so the
//! same inputs always give the same outputs.
//!
//! * **Lines.** One per instrument. The universe cap in Settings defaults to 45 stocks, plus SPY, QQQ and USD.CAD;
//!   the hub refuses anything that would pass [`MAX_LINES`] (90), which leaves IBKR's 100 lines room for the
//!   dashboard.
//! * **Stale, one stock.** An instrument with no live update for [`Settings::stale_after_ms`] during regular hours,
//!   or one the feed reports stale (a lost link, delayed prices), is stale until a live update comes. While it is
//!   stale, or delayed, or has a gap not yet backfilled, it is *blocked*: the hub sends [`HubEvent::Stale`] after
//!   each of its 1-minute bars, so the engine's two-fresh-bars rule (Doc 5, 5.3) can't count a bar until the block
//!   is gone.
//! * **Stale, whole feed.** When every instrument is stale at once, the feed is out: [`HubEvent::Health`] reports
//!   `Down`, which stops entries in every environment (Doc 10, 10.5's MarketData check). It stays `Down` after
//!   prices come back until every instrument has a live 1-minute bar again and every gap since the outage began is
//!   backfilled (Doc 5, 5.3: "Feed back and gaps backfilled").
//! * **Storage.** Complete 5-second and 1-minute bars are written as they come; each gap is written, then backfilled
//!   from IBKR's history. A backfill that fails is tried again a minute later.

use domain::{Bar, GapReason, MarketEvent, PriceLabel, Quote, Symbol};
use ops::health::Status;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// IBKR gives 100 lines; the hub keeps 10 for the dashboard (Doc 8, 8.4).
pub const MAX_LINES: usize = 90;

/// No live update for this long during regular hours makes an instrument stale. Twice Doc 7's R13 quote age
/// (5 seconds), so one quiet moment in a liquid stock isn't enough; R13 still refuses each entry on a quote older
/// than 5 seconds.
pub const STALE_AFTER_MS: i64 = 10_000;

/// A failed backfill is tried again after this long.
pub const BACKFILL_RETRY_MS: i64 = 60_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    pub max_lines: usize,
    pub stale_after_ms: i64,
    pub backfill_retry_ms: i64,
    /// Delayed prices count as prices (`[virtual] delayed_prices`): for the Virtual account alone, when the IBKR
    /// account has no live US stock data. The MarketData check then says Degraded, with the reason, and never
    /// Healthy while a delayed price is in use.
    pub allow_delayed: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            max_lines: MAX_LINES,
            stale_after_ms: STALE_AFTER_MS,
            backfill_retry_ms: BACKFILL_RETRY_MS,
            allow_delayed: false,
        }
    }
}

/// The hub's name for a gap until the store gives it its row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GapKey(pub u64);

/// What the engines receive.
#[derive(Debug, Clone, PartialEq)]
pub enum HubEvent {
    Quote(Quote),
    /// A complete 1-minute bar.
    Bar(Bar),
    /// This instrument's entries stop until two fresh bars in a row (Doc 5, 5.3).
    Stale(Symbol),
    /// The MarketData check (Doc 10, 10.5), every second.
    Health(Status),
}

/// What the store is asked to keep.
#[derive(Debug, Clone, PartialEq)]
pub enum Write {
    Bar5s(Bar),
    Bar1m(Bar),
    Gap {
        key: GapKey,
        symbol: Symbol,
        from: chrono::DateTime<chrono::Utc>,
        to: chrono::DateTime<chrono::Utc>,
        reason: GapReason,
    },
}

/// A gap to fill from IBKR's 1-minute history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backfill {
    pub key: GapKey,
    pub symbol: Symbol,
    pub from: chrono::DateTime<chrono::Utc>,
    pub to: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Out {
    Event(HubEvent),
    Write(Write),
    Backfill(Backfill),
}

/// A subscription the line budget refuses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TooManyLines {
    pub wanted: usize,
    pub max: usize,
}

impl fmt::Display for TooManyLines {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} instruments would need {} market data lines; the hub allows {}",
            self.wanted, self.wanted, self.max
        )
    }
}

impl std::error::Error for TooManyLines {}

/// What a new universe changes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Plan {
    pub add: Vec<Symbol>,
    pub remove: Vec<Symbol>,
}

/// The one currency pair the plan uses (Doc 8, 8.10). IB Gateway sends it quotes only, never bars, so after an
/// outage it is back on its first live quote; waiting for its bar would hold the feed Down for good.
const QUOTES_ONLY: &str = "USD.CAD";

#[derive(Debug, Clone)]
struct Instrument {
    /// When it was subscribed, which counts as its last update until one comes.
    since_ms: i64,
    fresh_ms: Option<i64>,
    stale: bool,
    delayed: bool,
    gaps: BTreeSet<GapKey>,
    /// A live 1-minute bar came since the last whole-feed outage ended.
    bar_since_outage: bool,
    /// A currency pair: quotes only, never a bar, so a live quote is its sign of being back.
    quotes_only: bool,
    /// Its last price was a delayed one, taken because the settings allow it.
    on_delayed: bool,
}

impl Instrument {
    fn new(symbol: &Symbol, now_ms: i64) -> Self {
        Instrument {
            quotes_only: symbol.as_str() == QUOTES_ONLY,
            since_ms: now_ms,
            fresh_ms: None,
            stale: false,
            delayed: false,
            gaps: BTreeSet::new(),
            bar_since_outage: true,
            on_delayed: false,
        }
    }

    /// Stale, on delayed prices nobody allowed, or with a gap not yet backfilled.
    ///
    /// On allowed delayed prices a gap doesn't block. Without a subscription IBKR's history runs about 15 minutes
    /// behind too, so the minute a stock just missed can't be backfilled until then, and every stock would sit
    /// blocked for its first quarter of an hour and again after each quiet minute. The backfill is still tried
    /// until it works.
    fn blocked(&self) -> bool {
        self.stale || self.delayed || (!self.gaps.is_empty() && !self.on_delayed)
    }

    /// Takes a price with this label; true if it counts as a fresh one. A delayed price does only when the
    /// settings allow it.
    fn update(&mut self, label: PriceLabel, now_ms: i64, allow_delayed: bool) -> bool {
        let fresh = label == PriceLabel::Live || (allow_delayed && label == PriceLabel::Delayed);
        if fresh {
            self.fresh_ms = Some(now_ms);
            self.stale = false;
            self.delayed = false;
            self.on_delayed = label == PriceLabel::Delayed;
        } else {
            self.delayed = true;
        }
        fresh
    }
}

#[derive(Debug, Clone)]
struct OpenGap {
    symbol: Symbol,
    from: chrono::DateTime<chrono::Utc>,
    to: chrono::DateTime<chrono::Utc>,
    /// When to try again after a failed backfill; `None` while one is running.
    retry_at: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Outage {
    /// Gaps from this key on belong to the outage.
    first_gap: GapKey,
    /// Prices are back; waiting for bars and backfills.
    over: bool,
}

/// The hub's state.
#[derive(Debug, Clone)]
pub struct Hub {
    settings: Settings,
    instruments: BTreeMap<Symbol, Instrument>,
    /// The ones followed aside: their prices come like any other's, but the feed's state never waits for them.
    aside: BTreeSet<Symbol>,
    gaps: BTreeMap<GapKey, OpenGap>,
    next_gap: u64,
    outage: Option<Outage>,
}

impl Hub {
    pub fn new(settings: Settings) -> Self {
        Hub {
            settings,
            instruments: BTreeMap::new(),
            aside: BTreeSet::new(),
            gaps: BTreeMap::new(),
            next_gap: 1,
            outage: None,
        }
    }

    /// What it takes to follow `wanted` from what is subscribed now, or a refusal if it needs too many lines.
    pub fn plan(&self, wanted: &[Symbol]) -> Result<Plan, TooManyLines> {
        let wanted: BTreeSet<&Symbol> = wanted.iter().collect();
        if wanted.len() > self.settings.max_lines {
            return Err(TooManyLines {
                wanted: wanted.len(),
                max: self.settings.max_lines,
            });
        }
        Ok(Plan {
            add: wanted
                .iter()
                .filter(|s| !self.instruments.contains_key(**s))
                .map(|s| (*s).clone())
                .collect(),
            remove: self
                .instruments
                .keys()
                .filter(|s| !wanted.contains(s))
                .cloned()
                .collect(),
        })
    }

    /// Takes one line for `symbol`; `Ok(false)` if it already has one.
    pub fn subscribe(&mut self, symbol: &Symbol, now_ms: i64) -> Result<bool, TooManyLines> {
        if self.instruments.contains_key(symbol) {
            return Ok(false);
        }
        if self.instruments.len() >= self.settings.max_lines {
            return Err(TooManyLines {
                wanted: self.instruments.len() + 1,
                max: self.settings.max_lines,
            });
        }
        self.instruments
            .insert(symbol.clone(), Instrument::new(symbol, now_ms));
        Ok(true)
    }

    /// Gives back `symbol`'s line. Its open gaps are still backfilled.
    pub fn unsubscribe(&mut self, symbol: &Symbol) -> bool {
        self.instruments.remove(symbol).is_some()
    }

    /// Which instruments are followed aside from now on. Nobody trades them, so one whose prices don't come, for
    /// want of a subscription, say, must not hold the entries of the stocks that have theirs.
    pub fn set_aside(&mut self, aside: BTreeSet<Symbol>) {
        self.aside = aside;
    }

    /// The instruments the feed's state is told by.
    fn counted(&self) -> impl Iterator<Item = (&Symbol, &Instrument)> {
        self.instruments
            .iter()
            .filter(|(s, _)| !self.aside.contains(*s))
    }

    pub fn lines(&self) -> usize {
        self.instruments.len()
    }

    pub fn subscribed(&self) -> Vec<Symbol> {
        self.instruments.keys().cloned().collect()
    }

    /// Whether `symbol`'s entries are blocked here: stale, delayed, or a gap not yet backfilled.
    pub fn blocked(&self, symbol: &Symbol) -> bool {
        self.instruments
            .get(symbol)
            .is_some_and(Instrument::blocked)
    }

    /// Gaps written and not yet backfilled.
    pub fn open_gaps(&self) -> usize {
        self.gaps.len()
    }

    /// One event from the feed, at `now_ms` on the PC's clock.
    pub fn on_event(&mut self, ev: MarketEvent, now_ms: i64) -> Vec<Out> {
        let mut out = Vec::new();
        let allow_delayed = self.settings.allow_delayed;
        let Some(st) = self.instruments.get_mut(ev.symbol()) else {
            // Late, from an instrument just unsubscribed.
            return out;
        };
        match ev {
            MarketEvent::Quote(q) => {
                let fresh = st.update(q.label, now_ms, allow_delayed);
                if st.quotes_only && fresh {
                    st.bar_since_outage = true;
                }
                out.push(Out::Event(HubEvent::Quote(q)));
            }
            MarketEvent::Bar(b) if b.seconds == 60 => {
                if st.update(b.label, now_ms, allow_delayed) {
                    st.bar_since_outage = true;
                }
                out.push(Out::Write(Write::Bar1m(b.clone())));
                // While blocked, the stale mark follows the bar, so the engine's count of fresh bars starts again
                // after it: only bars after the block is gone count (Doc 5, 5.3).
                let blocked = st.blocked().then(|| b.symbol.clone());
                out.push(Out::Event(HubEvent::Bar(b)));
                if let Some(s) = blocked {
                    out.push(Out::Event(HubEvent::Stale(s)));
                }
            }
            MarketEvent::Bar(b) => {
                st.update(b.label, now_ms, allow_delayed);
                if matches!(b.label, PriceLabel::Live | PriceLabel::Delayed) {
                    out.push(Out::Write(Write::Bar5s(b)));
                }
            }
            MarketEvent::Stale { symbol, .. } => {
                st.stale = true;
                st.fresh_ms = None;
                out.push(Out::Event(HubEvent::Stale(symbol)));
            }
            MarketEvent::Gap {
                symbol,
                from,
                to,
                reason,
            } => {
                let key = GapKey(self.next_gap);
                self.next_gap += 1;
                st.gaps.insert(key);
                self.gaps.insert(
                    key,
                    OpenGap {
                        symbol: symbol.clone(),
                        from,
                        to,
                        retry_at: None,
                    },
                );
                out.push(Out::Write(Write::Gap {
                    key,
                    symbol: symbol.clone(),
                    from,
                    to,
                    reason,
                }));
                out.push(Out::Backfill(Backfill {
                    key,
                    symbol: symbol.clone(),
                    from,
                    to,
                }));
                out.push(Out::Event(HubEvent::Stale(symbol)));
            }
        }
        out
    }

    /// Every second: staleness (only in regular hours, when prices must move), the backfills to try again, and
    /// the MarketData report.
    pub fn on_clock(&mut self, now_ms: i64, in_session: bool) -> Vec<Out> {
        let mut out = Vec::new();
        if in_session {
            for (s, st) in self.instruments.iter_mut() {
                let last = st.fresh_ms.unwrap_or(st.since_ms);
                if !st.stale && now_ms - last >= self.settings.stale_after_ms {
                    st.stale = true;
                    out.push(Out::Event(HubEvent::Stale(s.clone())));
                }
            }
        }
        for (key, g) in self.gaps.iter_mut() {
            if g.retry_at.is_some_and(|t| t <= now_ms) {
                g.retry_at = None;
                out.push(Out::Backfill(Backfill {
                    key: *key,
                    symbol: g.symbol.clone(),
                    from: g.from,
                    to: g.to,
                }));
            }
        }
        self.follow_outage();
        out.push(Out::Event(HubEvent::Health(self.health())));
        out
    }

    /// A backfill finished: the gap is closed when it worked, and tried again later when it didn't.
    pub fn backfilled(&mut self, key: GapKey, ok: bool, now_ms: i64) {
        if ok {
            if let Some(g) = self.gaps.remove(&key)
                && let Some(st) = self.instruments.get_mut(&g.symbol)
            {
                st.gaps.remove(&key);
            }
        } else if let Some(g) = self.gaps.get_mut(&key) {
            g.retry_at = Some(now_ms + self.settings.backfill_retry_ms);
        }
    }

    fn follow_outage(&mut self) {
        let all_stale = self.counted().next().is_some() && self.counted().all(|(_, st)| st.stale);
        match self.outage {
            None if all_stale => {
                self.outage = Some(Outage {
                    first_gap: GapKey(self.next_gap),
                    over: false,
                });
                for st in self.instruments.values_mut() {
                    st.bar_since_outage = false;
                }
            }
            Some(o) if all_stale => self.outage = Some(Outage { over: false, ..o }),
            Some(o) => {
                // Prices are back: catching up, and clear as soon as the bars and backfills are in.
                self.outage = if self.outage_cleared(o) {
                    None
                } else {
                    Some(Outage { over: true, ..o })
                };
            }
            None => {}
        }
    }

    fn outage_cleared(&self, o: Outage) -> bool {
        // A stock that stays stale on its own (halted, say) is blocked by itself; it doesn't hold the whole feed.
        let bars = self
            .counted()
            .filter(|(_, st)| !st.stale)
            .all(|(_, st)| st.bar_since_outage);
        bars && self.outage_gaps(o) == 0
    }

    /// The outage's gaps still to backfill that hold the whole feed. A stock on allowed delayed prices doesn't wait
    /// for its gaps, as [`Instrument::blocked`] says, so its gaps don't hold the feed either: IBKR's history runs
    /// about 15 minutes behind without a subscription, and every outage would keep the feed Down that long.
    fn outage_gaps(&self, o: Outage) -> usize {
        self.gaps
            .range(o.first_gap..)
            .filter(|(_, g)| {
                !self.aside.contains(&g.symbol)
                    && self
                        .instruments
                        .get(&g.symbol)
                        .is_none_or(|st| !st.on_delayed)
            })
            .count()
    }

    /// The MarketData check: `Down` while nothing is subscribed or the whole feed is out or catching up; `Degraded`
    /// while some instruments are blocked, which stops only their own entries.
    pub fn health(&self) -> Status {
        let counted = self.counted().count();
        if counted == 0 {
            return Status::Down("no instruments subscribed".into());
        }
        match self.outage {
            Some(Outage { over: false, .. }) => {
                return Status::Down("every instrument is stale: no prices from IB Gateway".into());
            }
            Some(o) => {
                let gaps = self.outage_gaps(o);
                let waiting = self
                    .counted()
                    .filter(|(_, st)| !st.stale && !st.bar_since_outage)
                    .count();
                return Status::Down(format!(
                    "prices are back; waiting for {waiting} instruments' first bar and {gaps} gaps to be backfilled"
                ));
            }
            None => {}
        }
        let blocked: Vec<&str> = self
            .counted()
            .filter(|(_, st)| st.blocked())
            .map(|(s, _)| s.as_str())
            .collect();
        let on_delayed = self.counted().filter(|(_, st)| st.on_delayed).count();
        let mut parts = Vec::new();
        if on_delayed > 0 {
            parts.push(format!(
                "{on_delayed} of {counted} instruments on DELAYED prices, about 15 minutes old: for Virtual only \
                 ([virtual] delayed_prices)"
            ));
        }
        if !blocked.is_empty() {
            parts.push(format!(
                "{} of {counted} instruments stale or waiting for a backfill: {}",
                blocked.len(),
                blocked.join(", ")
            ));
        }
        if parts.is_empty() {
            Status::Healthy
        } else {
            Status::Degraded(parts.join("; "))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{DateTime, Duration, TimeZone, Utc};
    use rust_decimal::Decimal;

    fn t0() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 30, 14, 31, 0).unwrap()
    }

    const T0: i64 = 1_796_049_060_000;

    fn sym(s: &str) -> Symbol {
        Symbol::new(s).unwrap()
    }

    fn quote(s: &str, label: PriceLabel) -> MarketEvent {
        MarketEvent::Quote(Quote {
            symbol: sym(s),
            bid: Decimal::from(10),
            ask: Decimal::from(11),
            bid_size: Decimal::ONE,
            ask_size: Decimal::ONE,
            last: None,
            at: t0(),
            label,
        })
    }

    fn bar(s: &str, minute: i64, seconds: u32, label: PriceLabel) -> MarketEvent {
        MarketEvent::Bar(Bar {
            symbol: sym(s),
            start: t0() + Duration::minutes(minute),
            seconds,
            open: Decimal::from(10),
            high: Decimal::from(11),
            low: Decimal::from(9),
            close: Decimal::from(10),
            volume: Decimal::from(100),
            label,
        })
    }

    fn gap(s: &str, from: i64, to: i64) -> MarketEvent {
        MarketEvent::Gap {
            symbol: sym(s),
            from: t0() + Duration::minutes(from),
            to: t0() + Duration::minutes(to),
            reason: GapReason::LinkLost,
        }
    }

    fn events(out: &[Out]) -> Vec<HubEvent> {
        out.iter()
            .filter_map(|o| match o {
                Out::Event(HubEvent::Health(_)) => None,
                Out::Event(e) => Some(e.clone()),
                _ => None,
            })
            .collect()
    }

    fn health(out: &[Out]) -> Status {
        out.iter()
            .rev()
            .find_map(|o| match o {
                Out::Event(HubEvent::Health(s)) => Some(s.clone()),
                _ => None,
            })
            .expect("every clock reports")
    }

    fn hub(symbols: &[&str]) -> Hub {
        let mut h = Hub::new(Settings::default());
        for s in symbols {
            assert_eq!(h.subscribe(&sym(s), T0), Ok(true));
        }
        h
    }

    #[test]
    fn the_line_budget_refuses_the_91st_instrument() {
        let symbols: Vec<Symbol> = (0..91).map(|i| sym(&format!("S{i}"))).collect();
        let mut h = Hub::new(Settings::default());
        assert_eq!(
            h.plan(&symbols),
            Err(TooManyLines {
                wanted: 91,
                max: 90
            })
        );
        let plan = h.plan(&symbols[..90]).unwrap();
        assert_eq!(plan.add.len(), 90);
        for s in &plan.add {
            h.subscribe(s, T0).unwrap();
        }
        assert_eq!(h.lines(), 90);
        assert_eq!(
            h.subscribe(&symbols[90], T0),
            Err(TooManyLines {
                wanted: 91,
                max: 90
            })
        );
        assert_eq!(
            h.subscribe(&symbols[0], T0),
            Ok(false),
            "already has its line"
        );
        // Repeats count once; a smaller universe frees lines.
        let mut again = symbols[..2].to_vec();
        again.push(symbols[0].clone());
        let plan = h.plan(&again).unwrap();
        assert!(plan.add.is_empty());
        assert_eq!(plan.remove.len(), 88);
        assert!(
            TooManyLines {
                wanted: 91,
                max: 90
            }
            .to_string()
            .contains("allows 90")
        );
    }

    #[test]
    fn quotes_and_minute_bars_go_to_the_engines_and_every_complete_bar_to_the_store() {
        let mut h = hub(&["AAPL"]);
        let out = h.on_event(quote("AAPL", PriceLabel::Live), T0 + 100);
        assert!(matches!(out[..], [Out::Event(HubEvent::Quote(_))]));
        let out = h.on_event(bar("AAPL", 0, 5, PriceLabel::Live), T0 + 200);
        assert!(
            matches!(out[..], [Out::Write(Write::Bar5s(_))]),
            "5-second bars are stored, not sent"
        );
        let out = h.on_event(bar("AAPL", 0, 60, PriceLabel::Live), T0 + 300);
        assert!(matches!(
            out[..],
            [Out::Write(Write::Bar1m(_)), Out::Event(HubEvent::Bar(_))]
        ));
        assert_eq!(health(&h.on_clock(T0 + 1_000, true)), Status::Healthy);
        // Late events of an instrument no longer subscribed are dropped.
        assert!(h.unsubscribe(&sym("AAPL")));
        assert!(
            h.on_event(quote("AAPL", PriceLabel::Live), T0 + 2_000)
                .is_empty()
        );
        assert_eq!(
            health(&h.on_clock(T0 + 3_000, true)),
            Status::Down("no instruments subscribed".into())
        );
    }

    #[test]
    fn ten_quiet_seconds_in_regular_hours_make_one_stock_stale_and_only_degrade_the_feed() {
        let mut h = hub(&["AAPL", "MSFT"]);
        h.on_event(quote("AAPL", PriceLabel::Live), T0);
        h.on_event(quote("MSFT", PriceLabel::Live), T0);
        // MSFT keeps quoting; AAPL goes quiet.
        let mut stale = Vec::new();
        for s in 1..=10 {
            h.on_event(quote("MSFT", PriceLabel::Live), T0 + s * 1_000);
            stale.extend(events(&h.on_clock(T0 + s * 1_000, true)));
        }
        assert_eq!(
            stale,
            [HubEvent::Stale(sym("AAPL"))],
            "at 10 seconds exactly, once"
        );
        assert!(h.blocked(&sym("AAPL")));
        assert!(!h.blocked(&sym("MSFT")));
        assert!(
            matches!(health(&h.on_clock(T0 + 11_000, true)), Status::Degraded(m) if m.contains("AAPL"))
        );
        // 9.999 seconds is not enough.
        let mut h = hub(&["AAPL"]);
        h.on_event(quote("AAPL", PriceLabel::Live), T0);
        assert!(events(&h.on_clock(T0 + 9_999, true)).is_empty());
        // Outside regular hours quiet is normal.
        assert!(events(&h.on_clock(T0 + 600_000, false)).is_empty());
        // A stock that never sent anything is stale 10 seconds after it was subscribed.
        let mut h = hub(&["AAPL"]);
        assert_eq!(
            events(&h.on_clock(T0 + 10_000, true)),
            [HubEvent::Stale(sym("AAPL"))]
        );
    }

    #[test]
    fn a_blocked_stock_marks_itself_stale_after_each_bar_until_its_gap_is_backfilled() {
        let mut h = hub(&["AAPL"]);
        let out = h.on_event(gap("AAPL", 0, 3), T0);
        let key = match &out[..] {
            [
                Out::Write(Write::Gap { key, .. }),
                Out::Backfill(Backfill {
                    key: k2, from, to, ..
                }),
                Out::Event(HubEvent::Stale(_)),
            ] => {
                assert_eq!(key, k2);
                assert_eq!((*from, *to), (t0(), t0() + Duration::minutes(3)));
                *key
            }
            other => panic!("{other:?}"),
        };
        assert_eq!(h.open_gaps(), 1);
        // Fresh bars arrive before the backfill lands: each is followed by Stale, so the engine can't count it.
        for m in 3..6 {
            let out = h.on_event(bar("AAPL", m, 60, PriceLabel::Live), T0 + m * 60_000);
            assert_eq!(
                events(&out),
                [
                    HubEvent::Bar(match bar("AAPL", m, 60, PriceLabel::Live) {
                        MarketEvent::Bar(b) => b,
                        _ => unreachable!(),
                    }),
                    HubEvent::Stale(sym("AAPL"))
                ]
            );
        }
        // A failed backfill is tried again a minute later, not sooner.
        h.backfilled(key, false, T0 + 400_000);
        assert!(
            !h.on_clock(T0 + 459_999, true)
                .iter()
                .any(|o| matches!(o, Out::Backfill(_)))
        );
        let retry = h.on_clock(T0 + 460_000, true);
        assert!(
            retry
                .iter()
                .any(|o| matches!(o, Out::Backfill(b) if b.key == key))
        );
        assert!(
            !h.on_clock(T0 + 461_000, true)
                .iter()
                .any(|o| matches!(o, Out::Backfill(_))),
            "once"
        );
        // Backfilled: the next bar goes without a Stale.
        h.backfilled(key, true, T0 + 470_000);
        assert_eq!(h.open_gaps(), 0);
        h.on_event(quote("AAPL", PriceLabel::Live), T0 + 470_000);
        let out = h.on_event(bar("AAPL", 7, 60, PriceLabel::Live), T0 + 480_000);
        assert!(matches!(events(&out)[..], [HubEvent::Bar(_)]));
        assert!(!h.blocked(&sym("AAPL")));
    }

    #[test]
    fn delayed_prices_keep_a_stock_blocked_and_are_never_stored_as_live() {
        let mut h = hub(&["AAPL"]);
        h.on_event(quote("AAPL", PriceLabel::Delayed), T0);
        assert!(h.blocked(&sym("AAPL")));
        let out = h.on_event(bar("AAPL", 0, 5, PriceLabel::Delayed), T0);
        assert!(
            matches!(&out[..], [Out::Write(Write::Bar5s(b))] if b.label == PriceLabel::Delayed)
        );
        let out = h.on_event(bar("AAPL", 0, 60, PriceLabel::Delayed), T0);
        assert!(matches!(
            events(&out)[..],
            [HubEvent::Bar(_), HubEvent::Stale(_)]
        ));
        // Live again.
        h.on_event(quote("AAPL", PriceLabel::Live), T0 + 1);
        assert!(!h.blocked(&sym("AAPL")));
        // History never goes to md.Bar5s.
        let out = h.on_event(bar("AAPL", 0, 5, PriceLabel::Historical), T0 + 2);
        assert!(out.is_empty());
    }

    #[test]
    fn on_allowed_delayed_prices_a_gap_is_backfilled_but_does_not_block_the_stock() {
        // What Ravni's PC saw: a minute after subscribing every stock had its first gap, IBKR had no history yet for
        // a minute that recent, and all 45 stayed blocked.
        let key = |out: &[Out]| {
            out.iter()
                .find_map(|o| match o {
                    Out::Backfill(b) => Some(b.key),
                    _ => None,
                })
                .unwrap()
        };
        let mut h = Hub::new(Settings {
            allow_delayed: true,
            ..Settings::default()
        });
        h.subscribe(&sym("AAPL"), T0).unwrap();
        h.on_event(quote("AAPL", PriceLabel::Delayed), T0);
        let k = key(&h.on_event(gap("AAPL", 0, 1), T0 + 1_000));
        assert!(!h.blocked(&sym("AAPL")));
        let s = health(&h.on_clock(T0 + 2_000, true));
        assert!(
            matches!(&s, Status::Degraded(m) if !m.contains("waiting for a backfill")),
            "{s:?}"
        );
        // The backfill fails, and is tried again until it works.
        h.backfilled(k, false, T0 + 2_000);
        assert_eq!(h.open_gaps(), 1);
        let out = h.on_clock(T0 + 2_000 + BACKFILL_RETRY_MS, true);
        assert_eq!(key(&out), k);
        h.backfilled(k, true, T0 + 3_000 + BACKFILL_RETRY_MS);
        assert_eq!(h.open_gaps(), 0);

        // Back on live prices, a gap blocks as ever; and so does one on delayed prices nobody allowed.
        h.on_event(quote("AAPL", PriceLabel::Live), T0 + 70_000);
        h.on_event(gap("AAPL", 1, 2), T0 + 71_000);
        assert!(h.blocked(&sym("AAPL")));
        let mut h = hub(&["AAPL"]);
        h.on_event(quote("AAPL", PriceLabel::Live), T0);
        h.on_event(gap("AAPL", 0, 1), T0 + 1_000);
        h.on_event(quote("AAPL", PriceLabel::Delayed), T0 + 2_000);
        h.on_event(quote("AAPL", PriceLabel::Live), T0 + 3_000);
        assert!(h.blocked(&sym("AAPL")));
    }

    #[test]
    fn delayed_prices_count_only_when_the_settings_allow_them_and_never_read_healthy() {
        // Off, as shipped: a delayed price blocks the stock.
        let mut h = hub(&["AAPL"]);
        h.on_event(quote("AAPL", PriceLabel::Delayed), T0);
        assert!(h.blocked(&sym("AAPL")));
        // On, for Virtual: it counts as a price, and the check says so every time.
        let mut h = Hub::new(Settings {
            allow_delayed: true,
            ..Settings::default()
        });
        for s in ["AAPL", "USD.CAD"] {
            h.subscribe(&sym(s), T0).unwrap();
        }
        h.on_event(quote("USD.CAD", PriceLabel::Live), T0);
        h.on_event(quote("AAPL", PriceLabel::Delayed), T0);
        assert!(!h.blocked(&sym("AAPL")));
        let s = health(&h.on_clock(T0 + 1_000, true));
        assert!(
            matches!(&s, Status::Degraded(m) if m.starts_with("1 of 2 instruments on DELAYED prices")),
            "{s:?}"
        );
        // A delayed bar is kept, labelled, and passed on with no stale mark after it.
        let out = h.on_event(bar("AAPL", 0, 60, PriceLabel::Delayed), T0 + 2_000);
        assert!(matches!(&out[0], Out::Write(Write::Bar1m(b)) if b.label == PriceLabel::Delayed));
        assert!(matches!(events(&out)[..], [HubEvent::Bar(_)]));
        // Quiet for 10 s, it is stale like any other, and after the outage a delayed bar is the feed back.
        h.on_event(quote("USD.CAD", PriceLabel::Live), T0 + 2_000);
        assert!(matches!(
            health(&h.on_clock(T0 + 20_000, true)),
            Status::Down(_)
        ));
        h.on_event(quote("USD.CAD", PriceLabel::Live), T0 + 21_000);
        h.on_event(quote("AAPL", PriceLabel::Delayed), T0 + 21_000);
        assert!(matches!(
            health(&h.on_clock(T0 + 21_500, true)),
            Status::Down(m) if m.contains("waiting for 1 instruments' first bar")
        ));
        h.on_event(bar("AAPL", 1, 60, PriceLabel::Delayed), T0 + 22_000);
        assert!(matches!(
            health(&h.on_clock(T0 + 22_500, true)),
            Status::Degraded(m) if m.contains("on DELAYED prices")
        ));
        // Live prices again: Healthy.
        h.on_event(quote("AAPL", PriceLabel::Live), T0 + 23_000);
        assert_eq!(health(&h.on_clock(T0 + 23_500, true)), Status::Healthy);
    }

    #[test]
    fn after_an_outage_the_currency_pair_is_back_on_a_live_quote() {
        // What Ravni's PC saw: only USD.CAD subscribed, a quiet 10 s made it stale, and the feed stayed Down
        // "waiting for 1 instruments' first bar", which a pair never sends.
        let mut h = hub(&["USD.CAD"]);
        h.on_event(quote("USD.CAD", PriceLabel::Live), T0);
        assert_eq!(health(&h.on_clock(T0 + 1_000, true)), Status::Healthy);
        assert!(matches!(
            health(&h.on_clock(T0 + 20_000, true)),
            Status::Down(m) if m.contains("every instrument is stale")
        ));
        // A delayed quote isn't back.
        h.on_event(quote("USD.CAD", PriceLabel::Delayed), T0 + 21_000);
        assert!(matches!(
            health(&h.on_clock(T0 + 21_500, true)),
            Status::Down(_)
        ));
        h.on_event(quote("USD.CAD", PriceLabel::Live), T0 + 22_000);
        assert_eq!(health(&h.on_clock(T0 + 22_500, true)), Status::Healthy);
        // With stocks too, the pair doesn't hold them up, and they still wait for their bar.
        let mut h = hub(&["AAPL", "USD.CAD"]);
        for s in ["AAPL", "USD.CAD"] {
            h.on_event(quote(s, PriceLabel::Live), T0);
        }
        assert!(matches!(
            health(&h.on_clock(T0 + 20_000, true)),
            Status::Down(_)
        ));
        for s in ["AAPL", "USD.CAD"] {
            h.on_event(quote(s, PriceLabel::Live), T0 + 21_000);
        }
        let s = health(&h.on_clock(T0 + 21_500, true));
        assert!(
            matches!(&s, Status::Down(m) if m.contains("waiting for 1 instruments' first bar")),
            "{s:?}"
        );
        h.on_event(quote("USD.CAD", PriceLabel::Live), T0 + 120_000);
        h.on_event(bar("AAPL", 1, 60, PriceLabel::Live), T0 + 120_000);
        assert_eq!(health(&h.on_clock(T0 + 120_500, true)), Status::Healthy);
    }

    #[test]
    fn one_followed_aside_never_holds_the_feed_and_says_itself_when_it_is_stale() {
        let mut h = hub(&["AAPL", "SPY"]);
        h.set_aside(BTreeSet::from([sym("SPY")]));
        h.on_event(quote("AAPL", PriceLabel::Live), T0 + 9_000);
        // No price of SPY's ever comes, for want of a subscription: the engine hears it, the feed is well.
        let out = h.on_clock(T0 + 10_000, true);
        assert!(out.contains(&Out::Event(HubEvent::Stale(sym("SPY")))));
        assert_eq!(health(&out), Status::Healthy);
        // Its prices alone aren't a feed: AAPL's outage is one all the same.
        h.on_event(quote("SPY", PriceLabel::Live), T0 + 20_000);
        assert!(matches!(
            health(&h.on_clock(T0 + 20_000, true)),
            Status::Down(m) if m.contains("every instrument is stale")
        ));
        // AAPL is back with its bar; SPY is stale, on delayed prices nobody allowed, and with a gap that is never
        // filled.
        h.on_event(quote("SPY", PriceLabel::Delayed), T0 + 21_000);
        h.on_event(gap("SPY", 0, 2), T0 + 21_000);
        h.on_event(quote("AAPL", PriceLabel::Live), T0 + 119_000);
        h.on_event(bar("AAPL", 1, 60, PriceLabel::Live), T0 + 120_000);
        assert_eq!(health(&h.on_clock(T0 + 120_500, true)), Status::Healthy);
        // Once it is a stock you trade it counts like any other.
        h.set_aside(BTreeSet::new());
        assert!(matches!(
            health(&h.on_clock(T0 + 121_000, true)),
            Status::Degraded(m) if m.contains("1 of 2 instruments stale or waiting for a backfill: SPY")
        ));
        // Nothing but one aside is no feed at all.
        let mut h = hub(&["SPY"]);
        h.set_aside(BTreeSet::from([sym("SPY")]));
        h.on_event(quote("SPY", PriceLabel::Live), T0);
        assert_eq!(
            health(&h.on_clock(T0 + 500, true)),
            Status::Down("no instruments subscribed".into())
        );
    }

    #[test]
    fn after_an_outage_only_a_live_bar_counts_as_back() {
        let mut h = hub(&["AAPL"]);
        h.on_event(quote("AAPL", PriceLabel::Live), T0);
        h.on_event(
            MarketEvent::Stale {
                symbol: sym("AAPL"),
                since: t0(),
            },
            T0 + 1_000,
        );
        assert!(matches!(
            health(&h.on_clock(T0 + 2_000, true)),
            Status::Down(_)
        ));
        h.on_event(quote("AAPL", PriceLabel::Live), T0 + 3_000);
        h.on_event(quote("AAPL", PriceLabel::Live), T0 + 119_000);
        h.on_event(bar("AAPL", 1, 60, PriceLabel::Delayed), T0 + 120_000);
        let s = health(&h.on_clock(T0 + 120_500, true));
        assert!(
            matches!(&s, Status::Down(m) if m.contains("waiting for 1 instruments' first bar")),
            "a delayed bar isn't the feed back: {s:?}"
        );
        h.on_event(bar("AAPL", 2, 60, PriceLabel::Live), T0 + 180_000);
        assert_eq!(health(&h.on_clock(T0 + 180_500, true)), Status::Healthy);
    }

    #[test]
    fn a_whole_feed_outage_is_down_until_prices_bars_and_backfills_are_all_back() {
        let mut h = hub(&["AAPL", "MSFT"]);
        for s in ["AAPL", "MSFT"] {
            h.on_event(quote(s, PriceLabel::Live), T0);
        }
        assert_eq!(health(&h.on_clock(T0 + 1_000, true)), Status::Healthy);
        // 1100: the feed reports both stale.
        for s in ["AAPL", "MSFT"] {
            h.on_event(
                MarketEvent::Stale {
                    symbol: sym(s),
                    since: t0(),
                },
                T0 + 2_000,
            );
        }
        let down = health(&h.on_clock(T0 + 3_000, true));
        assert!(
            matches!(&down, Status::Down(m) if m.contains("every instrument is stale")),
            "{down:?}"
        );
        // Quotes again: still Down until each has a live bar and the outage's gaps are backfilled.
        for s in ["AAPL", "MSFT"] {
            h.on_event(quote(s, PriceLabel::Live), T0 + 60_000);
        }
        assert!(
            matches!(health(&h.on_clock(T0 + 61_000, true)), Status::Down(m) if m.contains("prices are back"))
        );
        let mut keys = Vec::new();
        for s in ["AAPL", "MSFT"] {
            for o in h.on_event(gap(s, 0, 2), T0 + 120_000) {
                if let Out::Backfill(b) = o {
                    keys.push(b.key);
                }
            }
            h.on_event(bar(s, 2, 60, PriceLabel::Live), T0 + 180_000);
        }
        assert!(
            matches!(health(&h.on_clock(T0 + 181_000, true)), Status::Down(m) if m.contains("2 gaps"))
        );
        h.backfilled(keys[0], true, T0 + 182_000);
        assert!(
            matches!(health(&h.on_clock(T0 + 183_000, true)), Status::Down(m) if m.contains("1 gaps"))
        );
        h.backfilled(keys[1], true, T0 + 184_000);
        assert_eq!(health(&h.on_clock(T0 + 185_000, true)), Status::Healthy);
    }

    #[test]
    fn after_an_outage_on_allowed_delayed_prices_the_gaps_do_not_hold_the_feed() {
        // What Ravni's PC saw on 3 Dec: prices back on delayed data, every stock with its first bar, and the feed
        // held Down for "6 gaps to be backfilled", which IBKR's delayed history can't give for about 15 minutes.
        let mut h = Hub::new(Settings {
            allow_delayed: true,
            ..Settings::default()
        });
        for s in ["AAPL", "MSFT"] {
            h.subscribe(&sym(s), T0).unwrap();
            h.on_event(quote(s, PriceLabel::Delayed), T0);
        }
        for s in ["AAPL", "MSFT"] {
            h.on_event(
                MarketEvent::Stale {
                    symbol: sym(s),
                    since: t0(),
                },
                T0 + 2_000,
            );
        }
        assert!(matches!(
            health(&h.on_clock(T0 + 3_000, true)),
            Status::Down(_)
        ));
        let mut keys = Vec::new();
        for s in ["AAPL", "MSFT"] {
            h.on_event(quote(s, PriceLabel::Delayed), T0 + 60_000);
            for o in h.on_event(gap(s, 0, 2), T0 + 120_000) {
                if let Out::Backfill(b) = o {
                    keys.push(b.key);
                }
            }
            h.on_event(bar(s, 2, 60, PriceLabel::Delayed), T0 + 180_000);
        }
        assert_eq!(keys.len(), 2);
        // Bars are back and both gaps still wait: the feed is up, on delayed prices, and nothing is blocked.
        let s = health(&h.on_clock(T0 + 181_000, true));
        assert!(
            matches!(&s, Status::Degraded(m) if m.contains("DELAYED") && !m.contains("waiting for a backfill")),
            "{s:?}"
        );
        assert!(!h.blocked(&sym("AAPL")));
        // The backfills are still tried until they work.
        assert_eq!(h.open_gaps(), 2);
        for k in keys {
            h.backfilled(k, true, T0 + 1_000_000);
        }
        assert_eq!(h.open_gaps(), 0);
    }

    #[test]
    fn after_an_outage_a_stock_still_stale_on_its_own_does_not_hold_the_feed() {
        let mut h = hub(&["AAPL", "HALT"]);
        for s in ["AAPL", "HALT"] {
            h.on_event(
                MarketEvent::Stale {
                    symbol: sym(s),
                    since: t0(),
                },
                T0,
            );
        }
        assert!(matches!(
            health(&h.on_clock(T0 + 1_000, true)),
            Status::Down(_)
        ));
        h.on_event(quote("AAPL", PriceLabel::Live), T0 + 2_000);
        h.on_event(bar("AAPL", 1, 60, PriceLabel::Live), T0 + 60_000);
        let s = health(&h.on_clock(T0 + 61_000, true));
        assert!(
            matches!(&s, Status::Degraded(m) if m.contains("HALT")),
            "{s:?}"
        );
    }

    #[test]
    fn a_second_outage_while_catching_up_is_an_outage_again() {
        let mut h = hub(&["AAPL"]);
        let stale = |h: &mut Hub, at| {
            h.on_event(
                MarketEvent::Stale {
                    symbol: sym("AAPL"),
                    since: t0(),
                },
                at,
            )
        };
        stale(&mut h, T0);
        h.on_clock(T0 + 1_000, true);
        h.on_event(quote("AAPL", PriceLabel::Live), T0 + 2_000);
        assert!(
            matches!(health(&h.on_clock(T0 + 3_000, true)), Status::Down(m) if m.contains("prices are back"))
        );
        stale(&mut h, T0 + 4_000);
        assert!(
            matches!(health(&h.on_clock(T0 + 5_000, true)), Status::Down(m) if m.contains("every instrument"))
        );
    }
}
