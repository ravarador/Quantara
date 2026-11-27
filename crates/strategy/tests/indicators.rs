//! The indicators against values worked out by hand.
mod common;
use common::*;
use rust_decimal::Decimal;
use strategy::indicators::{Daily, Session, atr, highest_high, rsi, sma, true_range};

/// 50 rising days (closes 100 to 149, each day's range 1 either side of the close), then three falls of 2.
fn trend_then_pullback() -> Vec<domain::Bar> {
    let mut rows: Vec<_> = (0..50)
        .map(|i| {
            let c = Decimal::from(100 + i);
            (c + Decimal::ONE, c - Decimal::ONE, c)
        })
        .collect();
    for c in [147, 145, 143] {
        let c = Decimal::from(c);
        rows.push((c + Decimal::ONE, c - Decimal::ONE, c));
    }
    daily(&rows)
}

#[test]
fn moving_averages() {
    let v: Vec<Decimal> = ["1", "2", "3", "4", "10"].iter().map(|s| d(s)).collect();
    assert_eq!(sma(&v, 5), Some(d("4")));
    assert_eq!(sma(&v, 2), Some(d("7")));
    assert_eq!(sma(&v, 6), None, "not enough values");
    assert_eq!(sma(&v, 0), None);
}

#[test]
fn rsi_by_wilders_smoothing() {
    let closes: Vec<Decimal> = trend_then_pullback().iter().map(|b| b.close).collect();
    // Gains of 1 a day keep the averages at gain 1 and loss 0. Each fall of 2 then halves the gain average and
    // averages the loss in: (0.5, 1), (0.25, 1.5), (0.125, 1.75). RS is 1/14, so RSI is 100 - 100 x 14/15.
    assert_eq!(rsi(&closes, 2).unwrap().round_dp(10), d("6.6666666667"));
    assert_eq!(
        rsi(&closes[..52], 2).unwrap().round_dp(10),
        d("14.2857142857"),
        "after two falls: 100 / 7"
    );
    assert_eq!(rsi(&closes[..50], 2), Some(d("100")), "no losses");
    let flat = vec![d("10"); 5];
    assert_eq!(rsi(&flat, 2), Some(d("50")), "no change at all");
    assert_eq!(rsi(&closes[..2], 2), None, "needs n + 1 closes");
    // Over 3, where Wilder's (average x 2 + change) / 3 differs from a plain halving. Changes +1, +1, -1 seed the
    // averages at 2/3 and 1/3; then +2 makes them 10/9 and 2/9. RS is 5, so RSI is 100 - 100/6.
    let v: Vec<Decimal> = ["10", "11", "12", "11", "13"]
        .iter()
        .map(|s| d(s))
        .collect();
    assert_eq!(rsi(&v, 3).unwrap().round_dp(10), d("83.3333333333"));
}

#[test]
fn true_range_and_atr() {
    let b = |h: &str, l: &str| bar_at("10").clone_with(d(h), d(l));
    assert_eq!(true_range(&b("11", "9"), d("10")), d("2"), "its own range");
    assert_eq!(true_range(&b("11", "10.5"), d("8")), d("3"), "a gap up");
    assert_eq!(true_range(&b("9", "8.5"), d("12")), d("3.5"), "a gap down");

    let days = trend_then_pullback();
    // Rising days have a true range of 2; each fall of 2 has 3 (from the previous close to the new low). The first
    // ATR is 2, then (2 x 13 + 3) / 14 three times: 29/14, 419/196, 6035/2744.
    assert_eq!(
        atr(&days, 14).unwrap().round_dp(10),
        (d("6035") / d("2744")).round_dp(10)
    );
    assert_eq!(atr(&days[..15], 14), Some(d("2")));
    assert_eq!(atr(&days[..14], 14), None, "needs n + 1 bars");
    // Over 2, with different true ranges: 1, 2 and 1. The first ATR is their mean (1.5), then (1.5 + 1) / 2.
    let four = daily(&[
        (d("10"), d("9"), d("10")),
        (d("11"), d("10"), d("11")),
        (d("13"), d("11"), d("12")),
        (d("12"), d("11"), d("11.5")),
    ]);
    assert_eq!(atr(&four, 2), Some(d("1.25")));
    assert_eq!(atr(&four[..3], 2), Some(d("1.5")));
    assert_eq!(highest_high(&days, 20), Some(d("150")));
    assert_eq!(highest_high(&days[..3], 20), None);
}

#[test]
fn the_daily_figures_come_from_earlier_days() {
    let f = Daily::from_bars(&trend_then_pullback());
    assert_eq!(f.prev_close, Some(d("143")));
    // The last 50 closes: 103 to 149, then 147, 145 and 143.
    assert_eq!(f.sma50, Some(d("127.14")));
    // The last 20: 133 to 149, then 147, 145 and 143.
    assert_eq!(f.sma20, Some(d("141.6")));
    // The last 5: 148, 149, 147, 145 and 143.
    assert_eq!(f.sma5, Some(d("146.4")));
    assert_eq!(f.high20, Some(d("150")));
    assert_eq!(Daily::from_bars(&[]), Daily::default());
}

#[test]
fn session_vwap_and_relative_volume() {
    let day = bars(&[
        ("100.00", "100.50", "99.80", "100.20", 1000),
        ("100.20", "100.60", "100.00", "100.40", 1000),
        ("100.40", "100.70", "100.10", "100.30", 1000),
        ("100.30", "100.50", "99.90", "100.00", 1000),
        ("100.00", "100.40", "99.90", "100.30", 1000),
        ("100.30", "100.80", "100.20", "100.75", 1000),
        ("100.75", "101.00", "100.60", "100.90", 2000),
    ]);
    let mut s = Session::new(Daily::default(), flat_volume_history());
    let mut last = None;
    for (i, b) in day.iter().enumerate() {
        last = Some(s.next(b, i as u32 + 1, false));
    }
    let f = last.unwrap();
    // Typical prices (H + L + C) / 3 sum to 1,805.35 / 3 for the first six bars, at 1,000 shares each, and 302.50 / 3
    // for the last at 2,000: 2,410.35 / 3 x 1,000 over 8,000 shares is 100.43125.
    assert_eq!(f.vwap.unwrap().round_dp(10), d("100.43125"));
    assert_eq!(f.rel_volume, Some(d("2")));
    assert_eq!(f.minute, 7);

    // Nine sessions of history, or a session without that minute (an early close), give no relative volume.
    let mut short = Session::new(Daily::default(), vec![vec![Decimal::from(1000); 390]; 9]);
    assert_eq!(short.next(&day[0], 1, false).rel_volume, None);
    let mut early = flat_volume_history();
    early[9].truncate(210);
    let mut s = Session::new(Daily::default(), early);
    assert_eq!(s.next(&day[0], 210, false).rel_volume, Some(d("1")));
    assert_eq!(s.next(&day[1], 211, false).rel_volume, None);
}

trait CloneWith {
    fn clone_with(&self, high: Decimal, low: Decimal) -> Self;
}

impl CloneWith for domain::Bar {
    fn clone_with(&self, high: Decimal, low: Decimal) -> Self {
        domain::Bar {
            high,
            low,
            ..self.clone()
        }
    }
}
