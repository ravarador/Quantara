//! One instrument's market data, from ibapi's ticks to our events (Doc 8, 8.4). Pure: every input carries its time,
//! so the same ticks always give the same events.
//!
//! * **Quotes.** Bid, ask, their sizes and the last price fold into a [`domain::Quote`], sent whenever one of them
//!   changes and both sides are known. IBKR sends -1 (or 0) for a side it doesn't have; that side is unknown until a
//!   real price comes.
//! * **Bars.** Each RT Trade Volume tick (generic tick 375) is parsed ([`crate::ticks`]) and goes to the 5-second
//!   builder; every complete 5-second bar goes to the 1-minute builder ([`crate::bars`]). Only complete bars are
//!   sent. A run of incomplete minutes is sent as one [`MarketEvent::Gap`] once the next complete minute closes it,
//!   so the hub stores it and backfills it from IBKR's history.
//! * **Labels.** Prices are `Live` until IBKR says otherwise: a market data type other than real-time, a delayed tick
//!   type, or 10167 makes them `Delayed`, and the instrument is reported stale, so its entries stop.
//! * **Losses.** A lost link, a reconnect or a farm going down ([`SymbolStream::on_lost`]) marks the bars being built
//!   incomplete and reports the instrument stale at once, without waiting for the staleness window.
//!
//! A currency pair (USD.CAD) has quotes only: IDEALPRO reports no trades, so it builds no bars.

use crate::bars::{self, BarBuilder, MinuteBuilder};
use crate::ticks;
use chrono::{DateTime, TimeZone, Utc};
use domain::{Bar, GapReason, MarketEvent, PriceLabel, Quote, Symbol};
use ibapi::contracts::tick_types::TickType;
use ibapi::market_data::MarketDataType;
use ibapi::market_data::realtime::TickTypes;
use rust_decimal::Decimal;
use std::str::FromStr;

/// What kind of instrument: a stock builds bars from its trades; a currency pair has quotes only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Stock,
    Fx,
}

impl Kind {
    /// `USD.CAD` is the one currency pair the plan uses (Doc 8, 8.10); everything else is a US stock.
    pub fn of(symbol: &Symbol) -> Kind {
        if symbol.as_str() == FX_PAIR {
            Kind::Fx
        } else {
            Kind::Stock
        }
    }
}

/// The currency pair whose quotes convert CAD to USD (Doc 8, 8.10).
pub const FX_PAIR: &str = "USD.CAD";

/// The generic tick every stock asks for: RT Trade Volume (Doc 8, 8.4).
pub const RT_TRADE_VOLUME: &str = "375";

/// Counts, for the logs and the Paper test plan's checks (8.14 #2).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct StreamStats {
    pub ticks: u64,
    pub trade_ticks: u64,
    /// Trade ticks the parser refused; each is logged with its text.
    pub bad_trade_ticks: u64,
    pub quotes: u64,
    pub bars_5s: u64,
    pub bars_1m: u64,
    pub gaps: u64,
}

/// A run of incomplete minutes not yet closed by a complete one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OpenGap {
    from_ms: i64,
    reason: GapReason,
}

/// One instrument's feed state.
#[derive(Debug)]
pub struct SymbolStream {
    symbol: Symbol,
    kind: Kind,
    label: PriceLabel,
    bid: Option<Decimal>,
    ask: Option<Decimal>,
    bid_size: Option<Decimal>,
    ask_size: Option<Decimal>,
    last: Option<Decimal>,
    bars: BarBuilder,
    minutes: MinuteBuilder,
    gap: Option<OpenGap>,
    /// Why the next incomplete minute is incomplete.
    cause: GapReason,
    /// The last refused trade tick, for the log.
    pub last_bad_tick: Option<(String, ticks::TickError)>,
    pub stats: StreamStats,
    /// Delayed prices are taken as prices, labelled delayed (`[virtual] delayed_prices`): a stock's bars then come
    /// from its last-price and day-volume ticks, since delayed data has no RT Trade Volume.
    accept_delayed: bool,
    /// The day's volume as the last volume tick gave it, when delayed prices are accepted.
    day_volume: Option<Decimal>,
}

impl SymbolStream {
    pub fn new(symbol: Symbol) -> Self {
        let kind = Kind::of(&symbol);
        SymbolStream {
            symbol,
            kind,
            label: PriceLabel::Live,
            bid: None,
            ask: None,
            bid_size: None,
            ask_size: None,
            last: None,
            bars: BarBuilder::new(),
            minutes: MinuteBuilder::new(),
            gap: None,
            cause: GapReason::Subscribed,
            last_bad_tick: None,
            stats: StreamStats::default(),
            accept_delayed: false,
            day_volume: None,
        }
    }

    /// The same stream taking delayed prices as prices, labelled delayed: for the Virtual account alone, when the
    /// IBKR account has no live US stock data. A delayed price is then no reason to call the stock stale.
    pub fn accepting_delayed(mut self) -> Self {
        self.accept_delayed = true;
        self
    }

    pub fn symbol(&self) -> &Symbol {
        &self.symbol
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    pub fn label(&self) -> PriceLabel {
        self.label
    }

    /// One tick from ibapi, received at `now_ms` (the PC's clock, Unix milliseconds).
    pub fn on_tick(&mut self, tick: &TickTypes, now_ms: i64) -> Vec<MarketEvent> {
        self.stats.ticks += 1;
        let mut out = Vec::new();
        match tick {
            TickTypes::Price(p) => {
                self.price(p.tick_type, p.price, now_ms, &mut out);
                self.quote(now_ms, &mut out);
                self.last_tick(p.tick_type, now_ms, &mut out);
            }
            TickTypes::PriceSize(p) => {
                self.price(p.price_tick_type, p.price, now_ms, &mut out);
                self.size(p.size_tick_type, p.size);
                self.quote(now_ms, &mut out);
                self.last_tick(p.price_tick_type, now_ms, &mut out);
            }
            TickTypes::Size(s) => {
                self.size(s.tick_type, s.size);
                self.quote(now_ms, &mut out);
                self.volume_tick(s.tick_type, s.size, now_ms, &mut out);
            }
            // With delayed prices accepted the bars come from the last-price and volume ticks alone, so a trade
            // tick, were one to come, isn't counted twice.
            TickTypes::String(s)
                if s.tick_type == TickType::RtTrdVolume && !self.accept_delayed =>
            {
                self.trade(&s.value, now_ms, &mut out);
            }
            TickTypes::MarketDataType(t) => {
                self.set_label(
                    if *t == MarketDataType::Realtime {
                        PriceLabel::Live
                    } else {
                        PriceLabel::Delayed
                    },
                    now_ms,
                    &mut out,
                );
            }
            _ => {}
        }
        out
    }

    /// The clock moved on: publishes the bars that ended at least a second ago, flat ones for quiet periods.
    pub fn on_clock(&mut self, now_ms: i64) -> Vec<MarketEvent> {
        let mut out = Vec::new();
        if self.kind == Kind::Stock {
            let done = self.bars.on_clock(now_ms);
            self.publish(done, &mut out);
        }
        out
    }

    /// Data was lost for this instrument: the bars being built are incomplete, and it is stale from `now_ms` until
    /// fresh prices come.
    pub fn on_lost(&mut self, reason: GapReason, now_ms: i64) -> Vec<MarketEvent> {
        self.bars.on_gap();
        self.cause = reason;
        // The quote IBKR had may be gone: wait for fresh sides before sending another.
        self.bid = None;
        self.ask = None;
        vec![MarketEvent::Stale {
            symbol: self.symbol.clone(),
            since: at(now_ms),
        }]
    }

    /// IBKR said this instrument's live prices aren't available (10167 delayed, 354 not subscribed, 10197 competing
    /// session): delayed from now on, and stale.
    pub fn on_no_live_data(&mut self, now_ms: i64) -> Vec<MarketEvent> {
        self.label = PriceLabel::Delayed;
        self.on_lost(GapReason::NoLiveData, now_ms)
    }

    fn set_label(&mut self, label: PriceLabel, now_ms: i64, out: &mut Vec<MarketEvent>) {
        if label == self.label {
            return;
        }
        self.label = label;
        if label != PriceLabel::Live && !self.accept_delayed {
            out.extend(self.on_lost(GapReason::NoLiveData, now_ms));
        }
    }

    fn price(&mut self, t: TickType, price: f64, now_ms: i64, out: &mut Vec<MarketEvent>) {
        let delayed = matches!(
            t,
            TickType::DelayedBid | TickType::DelayedAsk | TickType::DelayedLast
        );
        if delayed {
            self.set_label(PriceLabel::Delayed, now_ms, out);
        }
        let p = positive(price);
        match t {
            TickType::Bid | TickType::DelayedBid => self.bid = p,
            TickType::Ask | TickType::DelayedAsk => self.ask = p,
            TickType::Last | TickType::DelayedLast if p.is_some() => self.last = p,
            _ => {}
        }
    }

    fn size(&mut self, t: TickType, size: f64) {
        let s = decimal(size).filter(|s| !s.is_sign_negative());
        match t {
            TickType::BidSize | TickType::DelayedBidSize => self.bid_size = s,
            TickType::AskSize | TickType::DelayedAskSize => self.ask_size = s,
            _ => {}
        }
    }

    fn quote(&mut self, now_ms: i64, out: &mut Vec<MarketEvent>) {
        let (Some(bid), Some(ask)) = (self.bid, self.ask) else {
            return;
        };
        self.stats.quotes += 1;
        out.push(MarketEvent::Quote(Quote {
            symbol: self.symbol.clone(),
            bid,
            ask,
            bid_size: self.bid_size.unwrap_or(Decimal::ZERO),
            ask_size: self.ask_size.unwrap_or(Decimal::ZERO),
            last: self.last,
            at: at(now_ms),
            label: self.label,
        }));
    }

    fn trade(&mut self, text: &str, now_ms: i64, out: &mut Vec<MarketEvent>) {
        if self.kind != Kind::Stock {
            return;
        }
        self.stats.trade_ticks += 1;
        let t = match ticks::parse_rt_volume(text) {
            Ok(t) => t,
            Err(e) => {
                self.stats.bad_trade_ticks += 1;
                self.last_bad_tick = Some((text.to_string(), e));
                return;
            }
        };
        if let Some(p) = t.price {
            self.last = Some(p);
        }
        self.take(&t, now_ms, out);
    }

    /// A last-price tick while delayed prices are accepted: the price of a trade at the day's volume so far.
    fn last_tick(&mut self, t: TickType, now_ms: i64, out: &mut Vec<MarketEvent>) {
        if !self.accept_delayed
            || self.kind != Kind::Stock
            || !matches!(t, TickType::Last | TickType::DelayedLast)
        {
            return;
        }
        // Before the first volume tick the day's volume is unknown, and a bar can't start without it.
        let (Some(price), Some(total)) = (self.last, self.day_volume) else {
            return;
        };
        self.synthetic_trade(Some(price), total, now_ms, out);
    }

    /// A day-volume tick while delayed prices are accepted: the shares traded since the last one.
    fn volume_tick(&mut self, t: TickType, size: f64, now_ms: i64, out: &mut Vec<MarketEvent>) {
        if !self.accept_delayed
            || self.kind != Kind::Stock
            || !matches!(t, TickType::Volume | TickType::DelayedVolume)
        {
            return;
        }
        let Some(total) = decimal(size).filter(|v| !v.is_sign_negative()) else {
            return;
        };
        self.day_volume = Some(total);
        self.synthetic_trade(None, total, now_ms, out);
    }

    /// A trade made from IBKR's last-price and day-volume ticks, timed by this PC's clock: delayed data carries
    /// no trade times, so a delayed bar is the market of about 15 minutes before its own start.
    fn synthetic_trade(
        &mut self,
        price: Option<Decimal>,
        total_volume: Decimal,
        now_ms: i64,
        out: &mut Vec<MarketEvent>,
    ) {
        self.stats.trade_ticks += 1;
        let t = ticks::Trade {
            price,
            size: Decimal::ZERO,
            time_ms: now_ms,
            total_volume,
            vwap: None,
            single_market_maker: false,
        };
        self.take(&t, now_ms, out);
    }

    fn take(&mut self, t: &ticks::Trade, now_ms: i64, out: &mut Vec<MarketEvent>) {
        let resets = self.bars.stats.volume_resets;
        let done = self.bars.on_trade(t);
        // The bars this tick closed came before it, so they are published before its own reset counts.
        self.publish(done, out);
        if self.bars.stats.volume_resets > resets {
            self.cause = GapReason::VolumeReset;
        }
        let done = self.bars.on_clock(now_ms);
        self.publish(done, out);
    }

    fn publish(&mut self, done: Vec<bars::Bar>, out: &mut Vec<MarketEvent>) {
        for b in done {
            if b.complete {
                self.stats.bars_5s += 1;
                out.push(MarketEvent::Bar(self.bar(&b, 5)));
            }
            for m in self.minutes.push(b) {
                self.minute(m, out);
            }
        }
    }

    fn minute(&mut self, m: bars::Bar, out: &mut Vec<MarketEvent>) {
        if m.complete {
            if let Some(g) = self.gap.take() {
                self.stats.gaps += 1;
                out.push(MarketEvent::Gap {
                    symbol: self.symbol.clone(),
                    from: at(g.from_ms),
                    to: at(m.start_ms),
                    reason: g.reason,
                });
                self.cause = GapReason::Incomplete;
            }
            self.stats.bars_1m += 1;
            out.push(MarketEvent::Bar(self.bar(&m, 60)));
        } else if self.gap.is_none() {
            self.gap = Some(OpenGap {
                from_ms: m.start_ms,
                reason: self.cause,
            });
        }
    }

    fn bar(&self, b: &bars::Bar, seconds: u32) -> Bar {
        Bar {
            symbol: self.symbol.clone(),
            start: at(b.start_ms),
            seconds,
            open: b.open,
            high: b.high,
            low: b.low,
            close: b.close,
            volume: b.volume,
            label: self.label,
        }
    }
}

/// Unix milliseconds as a UTC time; out of range only for times no clock gives.
pub fn at(ms: i64) -> DateTime<Utc> {
    Utc.timestamp_millis_opt(ms)
        .single()
        .unwrap_or(DateTime::<Utc>::UNIX_EPOCH)
}

/// ibapi's `f64` as the decimal it prints as: the shortest text that reads back as the same `f64`, so 189.12 stays
/// 189.12 and never becomes 189.1199999.
pub fn decimal(x: f64) -> Option<Decimal> {
    if !x.is_finite() {
        return None;
    }
    Decimal::from_str(&format!("{x}"))
        .ok()
        .or_else(|| Decimal::from_scientific(&format!("{x:e}")).ok())
}

/// A price IBKR sent, or `None` for its "no price" values (-1, 0).
fn positive(x: f64) -> Option<Decimal> {
    decimal(x).filter(|d| *d > Decimal::ZERO)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ibapi::market_data::realtime::{
        TickAttribute, TickPrice, TickPriceSize, TickSize, TickString,
    };

    const T0: i64 = 1_796_000_040_000; // a whole minute

    fn sym(s: &str) -> Symbol {
        Symbol::new(s).unwrap()
    }

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    fn price(t: TickType, p: f64) -> TickTypes {
        TickTypes::Price(TickPrice {
            tick_type: t,
            price: p,
            attributes: TickAttribute::default(),
        })
    }

    fn price_size(pt: TickType, p: f64, st: TickType, s: f64) -> TickTypes {
        TickTypes::PriceSize(TickPriceSize {
            price_tick_type: pt,
            price: p,
            attributes: TickAttribute::default(),
            size_tick_type: st,
            size: s,
        })
    }

    fn size(t: TickType, s: f64) -> TickTypes {
        TickTypes::Size(TickSize {
            tick_type: t,
            size: s,
        })
    }

    fn trade(price: &str, ms: i64, total: u64) -> TickTypes {
        TickTypes::String(TickString {
            tick_type: TickType::RtTrdVolume,
            value: format!("{price};100;{ms};{total};{price};false"),
        })
    }

    fn quotes(ev: &[MarketEvent]) -> Vec<&Quote> {
        ev.iter()
            .filter_map(|e| match e {
                MarketEvent::Quote(q) => Some(q),
                _ => None,
            })
            .collect()
    }

    fn bars(ev: &[MarketEvent], seconds: u32) -> Vec<&Bar> {
        ev.iter()
            .filter_map(|e| match e {
                MarketEvent::Bar(b) if b.seconds == seconds => Some(b),
                _ => None,
            })
            .collect()
    }

    fn gaps(ev: &[MarketEvent]) -> Vec<(DateTime<Utc>, DateTime<Utc>, GapReason)> {
        ev.iter()
            .filter_map(|e| match e {
                MarketEvent::Gap {
                    from, to, reason, ..
                } => Some((*from, *to, *reason)),
                _ => None,
            })
            .collect()
    }

    /// A trade every second for `minutes` minutes from `start_ms`, 100 shares each at the same price.
    fn steady(
        s: &mut SymbolStream,
        start_ms: i64,
        minutes: i64,
        total: &mut u64,
    ) -> Vec<MarketEvent> {
        let mut out = Vec::new();
        for i in 0..minutes * 60 {
            let ms = start_ms + i * 1_000;
            *total += 100;
            out.extend(s.on_tick(&trade("100.00", ms + 10, *total), ms + 20));
        }
        out
    }

    #[test]
    fn a_quote_needs_both_sides_and_follows_every_change() {
        let mut s = SymbolStream::new(sym("AAPL"));
        assert!(
            s.on_tick(&price(TickType::Bid, 189.12), T0).is_empty(),
            "no ask yet"
        );
        let ev = s.on_tick(
            &price_size(TickType::Ask, 189.14, TickType::AskSize, 300.0),
            T0 + 5,
        );
        let q = quotes(&ev);
        assert_eq!(q.len(), 1);
        assert_eq!(
            (q[0].bid, q[0].ask, q[0].ask_size),
            (d("189.12"), d("189.14"), d("300"))
        );
        assert_eq!(q[0].bid_size, Decimal::ZERO, "not reported yet");
        assert_eq!(q[0].at, at(T0 + 5));
        assert_eq!(q[0].label, PriceLabel::Live);
        let ev = s.on_tick(&size(TickType::BidSize, 200.0), T0 + 9);
        assert_eq!(quotes(&ev)[0].bid_size, d("200"));
        let ev = s.on_tick(&price(TickType::Last, 189.13), T0 + 10);
        assert_eq!(quotes(&ev)[0].last, Some(d("189.13")));
        // IBKR's "no bid": the quote stops until a real one comes.
        assert!(s.on_tick(&price(TickType::Bid, -1.0), T0 + 11).is_empty());
        assert!(s.on_tick(&price(TickType::Bid, 0.0), T0 + 12).is_empty());
        assert_eq!(
            quotes(&s.on_tick(&price(TickType::Bid, 189.11), T0 + 13)).len(),
            1
        );
        assert_eq!(s.stats.quotes, 4);
    }

    #[test]
    fn prices_keep_the_decimal_ibkr_printed() {
        for (x, text) in [
            (189.12, "189.12"),
            (0.1, "0.1"),
            (1.35215, "1.35215"),
            (100.0, "100"),
            (5e-7, "0.0000005"),
        ] {
            assert_eq!(decimal(x), Some(d(text)), "{x}");
        }
        assert_eq!(decimal(f64::NAN), None);
        assert_eq!(decimal(f64::INFINITY), None);
        assert_eq!(positive(-1.0), None);
        assert_eq!(positive(0.0), None);
    }

    #[test]
    fn steady_trades_give_complete_bars_and_no_gap_after_the_first_minute() {
        let mut s = SymbolStream::new(sym("AAPL"));
        let mut total = 1_000;
        // Starts mid-minute: the first minute is incomplete and becomes the subscription's gap.
        let start = T0 + 30_000;
        let ev = steady(&mut s, start, 3, &mut total);
        // Then quiet: flat, complete bars at the last price, until the clock closes T0 + 3 min.
        let ev: Vec<_> = ev.into_iter().chain(s.on_clock(T0 + 242_000)).collect();
        let minutes = bars(&ev, 60);
        assert_eq!(
            minutes.iter().map(|b| b.start).collect::<Vec<_>>(),
            [at(T0 + 60_000), at(T0 + 120_000), at(T0 + 180_000)]
        );
        assert_eq!(
            minutes.iter().map(|b| b.volume).collect::<Vec<_>>(),
            [d("6000"), d("6000"), d("3000")],
            "a tick of 100 shares a second; the last minute is half quiet"
        );
        for m in &minutes {
            assert!(m.is_consistent());
            assert_eq!(m.label, PriceLabel::Live);
        }
        assert_eq!(
            gaps(&ev),
            [(at(T0), at(T0 + 60_000), GapReason::Subscribed)],
            "the first, partial minute"
        );
        // The 5-second bars: the first one (no volume before the first tick) is incomplete and not sent.
        let fives = bars(&ev, 5);
        assert_eq!(fives.first().unwrap().start, at(start + 5_000));
        assert!(
            fives
                .windows(2)
                .all(|w| w[1].start == w[0].start + chrono::Duration::seconds(5))
        );
        assert_eq!(s.stats.gaps, 1);
        assert_eq!(s.stats.bad_trade_ticks, 0);
    }

    #[test]
    fn a_lost_link_makes_it_stale_at_once_and_its_minutes_become_one_gap() {
        let mut s = SymbolStream::new(sym("MSFT"));
        let mut total = 0;
        let mut ev = steady(&mut s, T0, 2, &mut total);
        ev.extend(s.on_clock(T0 + 121_500));
        assert_eq!(
            gaps(&ev),
            [(at(T0), at(T0 + 60_000), GapReason::Subscribed)]
        );
        let lost_at = T0 + 120_000 + 10_000;
        let ev = s.on_lost(GapReason::LinkLost, lost_at);
        assert_eq!(
            ev,
            [MarketEvent::Stale {
                symbol: sym("MSFT"),
                since: at(lost_at)
            }]
        );
        // Two minutes of nothing, then trades again from T0 + 4 min; the clock keeps running meanwhile.
        let mut ev = Vec::new();
        for ms in (lost_at..T0 + 240_000).step_by(1_000) {
            ev.extend(s.on_clock(ms));
        }
        assert!(
            bars(&ev, 60).is_empty(),
            "no complete minute while the link is down"
        );
        ev.extend(steady(&mut s, T0 + 240_000, 2, &mut total));
        ev.extend(s.on_clock(T0 + 362_000));
        let g = gaps(&ev);
        assert_eq!(
            g,
            [(at(T0 + 120_000), at(T0 + 300_000), GapReason::LinkLost)]
        );
        assert_eq!(
            bars(&ev, 60).first().map(|b| b.start),
            Some(at(T0 + 300_000)),
            "the first minute after the gap with all twelve bars complete"
        );
    }

    #[test]
    fn delayed_prices_are_labelled_and_reported_stale() {
        let mut s = SymbolStream::new(sym("AAPL"));
        let ev = s.on_tick(&TickTypes::MarketDataType(MarketDataType::Delayed), T0);
        assert!(matches!(ev[..], [MarketEvent::Stale { .. }]));
        assert_eq!(s.label(), PriceLabel::Delayed);
        s.on_tick(&price(TickType::DelayedBid, 10.0), T0 + 1);
        let ev = s.on_tick(&price(TickType::DelayedAsk, 10.02), T0 + 2);
        assert_eq!(quotes(&ev)[0].label, PriceLabel::Delayed);
        // Live again.
        assert!(
            s.on_tick(&TickTypes::MarketDataType(MarketDataType::Realtime), T0 + 3)
                .is_empty()
        );
        assert_eq!(s.label(), PriceLabel::Live);
        // A delayed tick type alone is enough.
        let ev = s.on_tick(&price(TickType::DelayedLast, 10.01), T0 + 4);
        assert!(matches!(ev[..], [MarketEvent::Stale { .. }]));
        assert_eq!(s.label(), PriceLabel::Delayed);
        // 10167 and its kind.
        let mut s = SymbolStream::new(sym("AAPL"));
        assert_eq!(s.on_no_live_data(T0).len(), 1);
        assert_eq!(s.label(), PriceLabel::Delayed);
    }

    #[test]
    fn with_delayed_prices_accepted_a_stock_s_bars_come_from_its_last_and_volume_ticks() {
        let mut s = SymbolStream::new(sym("AAPL")).accepting_delayed();
        // The delayed mark and the delayed ticks label the prices; nothing calls the stock stale.
        let ev = s.on_tick(&TickTypes::MarketDataType(MarketDataType::Delayed), T0);
        assert!(ev.is_empty(), "{ev:?}");
        s.on_tick(&price(TickType::DelayedBid, 10.0), T0);
        let ev = s.on_tick(&price(TickType::DelayedAsk, 10.02), T0);
        assert_eq!(quotes(&ev)[0].label, PriceLabel::Delayed);
        // A last price before the day's volume is known starts no bar.
        s.on_tick(&price(TickType::DelayedLast, 10.01), T0);
        assert_eq!(s.stats.trade_ticks, 0);
        // Two minutes: the day's volume grows by 100 a second, and the last price steps each second.
        let mut out = Vec::new();
        let mut total = 50_000.0;
        for i in 0..180 {
            let ms = T0 + i * 1_000;
            total += 100.0;
            out.extend(s.on_tick(&size(TickType::DelayedVolume, total), ms + 10));
            let p = if i % 2 == 0 { 10.01 } else { 10.03 };
            out.extend(s.on_tick(&price(TickType::DelayedLast, p), ms + 20));
        }
        let minutes = bars(&out, 60);
        assert!(!minutes.is_empty(), "a complete minute");
        let m = minutes[0];
        assert_eq!(m.label, PriceLabel::Delayed);
        assert_eq!(m.volume, d("6000"), "100 a second");
        assert_eq!((m.low, m.high), (d("10.01"), d("10.03")));
        assert!(bars(&out, 5).iter().all(|b| b.label == PriceLabel::Delayed));
        // A trade tick, were one to come, isn't counted on top.
        let before = s.stats.trade_ticks;
        assert!(
            s.on_tick(&trade("10.02", T0 + 181_000, 99), T0 + 181_000)
                .is_empty()
        );
        assert_eq!(s.stats.trade_ticks, before);
        // Live ticks later (a subscription added): the same bars, labelled live.
        let ev = s.on_tick(
            &TickTypes::MarketDataType(MarketDataType::Realtime),
            T0 + 182_000,
        );
        assert!(ev.is_empty());
        assert_eq!(s.label(), PriceLabel::Live);
        // The pair has quotes only, as ever.
        let mut fx = SymbolStream::new(sym("USD.CAD")).accepting_delayed();
        fx.on_tick(&size(TickType::Volume, 5.0), T0);
        fx.on_tick(&price(TickType::Last, 1.35), T0);
        assert_eq!(fx.stats.trade_ticks, 0);
    }

    #[test]
    fn without_it_a_delayed_price_still_makes_the_stock_stale_and_volume_ticks_make_no_bar() {
        let mut s = SymbolStream::new(sym("AAPL"));
        s.on_tick(&size(TickType::Volume, 5_000.0), T0);
        s.on_tick(&price(TickType::Last, 10.0), T0);
        assert_eq!(s.stats.trade_ticks, 0);
        let ev = s.on_tick(&price(TickType::DelayedLast, 10.01), T0 + 4);
        assert!(matches!(ev[..], [MarketEvent::Stale { .. }]));
    }

    #[test]
    fn bad_trade_ticks_are_counted_and_kept_for_the_log() {
        let mut s = SymbolStream::new(sym("AAPL"));
        let bad = TickTypes::String(TickString {
            tick_type: TickType::RtTrdVolume,
            value: "701.28;1;1348075471534;67854;701.46918464".into(),
        });
        assert!(s.on_tick(&bad, T0).is_empty());
        assert_eq!(s.stats.bad_trade_ticks, 1);
        assert_eq!(
            s.last_bad_tick.as_ref().unwrap().1,
            ticks::TickError::FieldCount(5)
        );
        // Other string ticks are not trades.
        let other = TickTypes::String(TickString {
            tick_type: TickType::LastTimestamp,
            value: "1796000040".into(),
        });
        assert!(s.on_tick(&other, T0).is_empty());
        assert_eq!(s.stats.trade_ticks, 1);
    }

    #[test]
    fn a_volume_reset_is_the_gaps_reason() {
        let mut s = SymbolStream::new(sym("AAPL"));
        let mut total = 10_000;
        let mut ev = steady(&mut s, T0, 2, &mut total);
        // The cumulative volume goes down mid-minute.
        ev.extend(s.on_tick(&trade("100.00", T0 + 120_500, 5), T0 + 120_600));
        total = 5;
        ev.extend(steady(&mut s, T0 + 121_000, 3, &mut total));
        let g = gaps(&ev);
        assert_eq!(g.len(), 2, "{g:?}");
        assert_eq!(
            g[1],
            (at(T0 + 120_000), at(T0 + 180_000), GapReason::VolumeReset)
        );
    }

    #[test]
    fn a_currency_pair_has_quotes_only() {
        let mut s = SymbolStream::new(sym("USD.CAD"));
        assert_eq!(s.kind(), Kind::Fx);
        s.on_tick(&price(TickType::Bid, 1.40215), T0);
        let ev = s.on_tick(&price(TickType::Ask, 1.4022), T0 + 1);
        assert_eq!(quotes(&ev)[0].ask, d("1.4022"));
        assert!(s.on_tick(&trade("1.4022", T0, 1), T0 + 2).is_empty());
        assert!(s.on_clock(T0 + 600_000).is_empty());
        assert_eq!(Kind::of(&sym("AAPL")), Kind::Stock);
    }
}
