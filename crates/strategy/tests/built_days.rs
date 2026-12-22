//! Every strategy on synthetic days: the same input always gives the same signals, and every entry keeps the
//! rules (a stop below the price, a target above it, inside the strategy's window, at most once a day).
mod common;
use chrono::Duration;
use common::*;
use domain::{Bar, Signal, Strategy};
use rust_decimal::Decimal;
use strategy::*;
use testkit::{DaySpec, SymbolSpec};

fn built(seed: u64, open_cents: i64) -> Vec<Bar> {
    DaySpec {
        open: open(),
        close: open() + Duration::minutes(390),
        bar_seconds: 60,
        seed,
        symbols: vec![SymbolSpec {
            volatility_bp: 8,
            ..SymbolSpec::new("TEST", open_cents)
        }],
    }
    .build()
    .bars()
    .cloned()
    .collect()
}

/// Runs each day twice, checks the two runs agree and every entry's prices, and returns the entries' minutes.
fn entries<S: Strategy>(p: &S::Params, history: &[Bar], open_cents: i64) -> Vec<u32> {
    let mut minutes = Vec::new();
    for seed in 0..20 {
        let day = built(seed, open_cents);
        let first = run::<S>(p, history, &day, Some(360), |_| None);
        assert_eq!(
            first,
            run::<S>(p, history, &day, Some(360), |_| None),
            "{} seed {seed}",
            S::CODE
        );
        let enters: Vec<_> = first
            .iter()
            .filter(|(_, s)| matches!(s, Signal::Enter { .. }))
            .collect();
        assert!(enters.len() <= 1, "{} seed {seed}: {enters:?}", S::CODE);
        for (minute, s) in enters {
            let close = day[*minute as usize - 1].close;
            let Signal::Enter { stop, target, .. } = s else {
                unreachable!()
            };
            assert!(
                *stop > Decimal::ZERO && *stop < close,
                "{} seed {seed}: {s:?} at {close}",
                S::CODE
            );
            assert!(
                target.is_none_or(|t| t > close),
                "{} seed {seed}: {s:?} at {close}",
                S::CODE
            );
            assert_eq!(stop.scale().min(2), stop.scale(), "whole cents");
            minutes.push(*minute);
        }
    }
    minutes
}

#[test]
fn orb_on_twenty_built_days() {
    let p = OrbParams {
        rel_volume: d("1.0"),
        max_stop_pct: d("3.0"),
        deadline_minute: d("270"),
        ..Orb::default_params()
    };
    let m = entries::<Orb>(&p, &[], 10_000);
    assert!(m.len() >= 5, "only {} entries", m.len());
    assert!(m.iter().all(|m| *m > 15 && *m < 270), "{m:?}");
}

#[test]
fn vwap_reclaim_on_twenty_built_days() {
    let p = VwapReclaimParams {
        rel_volume: d("1.0"),
        max_stop_pct: d("3.0"),
        deadline_minute: d("330"),
        ..VwapReclaim::default_params()
    };
    let m = entries::<VwapReclaim>(&p, &daily(&[(d("90"), d("90"), d("90"))]), 10_000);
    assert!(m.len() >= 5, "only {} entries", m.len());
    assert!(m.iter().all(|m| *m < 330), "{m:?}");
}

#[test]
fn trend_pullback_on_twenty_built_days() {
    // The uptrend-and-pullback history from the hand-worked tests, and days starting near its last close.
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
    let m = entries::<TrendPullback>(&TrendPullback::default_params(), &daily(&rows), 14_300);
    assert!(m.len() >= 5, "only {} entries", m.len());
    assert!(m.iter().all(|m| *m > 30), "{m:?}");
    // Version 2's setup is the same one.
    let p = TrendPullbackV2::default_params();
    assert_eq!(entries::<TrendPullbackV2>(&p, &daily(&rows), 14_300), m);
}

#[test]
fn breakout_swing_on_twenty_built_days() {
    let mut rows = vec![(d("101"), d("99"), d("100")); 50];
    rows.push((d("101"), d("99.50"), d("100.50")));
    let m = entries::<BreakoutSwing>(&BreakoutSwing::default_params(), &daily(&rows), 10_080);
    assert!(m.len() >= 5, "only {} entries", m.len());
    assert!(m.iter().all(|m| *m < 330), "{m:?}");
}

#[test]
fn a_new_session_starts_afresh() {
    // Two built days back to back through one state: each day can enter once.
    let p = OrbParams {
        rel_volume: d("1.0"),
        max_stop_pct: d("3.0"),
        ..Orb::default_params()
    };
    let (mut state, mut count) = (OrbState::default(), 0);
    for seed in 0..20 {
        let day = built(seed, 10_000);
        let mut f = strategy::indicators::Session::new(Default::default(), flat_volume_history());
        let mut today = 0;
        for b in &day {
            let minute = (b.end() - open()).num_minutes() as u32;
            let (next, s) = Orb::on_bar(&p, &state, b, &f.next(b, minute, false), None);
            state = next;
            today += s.len();
        }
        assert!(today <= 1);
        count += today;
    }
    assert!(count >= 5, "{count}");
}
