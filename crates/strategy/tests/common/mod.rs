//! Helpers for the strategy tests: hand-built bars, daily histories and a runner.
#![allow(dead_code)]

use chrono::{DateTime, Duration, TimeZone, Utc};
use domain::{Bar, Features, PositionView, PriceLabel, Signal, Strategy, Symbol};
use rust_decimal::Decimal;
use strategy::indicators::{Daily, Session};

pub fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}

/// 9:30 New York time on a winter day.
pub fn open() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 1, 14, 30, 0).unwrap()
}

/// 1-minute bars from (open, high, low, close, volume), the first starting at the open.
pub fn bars(rows: &[(&str, &str, &str, &str, u32)]) -> Vec<Bar> {
    rows.iter()
        .enumerate()
        .map(|(i, (o, h, l, c, v))| Bar {
            symbol: Symbol::new("TEST").unwrap(),
            start: open() + Duration::minutes(i as i64),
            seconds: 60,
            open: d(o),
            high: d(h),
            low: d(l),
            close: d(c),
            volume: Decimal::from(*v),
            label: PriceLabel::Simulated,
        })
        .collect()
}

/// A flat bar: open, high, low and close from one price, high and low 10 cents either side.
pub fn flat(c: &str, v: u32) -> (String, String, String, String, u32) {
    let p = d(c);
    let s = |x: Decimal| x.to_string();
    (s(p), s(p + d("0.10")), s(p - d("0.10")), s(p), v)
}

pub fn owned_bars(rows: &[(String, String, String, String, u32)]) -> Vec<Bar> {
    let r: Vec<(&str, &str, &str, &str, u32)> = rows
        .iter()
        .map(|(o, h, l, c, v)| (o.as_str(), h.as_str(), l.as_str(), c.as_str(), *v))
        .collect();
    bars(&r)
}

/// A daily bar from (high, low, close), with the open at the close.
pub fn daily(rows: &[(Decimal, Decimal, Decimal)]) -> Vec<Bar> {
    rows.iter()
        .enumerate()
        .map(|(i, (h, l, c))| Bar {
            symbol: Symbol::new("TEST").unwrap(),
            start: open() - Duration::days(400 - i as i64),
            seconds: 23_400,
            open: *c,
            high: *h,
            low: *l,
            close: *c,
            volume: Decimal::from(1_000_000),
            label: PriceLabel::Historical,
        })
        .collect()
}

/// Ten earlier sessions with 1,000 shares in every minute, so a bar's relative volume is its volume / 1,000.
pub fn flat_volume_history() -> Vec<Vec<Decimal>> {
    vec![vec![Decimal::from(1000); 390]; 10]
}

/// Runs a strategy over a session's bars with the shared indicators, as the engine will. `position` gives the
/// position, if any, as each bar closes. Returns each signal with the minute of the bar that produced it, counted
/// from the open to the bar's close.
pub fn run<S: Strategy>(
    params: &S::Params,
    daily_bars: &[Bar],
    session: &[Bar],
    hold_minute: Option<u32>,
    position: impl Fn(u32) -> Option<PositionView>,
) -> Vec<(u32, Signal)> {
    let mut features = Session::new(Daily::from_bars(daily_bars), flat_volume_history());
    let mut state = S::State::default();
    let mut out = Vec::new();
    for bar in session {
        // From the bar's own time, so a missing bar leaves a gap in the minutes.
        let minute = (bar.end() - open()).num_minutes() as u32;
        let f = features.next(bar, minute, hold_minute == Some(minute));
        let (next, signals) = S::on_bar(params, &state, bar, &f, position(minute).as_ref());
        state = next;
        out.extend(signals.into_iter().map(|s| (minute, s)));
    }
    out
}

/// One bar with hand-set features, for the branches that are easier to reach directly.
pub fn bar_at(close: &str) -> Bar {
    let c = d(close);
    Bar {
        symbol: Symbol::new("TEST").unwrap(),
        start: open(),
        seconds: 60,
        open: c,
        high: c,
        low: c,
        close: c,
        volume: Decimal::from(1000),
        label: PriceLabel::Simulated,
    }
}

pub fn features(minute: u32) -> Features {
    Features {
        minute,
        ..Features::default()
    }
}

pub fn position(avg_cost: &str, stop: &str, days_held: u32) -> PositionView {
    PositionView {
        symbol: Symbol::new("TEST").unwrap(),
        qty: Decimal::from(10),
        avg_cost: d(avg_cost),
        entry_strategy: "TEST",
        entry_version: 1,
        stop: Some(d(stop)),
        days_held,
        risk: d(avg_cost) - d(stop),
        highest_close: None,
    }
}

pub fn enter(stop: &str, target: Option<&str>, reason: &'static str) -> Signal {
    Signal::Enter {
        stop: d(stop),
        target: target.map(d),
        reason,
    }
}
