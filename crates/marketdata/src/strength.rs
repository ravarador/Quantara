//! The wide search before the 8:30 list: how strong each of the most traded US stocks is, and which of the strongest
//! are in a pullback.
//!
//! Trend Pullback version 2 buys only a strong stock, and strength is a place among many: the 8:30 list, about 40
//! stocks that moved a lot, is no measure of it. So each morning:
//!
//! 1. IBKR's scanner is asked for the most traded stocks. It shows 50 a scan, so it is asked range by range of the
//!    dollars a stock trades a day, from the top, and a range that comes back full is asked again in two halves.
//!    Where that finds too few, one scan for each range of prices adds to them.
//! 2. Each stock's daily bars give its gain over six months. The [`RANKED`] most traded are ranked by it, and a
//!    stock's strength is the percentage of them that gained no more than it did ([`rank`]).
//! 3. Those the strategy would buy today, its own rules asked, are suggested for approval beside the 8:30 list
//!    ([`suggest`]), in the environments that offer it.
//!
//! The limits are the ones the strategy was tested with, so they are constants and not Settings: a strength means
//! what it meant in the test only among the same kind of stocks. An environment's own filters still apply to what
//! is suggested to it. Nothing here approves anything, and nothing is kept but the suggestions: after a restart the
//! search runs again.

use crate::scanner::{self, Candidate, ENVS, Metrics, Pick, ScanStore, Settings, listings};
use calendar::{Calendar, earnings};
use chrono::{NaiveDate, NaiveTime};
use domain::{Backdrop, Bar, Env, Features, PriceLabel, Strategy, Symbol};
use futures_util::stream::{self, StreamExt};
use ports::{DailyBar, DailyHistory, ScanHit, ScanRequest, ScannerSource};
use rust_decimal::Decimal;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::ready;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use strategy::indicators::Daily;
use strategy::{TrendPullbackV2, TrendPullbackV2State};
use tokio::time::Instant;

/// What its suggestions are filed under, where the 8:30 list's have IBKR's scan code: the reason the strategy gives
/// with its entries.
pub const CODE: &str = store::scanner::STRONG_PULLBACK;
/// The sessions a stock's gain is measured over: about six months.
pub const GAIN_SESSIONS: usize = 126;
/// How many of the most traded stocks are ranked.
pub const RANKED: usize = 500;
/// How many the scans look for. IBKR's average of the dollars traded isn't the 20-day one the ranking goes by, and
/// the limits will leave some out.
pub const WANTED: usize = 650;
/// Among fewer than this a place says too little, and no stock has a strength.
pub const LEAST_RANKED: usize = 200;
/// The most suggestions a day for one bot.
pub const MOST_SUGGESTED: usize = 20;
/// A stock that reports in fewer trading days than this isn't suggested: it would be sold before the report, with no
/// time to gain.
pub const REPORT_AWAY: u32 = 5;

/// The dollars a day the scans look between: what the ranking asks for, and more than any stock trades.
const USD_A_DAY: (u64, u64) = (20_000_000, 100_000_000_000);
/// A scan with this many rows may have left some out. IBKR shows 50, less the few that aren't kept.
const FULL: usize = 45;
/// No search needs this many scans, unless IBKR isn't going by the ranges at all.
const MOST_SCANS: usize = 100;
/// The ranges of prices, in USD, of the scans that go by price.
const PRICES: [i64; 11] = [5, 10, 15, 20, 30, 40, 50, 70, 100, 150, 500];
/// How long a scan that failed waits for its second try.
const SCAN_AGAIN: Duration = Duration::from_secs(2);
/// After this many ranges that failed twice, IBKR isn't answering scans.
const SCANS_GIVE_UP: usize = 3;
/// Stocks whose bars are asked for at once. The feed spaces the requests.
const AT_ONCE: usize = 4;
/// After this many stocks in a row without bars, IBKR isn't answering.
const BARS_GIVE_UP: usize = 10;

/// The environments whose AI is offered a strategy that asks how strong a stock is.
pub fn envs() -> Vec<&'static str> {
    ENVS.into_iter()
        .filter(|env| {
            Env::from_db(env)
                .is_some_and(|e| strategy::offered(e).iter().any(|info| info.needs_backdrop))
        })
        .collect()
}

/// One of the most traded stocks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stock {
    pub listing: ScanHit,
    /// Its daily bars up to the last session, oldest first.
    pub bars: Vec<DailyBar>,
    pub metrics: Metrics,
    /// What it gained over the last [`GAIN_SESSIONS`], in percent.
    pub gain_pct: Decimal,
}

/// A stock with its place among the day's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ranked {
    pub stock: Stock,
    /// The percentage of the ranked stocks that gained no more than it: 100 for the strongest.
    pub strength: Decimal,
}

/// What one search found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Search {
    /// The strongest first; none when there were fewer than [`LEAST_RANKED`] to rank.
    pub ranked: Vec<Ranked>,
    /// How many stocks the scans found, in how many scans, and whether the ranges of prices were needed.
    pub found: usize,
    pub scans: usize,
    pub by_price: bool,
    /// Why stocks aren't ranked, and how many for each reason.
    pub left_out: BTreeMap<&'static str, usize>,
    /// The scans and the bars that failed.
    pub errors: Vec<String>,
}

impl Search {
    /// Each ranked stock's strength, for the engines.
    pub fn strengths(&self) -> BTreeMap<Symbol, Decimal> {
        self.ranked
            .iter()
            .map(|r| (r.stock.listing.symbol.clone(), r.strength))
            .collect()
    }

    /// One line for the log.
    pub fn summary(&self) -> String {
        let mut s = format!(
            "{} stocks found in {} scans{}, {} ranked",
            self.found,
            self.scans,
            if self.by_price {
                ", some of them by price"
            } else {
                ""
            },
            self.ranked.len()
        );
        for (why, n) in &self.left_out {
            s.push_str(&format!("; {n} {why}"));
        }
        s
    }
}

/// Looks for the most traded US stocks and ranks them by their six-month gain. `last_session` is the session before
/// today, which every stock's bars must reach. Nothing more is asked for after `until`, and what is known by then is
/// ranked.
pub async fn search<Src: ScannerSource, H: DailyHistory>(
    source: &Src,
    history: &H,
    last_session: NaiveDate,
    until: Instant,
) -> Search {
    let mut found = Found::default();
    found.by_dollars(source, until).await;
    let by_price = found.hits.len() < RANKED;
    if by_price {
        found.by_price(source, until).await;
    }
    let mut out = Search {
        found: found.hits.len(),
        scans: found.scans,
        by_price,
        errors: found.errors,
        ..Search::default()
    };
    let mut stocks = Vec::new();
    for (listing, bars) in bars_of(history, found.hits, until).await {
        let measured = match bars {
            Ok(bars) => measure(listing, bars, last_session),
            Err(e) => {
                out.errors.push(e);
                Err("have no daily bars")
            }
        };
        match measured {
            Ok(s) => stocks.push(s),
            Err(why) => *out.left_out.entry(why).or_default() += 1,
        }
    }
    let least_traded = stocks.len().saturating_sub(RANKED);
    if least_traded > 0 {
        out.left_out
            .insert("trade less than the ranked ones", least_traded);
    }
    if stocks.len() >= LEAST_RANKED {
        out.ranked = rank(stocks);
    }
    out
}

/// What the scans have found so far.
#[derive(Default)]
struct Found {
    hits: Vec<ScanHit>,
    seen: BTreeSet<Symbol>,
    scans: usize,
    failed: usize,
    errors: Vec<String>,
}

impl Found {
    /// The most traded stocks first: the range of dollars a day from the top down, and a range with more stocks than
    /// a scan shows in two halves.
    async fn by_dollars<Src: ScannerSource>(&mut self, source: &Src, until: Instant) {
        let mut ranges = vec![USD_A_DAY];
        while let Some((low, high)) = ranges.pop() {
            if self.hits.len() >= WANTED || self.scans >= MOST_SCANS {
                return;
            }
            let request = ScanRequest {
                above_usd_volume: Some(low),
                below_usd_volume: Some(high),
                ..most_active()
            };
            let Some(rows) = self.scan(source, &request, until).await else {
                continue;
            };
            // Halves by ratio, since far more stocks trade 30 million a day than 3 billion.
            let middle = low.isqrt() * high.isqrt();
            if rows.len() >= FULL && high - low > low / 50 {
                ranges.extend([(low, middle), (middle, high)]);
            } else {
                self.add(rows);
            }
        }
    }

    /// The most active stocks of each range of prices.
    async fn by_price<Src: ScannerSource>(&mut self, source: &Src, until: Instant) {
        self.failed = 0;
        for range in PRICES.windows(2) {
            let request = ScanRequest {
                above_price: Some(Decimal::from(range[0])),
                below_price: Some(Decimal::from(range[1])),
                ..most_active()
            };
            if let Some(rows) = self.scan(source, &request, until).await {
                self.add(rows);
            }
        }
    }

    /// One scan, tried twice. None when it failed, when IBKR has stopped answering scans, or after `until`.
    async fn scan<Src: ScannerSource>(
        &mut self,
        source: &Src,
        request: &ScanRequest,
        until: Instant,
    ) -> Option<Vec<ScanHit>> {
        if self.failed >= SCANS_GIVE_UP || Instant::now() >= until {
            return None;
        }
        self.scans += 1;
        let first = source.scan(request).await;
        let rows = match first {
            Ok(rows) => Ok(rows),
            Err(_) => {
                tokio::time::sleep(SCAN_AGAIN).await;
                source.scan(request).await
            }
        };
        match rows {
            Ok(rows) => Some(rows),
            Err(e) => {
                self.failed += 1;
                self.errors.push(e.0);
                None
            }
        }
    }

    fn add(&mut self, rows: Vec<ScanHit>) {
        for hit in rows {
            if self.seen.insert(hit.symbol.clone()) {
                self.hits.push(hit);
            }
        }
    }
}

/// US stocks from USD 5, the day's most active first.
fn most_active() -> ScanRequest {
    ScanRequest {
        scan_code: "MOST_ACTIVE".into(),
        location: "STK.US.MAJOR".into(),
        rows: 50,
        above_price: Some(Decimal::from(PRICES[0])),
        below_price: None,
        above_volume: None,
        above_usd_volume: None,
        below_usd_volume: None,
    }
}

/// Each stock's daily bars, or why it has none. Stocks not reached before `until`, or before IBKR stopped answering,
/// are left out.
async fn bars_of<H: DailyHistory>(
    history: &H,
    hits: Vec<ScanHit>,
    until: Instant,
) -> Vec<(ScanHit, Result<Vec<DailyBar>, String>)> {
    let sessions = u32::try_from(GAIN_SESSIONS + 1).unwrap_or(u32::MAX);
    let failed = &AtomicUsize::new(0);
    stream::iter(hits)
        .take_while(|_| {
            ready(Instant::now() < until && failed.load(Ordering::Relaxed) < BARS_GIVE_UP)
        })
        .map(|hit| async move {
            let bars = history.daily_bars(&hit.symbol, sessions).await;
            match &bars {
                Ok(_) => failed.store(0, Ordering::Relaxed),
                Err(_) => {
                    failed.fetch_add(1, Ordering::Relaxed);
                }
            }
            (hit, bars.map_err(|e| e.0))
        })
        .buffer_unordered(AT_ONCE)
        .collect()
        .await
}

/// A stock's figures from its daily bars. Or why it isn't ranked, to be read after a number of stocks: it is too new,
/// its bars don't reach `last_session`, or it is outside the limits the strategy was tested within.
pub fn measure(
    listing: ScanHit,
    bars: Vec<DailyBar>,
    last_session: NaiveDate,
) -> Result<Stock, &'static str> {
    let then = bars
        .len()
        .checked_sub(GAIN_SESSIONS + 1)
        .map(|i| bars[i].close)
        .filter(|close| *close > Decimal::ZERO);
    let (Some(then), Some(metrics)) = (then, scanner::metrics(&bars)) else {
        return Err("have less than six months of history");
    };
    if metrics.last_session != last_session {
        return Err("have no bar for the last session");
    }
    if metrics.last_close < Decimal::from(PRICES[0]) {
        return Err("cost under USD 5");
    }
    if metrics.avg_dollar_volume_usd < Decimal::from(USD_A_DAY.0) {
        return Err("trade under USD 20M a day");
    }
    if metrics.atr_pct < Decimal::new(15, 1) || metrics.atr_pct > Decimal::TEN {
        return Err("move under 1.5% or over 10% a day");
    }
    Ok(Stock {
        gain_pct: (metrics.last_close / then - Decimal::ONE) * Decimal::ONE_HUNDRED,
        listing,
        bars,
        metrics,
    })
}

/// The [`RANKED`] most traded of `stocks`, the strongest first, each with its strength. Stocks that gained the same
/// share the average of their places.
pub fn rank(mut stocks: Vec<Stock>) -> Vec<Ranked> {
    stocks.sort_by(|a, b| {
        (b.metrics.avg_dollar_volume_usd)
            .cmp(&a.metrics.avg_dollar_volume_usd)
            .then_with(|| a.listing.symbol.cmp(&b.listing.symbol))
    });
    stocks.truncate(RANKED);
    let mut gains: Vec<Decimal> = stocks.iter().map(|s| s.gain_pct).collect();
    gains.sort_unstable();
    let mut ranked: Vec<Ranked> = stocks
        .into_iter()
        .map(|stock| {
            let first = gains.partition_point(|g| *g < stock.gain_pct) + 1;
            let last = gains.partition_point(|g| *g <= stock.gain_pct);
            let place = Decimal::from(first + last) / Decimal::TWO;
            Ranked {
                strength: place * Decimal::ONE_HUNDRED / Decimal::from(gains.len()),
                stock,
            }
        })
        .collect();
    // The most traded first among equals: the sort keeps their order.
    ranked.sort_by_key(|r| std::cmp::Reverse(r.strength));
    ranked
}

/// Daily bars as the indicators take them.
fn as_bars(symbol: &Symbol, bars: &[DailyBar]) -> Vec<Bar> {
    bars.iter()
        .map(|b| Bar {
            symbol: symbol.clone(),
            start: b.date.and_time(NaiveTime::MIN).and_utc(),
            seconds: 23_400,
            open: b.open,
            high: b.high,
            low: b.low,
            close: b.close,
            volume: b.volume,
            label: PriceLabel::Historical,
        })
        .collect()
}

/// The stock's RSI(2), when the strategy would buy it today by its daily bars. Its own rules are asked, with a price
/// over VWAP after 10:00, so this list can't come to say something else than they do.
fn in_pullback(s: &Stock) -> Option<Decimal> {
    let bars = as_bars(&s.listing.symbol, &s.bars);
    let daily = Daily::from_bars(&bars);
    let features = Features {
        minute: 31,
        vwap: Some(Decimal::ZERO),
        prev_close: daily.prev_close,
        atr14: daily.atr14,
        sma20: daily.sma20,
        sma50: daily.sma50,
        rsi2: daily.rsi2,
        ..Features::default()
    };
    let (_, signals) = TrendPullbackV2::on_bar(
        &TrendPullbackV2::default_params(),
        &TrendPullbackV2State::default(),
        bars.last()?,
        &features,
        None,
    );
    daily.rsi2.filter(|_| !signals.is_empty())
}

/// What [`suggest`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Suggested {
    /// How many of the strongest stocks are in a pullback today.
    pub in_pullback: usize,
    /// Per environment and bot: suggestions written.
    pub written: BTreeMap<(&'static str, u128), u64>,
    /// Per environment: the stocks a filter left out, with why.
    pub dropped: BTreeMap<&'static str, Vec<(Symbol, String)>>,
    pub errors: Vec<String>,
}

/// Suggests the stocks the strategy would buy on `day`, the strongest first, to each bot whose AI may choose it.
/// `market_up` is whether the S&P 500 last closed above its 200-day average. When it didn't, or that isn't known, the
/// strategy buys nothing and nothing is suggested.
pub async fn suggest<S: ScanStore>(
    store: &S,
    cal: &Calendar,
    day: NaiveDate,
    ranked: &[Ranked],
    market_up: Option<bool>,
) -> Suggested {
    let mut out = Suggested::default();
    let params = TrendPullbackV2::default_params();
    let wanted: Vec<(&Ranked, Decimal)> = ranked
        .iter()
        .filter(|r| {
            let backdrop = Backdrop {
                strength: Some(r.strength),
                market_up,
            };
            TrendPullbackV2::may_enter(&params, &backdrop).is_ok()
        })
        .filter_map(|r| in_pullback(&r.stock).map(|rsi2| (r, rsi2)))
        .collect();
    out.in_pullback = wanted.len();
    if wanted.is_empty() {
        return out;
    }
    let listed: Vec<ScanHit> = wanted
        .iter()
        .map(|(r, _)| r.stock.listing.clone())
        .collect();
    let ids = match store.instruments(&listed).await {
        Ok(ids) if ids.len() == listed.len() => ids,
        Ok(_) => {
            out.errors
                .push("instruments: the store answered for the wrong number of stocks".into());
            return out;
        }
        Err(e) => {
            out.errors.push(format!("instruments: {e}"));
            return out;
        }
    };
    let releases = match store.releases(&ids, day).await {
        Ok(r) => r,
        Err(e) => {
            out.errors.push(format!("earnings dates: {e}"));
            HashMap::new()
        }
    };
    let mut candidates: Vec<(Candidate, &Ranked, Decimal)> = Vec::new();
    for ((r, rsi2), id) in wanted.into_iter().zip(ids) {
        // Before any suggestion is written, so that whoever reads one finds its bars.
        if let Err(e) = store.keep_daily(id, &r.stock.bars).await {
            out.errors
                .push(format!("daily bars for {}: {e}", r.stock.listing.symbol));
        }
        let c = Candidate {
            symbol: r.stock.listing.symbol.clone(),
            instrument_id: id,
            hits: Vec::new(),
            metrics: Ok(r.stock.metrics.clone()),
            earn_days: releases
                .get(&id)
                .and_then(|known| earnings::trading_days_to(cal, day, known)),
        };
        candidates.push((c, r, rsi2));
    }
    for l in listings(store, envs(), day, &mut out.errors).await {
        let settings = Settings {
            skip_earnings_within_days: l.settings.skip_earnings_within_days.max(REPORT_AWAY - 1),
            ..l.settings.clone()
        };
        let mut kept = Vec::new();
        for (c, r, rsi2) in &candidates {
            match scanner::dropped(c, &settings) {
                Some(why) => out
                    .dropped
                    .entry(l.env)
                    .or_default()
                    .push((c.symbol.clone(), why)),
                None => kept.push((c, *r, *rsi2)),
            }
        }
        for bot in &l.bots {
            let taken = l.taken_by(*bot);
            let picks: Vec<Pick> = kept
                .iter()
                .filter(|(c, ..)| !taken.contains(c.symbol.as_str()))
                .take(MOST_SUGGESTED)
                .zip(1..)
                .map(|((c, r, rsi2), place)| pick(c, r, *rsi2, place))
                .collect();
            match store.write(l.env, *bot, day, &picks).await {
                Ok(n) => {
                    out.written.insert((l.env, *bot), n);
                }
                Err(e) => out.errors.push(format!("{}: writing the list: {e}", l.env)),
            }
        }
    }
    out
}

/// The suggestion of one stock, `place` in its list.
fn pick(c: &Candidate, r: &Ranked, rsi2: Decimal, place: i32) -> Pick {
    let m = &r.stock.metrics;
    let (gain, strength, rsi2) = (
        r.stock.gain_pct.round_dp(1),
        r.strength.round_dp(1),
        rsi2.round_dp(1),
    );
    let mut j = scanner::json(m, c.earn_days);
    j["gainPct"] = gain.to_string().into();
    j["strength"] = strength.to_string().into();
    j["rsi2"] = rsi2.to_string().into();
    Pick {
        symbol: c.symbol.clone(),
        instrument_id: c.instrument_id,
        scan_code: CODE.into(),
        rank: place,
        metrics_json: j.to_string(),
        reason: format!(
            "Strong stock in a pullback, for Trend Pullback: {gain:+}% in six months, strength {strength} of 100; \
             RSI(2) {rsi2}; {}",
            scanner::facts(m, c.earn_days)
        ),
    }
}
