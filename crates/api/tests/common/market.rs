//! A small market for the backtest tests: three stocks with seventy sessions of daily bars, ten sessions of flat
//! 1-minute volumes, then five built sessions, Monday 16 to Friday 20 November 2026.

use api::backend::{MemoryBackend, PriceBar, StoredBar, StoredStock};
use api::types::{Interval, Stock};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use domain::{Bar, PriceLabel, Symbol};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::str::FromStr;
use testkit::{DaySpec, SymbolSpec};
use uuid::Uuid;

pub const SYMBOLS: [&str; 3] = ["AAPL", "MSFT", "NVDA"];
pub const BASE: u128 = 0xA000_0000_0000_4000_8000_0000_0000_0000;

pub fn d(x: &str) -> Decimal {
    Decimal::from_str(x).unwrap()
}

pub fn date(m: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, m, day).unwrap()
}

/// The sessions run: Monday 16 to Friday 20 November 2026.
pub fn run_dates() -> Vec<NaiveDate> {
    (16..=20).map(|day| date(11, day)).collect()
}

pub fn session(day: NaiveDate) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
    calendar::Calendar::nyse()
        .day(day)
        .unwrap()
        .session()
        .map(|s| (s.open, s.close))
}

/// The `n` sessions before `day`, oldest first.
pub fn before(day: NaiveDate, n: usize) -> Vec<NaiveDate> {
    let mut out = Vec::new();
    let mut at = day;
    while out.len() < n {
        at = at.pred_opt().unwrap();
        if session(at).is_some() {
            out.push(at);
        }
    }
    out.reverse();
    out
}

pub fn base(s: &str) -> Decimal {
    match s {
        "AAPL" => d("150"),
        "MSFT" => d("400"),
        _ => d("120"),
    }
}

/// What the market data store holds: each stock's 1-minute bars and daily bars by date.
#[derive(Default, Clone)]
pub struct Market {
    pub minutes: BTreeMap<&'static str, Vec<Bar>>,
    pub daily: BTreeMap<&'static str, BTreeMap<NaiveDate, PriceBar>>,
}

pub fn price_bar(
    start: DateTime<Utc>,
    o: Decimal,
    h: Decimal,
    l: Decimal,
    c: Decimal,
    v: Decimal,
) -> PriceBar {
    PriceBar {
        start_utc: start,
        open: o,
        high: h,
        low: l,
        close: c,
        volume: v,
        label: "HISTORICAL".into(),
    }
}

pub fn midnight(day: NaiveDate) -> DateTime<Utc> {
    day.and_hms_opt(0, 0, 0).unwrap().and_utc()
}

/// Seventy sessions of an orderly uptrend, ten of them with flat 1-minute volumes, then five built sessions.
pub fn market() -> Market {
    let mut m = Market::default();
    let first = run_dates()[0];
    let earlier = before(first, 70);
    for s in SYMBOLS {
        for (i, day) in earlier.iter().enumerate() {
            let close = base(s) * (Decimal::ONE - Decimal::new(70 - i as i64, 3));
            m.daily.entry(s).or_default().insert(
                *day,
                price_bar(
                    midnight(*day),
                    close - d("0.20"),
                    close + d("0.50"),
                    close - d("1.00"),
                    close,
                    Decimal::from(3_900_000),
                ),
            );
            if i >= 60 {
                let (open, close_at) = session(*day).unwrap();
                let n = (close_at - open).num_minutes();
                for minute in 0..n {
                    m.minutes.entry(s).or_default().push(Bar {
                        symbol: Symbol::new(s).unwrap(),
                        start: open + Duration::minutes(minute),
                        seconds: 60,
                        open: close,
                        high: close,
                        low: close,
                        close,
                        volume: Decimal::from(10_000),
                        label: PriceLabel::Historical,
                    });
                }
            }
        }
    }
    let mut opens = [14_940_i64, 39_840, 11_950];
    for (i, day) in run_dates().iter().enumerate() {
        let (open, close) = session(*day).unwrap();
        let symbols = SYMBOLS
            .iter()
            .zip(&opens)
            .map(|(name, open)| {
                let mut spec = SymbolSpec::new(name, *open);
                spec.volatility_bp = if *name == "NVDA" { 4 } else { 12 };
                spec
            })
            .collect();
        let built = DaySpec {
            open,
            close,
            bar_seconds: 60,
            seed: 7 + i as u64,
            symbols,
        }
        .build();
        for (n, s) in SYMBOLS.iter().enumerate() {
            let bars: Vec<Bar> = built
                .bars()
                .filter(|b| b.symbol.as_str() == *s)
                .cloned()
                .collect();
            let last = bars.last().unwrap();
            opens[n] = (last.close * Decimal::ONE_HUNDRED).try_into().unwrap();
            m.daily.entry(s).or_default().insert(
                *day,
                price_bar(
                    midnight(*day),
                    bars[0].open,
                    bars.iter().map(|b| b.high).max().unwrap(),
                    bars.iter().map(|b| b.low).min().unwrap(),
                    last.close,
                    bars.iter().map(|b| b.volume).sum(),
                ),
            );
            m.minutes.entry(s).or_default().extend(bars);
        }
    }
    m
}

pub fn id_of(s: &str) -> Uuid {
    let n = SYMBOLS.iter().position(|x| *x == s).unwrap() as u128;
    Uuid::from_u128(BASE + n + 1)
}

pub fn store(b: &MemoryBackend, m: &Market) {
    let mut mem = b.0.lock().unwrap();
    for s in SYMBOLS {
        mem.stocks.push(StoredStock {
            stock: Stock {
                instrument_id: id_of(s),
                symbol: s.into(),
                exchange: "NASDAQ".into(),
                currency: "USD".into(),
                name: None,
            },
            sec_type: "STK".into(),
            active: true,
        });
        for bar in m.daily.get(s).into_iter().flat_map(|d| d.values()) {
            mem.bars.push(StoredBar {
                instrument_id: id_of(s),
                interval: Interval::OneDay,
                bar: bar.clone(),
            });
        }
        for b in m.minutes.get(s).into_iter().flatten() {
            mem.bars.push(StoredBar {
                instrument_id: id_of(s),
                interval: Interval::OneMinute,
                bar: price_bar(b.start, b.open, b.high, b.low, b.close, b.volume),
            });
        }
    }
}

/// (strategy code, parameters) for each stock: loose enough to trade on built prices.
pub fn chosen(s: &str) -> (&'static str, Vec<(&'static str, &'static str)>) {
    match s {
        "AAPL" => (
            "ORB",
            vec![
                ("range_minutes", "5"),
                ("rel_volume", "1.0"),
                ("deadline_minute", "270"),
                ("max_stop_pct", "3.0"),
            ],
        ),
        "MSFT" => (
            "VWAP_RECLAIM",
            vec![
                ("min_minutes_below", "5"),
                ("rel_volume", "1.0"),
                ("max_stop_pct", "3.0"),
            ],
        ),
        _ => (
            "BREAKOUT_SWING",
            vec![
                ("near_high_pct", "5"),
                ("rel_volume", "1.0"),
                ("atr_mult", "2.0"),
                ("max_days", "5"),
            ],
        ),
    }
}

pub fn request(symbols: &[&str], from: NaiveDate, to: NaiveDate) -> Value {
    let stocks: Vec<Value> = symbols
        .iter()
        .map(|s| {
            let (strategy, params) = chosen(s);
            let params: BTreeMap<&str, &str> = params.into_iter().collect();
            json!({"symbol": s, "strategy": strategy, "params": params})
        })
        .collect();
    json!({
        "from": from, "to": to, "startingCapitalCad": "100000", "usdCad": "1.4000", "stocks": stocks,
    })
}
