//! Each strategy's signals on days built by hand, against what the rules give when worked out on paper.
mod common;
use common::*;
use domain::{Signal, Strategy};
use rust_decimal::Decimal;
use strategy::*;

// ------------------------------------------------------------------ ORB

/// A 5-minute opening range of 100.70 to 99.80, a breakout on weak volume at minute 6, then on 2x volume at 7.
fn orb_day() -> Vec<domain::Bar> {
    bars(&[
        ("100.00", "100.50", "99.80", "100.20", 1000),
        ("100.20", "100.60", "100.00", "100.40", 1000),
        ("100.40", "100.70", "100.10", "100.30", 1000),
        ("100.30", "100.50", "99.90", "100.00", 1000),
        ("100.00", "100.40", "99.90", "100.30", 1000),
        ("100.30", "100.80", "100.20", "100.75", 1000),
        ("100.75", "101.00", "100.60", "100.90", 2000),
        ("100.90", "101.20", "100.80", "101.10", 3000),
    ])
}

fn orb(range: &str) -> OrbParams {
    OrbParams {
        range_minutes: d(range),
        ..Orb::default_params()
    }
}

#[test]
fn orb_enters_on_the_first_breakout_with_volume() {
    // Minute 6 closes above the range at 100.75 but on 1x volume. Minute 7 closes at 100.90, above VWAP
    // (100.43125) on 2x: stop at the low 99.80, risk 1.10 (1.09%, inside 1.5%), target 100.90 + 2 x 1.10.
    let s = run::<Orb>(&orb("5"), &[], &orb_day(), None, |_| None);
    assert_eq!(s, [(7, enter("99.80", Some("103.10"), "ORB_BREAKOUT"))]);
}

#[test]
fn orb_with_the_stop_at_the_midpoint() {
    // The midpoint of 100.70 and 99.80 is 100.25: risk 0.65, target 100.90 + 1.30.
    let p = OrbParams {
        stop_at_mid: d("1"),
        ..orb("5")
    };
    let s = run::<Orb>(&p, &[], &orb_day(), None, |_| None);
    assert_eq!(s, [(7, enter("100.25", Some("102.20"), "ORB_BREAKOUT"))]);
}

#[test]
fn orb_skips_a_stop_wider_than_the_maximum() {
    // At 1.0%: minute 7 risks 1.10 on 100.90 (1.09%), minute 8 risks 1.30 on 101.10 (1.29%).
    let p = OrbParams {
        max_stop_pct: d("1.0"),
        ..orb("5")
    };
    assert_eq!(run::<Orb>(&p, &[], &orb_day(), None, |_| None), []);
    // At 1.1%, minute 7 fits.
    let p = OrbParams {
        max_stop_pct: d("1.1"),
        ..orb("5")
    };
    assert_eq!(run::<Orb>(&p, &[], &orb_day(), None, |_| None).len(), 1);
}

#[test]
fn orb_needs_volume_a_whole_range_and_no_position() {
    let p = OrbParams {
        rel_volume: d("3.0"),
        ..orb("5")
    };
    // Only minute 8 has 3x volume.
    assert_eq!(
        run::<Orb>(&p, &[], &orb_day(), None, |_| None),
        [(8, enter("99.80", Some("103.70"), "ORB_BREAKOUT"))]
    );
    // A missing bar in the range (a halt in minute 3): no entry today.
    let mut gap = orb_day();
    gap.remove(2);
    assert_eq!((gap[1].end() - open()).num_minutes(), 2);
    assert_eq!((gap[2].end() - open()).num_minutes(), 4);
    assert_eq!(run::<Orb>(&orb("5"), &[], &gap, None, |_| None), []);
    // Already holding it.
    let held = run::<Orb>(&orb("5"), &[], &orb_day(), None, |_| {
        Some(position("100", "99", 1))
    });
    assert_eq!(held, []);
}

#[test]
fn orb_stops_at_its_deadline() {
    // The same range, then quiet bars inside it until a breakout at minute 30 (10:00).
    let mut rows: Vec<_> = orb_day()[..5]
        .iter()
        .map(|b| {
            (
                b.open.to_string(),
                b.high.to_string(),
                b.low.to_string(),
                b.close.to_string(),
                1000,
            )
        })
        .collect();
    rows.extend((6..30).map(|_| flat("100.30", 1000)));
    rows.push((
        "100.30".into(),
        "101.00".into(),
        "100.20".into(),
        "100.90".into(),
        2000,
    ));
    let day = owned_bars(&rows);
    let at = |deadline: &str| OrbParams {
        deadline_minute: d(deadline),
        ..orb("5")
    };
    assert_eq!(
        run::<Orb>(&at("30"), &[], &day, None, |_| None),
        [],
        "minute 30 is not before 30"
    );
    assert_eq!(
        run::<Orb>(&at("45"), &[], &day, None, |_| None),
        [(30, enter("99.80", Some("103.10"), "ORB_BREAKOUT"))]
    );
}

// ------------------------------------------------------------------ VWAP Reclaim

/// One bar above VWAP, five closes below it, then a close back above on 1.5x volume.
fn reclaim_day() -> Vec<domain::Bar> {
    bars(&[
        ("100.00", "100.20", "99.90", "100.10", 1000),
        ("100.10", "100.00", "99.75", "99.80", 1000),
        ("99.80", "99.85", "99.65", "99.70", 1000),
        ("99.70", "99.75", "99.55", "99.60", 1000),
        ("99.60", "99.70", "99.55", "99.65", 1000),
        ("99.65", "99.75", "99.60", "99.70", 1000),
        ("99.70", "100.10", "99.68", "100.05", 1500),
    ])
}

fn yesterday(close: &str) -> Vec<domain::Bar> {
    daily(&[(d(close), d(close), d(close))])
}

fn reclaim() -> VwapReclaimParams {
    VwapReclaimParams {
        min_minutes_below: d("5"),
        lookback_bars: d("5"),
        ..VwapReclaim::default_params()
    }
}

#[test]
fn vwap_reclaim_enters_after_five_minutes_below() {
    // Minute 7 closes at 100.05 above VWAP (99.802) on 1.5x, above yesterday's 99.00. The lowest low of the
    // last 5 bars is 99.55: risk 0.50 (0.50%, inside 1.0%), target 100.05 + 1.5 x 0.50.
    let s = run::<VwapReclaim>(
        &reclaim(),
        &yesterday("99.00"),
        &reclaim_day(),
        None,
        |_| None,
    );
    assert_eq!(s, [(7, enter("99.55", Some("100.80"), "VWAP_RECLAIM"))]);
}

#[test]
fn vwap_reclaim_needs_the_run_the_volume_and_yesterdays_close() {
    let none = |p: &VwapReclaimParams, prev: &str| {
        run::<VwapReclaim>(p, &yesterday(prev), &reclaim_day(), None, |_| None)
    };
    let longer = VwapReclaimParams {
        min_minutes_below: d("10"),
        ..reclaim()
    };
    assert_eq!(none(&longer, "99.00"), [], "only 5 minutes below");
    assert_eq!(
        none(&reclaim(), "100.10"),
        [],
        "not above yesterday's close"
    );
    let louder = VwapReclaimParams {
        rel_volume: d("1.6"),
        ..reclaim()
    };
    assert_eq!(none(&louder, "99.00"), [], "1.5x volume");
    let lookback = VwapReclaimParams {
        lookback_bars: d("10"),
        ..reclaim()
    };
    assert_eq!(none(&lookback, "99.00"), [], "fewer bars than the lookback");
    let tight = VwapReclaimParams {
        max_stop_pct: d("0.4"),
        ..reclaim()
    };
    assert_eq!(none(&tight, "99.00"), [], "risk 0.50%");
}

#[test]
fn vwap_reclaim_a_close_at_vwap_ends_the_run() {
    // Room for the 99.00 stop (1.49% of 100.50), so only the run decides.
    let p = VwapReclaimParams {
        max_stop_pct: d("2.0"),
        ..reclaim()
    };
    let f = |minute: u32, vwap: &str| domain::Features {
        vwap: Some(d(vwap)),
        rel_volume: Some(d("2")),
        prev_close: Some(d("90")),
        ..features(minute)
    };
    let mut state = VwapReclaimState::default();
    for m in 1..=5 {
        state = VwapReclaim::on_bar(&p, &state, &bar_at("99"), &f(m, "100"), None).0;
    }
    // Exactly at VWAP: the run of 5 ends without an entry, so the next close above it doesn't enter either.
    let (state, s) = VwapReclaim::on_bar(&p, &state, &bar_at("100"), &f(6, "100"), None);
    assert_eq!(s, []);
    let (_, s) = VwapReclaim::on_bar(&p, &state, &bar_at("100.50"), &f(7, "100"), None);
    assert_eq!(s, []);
}

// ------------------------------------------------------------------ Trend Pullback

/// 50 rising days (closes 100 to 149, ranges 1 either side), then three falls of 2 to 143: SMA 50 127.14, SMA 20
/// 141.6, RSI(2) 6.67, ATR 6035/2744 (about 2.1993).
fn pullback_history() -> Vec<domain::Bar> {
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

/// Flat at 143 until 10:00, a close above VWAP at 10:00 itself, then another at 10:01.
fn pullback_day() -> Vec<domain::Bar> {
    let mut rows: Vec<_> = (1..30).map(|_| flat("143.00", 1000)).collect();
    rows.push((
        "143.00".into(),
        "143.60".into(),
        "142.90".into(),
        "143.50".into(),
        1000,
    ));
    rows.push((
        "143.50".into(),
        "144.10".into(),
        "143.40".into(),
        "144.00".into(),
        1000,
    ));
    owned_bars(&rows)
}

#[test]
fn trend_pullback_enters_on_the_first_close_above_vwap_after_10() {
    // 10:00's close above VWAP doesn't count. At 10:01, 144.00: stop 144 - 1.5 x 2.19934 = 140.70098, so 140.70;
    // risk 3.30; target 144 + 2 x 3.30.
    let p = TrendPullback::default_params();
    let s = run::<TrendPullback>(&p, &pullback_history(), &pullback_day(), None, |_| None);
    assert_eq!(s, [(31, enter("140.70", Some("150.60"), "TREND_PULLBACK"))]);
}

#[test]
fn trend_pullback_needs_the_trend_and_a_low_rsi() {
    // After two falls RSI(2) is 14.29: above the default 10, below 15.
    let two_falls = &pullback_history()[..52];
    let with = |rsi_max: &str| TrendPullbackParams {
        rsi2_max: d(rsi_max),
        ..TrendPullback::default_params()
    };
    assert_eq!(
        run::<TrendPullback>(&with("10"), two_falls, &pullback_day(), None, |_| None),
        []
    );
    assert_eq!(
        run::<TrendPullback>(&with("15"), two_falls, &pullback_day(), None, |_| None).len(),
        1
    );
    // Without 51 days there is no SMA 50, so no trend.
    let short = &pullback_history()[3..];
    assert_eq!(
        run::<TrendPullback>(&with("30"), &short[..49], &pullback_day(), None, |_| None),
        []
    );
}

#[test]
fn trend_pullback_moves_the_stop_to_break_even_after_1r() {
    let p = TrendPullback::default_params();
    let held = position("144.00", "140.70", 2);
    let step = |close: &str, pos: &domain::PositionView| {
        TrendPullback::on_bar(
            &p,
            &TrendPullbackState::default(),
            &bar_at(close),
            &features(100),
            Some(pos),
        )
        .1
    };
    // Risk 3.30: break-even from 147.30.
    assert_eq!(step("147.29", &held), []);
    assert_eq!(
        step("147.30", &held),
        [Signal::MoveStop {
            stop: d("144.00"),
            reason: "BREAK_EVEN"
        }]
    );
    assert_eq!(
        step("150.00", &position("144.00", "144.00", 2)),
        [],
        "already at break-even"
    );
    // A cost of 144.004 (risk 3.304, break-even from 147.308): the stop goes up to 144.01, not down to 144.00.
    let odd = position("144.004", "140.70", 2);
    assert_eq!(step("147.30", &odd), []);
    assert_eq!(
        step("147.31", &odd),
        [Signal::MoveStop {
            stop: d("144.01"),
            reason: "BREAK_EVEN"
        }]
    );
    let off = TrendPullbackParams {
        breakeven_r: Decimal::ZERO,
        ..p.clone()
    };
    let (_, s) = TrendPullback::on_bar(
        &off,
        &TrendPullbackState::default(),
        &bar_at("150"),
        &features(100),
        Some(&held),
    );
    assert_eq!(s, [], "break-even off");
}

#[test]
fn multi_day_strategies_exit_on_their_last_day_at_the_hold_or_exit_time() {
    let due = domain::Features {
        hold_or_exit_due: true,
        ..features(360)
    };
    let exit = [Signal::Exit {
        reason: "TIME_STOP",
    }];
    let tp = TrendPullback::default_params();
    let bs = BreakoutSwing::default_params();
    for (days, f, want) in [
        (5, &due, &exit[..]),
        (4, &due, &[][..]),
        (5, &features(359), &[][..]),
    ] {
        let pos = position("100", "90", days);
        let (_, s) = TrendPullback::on_bar(&tp, &Default::default(), &bar_at("95"), f, Some(&pos));
        assert_eq!(s, want, "trend pullback, day {days}");
        let (_, s) = BreakoutSwing::on_bar(&bs, &Default::default(), &bar_at("95"), f, Some(&pos));
        assert_eq!(s, want, "breakout swing, day {days}");
    }
    // With max days 1, the entry day itself.
    let one = TrendPullbackParams {
        max_days: d("1"),
        ..tp
    };
    let (_, s) = TrendPullback::on_bar(
        &one,
        &Default::default(),
        &bar_at("95"),
        &due,
        Some(&position("100", "90", 1)),
    );
    assert_eq!(s, exit);
}

// ------------------------------------------------------------------ Trend Pullback, version 2

#[test]
fn trend_pullback_v2_enters_where_version_1_does_with_a_wider_stop_and_no_target() {
    // 10:01, at 144.00: the stop is 144 - 3 x 2.19934 = 137.40197, so 137.40.
    let p = TrendPullbackV2::default_params();
    let s = run::<TrendPullbackV2>(&p, &pullback_history(), &pullback_day(), None, |_| None);
    assert_eq!(s, [(31, enter("137.40", None, "STRONG_PULLBACK"))]);
    // After two falls RSI(2) is 14.29: too high for the default of 10, low enough for 15.
    let two_falls = &pullback_history()[..52];
    let with = |rsi_max: &str| TrendPullbackV2Params {
        rsi2_max: d(rsi_max),
        ..TrendPullbackV2::default_params()
    };
    let entries = |p: &TrendPullbackV2Params| {
        run::<TrendPullbackV2>(p, two_falls, &pullback_day(), None, |_| None).len()
    };
    assert_eq!((entries(&with("10")), entries(&with("15"))), (0, 1));
}

#[test]
fn trend_pullback_v2_buys_only_a_strong_stock_while_the_market_rises() {
    let p = TrendPullbackV2::default_params();
    let look = |strength: Option<&str>, market_up: Option<bool>| {
        TrendPullbackV2::may_enter(
            &p,
            &domain::Backdrop {
                strength: strength.map(d),
                market_up,
            },
        )
    };
    assert_eq!(look(Some("80.1"), Some(true)), Ok(()));
    assert_eq!(look(Some("100"), Some(true)), Ok(()));
    assert_eq!(
        look(Some("80"), Some(true)).unwrap_err(),
        "its strength is 80, and it must be over 80"
    );
    assert_eq!(
        look(Some("41.27"), Some(true)).unwrap_err(),
        "its strength is 41.3, and it must be over 80"
    );
    assert_eq!(
        look(None, Some(true)).unwrap_err(),
        "its strength isn't known today"
    );
    // The market goes first: while it falls, no stock's strength matters.
    assert_eq!(
        look(Some("99"), Some(false)).unwrap_err(),
        "the S&P 500 last closed under its 200-day average"
    );
    assert_eq!(
        look(Some("99"), None).unwrap_err(),
        "the S&P 500's 200-day average isn't known"
    );
    let lower = TrendPullbackV2Params {
        strength_min: d("70"),
        ..p.clone()
    };
    let at_75 = domain::Backdrop {
        strength: Some(d("75")),
        market_up: Some(true),
    };
    assert_eq!(TrendPullbackV2::may_enter(&lower, &at_75), Ok(()));
    assert!(TrendPullbackV2::may_enter(&p, &at_75).is_err());
    // The others go by the stock's own bars.
    let nothing = domain::Backdrop::default();
    assert_eq!(
        TrendPullback::may_enter(&TrendPullback::default_params(), &nothing),
        Ok(())
    );
    assert_eq!(Orb::may_enter(&Orb::default_params(), &nothing), Ok(()));
}

#[test]
fn trend_pullback_v2_trails_the_highest_daily_close_once_1r_is_reached() {
    // Cost 100.00, first stop 91.00: 1R is 9.00. The trail is 3 ATRs under the highest daily close.
    let p = TrendPullbackV2::default_params();
    let step = |close: &str, highest: Option<&str>, atr: &str, stop: Option<&str>| {
        let pos = domain::PositionView {
            highest_close: highest.map(d),
            stop: stop.map(d),
            ..position("100.00", "91.00", 7)
        };
        let f = domain::Features {
            atr14: Some(d(atr)),
            ..features(1)
        };
        // A new state every time, as after a restart: nothing the trail needs is kept in it.
        let state = TrendPullbackV2State::default();
        TrendPullbackV2::on_bar(&p, &state, &bar_at(close), &f, Some(&pos)).1
    };
    let to = |stop: &str| {
        vec![Signal::MoveStop {
            stop: d(stop),
            reason: "TRAIL",
        }]
    };
    let first = Some("91.00");
    assert_eq!(step("120", None, "3", first), [], "the entry day");
    assert_eq!(
        step("120", Some("108.99"), "3", first),
        [],
        "a cent short of 1R, whatever the price does during the day"
    );
    assert_eq!(step("105", Some("109.00"), "3", first), to("100.00"));
    assert_eq!(step("105", Some("109.00"), "3", Some("100.00")), []);
    assert_eq!(
        step("110", Some("112.50"), "3", Some("100.00")),
        to("103.50")
    );
    // Down to the cent, never up: 112.50 - 3 x 2.555 = 104.835.
    assert_eq!(
        step("110", Some("112.50"), "2.555", Some("103.50")),
        to("104.83")
    );
    assert_eq!(
        step("110", Some("112.50"), "4", Some("104.83")),
        [],
        "a wider day doesn't lower it"
    );
    // The stock opened under where the stop belongs: a sell stop above the price can't wait, so it sells.
    let out = [Signal::Exit { reason: "TRAIL" }];
    assert_eq!(step("103.50", Some("112.50"), "3", Some("100.00")), out);
    assert_eq!(
        step("103.51", Some("112.50"), "3", Some("100.00")),
        to("103.50")
    );
    assert_eq!(
        step("110", Some("112.50"), "3", None),
        [],
        "with no stop working there is none to raise"
    );
    // A trail of 4 ATRs, from the parameters.
    let wide = TrendPullbackV2Params {
        trail_atr: d("4"),
        ..p.clone()
    };
    let pos = domain::PositionView {
        highest_close: Some(d("112.50")),
        ..position("100.00", "91.00", 7)
    };
    let f = domain::Features {
        atr14: Some(d("3")),
        ..features(1)
    };
    let (_, s) =
        TrendPullbackV2::on_bar(&wide, &Default::default(), &bar_at("110"), &f, Some(&pos));
    assert_eq!(s, to("100.50"));
    // Without a daily range there is nothing to trail by.
    let (_, s) = TrendPullbackV2::on_bar(
        &p,
        &Default::default(),
        &bar_at("110"),
        &features(1),
        Some(&pos),
    );
    assert_eq!(s, []);
}

#[test]
fn trend_pullback_v2_sells_on_its_60th_day_at_the_hold_or_exit_time() {
    let p = TrendPullbackV2::default_params();
    let due = domain::Features {
        hold_or_exit_due: true,
        atr14: Some(d("3")),
        ..features(360)
    };
    let not_yet = domain::Features {
        hold_or_exit_due: false,
        ..due.clone()
    };
    let exit = [Signal::Exit {
        reason: "TIME_STOP",
    }];
    for (days, f, want) in [
        (60, &due, &exit[..]),
        (61, &due, &exit[..]),
        (59, &due, &[][..]),
        (60, &not_yet, &[][..]),
    ] {
        let pos = position("100", "91", days);
        let (_, s) = TrendPullbackV2::on_bar(&p, &Default::default(), &bar_at("99"), f, Some(&pos));
        assert_eq!(s, want, "day {days}");
    }
    // The last day's sale goes before a stop that could still be raised.
    let pos = domain::PositionView {
        highest_close: Some(d("120")),
        ..position("100", "91", 60)
    };
    let (_, s) = TrendPullbackV2::on_bar(&p, &Default::default(), &bar_at("118"), &due, Some(&pos));
    assert_eq!(s, exit);
}

// ------------------------------------------------------------------ Breakout Swing

/// 50 days at 100 (high 101, low 99), then yesterday at 100.50 (high 101, low 99.50): 20-day high 101, SMA 50
/// 100.01, ATR (2 x 13 + 1.5) / 14 = 1.9642857.
fn swing_history() -> Vec<domain::Bar> {
    let mut rows = vec![(d("101"), d("99"), d("100")); 50];
    rows.push((d("101"), d("99.50"), d("100.50")));
    daily(&rows)
}

/// Quiet at 100.80, a close above 101 on 1x volume at minute 9, then on 2x at minute 10.
fn swing_day() -> Vec<domain::Bar> {
    let mut rows: Vec<_> = (1..9).map(|_| flat("100.80", 1000)).collect();
    rows.push((
        "100.80".into(),
        "101.15".into(),
        "100.80".into(),
        "101.10".into(),
        1000,
    ));
    rows.push((
        "101.10".into(),
        "101.30".into(),
        "101.05".into(),
        "101.20".into(),
        2000,
    ));
    owned_bars(&rows)
}

#[test]
fn breakout_swing_enters_above_the_20_day_high_with_volume() {
    // Minute 10, 101.20 on 2x: stop 101 - 1.0 x 1.9642857 = 99.0357, so 99.03; risk 2.17; target 101.20 + 3 x 2.17.
    let p = BreakoutSwing::default_params();
    let s = run::<BreakoutSwing>(&p, &swing_history(), &swing_day(), None, |_| None);
    assert_eq!(s, [(10, enter("99.03", Some("107.71"), "BREAKOUT"))]);
    let no_target = BreakoutSwingParams {
        target_r: Decimal::ZERO,
        ..p
    };
    let s = run::<BreakoutSwing>(&no_target, &swing_history(), &swing_day(), None, |_| None);
    assert_eq!(s, [(10, enter("99.03", None, "BREAKOUT"))]);
}

#[test]
fn breakout_swing_needs_yesterday_near_the_high() {
    let p = BreakoutSwing::default_params();
    let f = |prev: &str| domain::Features {
        prev_close: Some(d(prev)),
        high20: Some(d("101")),
        sma50: Some(d("90")),
        atr14: Some(d("2")),
        rel_volume: Some(d("2")),
        ..features(10)
    };
    // Within 2% of 101 means at least 98.98.
    let (_, s) = BreakoutSwing::on_bar(
        &p,
        &Default::default(),
        &bar_at("101.20"),
        &f("98.98"),
        None,
    );
    assert_eq!(s.len(), 1);
    let (_, s) = BreakoutSwing::on_bar(
        &p,
        &Default::default(),
        &bar_at("101.20"),
        &f("98.97"),
        None,
    );
    assert_eq!(s, []);
    // A close at the high itself is not above it.
    let (_, s) = BreakoutSwing::on_bar(&p, &Default::default(), &bar_at("101.00"), &f("100"), None);
    assert_eq!(s, []);
    // After the deadline (15:00, minute 330).
    let late = domain::Features {
        minute: 330,
        ..f("100")
    };
    let (_, s) = BreakoutSwing::on_bar(&p, &Default::default(), &bar_at("101.20"), &late, None);
    assert_eq!(s, []);
}

#[test]
fn breakout_swing_trails_once_1r_is_reached_and_only_upward() {
    // Cost 101.20, first stop 99.03: 1R is 2.17, reached at a close of 103.37. Trail 1.5 x ATR 2.00 = 3.00.
    let p = BreakoutSwingParams {
        trail_atr: d("1.5"),
        ..BreakoutSwing::default_params()
    };
    let f = |minute: u32, atr: &str| domain::Features {
        atr14: Some(d(atr)),
        ..features(minute)
    };
    let mut state = BreakoutSwingState::default();
    let mut pos = position("101.20", "99.03", 1);
    let mut step_atr = |close: &str, minute: u32, atr: &str, pos: &domain::PositionView| {
        let (next, s) =
            BreakoutSwing::on_bar(&p, &state, &bar_at(close), &f(minute, atr), Some(pos));
        state = next;
        s
    };
    let mut step =
        |close: &str, minute: u32, pos: &domain::PositionView| step_atr(close, minute, "2", pos);
    assert_eq!(
        step("103.36", 20, &pos),
        [],
        "below 1R, though 100.36 would be above the stop"
    );
    assert_eq!(
        step("103.37", 21, &pos),
        [Signal::MoveStop {
            stop: d("100.37"),
            reason: "TRAIL"
        }]
    );
    pos.stop = Some(d("100.37"));
    assert_eq!(
        step("102.00", 22, &pos),
        [],
        "a lower close keeps the highest close"
    );
    assert_eq!(
        step("106.00", 23, &pos),
        [Signal::MoveStop {
            stop: d("103.00"),
            reason: "TRAIL"
        }]
    );
    pos.stop = Some(d("103.00"));
    // The next session: the highest close (106.00) and the first stop are remembered while the position is open.
    // With the ATR down to 1.50 the trail is 106.00 - 2.25 = 103.75; today's 105.50 alone would give 103.25.
    pos.days_held = 2;
    assert_eq!(
        step_atr("105.50", 1, "1.5", &pos),
        [Signal::MoveStop {
            stop: d("103.75"),
            reason: "TRAIL"
        }]
    );
    pos.stop = Some(d("103.75"));
    // A new high of 106.50 with the ATR back at 2.00 trails to 103.50, below the stop: the stop stays.
    assert_eq!(step_atr("106.50", 2, "2", &pos), [], "never lowered");
    assert_eq!(
        step_atr("107.00", 3, "2", &pos),
        [Signal::MoveStop {
            stop: d("104.00"),
            reason: "TRAIL"
        }]
    );
}

// ------------------------------------------------------------------ No trade

#[test]
fn no_trade_never_signals() {
    let s = run::<NoTrade>(
        &NoTradeParams {},
        &swing_history(),
        &swing_day(),
        None,
        |_| None,
    );
    assert_eq!(s, []);
}

// ------------------------------------------------------------------ edges, with the features set by hand

/// Runs bars through a strategy with features from `f`, returning every signal.
fn direct<S: Strategy>(
    p: &S::Params,
    steps: &[(domain::Bar, domain::Features)],
) -> Vec<(u32, Signal)> {
    let mut state = S::State::default();
    let mut out = Vec::new();
    for (bar, f) in steps {
        let (next, s) = S::on_bar(p, &state, bar, f, None);
        state = next;
        out.extend(s.into_iter().map(|s| (f.minute, s)));
    }
    out
}

fn ranged(low: &str, high: &str, close: &str) -> domain::Bar {
    domain::Bar {
        low: d(low),
        high: d(high),
        ..bar_at(close)
    }
}

#[test]
fn orb_a_close_at_the_range_high_or_below_vwap_is_no_breakout() {
    let p = orb("5");
    let f = |minute: u32, vwap: &str| domain::Features {
        vwap: Some(d(vwap)),
        rel_volume: Some(d("2")),
        ..features(minute)
    };
    let mut steps: Vec<_> = (1..=5)
        .map(|m| (ranged("99", "100", "99.50"), f(m, "99.50")))
        .collect();
    steps.push((bar_at("100.00"), f(6, "99.50")));
    steps.push((bar_at("100.50"), f(7, "100.60")));
    assert_eq!(
        direct::<Orb>(&p, &steps),
        [],
        "at the high, then below VWAP"
    );
    steps.push((bar_at("100.50"), f(8, "100.40")));
    assert_eq!(
        direct::<Orb>(&p, &steps),
        [(8, enter("99.00", Some("103.50"), "ORB_BREAKOUT"))]
    );
}

#[test]
fn vwap_reclaim_on_both_sides_of_the_run_the_deadline_and_the_max_stop() {
    let f = |minute: u32| domain::Features {
        vwap: Some(d("100")),
        rel_volume: Some(d("2")),
        prev_close: Some(d("90")),
        ..features(minute)
    };
    // `below` minutes under VWAP, then a close at `close` back above it at minute `at`. With a 5-bar lookback
    // the window is the entry bar and the last 4 bars below, so the first bar below (low 98.50) is just outside
    // it and the second (low `lowest`) is the oldest bar inside it.
    let day = |below: u32, at: u32, close: &str, lowest: &str| {
        let mut steps = vec![(ranged("98.50", "99.80", "99.50"), f(at - below))];
        steps.push((ranged(lowest, "99.80", "99.50"), f(at - below + 1)));
        steps.extend((2..below).map(|i| (ranged("99.40", "99.80", "99.50"), f(at - below + i))));
        steps.push((ranged("99.60", close, close), f(at)));
        steps
    };
    let with_max = |pct: &str| VwapReclaimParams {
        max_stop_pct: d(pct),
        ..reclaim()
    };
    let wide = with_max("1.2");
    // With 4 minutes below, the window holds all five bars: a stop of 98.50, inside 3.0%.
    assert_eq!(
        direct::<VwapReclaim>(&with_max("3.0"), &day(4, 100, "100.20", "99.00")),
        [],
        "4 minutes below"
    );
    assert_eq!(
        direct::<VwapReclaim>(&with_max("3.0"), &day(5, 100, "100.20", "99.00")).len(),
        1,
        "5 minutes below"
    );
    // Stop 99.00: risk 1.20 is 1.198% of 100.20, over 1.0 and under 1.2. The target is 100.20 + 1.5 x 1.20.
    assert_eq!(
        direct::<VwapReclaim>(&reclaim(), &day(5, 100, "100.20", "99.00")),
        [],
        "risk 1.20 is over 1.0% of 100.20"
    );
    assert_eq!(
        direct::<VwapReclaim>(&wide, &day(5, 100, "100.20", "99.00")),
        [(100, enter("99.00", Some("102.00"), "VWAP_RECLAIM"))],
        "a 6-bar window would reach 98.50 (1.70%) and a 4-bar one would stop at 99.40"
    );
    assert_eq!(
        direct::<VwapReclaim>(&wide, &day(5, 100, "100.00", "99.00")),
        [],
        "a close at VWAP is not above it"
    );
    // The entry bar is in the window: a wick to 98.95 makes the stop, risk 1.25 (1.248%), target 102.075.
    let mut wick = day(5, 100, "100.20", "99.00");
    wick.last_mut().unwrap().0.low = d("98.95");
    assert_eq!(
        direct::<VwapReclaim>(&with_max("1.3"), &wick),
        [(100, enter("98.95", Some("102.07"), "VWAP_RECLAIM"))]
    );
    // Exactly at the limit: risk 2.02 on 101.00 is 2.0%, allowed; 1.9% allows 1.919. Target 101 + 1.5 x 2.02.
    let at_limit =
        |pct: &str| direct::<VwapReclaim>(&with_max(pct), &day(5, 100, "101.00", "98.98"));
    assert_eq!(
        at_limit("2.0"),
        [(100, enter("98.98", Some("104.03"), "VWAP_RECLAIM"))]
    );
    assert_eq!(at_limit("1.9"), [], "risk 2.02 is 2.0% of 101");
    // The deadline (14:30, minute 300) itself is too late.
    let late = |at: u32| direct::<VwapReclaim>(&wide, &day(5, at, "100.20", "99.00"));
    assert_eq!(late(299).len(), 1);
    assert_eq!(late(300), []);
}

#[test]
fn trend_pullback_on_both_sides_of_each_trend_condition() {
    let p = TrendPullback::default_params();
    let f = |prev: &str, sma20: &str, rsi2: &str, atr: &str| domain::Features {
        prev_close: Some(d(prev)),
        sma20: Some(d(sma20)),
        sma50: Some(d("100")),
        rsi2: Some(d(rsi2)),
        atr14: Some(d(atr)),
        vwap: Some(d("110")),
        ..features(31)
    };
    let go = |f: domain::Features| direct::<TrendPullback>(&p, &[(bar_at("111"), f)]);
    // 111 - 1.5 x 2 = 108: risk 3, target 117.
    assert_eq!(
        go(f("101", "101", "9.99", "2")),
        [(31, enter("108.00", Some("117.00"), "TREND_PULLBACK"))]
    );
    assert_eq!(
        go(f("100", "101", "9.99", "2")),
        [],
        "yesterday's close at SMA 50"
    );
    assert_eq!(go(f("101", "100", "9.99", "2")), [], "SMA 20 at SMA 50");
    assert_eq!(go(f("101", "101", "10", "2")), [], "RSI(2) at the maximum");
    assert_eq!(
        go(f("101", "101", "9.99", "0")),
        [],
        "no range at all: the stop would be the price"
    );
    let at_vwap = domain::Features {
        vwap: Some(d("111")),
        ..f("101", "101", "9.99", "2")
    };
    assert_eq!(go(at_vwap), [], "a close at VWAP is not above it");
    // A $3 stock: 3.00 - 1.5 x 2 is a stop of 0, which is no stop; at 3.01 the stop is 0.01, risk 3.00.
    let penny = |close: &str| {
        let f = domain::Features {
            vwap: Some(d("2")),
            ..f("101", "101", "9.99", "2")
        };
        direct::<TrendPullback>(&p, &[(bar_at(close), f)])
    };
    assert_eq!(penny("3.00"), [], "a stop of 0");
    assert_eq!(
        penny("3.01"),
        [(31, enter("0.01", Some("9.01"), "TREND_PULLBACK"))]
    );
}

#[test]
fn trend_pullback_v2_on_both_sides_of_each_trend_condition() {
    let p = TrendPullbackV2::default_params();
    let f = |prev: &str, sma20: &str, rsi2: &str, atr: &str| domain::Features {
        prev_close: Some(d(prev)),
        sma20: Some(d(sma20)),
        sma50: Some(d("100")),
        rsi2: Some(d(rsi2)),
        atr14: Some(d(atr)),
        vwap: Some(d("110")),
        ..features(31)
    };
    let go = |f: domain::Features| direct::<TrendPullbackV2>(&p, &[(bar_at("111"), f)]);
    // 111 - 3 x 2 = 105.
    let entry = [(31, enter("105.00", None, "STRONG_PULLBACK"))];
    assert_eq!(go(f("101", "101", "9.99", "2")), entry);
    assert_eq!(go(f("100", "101", "9.99", "2")), [], "yesterday at SMA 50");
    assert_eq!(go(f("101", "100", "9.99", "2")), [], "SMA 20 at SMA 50");
    assert_eq!(go(f("101", "101", "10", "2")), [], "RSI(2) at the maximum");
    assert_eq!(go(f("101", "101", "9.99", "0")), [], "no range at all");
    assert_eq!(go(f("101", "101", "9.99", "37")), [], "a stop of 0");
    let fine = f("101", "101", "9.99", "2");
    let at_vwap = domain::Features {
        vwap: Some(d("111")),
        ..fine.clone()
    };
    assert_eq!(go(at_vwap), [], "a close at VWAP is not above it");
    let at_10 = domain::Features {
        minute: 30,
        ..fine.clone()
    };
    assert_eq!(go(at_10.clone()), [], "10:00 itself is too early");
    // Any figure that isn't known.
    let without: [fn(&mut domain::Features); 6] = [
        |f| f.prev_close = None,
        |f| f.sma20 = None,
        |f| f.sma50 = None,
        |f| f.rsi2 = None,
        |f| f.atr14 = None,
        |f| f.vwap = None,
    ];
    for (i, take) in without.iter().enumerate() {
        let mut f = fine.clone();
        take(&mut f);
        assert_eq!(go(f), [], "figure {i} missing");
    }
    // Once a day, and again the next.
    let minute = |m: u32| {
        (
            bar_at("111"),
            domain::Features {
                minute: m,
                ..fine.clone()
            },
        )
    };
    let two_days = [minute(31), minute(32), minute(390), minute(1), minute(31)];
    let s = direct::<TrendPullbackV2>(&p, &two_days);
    assert_eq!(s.iter().map(|x| x.0).collect::<Vec<_>>(), [31, 31]);
}

#[test]
fn breakout_swing_needs_yesterday_above_sma_50_and_sets_the_stop_by_atr() {
    let p = BreakoutSwing::default_params();
    let f = |sma50: &str| domain::Features {
        prev_close: Some(d("100")),
        high20: Some(d("101")),
        sma50: Some(d(sma50)),
        atr14: Some(d("2")),
        rel_volume: Some(d("2")),
        ..features(10)
    };
    assert_eq!(
        direct::<BreakoutSwing>(&p, &[(bar_at("101.20"), f("99.99"))]).len(),
        1
    );
    assert_eq!(
        direct::<BreakoutSwing>(&p, &[(bar_at("101.20"), f("100"))]),
        []
    );
    // 101 - 1.5 x 2 = 98.00: risk 3.20, target 101.20 + 3 x 3.20.
    let wider = BreakoutSwingParams {
        atr_mult: d("1.5"),
        ..p.clone()
    };
    assert_eq!(
        direct::<BreakoutSwing>(&wider, &[(bar_at("101.20"), f("99.99"))]),
        [(10, enter("98.00", Some("110.80"), "BREAKOUT"))]
    );
}
