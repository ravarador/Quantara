//! The market data half of the Paper test plan (Doc 8, 8.14, tests 1 to 4), which `examples/paper_md.rs` runs on
//! the PC against the paper Gateway. It lives here so the cloud can test every step against the stand-in Gateway.
//!
//! It only reads: it subscribes to prices and asks for history. Nothing here places, changes or cancels an order.
//!
//! * Test 1: both clients connect, the Gateway is version 219 or later, the account is a `DU...` one, and the
//!   settings check reports nothing ([`connected`]).
//! * Test 2: the 48 instruments (45 stocks, SPY, QQQ and USD.CAD) take 48 lines, and the trade ticks parse
//!   ([`universe`], [`record`], [`StreamStats`]).
//! * Test 3: our complete 1-minute bars against IBKR's 1-minute TRADES history: volume within 1%, open and close
//!   within a cent, for at least 99% of the minutes ([`against_history`], [`Summary`]). Each session's minutes go to
//!   a CSV file, and five sessions' files are summed ([`summary_of_csv`]).
//! * Test 4 (optional): IBKR's own 5-second bars next to ours for a few stocks ([`ibkr_5s_bars`], [`compare`]).

use crate::connect::{self, Hello};
use crate::env::IbkrEnv;
use crate::feed::contract_for;
use crate::stream::{FX_PAIR, Kind, StreamStats, at, decimal};
use chrono::{DateTime, Utc};
use domain::{Bar, GapReason, MarketEvent, PriceLabel, Symbol};
use futures_util::StreamExt;
use ibapi::Client;
use ibapi::market_data::TradingHours;
use ibapi::market_data::realtime::WhatToShow;
use ibapi::subscriptions::SubscriptionItem;
use ports::{FeedError, HistorySource, MarketDataFeed};
use rust_decimal::Decimal;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::future::Future;
use tokio::sync::mpsc;

/// The instruments every universe adds to its stocks (Doc 8, 8.4).
pub const ALWAYS: [&str; 3] = ["SPY", "QQQ", FX_PAIR];

/// The stocks of a full universe; with [`ALWAYS`], 48 lines.
pub const STOCKS: usize = 45;

/// Test 3's thresholds: volume within 1%, open and close within a cent, on at least 99% of the minutes.
pub const VOLUME_TOLERANCE: Decimal = Decimal::from_parts(1, 0, 0, false, 2);
pub const PRICE_TOLERANCE: Decimal = Decimal::from_parts(1, 0, 0, false, 2);
pub const PASS_PERCENT: u64 = 99;

/// The 48 instruments of test 2 from 45 stock symbols: each a US stock, none repeated, none of [`ALWAYS`].
pub fn universe(stocks: &[&str]) -> Result<Vec<Symbol>, String> {
    let mut out: Vec<Symbol> = Vec::with_capacity(STOCKS + ALWAYS.len());
    for s in stocks {
        let s = s.trim().to_uppercase();
        let sym = Symbol::new(&s).map_err(|e| format!("{s}: {e}"))?;
        if ALWAYS.contains(&s.as_str()) {
            return Err(format!("{s} is always added; list only the 45 stocks"));
        }
        if Kind::of(&sym) != Kind::Stock {
            return Err(format!("{s} is not a stock symbol"));
        }
        if out.contains(&sym) {
            return Err(format!("{s} is listed twice"));
        }
        out.push(sym);
    }
    if out.len() != STOCKS {
        return Err(format!(
            "{} stocks listed; test 2 takes {STOCKS}",
            out.len()
        ));
    }
    for s in ALWAYS {
        out.push(Symbol::new(s).expect("valid"));
    }
    Ok(out)
}

/// Test 1 for one client: what the Gateway said, and what is wrong with it. Passes when both lists are empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connected {
    pub client_id: i32,
    pub server_version: i32,
    pub accounts: Vec<String>,
    /// Why the adapter would refuse this connection.
    pub refused: Option<String>,
    /// The settings that differ from 8.3.
    pub problems: Vec<String>,
}

impl Connected {
    pub fn passed(&self) -> bool {
        self.refused.is_none() && self.problems.is_empty()
    }
}

/// Test 1's checks, as the adapter makes them at every connection.
pub fn connected<E: IbkrEnv>(
    client_id: i32,
    account: &str,
    hello: &Hello,
    config: Result<ibapi::config::Config, crate::gateway::GatewayError>,
) -> Connected {
    let (config, unread) = match config {
        Ok(c) => (Some(c), None),
        Err(e) => (None, Some(format!("the settings could not be read: {e}"))),
    };
    let mut problems: Vec<String> = unread.into_iter().collect();
    problems.extend(
        connect::check_settings::<E>(config.as_ref())
            .into_iter()
            .map(|p| format!("{p:?}")),
    );
    Connected {
        client_id,
        server_version: hello.server_version,
        accounts: hello.accounts.clone(),
        refused: connect::check_hello::<E>(account, hello)
            .err()
            .map(|r| r.to_string()),
        problems,
    }
}

/// What the feed gave in one run of test 2 or 3.
#[derive(Debug, Clone, Default)]
pub struct Recording {
    /// Complete live 1-minute bars, by instrument, oldest first.
    pub bars_1m: BTreeMap<Symbol, Vec<Bar>>,
    /// Complete live 5-second bars, by instrument, oldest first.
    pub bars_5s: BTreeMap<Symbol, Vec<Bar>>,
    pub quotes: BTreeMap<Symbol, u64>,
    pub stale: BTreeMap<Symbol, u64>,
    pub gaps: Vec<(Symbol, DateTime<Utc>, DateTime<Utc>, GapReason)>,
    /// Bars that came labelled delayed: the account has no live data for them.
    pub delayed: BTreeMap<Symbol, u64>,
    /// Instruments the feed refused, with its reason.
    pub refused: Vec<(Symbol, String)>,
    /// The instruments that held a line.
    pub subscribed: Vec<Symbol>,
    /// The feed's counts just before the lines were given back: ticks, trade ticks and the ones that didn't parse.
    pub stats: BTreeMap<Symbol, StreamStats>,
}

/// Subscribes `symbols` on `feed`, keeps what comes until `until` finishes, reads the feed's counts with `stats`,
/// then gives every line back.
pub async fn record<F: MarketDataFeed, S: IntoIterator<Item = (Symbol, StreamStats)>>(
    feed: &F,
    symbols: &[Symbol],
    until: impl Future<Output = ()>,
    stats: impl FnOnce() -> S,
) -> Recording {
    let mut rec = Recording::default();
    let (tx, mut rx) = mpsc::channel::<MarketEvent>(8192);
    let mut forwards = Vec::new();
    for s in symbols {
        match feed.subscribe(s).await {
            Ok(mut events) => {
                rec.subscribed.push(s.clone());
                let tx = tx.clone();
                forwards.push(tokio::spawn(async move {
                    while let Some(e) = events.recv().await {
                        if tx.send(e).await.is_err() {
                            break;
                        }
                    }
                }));
            }
            Err(e) => rec.refused.push((s.clone(), e.0)),
        }
    }
    drop(tx);
    tokio::pin!(until);
    loop {
        tokio::select! {
            () = &mut until => break,
            e = rx.recv() => match e {
                Some(e) => rec.take(e),
                None => break,
            },
        }
    }
    for f in forwards {
        f.abort();
    }
    rec.stats = stats().into_iter().collect();
    for s in &rec.subscribed {
        feed.unsubscribe(s).await;
    }
    rec
}

impl Recording {
    fn take(&mut self, e: MarketEvent) {
        match e {
            MarketEvent::Quote(q) => *self.quotes.entry(q.symbol).or_default() += 1,
            MarketEvent::Bar(b) if b.label != PriceLabel::Live => {
                *self.delayed.entry(b.symbol).or_default() += 1;
            }
            MarketEvent::Bar(b) if b.seconds == 60 => {
                self.bars_1m.entry(b.symbol.clone()).or_default().push(b)
            }
            MarketEvent::Bar(b) => self.bars_5s.entry(b.symbol.clone()).or_default().push(b),
            MarketEvent::Stale { symbol, .. } => *self.stale.entry(symbol).or_default() += 1,
            MarketEvent::Gap {
                symbol,
                from,
                to,
                reason,
            } => self.gaps.push((symbol, from, to, reason)),
        }
    }
}

/// One of our complete bars next to IBKR's bar for the same instrument and start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub symbol: Symbol,
    pub start: DateTime<Utc>,
    pub seconds: u32,
    pub ours: (Decimal, Decimal, Decimal),
    /// IBKR's open, close and volume; `None` if IBKR has no bar for that period.
    pub theirs: Option<(Decimal, Decimal, Decimal)>,
    pub volume_ok: bool,
    pub open_ok: bool,
    pub close_ok: bool,
}

impl Check {
    pub fn ok(&self) -> bool {
        self.volume_ok && self.open_ok && self.close_ok
    }
}

/// Each of `ours` next to the bar of `theirs` for the same instrument and start.
pub fn compare(ours: &[Bar], theirs: &[Bar]) -> Vec<Check> {
    let by_start: BTreeMap<(&Symbol, DateTime<Utc>), &Bar> =
        theirs.iter().map(|b| ((&b.symbol, b.start), b)).collect();
    ours.iter()
        .map(|o| {
            let t = by_start.get(&(&o.symbol, o.start));
            let near = |a: Decimal, b: Decimal| (a - b).abs() <= PRICE_TOLERANCE;
            let volume_ok = t.is_some_and(|t| {
                if t.volume.is_zero() {
                    o.volume.is_zero()
                } else {
                    (o.volume - t.volume).abs() <= t.volume * VOLUME_TOLERANCE
                }
            });
            Check {
                symbol: o.symbol.clone(),
                start: o.start,
                seconds: o.seconds,
                ours: (o.open, o.close, o.volume),
                theirs: t.map(|t| (t.open, t.close, t.volume)),
                volume_ok,
                open_ok: t.is_some_and(|t| near(o.open, t.open)),
                close_ok: t.is_some_and(|t| near(o.close, t.close)),
            }
        })
        .collect()
}

/// Test 3 for one session: every stock's complete 1-minute bars against IBKR's history for the same span. The
/// currency pair has no TRADES history and is left out.
pub async fn against_history<H: HistorySource>(
    history: &H,
    rec: &Recording,
) -> Result<Vec<Check>, FeedError> {
    let mut out = Vec::new();
    for (s, bars) in &rec.bars_1m {
        if Kind::of(s) != Kind::Stock {
            continue;
        }
        let (Some(first), Some(last)) = (bars.first(), bars.last()) else {
            continue;
        };
        let theirs = history.minute_bars(s, first.start, last.end()).await?;
        out.extend(compare(bars, &theirs));
    }
    Ok(out)
}

/// Test 3's tally.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Summary {
    pub minutes: u64,
    pub ok: u64,
    pub missing: u64,
    pub volume_off: u64,
    pub open_off: u64,
    pub close_off: u64,
    /// Our volume and IBKR's over every compared bar, to show a unit difference at a glance.
    pub our_volume: Decimal,
    pub their_volume: Decimal,
}

impl Summary {
    pub fn of(checks: &[Check]) -> Summary {
        let mut s = Summary::default();
        for c in checks {
            s.add(
                c.ok(),
                c.theirs.is_none(),
                c.volume_ok,
                c.open_ok,
                c.close_ok,
            );
            if let Some(t) = c.theirs {
                s.our_volume += c.ours.2;
                s.their_volume += t.2;
            }
        }
        s
    }

    fn add(&mut self, ok: bool, missing: bool, volume_ok: bool, open_ok: bool, close_ok: bool) {
        self.minutes += 1;
        self.ok += u64::from(ok);
        self.missing += u64::from(missing);
        if !missing {
            self.volume_off += u64::from(!volume_ok);
            self.open_off += u64::from(!open_ok);
            self.close_off += u64::from(!close_ok);
        }
    }

    /// At least 99% of the minutes match, and there is at least one.
    pub fn passed(&self) -> bool {
        self.minutes > 0 && self.ok * 100 >= self.minutes * PASS_PERCENT
    }

    pub fn percent_ok(&self) -> Decimal {
        if self.minutes == 0 {
            return Decimal::ZERO;
        }
        (Decimal::from(self.ok) * Decimal::from(100) / Decimal::from(self.minutes)).round_dp(2)
    }
}

/// The CSV header of [`to_csv`].
pub const CSV_HEADER: &str =
    "symbol,start_utc,seconds,our_open,our_close,our_volume,ibkr_open,ibkr_close,ibkr_volume,ok";

/// One line per check, after [`CSV_HEADER`].
pub fn to_csv(checks: &[Check]) -> String {
    let mut out = String::from(CSV_HEADER);
    out.push('\n');
    for c in checks {
        let (to, tc, tv) = match c.theirs {
            Some((o, cl, v)) => (o.to_string(), cl.to_string(), v.to_string()),
            None => Default::default(),
        };
        let _ = writeln!(
            out,
            "{},{},{},{},{},{},{to},{tc},{tv},{}",
            c.symbol,
            c.start.format("%Y-%m-%dT%H:%M:%SZ"),
            c.seconds,
            c.ours.0,
            c.ours.1,
            c.ours.2,
            u8::from(c.ok())
        );
    }
    out
}

/// Test 3 over several sessions: the files [`to_csv`] wrote, summed. A line that doesn't parse is an error.
pub fn summary_of_csv<'a>(files: impl IntoIterator<Item = &'a str>) -> Result<Summary, String> {
    let mut checks = Vec::new();
    for (n, text) in files.into_iter().enumerate() {
        for (i, line) in text.lines().enumerate() {
            if i == 0 {
                if line.trim() != CSV_HEADER {
                    return Err(format!("file {}: not a test 3 file", n + 1));
                }
                continue;
            }
            if line.trim().is_empty() {
                continue;
            }
            let bad = || format!("file {}, line {}: {line}", n + 1, i + 1);
            let f: Vec<&str> = line.split(',').collect();
            if f.len() != 10 {
                return Err(bad());
            }
            let dec = |s: &str| s.parse::<Decimal>().map_err(|_| bad());
            let symbol = Symbol::new(f[0]).map_err(|_| bad())?;
            let start = DateTime::parse_from_rfc3339(f[1])
                .map_err(|_| bad())?
                .with_timezone(&Utc);
            let seconds = f[2].parse::<u32>().map_err(|_| bad())?;
            let ours = (dec(f[3])?, dec(f[4])?, dec(f[5])?);
            let theirs = if f[6].is_empty() {
                None
            } else {
                Some((dec(f[6])?, dec(f[7])?, dec(f[8])?))
            };
            let mk = |(o, c, v): (Decimal, Decimal, Decimal), label| Bar {
                symbol: symbol.clone(),
                start,
                seconds,
                open: o,
                high: o.max(c),
                low: o.min(c),
                close: c,
                volume: v,
                label,
            };
            let ours_bar = mk(ours, PriceLabel::Live);
            let theirs_bar: Vec<Bar> = theirs
                .map(|t| mk(t, PriceLabel::Historical))
                .into_iter()
                .collect();
            let c = compare(std::slice::from_ref(&ours_bar), &theirs_bar);
            if u8::from(c[0].ok()).to_string() != f[9] {
                return Err(format!(
                    "{}: the ok column doesn't match the numbers",
                    bad()
                ));
            }
            checks.extend(c);
        }
    }
    Ok(Summary::of(&checks))
}

/// Test 4: IBKR's own 5-second TRADES bars for `symbol`, regular hours, until `until` finishes. Read only.
pub async fn ibkr_5s_bars(
    client: &Client,
    symbol: &Symbol,
    until: impl Future<Output = ()>,
) -> Result<Vec<Bar>, FeedError> {
    let contract = contract_for(symbol);
    let mut sub = client
        .realtime_bars(&contract)
        .what_to_show(WhatToShow::Trades)
        .trading_hours(TradingHours::Regular)
        .subscribe()
        .await
        .map_err(|e| FeedError(format!("5-second bars for {symbol}: {e}")))?;
    let mut out = Vec::new();
    tokio::pin!(until);
    loop {
        tokio::select! {
            () = &mut until => break,
            item = sub.next() => match item {
                Some(Ok(SubscriptionItem::Data(b))) => {
                    let bar = Bar {
                        symbol: symbol.clone(),
                        start: at(b.date.unix_timestamp() * 1_000),
                        seconds: 5,
                        open: decimal(b.open).unwrap_or_default(),
                        high: decimal(b.high).unwrap_or_default(),
                        low: decimal(b.low).unwrap_or_default(),
                        close: decimal(b.close).unwrap_or_default(),
                        volume: decimal(b.volume).unwrap_or_default(),
                        label: PriceLabel::Historical,
                    };
                    out.push(bar);
                }
                Some(Ok(SubscriptionItem::Notice(_))) => {}
                Some(Err(e)) => return Err(FeedError(format!("5-second bars for {symbol}: {e}"))),
                None => break,
            },
        }
    }
    // Dropping the subscription cancels it.
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, TimeZone};

    fn t0() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 1, 14, 31, 0).unwrap()
    }

    fn bar(s: &str, m: i64, o: &str, c: &str, v: i64, label: PriceLabel) -> Bar {
        let (o, c): (Decimal, Decimal) = (o.parse().unwrap(), c.parse().unwrap());
        Bar {
            symbol: Symbol::new(s).unwrap(),
            start: t0() + Duration::minutes(m),
            seconds: 60,
            open: o,
            high: o.max(c),
            low: o.min(c),
            close: c,
            volume: Decimal::from(v),
            label,
        }
    }

    fn stocks(n: usize) -> Vec<String> {
        (0..n).map(|i| format!("S{i}")).collect()
    }

    #[test]
    fn the_universe_is_45_stocks_and_the_three_always_there() {
        let s = stocks(45);
        let refs: Vec<&str> = s.iter().map(String::as_str).collect();
        let u = universe(&refs).unwrap();
        assert_eq!(u.len(), 48);
        assert_eq!(
            u[45..].iter().map(Symbol::as_str).collect::<Vec<_>>(),
            ALWAYS
        );
        assert!(universe(&refs[..44]).unwrap_err().contains("44 stocks"));
        let mut twice = refs.clone();
        twice[44] = "S0";
        assert!(universe(&twice).unwrap_err().contains("twice"));
        let mut spy = refs.clone();
        spy[44] = "spy";
        assert!(universe(&spy).unwrap_err().contains("always added"));
    }

    #[test]
    fn a_minute_matches_within_one_percent_of_volume_and_a_cent_of_open_and_close() {
        let theirs = [
            bar(
                "AAPL",
                0,
                "189.10",
                "189.20",
                10_000,
                PriceLabel::Historical,
            ),
            bar(
                "AAPL",
                1,
                "189.20",
                "189.30",
                10_000,
                PriceLabel::Historical,
            ),
            bar(
                "AAPL",
                2,
                "189.30",
                "189.40",
                10_000,
                PriceLabel::Historical,
            ),
            bar("AAPL", 3, "189.40", "189.50", 0, PriceLabel::Historical),
        ];
        let ours = [
            bar("AAPL", 0, "189.11", "189.19", 10_100, PriceLabel::Live),
            bar("AAPL", 1, "189.22", "189.30", 9_900, PriceLabel::Live),
            bar("AAPL", 2, "189.30", "189.40", 10_101, PriceLabel::Live),
            bar("AAPL", 3, "189.40", "189.50", 0, PriceLabel::Live),
            bar("AAPL", 4, "189.50", "189.50", 100, PriceLabel::Live),
        ];
        let c = compare(&ours, &theirs);
        assert!(c[0].ok(), "a cent and 1% are inside");
        assert!(
            !c[1].open_ok && c[1].volume_ok && c[1].close_ok,
            "two cents off"
        );
        assert!(!c[2].volume_ok && c[2].open_ok, "just over 1%");
        assert!(c[3].ok(), "no volume on both sides");
        assert!(c[4].theirs.is_none() && !c[4].ok(), "IBKR has no bar");
        let s = Summary::of(&c);
        assert_eq!(
            (
                s.minutes,
                s.ok,
                s.missing,
                s.volume_off,
                s.open_off,
                s.close_off
            ),
            (5, 2, 1, 1, 1, 0)
        );
        assert!(!s.passed());
        assert_eq!(s.percent_ok(), Decimal::from(40));
        assert_eq!(s.our_volume, Decimal::from(30_101));
        assert_eq!(s.their_volume, Decimal::from(30_000));
    }

    #[test]
    fn ninety_nine_of_a_hundred_minutes_pass_and_ninety_eight_do_not() {
        let mk = |bad: usize| {
            let theirs: Vec<Bar> = (0..100)
                .map(|m| bar("AAPL", m, "10", "10", 1_000, PriceLabel::Historical))
                .collect();
            let ours: Vec<Bar> = (0..100)
                .map(|m| {
                    let v = if (m as usize) < bad { 2_000 } else { 1_000 };
                    bar("AAPL", m, "10", "10", v, PriceLabel::Live)
                })
                .collect();
            Summary::of(&compare(&ours, &theirs))
        };
        assert!(mk(1).passed());
        assert!(!mk(2).passed());
        assert!(
            !Summary::default().passed(),
            "nothing compared is not a pass"
        );
    }

    #[test]
    fn sessions_written_as_csv_sum_to_the_same_tally() {
        let theirs = [
            bar(
                "AAPL",
                0,
                "189.10",
                "189.20",
                10_000,
                PriceLabel::Historical,
            ),
            bar("MSFT", 0, "420.00", "420.50", 5_000, PriceLabel::Historical),
        ];
        let day1 = compare(
            &[
                bar("AAPL", 0, "189.10", "189.20", 10_000, PriceLabel::Live),
                bar("AAPL", 1, "1", "1", 1, PriceLabel::Live),
            ],
            &theirs,
        );
        let day2 = compare(
            &[bar("MSFT", 0, "420.00", "420.52", 5_000, PriceLabel::Live)],
            &theirs[1..],
        );
        let (a, b) = (to_csv(&day1), to_csv(&day2));
        assert!(a.starts_with(CSV_HEADER));
        assert!(
            a.contains("AAPL,2026-12-01T14:31:00Z,60,189.10,189.20,10000,189.10,189.20,10000,1"),
            "{a}"
        );
        assert!(a.contains("AAPL,2026-12-01T14:32:00Z,60,1,1,1,,,,0"), "{a}");
        let mut all = day1.clone();
        all.extend(day2);
        assert_eq!(
            summary_of_csv([a.as_str(), b.as_str()]).unwrap(),
            Summary::of(&all)
        );
        assert!(
            summary_of_csv(["not,a,header\n"])
                .unwrap_err()
                .contains("not a test 3 file")
        );
        let tampered = a.replace("189.20,10000,1\n", "189.20,10000,0\n");
        assert_ne!(tampered, a);
        assert!(
            summary_of_csv([tampered.as_str()])
                .unwrap_err()
                .contains("doesn't match")
        );
        let short = format!("{CSV_HEADER}\nAAPL,2026-12-01T14:31:00Z\n");
        assert!(
            summary_of_csv([short.as_str()])
                .unwrap_err()
                .contains("line 2")
        );
    }

    #[test]
    fn a_recording_keeps_live_bars_and_counts_the_rest() {
        let mut r = Recording::default();
        r.take(MarketEvent::Bar(bar(
            "AAPL",
            0,
            "1",
            "1",
            1,
            PriceLabel::Live,
        )));
        r.take(MarketEvent::Bar(Bar {
            seconds: 5,
            ..bar("AAPL", 0, "1", "1", 1, PriceLabel::Live)
        }));
        r.take(MarketEvent::Bar(bar(
            "AAPL",
            1,
            "1",
            "1",
            1,
            PriceLabel::Delayed,
        )));
        r.take(MarketEvent::Stale {
            symbol: Symbol::new("AAPL").unwrap(),
            since: t0(),
        });
        let a = Symbol::new("AAPL").unwrap();
        assert_eq!(
            (
                r.bars_1m[&a].len(),
                r.bars_5s[&a].len(),
                r.delayed[&a],
                r.stale[&a]
            ),
            (1, 1, 1, 1)
        );
    }
}
