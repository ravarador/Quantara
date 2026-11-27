//! Synthetic days: prices that fit together, inside the session, outside halts, and the same for the same seed.
use chrono::{DateTime, Duration, TimeZone, Utc};
use domain::MarketEvent;
use proptest::prelude::*;
use testkit::{DaySpec, SymbolSpec};

/// 27 Nov 2026, the day after Thanksgiving: NYSE opens at 9:30 and closes early at 13:00 New York time.
fn early_close_day() -> (DateTime<Utc>, DateTime<Utc>) {
    (
        Utc.with_ymd_and_hms(2026, 11, 27, 14, 30, 0).unwrap(),
        Utc.with_ymd_and_hms(2026, 11, 27, 18, 0, 0).unwrap(),
    )
}

fn spec(seed: u64) -> DaySpec {
    let (open, close) = early_close_day();
    DaySpec {
        open,
        close,
        bar_seconds: 60,
        seed,
        symbols: vec![
            SymbolSpec::new("AAPL", 19_025),
            SymbolSpec::new("MSFT", 41_500),
        ],
    }
}

#[test]
fn an_early_close_day_has_its_210_one_minute_bars_per_stock() {
    let day = spec(1).build();
    assert_eq!(day.bars().count(), 2 * 210);
    assert_eq!(day.quotes().count(), 2 * 210);
    let (open, close) = early_close_day();
    let first = day.bars().next().unwrap();
    assert_eq!(
        (first.symbol.as_str(), first.start, first.open),
        ("AAPL", open, "190.25".parse().unwrap())
    );
    assert_eq!(day.bars().last().unwrap().end(), close);
}

#[test]
fn the_same_seed_builds_the_same_day_and_another_seed_another() {
    assert_eq!(spec(42).build(), spec(42).build());
    assert_ne!(spec(42).build(), spec(43).build());
}

#[test]
fn each_stock_follows_its_own_path_whatever_else_is_in_the_day() {
    let both = spec(5).build();
    let mut alone = spec(5);
    alone.symbols.remove(1);
    let aapl: Vec<_> = both
        .bars()
        .filter(|b| b.symbol.as_str() == "AAPL")
        .cloned()
        .collect();
    assert_eq!(aapl, alone.build().bars().cloned().collect::<Vec<_>>());
}

#[test]
fn two_stocks_alike_in_everything_but_name_still_move_apart() {
    let mut s = spec(5);
    s.symbols = vec![
        SymbolSpec::new("AAA", 10_000),
        SymbolSpec::new("BBB", 10_000),
    ];
    let day = s.build();
    let closes = |sym: &str| {
        day.bars()
            .filter(|b| b.symbol.as_str() == sym)
            .map(|b| b.close)
            .collect::<Vec<_>>()
    };
    assert_eq!(closes("AAA").len(), 210);
    assert_ne!(
        closes("AAA"),
        closes("BBB"),
        "each stock has its own stream"
    );
}

#[test]
fn a_halted_stock_has_no_prices_in_its_halt_and_picks_up_where_it_stopped() {
    let mut s = spec(9);
    let (open, _) = early_close_day();
    let (from, to) = (open + Duration::minutes(30), open + Duration::minutes(45));
    s.symbols[0].halts.push((from, to));
    let day = s.build();
    let aapl: Vec<_> = day.bars().filter(|b| b.symbol.as_str() == "AAPL").collect();
    assert_eq!(aapl.len(), 210 - 15);
    assert!(aapl.iter().all(|b| b.end() <= from || b.start >= to));
    let before = aapl.iter().find(|b| b.end() == from).unwrap();
    let after = aapl.iter().find(|b| b.start == to).unwrap();
    assert_eq!(after.open, before.close);
    assert!(
        day.quotes()
            .filter(|q| q.symbol.as_str() == "AAPL")
            .all(|q| q.at <= from || q.at > to)
    );
    assert_eq!(
        day.bars().filter(|b| b.symbol.as_str() == "MSFT").count(),
        210,
        "MSFT kept trading"
    );
}

#[test]
fn a_session_that_isnt_whole_bars_drops_the_last_part() {
    let mut s = spec(3);
    s.close = s.open + Duration::seconds(150);
    let day = s.build();
    assert_eq!(day.bars().count(), 2 * 2);
    assert!(day.bars().all(|b| b.end() <= s.close));
}

#[test]
#[should_panic(expected = "must be before the close")]
fn a_day_that_closes_before_it_opens_is_a_mistake() {
    let mut s = spec(1);
    s.close = s.open;
    s.build();
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    #[test]
    fn every_day_is_well_formed(
        seed in any::<u64>(),
        opens in proptest::collection::vec(1i64..2_000_000, 1..4),
        vol in 0u32..300,
        spread in 1u32..50,
        bar_seconds in prop_oneof![Just(5u32), Just(60u32)],
        minutes in 1i64..400,
        halt in proptest::option::of((0i64..400, 1i64..60)),
    ) {
        let (open, _) = early_close_day();
        let close = open + Duration::minutes(minutes);
        let names = ["AAA", "BBB", "CCC"];
        let mut symbols: Vec<SymbolSpec> = opens.iter().zip(names).map(|(&c, n)| {
            let mut s = SymbolSpec::new(n, c);
            s.volatility_bp = vol;
            s.spread_cents = spread;
            s
        }).collect();
        if let Some((at, len)) = halt {
            symbols[0].halts.push((open + Duration::minutes(at), open + Duration::minutes(at + len)));
        }
        let spec = DaySpec { open, close, bar_seconds, seed, symbols };
        let day = spec.build();
        prop_assert_eq!(&day, &spec.build());

        let mut last = open;
        for e in &day.events {
            prop_assert!(e.at() >= last, "events in time order");
            last = e.at();
            match e {
                MarketEvent::Bar(b) => {
                    prop_assert!(b.is_consistent(), "{:?}", b);
                    prop_assert!(b.start >= open && b.end() <= close);
                    prop_assert_eq!(b.seconds, bar_seconds);
                    let s = spec.symbols.iter().find(|s| s.symbol == b.symbol).unwrap();
                    prop_assert!(s.halts.iter().all(|(f, t)| b.end() <= *f || b.start >= *t));
                }
                MarketEvent::Quote(q) => {
                    prop_assert!(q.bid > rust_decimal::Decimal::ZERO && q.bid < q.ask);
                    prop_assert_eq!(q.spread(), rust_decimal::Decimal::new(i64::from(spread), 2));
                }
                other => prop_assert!(false, "a built day has only bars and quotes: {:?}", other),
            }
        }
        // Each stock's bars follow on from each other: every open is the previous close.
        for s in &spec.symbols {
            let bars: Vec<_> = day.bars().filter(|b| b.symbol == s.symbol).collect();
            for w in bars.windows(2) {
                prop_assert_eq!(w[1].open, w[0].close);
            }
            if s.halts.is_empty() {
                prop_assert_eq!(bars.len() as i64, minutes * 60 / i64::from(bar_seconds));
            }
        }
    }
}
