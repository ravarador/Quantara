//! Which way the market is going (Doc 6, 6.3): the S&P 500 and the Nasdaq-100, through the funds that follow them,
//! SPY and QQQ, and how many of the approved stocks go along. Code sets the label by the design's rules, version 1,
//! checked in their order. The AI gets the label with the figures behind it, `ai.RegimeSnapshot` keeps what each
//! call was told, and each trade keeps what held when its order went.
//!
//! The rules speak of a session under way, and the day's most important call is the one before the open, when there
//! is no VWAP and no day's range. Until the open the label is read from the last daily bars and the pre-market
//! price: a trend needs only the 20-day average, the range is the last session's, the breadth counts the stocks
//! above their last close, and a missing pre-market price leaves the last close, which is still true.

use crate::prompt::{Figure, StockFacts, figures_json, stock_row};
use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use domain::{Bar, Quote};
use rust_decimal::{Decimal, MathematicalOps};
use serde_json::json;
use strategy::indicators::sma;

/// The S&P 500's fund, which the label is read from, and the Nasdaq-100's.
pub const FUNDS: [&str; 2] = ["SPY", "QQQ"];

/// `ai.RegimeSnapshot.ClassifierVersion`: the rules and their thresholds.
pub const VERSION: &str = "regime-v1";

/// The figures of a fund's row in the AI's message, after its symbol.
pub const FUND_COLUMNS: &str = "symbol,last,chg_pct,vwap_dist_pct,ma20_dist_pct,ma20_slope_pct,ma50_dist_pct,ma200_dist_pct,vol30_pct,range_x";

/// Prices older than this make the label UNKNOWN during the session.
const FRESH: TimeDelta = TimeDelta::minutes(2);
/// The 20-day average is rising when it is above where it was this many sessions ago.
const SLOPE_SESSIONS: usize = 5;
/// The minutes the realized volatility looks at, and the fewest of them that say anything.
const VOL_MINUTES: usize = 30;
const VOL_MINUTES_LEAST: usize = 20;
/// One-minute bars in a year of sessions, to make a minute's volatility a yearly one.
const MINUTES_A_YEAR: i64 = 252 * 390;

/// The daily bars a fund needs for its label.
pub const DAILY_NEEDED: usize = 20 + SLOPE_SESSIONS;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Regime {
    Unknown,
    RiskOff,
    HighVol,
    TrendUp,
    TrendDown,
    Range,
}

impl Regime {
    /// The label, as the AI reads it and the database keeps it.
    pub const fn code(self) -> &'static str {
        match self {
            Regime::Unknown => "UNKNOWN",
            Regime::RiskOff => "RISK_OFF",
            Regime::HighVol => "HIGH_VOL",
            Regime::TrendUp => "TREND_UP",
            Regime::TrendDown => "TREND_DOWN",
            Regime::Range => "RANGE",
        }
    }
}

/// One fund's prices.
#[derive(Debug, Clone, Copy, Default)]
pub struct Fund<'a> {
    /// Earlier sessions' daily bars, oldest first.
    pub daily: &'a [Bar],
    /// The session's closed 1-minute bars, oldest first; none before the open.
    pub today: &'a [Bar],
    pub quote: Option<&'a Quote>,
    /// When its last price came.
    pub seen: Option<DateTime<Utc>>,
}

/// The figures of one fund; each None when it isn't known.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FundRow {
    pub last: Option<Decimal>,
    pub chg_pct: Option<Decimal>,
    pub vwap_dist_pct: Option<Decimal>,
    pub ma20_dist_pct: Option<Decimal>,
    /// The 20-day average against itself [`SLOPE_SESSIONS`] sessions ago.
    pub ma20_slope_pct: Option<Decimal>,
    pub ma50_dist_pct: Option<Decimal>,
    /// From the 200-day average, the long-run trend.
    pub ma200_dist_pct: Option<Decimal>,
    /// The last half hour's realized volatility, a year's worth, in percent.
    pub vol30_pct: Option<Decimal>,
    /// The session's range so far, or before the open the last session's, against the average of the 20 before it.
    pub range_x: Option<Decimal>,
}

/// How many of the approved stocks are up: above their VWAP, or before the open above their last close.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Breadth {
    pub above: usize,
    /// The stocks with a price to tell by.
    pub of: usize,
}

impl Breadth {
    pub fn pct(self) -> Option<Decimal> {
        (self.of > 0)
            .then(|| Decimal::from(self.above) * Decimal::ONE_HUNDRED / Decimal::from(self.of))
    }
}

/// The market as one look found it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Market {
    pub at: DateTime<Utc>,
    pub regime: Regime,
    /// What is missing, when the label is UNKNOWN.
    pub missing: Option<String>,
    /// Whether the session had opened, so that the breadth and the ranges are the day's own.
    pub open: bool,
    pub spy: FundRow,
    pub qqq: FundRow,
    pub breadth: Breadth,
}

impl FundRow {
    /// Its figures, in the order of [`FUND_COLUMNS`].
    pub fn figures(&self) -> [Figure; 9] {
        [
            ("last", self.last, 2),
            ("chg_pct", self.chg_pct, 2),
            ("vwap_dist_pct", self.vwap_dist_pct, 2),
            ("ma20_dist_pct", self.ma20_dist_pct, 2),
            ("ma20_slope_pct", self.ma20_slope_pct, 2),
            ("ma50_dist_pct", self.ma50_dist_pct, 2),
            ("ma200_dist_pct", self.ma200_dist_pct, 2),
            ("vol30_pct", self.vol30_pct, 1),
            ("range_x", self.range_x, 2),
        ]
    }
}

impl Market {
    /// The label and every figure behind it (`ai.RegimeSnapshot.FeaturesJson`, and a trade's features at entry).
    pub fn to_json(&self) -> serde_json::Value {
        json!({
            "at": self.at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            "regime": self.regime.code(),
            "missing": self.missing,
            "open": self.open,
            "SPY": figures_json(&self.spy.figures()),
            "QQQ": figures_json(&self.qqq.figures()),
            "breadth": { "above": self.breadth.above, "of": self.breadth.of },
        })
    }
}

/// Whether a fund last closed above its 200-day average: the long-run trend. None without 200 daily bars, or when
/// they don't reach `last_session`.
pub fn long_run_up(daily: &[Bar], last_session: Option<NaiveDate>) -> Option<bool> {
    let last = daily.last()?;
    if last_session.is_some_and(|d| last.start.date_naive() < d) {
        return None;
    }
    let closes: Vec<Decimal> = daily.iter().map(|b| b.close).collect();
    sma(&closes, 200).map(|average| last.close > average)
}

fn range_of(bars: &[Bar]) -> Option<Decimal> {
    let high = bars.iter().map(|b| b.high).max()?;
    let low = bars.iter().map(|b| b.low).min()?;
    Some(high - low)
}

/// The realized volatility of the last [`VOL_MINUTES`] of `bars`: each minute's change from the close before it, the
/// session's first from its own open, as a yearly rate in percent.
fn vol30_pct(bars: &[Bar]) -> Option<Decimal> {
    let from = bars.len().saturating_sub(VOL_MINUTES);
    let changes: Vec<Decimal> = (from..bars.len())
        .filter_map(|i| {
            let before = if i == 0 {
                bars[0].open
            } else {
                bars[i - 1].close
            };
            (before > Decimal::ZERO).then(|| bars[i].close / before - Decimal::ONE)
        })
        .collect();
    if changes.len() < VOL_MINUTES_LEAST {
        return None;
    }
    let mean_square = changes.iter().map(|c| c * c).sum::<Decimal>() / Decimal::from(changes.len());
    (mean_square * Decimal::from(MINUTES_A_YEAR))
        .sqrt()
        .map(|v| v * Decimal::ONE_HUNDRED)
}

/// A fund's figures. `open` is whether the session has opened; `price` is whether its quote is worth using.
fn fund_row(f: &Fund, open: bool, price: bool) -> FundRow {
    let today = if open { f.today } else { &[] };
    let r = stock_row(&StockFacts {
        daily: f.daily,
        today,
        quote: f.quote.filter(|_| price),
        ..StockFacts::default()
    });
    let closes: Vec<Decimal> = f.daily.iter().map(|b| b.close).collect();
    let then = closes.len().saturating_sub(SLOPE_SESSIONS);
    let change = |now: Option<Decimal>, then: Option<Decimal>| {
        now.zip(then)
            .filter(|(_, b)| !b.is_zero())
            .map(|(a, b)| (a - b) / b * Decimal::ONE_HUNDRED)
    };
    // The day's range against the 20 sessions before it; before the open, the last session's against its 20.
    let (day, before) = if open {
        (range_of(today), f.daily)
    } else {
        match f.daily.split_last() {
            Some((last, before)) => (Some(last.high - last.low), before),
            None => (None, f.daily),
        }
    };
    let ranges: Vec<Decimal> = before.iter().map(|b| b.high - b.low).collect();
    FundRow {
        last: r.last,
        chg_pct: r.chg_pct,
        vwap_dist_pct: r.vwap_dist_pct,
        ma20_dist_pct: r.ma20_dist_pct,
        ma20_slope_pct: change(sma(&closes, 20), sma(&closes[..then], 20)),
        ma50_dist_pct: r.ma50_dist_pct,
        ma200_dist_pct: change(r.last, sma(&closes, 200)),
        vol30_pct: vol30_pct(today),
        range_x: day
            .zip(sma(&ranges, 20))
            .filter(|(_, avg)| !avg.is_zero())
            .map(|(d, avg)| d / avg),
    }
}

/// The label from the figures: the design's rules, version 1, in their order. A figure that can't be there yet
/// (VWAP before the first bar) holds no rule back.
fn label(spy: &FundRow, breadth: Breadth) -> Regime {
    let at_least = |v: Option<Decimal>, x: i64| v.is_some_and(|v| v >= Decimal::from(x));
    let (up, down) = (
        |v: Option<Decimal>| v.is_some_and(|v| v > Decimal::ZERO),
        |v: Option<Decimal>| v.is_some_and(|v| v < Decimal::ZERO),
    );
    let falling_hard = spy.chg_pct.is_some_and(|c| c <= Decimal::new(-15, 1));
    let few_up = breadth.pct().is_none_or(|p| p < Decimal::from(20));
    if falling_hard && few_up {
        Regime::RiskOff
    } else if at_least(spy.vol30_pct, 30) || at_least(spy.range_x, 2) {
        Regime::HighVol
    } else if (spy.vwap_dist_pct.is_none() || up(spy.vwap_dist_pct))
        && up(spy.ma20_dist_pct)
        && up(spy.ma20_slope_pct)
    {
        Regime::TrendUp
    } else if (spy.vwap_dist_pct.is_none() || down(spy.vwap_dist_pct))
        && down(spy.ma20_dist_pct)
        && down(spy.ma20_slope_pct)
    {
        Regime::TrendDown
    } else {
        Regime::Range
    }
}

/// One look at the market at `now`. `open` is whether the session has opened, and `last_session` the date of the
/// session before it, which the daily bars must reach.
pub fn read(
    now: DateTime<Utc>,
    open: bool,
    last_session: Option<NaiveDate>,
    spy: &Fund,
    qqq: &Fund,
    breadth: Breadth,
) -> Market {
    let fresh = |f: &Fund| f.seen.is_some_and(|t| now - t <= FRESH);
    let missing = [(FUNDS[0], spy), (FUNDS[1], qqq)]
        .into_iter()
        .find_map(|(name, f)| {
            if f.daily.len() < DAILY_NEEDED {
                return Some(format!(
                    "{name} has {} daily bars, and the label needs {DAILY_NEEDED}",
                    f.daily.len()
                ));
            }
            let reaches = f.daily.last().map(|b| b.start.date_naive());
            if let (Some(have), Some(want)) = (reaches, last_session)
                && have < want
            {
                return Some(format!("{name}'s daily bars end on {have}, not {want}"));
            }
            (open && !fresh(f)).then(|| match f.seen {
                Some(_) => format!("{name} has had no price for over 2 minutes"),
                None => format!("no price for {name} has come in"),
            })
        });
    let (spy, qqq) = (
        fund_row(spy, open, open || fresh(spy)),
        fund_row(qqq, open, open || fresh(qqq)),
    );
    Market {
        at: now,
        regime: match missing {
            Some(_) => Regime::Unknown,
            None => label(&spy, breadth),
        },
        missing,
        open,
        spy,
        qqq,
        breadth,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, TimeZone};
    use domain::{PriceLabel, Symbol};

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    /// 9:30 in New York on Tuesday 1 December 2026.
    fn open_at() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 1, 14, 30, 0).unwrap()
    }

    fn bar(
        start: DateTime<Utc>,
        seconds: u32,
        o: Decimal,
        h: Decimal,
        l: Decimal,
        c: Decimal,
    ) -> Bar {
        Bar {
            symbol: Symbol::new("SPY").unwrap(),
            start,
            seconds,
            open: o,
            high: h,
            low: l,
            close: c,
            volume: d("1000"),
            label: PriceLabel::Live,
        }
    }

    /// `n` daily bars up to 30 November, each 4 dollars from low to high, closing `step` further each day and at
    /// `last` on the last.
    fn daily(n: i64, last: &str, step: &str) -> Vec<Bar> {
        (0..n)
            .map(|i| {
                let c = d(last) - d(step) * Decimal::from(n - 1 - i);
                let start = open_at() - Duration::days(n - i);
                bar(start, 23_400, c, c + d("2"), c - d("2"), c)
            })
            .collect()
    }

    /// Closed 1-minute bars from the open, one a price, each from the close before it.
    fn minutes(from: &str, closes: &[&str]) -> Vec<Bar> {
        let mut before = d(from);
        closes
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let c = d(c);
                let (o, start) = (before, open_at() + Duration::minutes(i as i64));
                before = c;
                bar(start, 60, o, o.max(c), o.min(c), c)
            })
            .collect()
    }

    fn quote(last: &str) -> Quote {
        Quote {
            symbol: Symbol::new("SPY").unwrap(),
            bid: d(last) - d("0.01"),
            ask: d(last) + d("0.01"),
            bid_size: d("100"),
            ask_size: d("100"),
            last: Some(d(last)),
            at: open_at(),
            label: PriceLabel::Live,
        }
    }

    fn monday() -> Option<NaiveDate> {
        NaiveDate::from_ymd_opt(2026, 11, 30)
    }

    const HALF_UP: Breadth = Breadth { above: 5, of: 10 };

    /// The label with both funds alike, `minutes` after the open.
    fn at(now: DateTime<Utc>, daily: &[Bar], today: &[Bar], breadth: Breadth) -> Market {
        let f = Fund {
            daily,
            today,
            quote: None,
            seen: Some(now),
        };
        read(now, true, monday(), &f, &f, breadth)
    }

    #[test]
    fn the_long_run_trend_is_the_last_close_against_the_200_day_average() {
        // 150 days at 100, 49 at `then`, and the last. The 50-day average would say the opposite each time.
        let days = |then: &str, last: &str| {
            let mut bars = daily(200, "100", "0");
            bars[150..].iter_mut().for_each(|b| b.close = d(then));
            bars[199].close = d(last);
            bars
        };
        let last_session = NaiveDate::from_ymd_opt(2026, 11, 30);
        assert_eq!(long_run_up(&days("120", "110"), last_session), Some(true));
        assert_eq!(long_run_up(&days("80", "90"), last_session), Some(false));
        let level = days("100", "100");
        assert_eq!(long_run_up(&level, last_session), Some(false), "not above");
        // Not known from fewer days, or from bars that end before the last session.
        let up = days("120", "110");
        assert_eq!(long_run_up(&up[1..], last_session), None);
        assert_eq!(long_run_up(&up, NaiveDate::from_ymd_opt(2026, 12, 1)), None);
        assert_eq!(long_run_up(&[], last_session), None);
    }

    #[test]
    fn each_rule_gives_its_label_and_an_earlier_one_goes_first() {
        let now = open_at() + Duration::minutes(3);
        let (rising, falling) = (daily(60, "600", "1"), daily(60, "600", "-1"));
        // 601 is above the session's VWAP and the rising average of the last 20 closes, 590.5.
        let up = minutes("600", &["600", "600.5", "601"]);
        assert_eq!(at(now, &rising, &up, HALF_UP).regime, Regime::TrendUp);
        // The same prices over a falling average, from 660 down to 600: below it, but above VWAP.
        assert_eq!(at(now, &falling, &up, HALF_UP).regime, Regime::Range);
        let down = minutes("600", &["600", "599.5", "599"]);
        assert_eq!(at(now, &falling, &down, HALF_UP).regime, Regime::TrendDown);
        // Above a rising average but below VWAP.
        assert_eq!(at(now, &rising, &down, HALF_UP).regime, Regime::Range);
        // 8 dollars from low to high, against 4 a day: twice the average, and it goes before the trend.
        let wide = minutes("600", &["597", "601", "605"]);
        assert_eq!(at(now, &rising, &wide, HALF_UP).regime, Regime::HighVol);
        // Down 1.5% exactly, with 1 stock in 10 above its VWAP: it goes before the range.
        let fall = minutes("600", &["597", "594", "591"]);
        let few = Breadth { above: 1, of: 10 };
        assert_eq!(at(now, &rising, &fall, few).regime, Regime::RiskOff);
        // With 2 in 10 it isn't risk off, nor with a smaller fall.
        let some = Breadth { above: 2, of: 10 };
        assert_eq!(at(now, &rising, &fall, some).regime, Regime::HighVol);
        let less = minutes("600", &["597", "594", "591.1"]);
        assert_eq!(at(now, &rising, &less, few).regime, Regime::HighVol);
        // No stock to tell by leaves the fall itself.
        let none = Breadth { above: 0, of: 0 };
        assert_eq!(at(now, &rising, &fall, none).regime, Regime::RiskOff);
    }

    #[test]
    fn the_figures_are_what_the_prompt_says_they_are() {
        let now = open_at() + Duration::minutes(3);
        let days = daily(220, "600", "1");
        let m = at(now, &days, &minutes("600", &["600", "603", "606"]), HALF_UP);
        let two = |v: Option<Decimal>| v.map(|v| v.round_dp(2));
        assert_eq!(m.spy.last, Some(d("606")));
        assert_eq!(m.spy.chg_pct, Some(d("1")));
        // VWAP of three bars of one size, whose typical prices are 600, 602 and 605.
        assert_eq!(two(m.spy.vwap_dist_pct), Some(d("0.61")));
        // The averages: 590.5 over 20 closes, five sessions before 585.5; 575.5 over 50; 500.5 over 200.
        assert_eq!(two(m.spy.ma20_dist_pct), Some(d("2.62")));
        assert_eq!(two(m.spy.ma20_slope_pct), Some(d("0.85")));
        assert_eq!(two(m.spy.ma50_dist_pct), Some(d("5.30")));
        assert_eq!(two(m.spy.ma200_dist_pct), Some(d("21.08")));
        // 600 to 606 against 4 dollars a day.
        assert_eq!(m.spy.range_x, Some(d("1.5")));
        assert_eq!(
            m.spy.vol30_pct, None,
            "three minutes say nothing about half an hour"
        );
        assert_eq!(m.qqq, m.spy);
        let columns: Vec<&str> = m.spy.figures().iter().map(|f| f.0).collect();
        assert_eq!(FUND_COLUMNS, format!("symbol,{}", columns.join(",")));
        assert_eq!(
            m.to_json(),
            json!({
                "at": "2026-12-01T14:33:00.000Z",
                "regime": "TREND_UP",
                "missing": null,
                "open": true,
                "SPY": {
                    "last": "606.00", "chg_pct": "1.00", "vwap_dist_pct": "0.61", "ma20_dist_pct": "2.62",
                    "ma20_slope_pct": "0.85", "ma50_dist_pct": "5.30", "ma200_dist_pct": "21.08",
                    "vol30_pct": null, "range_x": "1.50",
                },
                "QQQ": {
                    "last": "606.00", "chg_pct": "1.00", "vwap_dist_pct": "0.61", "ma20_dist_pct": "2.62",
                    "ma20_slope_pct": "0.85", "ma50_dist_pct": "5.30", "ma200_dist_pct": "21.08",
                    "vol30_pct": null, "range_x": "1.50",
                },
                "breadth": { "above": 5, "of": 10 },
            })
        );
        // 60 days of history have no 200-day average, and the label doesn't need one.
        let m = at(
            now,
            &daily(60, "600", "1"),
            &minutes("600", &["600", "601"]),
            HALF_UP,
        );
        assert_eq!((m.regime, m.spy.ma200_dist_pct), (Regime::TrendUp, None));
    }

    #[test]
    fn half_an_hour_of_sharp_minutes_is_high_volatility() {
        let days = daily(60, "600", "1");
        // Up and down by the same share each minute: that share, times the square root of a year's minutes, is
        // the volatility. 0.1% a minute is 31.3% a year; 0.09% is 28.2%.
        let swing = |share: &str, n: usize| {
            let up = d("600") * (Decimal::ONE + d(share));
            let closes: Vec<String> = (0..n)
                .map(|i| if i % 2 == 0 { up } else { d("600") }.to_string())
                .collect();
            minutes(
                "600",
                &closes.iter().map(String::as_str).collect::<Vec<_>>(),
            )
        };
        let now = open_at() + Duration::minutes(40);
        let m = at(now, &days, &swing("0.001", 40), HALF_UP);
        assert_eq!(m.spy.vol30_pct.map(|v| v.round_dp(1)), Some(d("31.3")));
        assert_eq!(m.regime, Regime::HighVol);
        let m = at(now, &days, &swing("0.0009", 40), HALF_UP);
        assert_eq!(m.spy.vol30_pct.map(|v| v.round_dp(1)), Some(d("28.2")));
        assert_ne!(m.regime, Regime::HighVol);
        // 20 minutes are enough to tell, 19 aren't, and only the last 30 count.
        assert!(
            at(now, &days, &swing("0.001", 20), HALF_UP)
                .spy
                .vol30_pct
                .is_some()
        );
        assert!(
            at(now, &days, &swing("0.001", 19), HALF_UP)
                .spy
                .vol30_pct
                .is_none()
        );
        let mut calm = swing("0.001", 10);
        calm.extend(swing("0", 30).into_iter().map(|b| Bar {
            start: b.start + Duration::minutes(10),
            open: d("600"),
            ..b
        }));
        assert_eq!(vol30_pct(&calm), Some(Decimal::ZERO));
    }

    #[test]
    fn before_the_open_the_label_comes_from_the_daily_bars_and_the_pre_market_price() {
        let nine = open_at() - Duration::minutes(30);
        let days = daily(60, "600", "1");
        // Bars from before the open are there, as a line taken early gives them, and don't count.
        let early = minutes("600", &["500", "700"]);
        let q = quote("603");
        let look = |days: &[Bar], q: Option<&Quote>, seen: Option<DateTime<Utc>>, b: Breadth| {
            let f = Fund {
                daily: days,
                today: &early,
                quote: q,
                seen,
            };
            read(nine, false, monday(), &f, &f, b)
        };
        let m = look(&days, Some(&q), Some(nine), HALF_UP);
        assert_eq!((m.regime, m.open), (Regime::TrendUp, false));
        assert_eq!(
            (m.spy.last, m.spy.chg_pct),
            (Some(d("603")), Some(d("0.5")))
        );
        assert_eq!((m.spy.vwap_dist_pct, m.spy.vol30_pct), (None, None));
        assert_eq!(
            m.spy.range_x,
            Some(d("1")),
            "the last session's range, like the 20 before it"
        );
        // No pre-market price, or an old one: the last close still says which way the days went.
        for (q, seen) in [(None, None), (Some(&q), Some(nine - Duration::minutes(3)))] {
            let m = look(&days, q, seen, HALF_UP);
            assert_eq!(m.regime, Regime::TrendUp);
            assert_eq!((m.spy.last, m.spy.chg_pct), (Some(d("600")), None));
            assert_eq!(m.missing, None);
        }
        let falling = daily(60, "600", "-1");
        assert_eq!(
            look(&falling, None, None, HALF_UP).regime,
            Regime::TrendDown
        );
        // Down 2% before the open with no approved stock up.
        let low = quote("588");
        let none_up = Breadth { above: 0, of: 10 };
        assert_eq!(
            look(&days, Some(&low), Some(nine), none_up).regime,
            Regime::RiskOff
        );
        // A wild session yesterday.
        let mut wild = daily(60, "600", "1");
        let last = wild.last_mut().unwrap();
        (last.high, last.low) = (d("604"), d("596"));
        assert_eq!(look(&wild, None, None, HALF_UP).regime, Regime::HighVol);
    }

    #[test]
    fn without_the_funds_prices_the_label_is_unknown_and_says_what_is_missing() {
        let now = open_at() + Duration::minutes(10);
        let days = daily(60, "600", "1");
        let up = minutes("600", &["600", "601"]);
        let fund = |daily, seen| Fund {
            daily,
            today: &up,
            quote: None,
            seen,
        };
        let fine = fund(&days[..], Some(now));
        let old = Some(now - Duration::seconds(121));
        let why = |spy: &Fund, qqq: &Fund| {
            let m = read(now, true, monday(), spy, qqq, HALF_UP);
            assert_eq!(
                m.regime.code(),
                if m.missing.is_some() {
                    "UNKNOWN"
                } else {
                    "TREND_UP"
                }
            );
            m.missing
        };
        assert_eq!(why(&fine, &fine), None);
        assert_eq!(
            why(&fund(&days, Some(now - Duration::seconds(120))), &fine),
            None,
            "2 minutes are still fresh"
        );
        assert_eq!(
            why(&fund(&days, old), &fine).unwrap(),
            "SPY has had no price for over 2 minutes"
        );
        assert_eq!(
            why(&fine, &fund(&days, None)).unwrap(),
            "no price for QQQ has come in"
        );
        assert_eq!(
            why(&fund(&days[..24], Some(now)), &fine).unwrap(),
            "SPY has 24 daily bars, and the label needs 25"
        );
        assert_eq!(
            why(&fund(&days[35..], Some(now)), &fine),
            None,
            "25 are enough"
        );
        assert_eq!(
            why(&fine, &fund(&days[..59], Some(now))).unwrap(),
            "QQQ's daily bars end on 2026-11-29, not 2026-11-30"
        );
        assert_eq!(
            why(&Fund::default(), &fine).unwrap(),
            "SPY has 0 daily bars, and the label needs 25"
        );
    }
}
