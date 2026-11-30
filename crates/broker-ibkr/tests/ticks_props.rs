//! Property tests for the RT Volume parser.

use broker_ibkr::ticks::{Trade, parse_rt_volume};
use proptest::prelude::*;
use rust_decimal::Decimal;

fn decimal() -> impl Strategy<Value = Decimal> {
    (1i64..=100_000_000, 0u32..=8).prop_map(|(m, scale)| Decimal::new(m, scale))
}

fn trade() -> impl Strategy<Value = Trade> {
    (
        prop::option::of(decimal()),
        prop::option::of(0i64..=1_000_000),
        1i64..=4_102_444_800_000,
        0i64..=2_000_000_000,
        prop::option::of(decimal()),
        any::<bool>(),
    )
        .prop_map(|(price, size, time_ms, total, vwap, single)| Trade {
            price,
            size: size.map(Decimal::from).unwrap_or(Decimal::ZERO),
            time_ms,
            total_volume: Decimal::from(total),
            vwap,
            single_market_maker: single,
        })
}

fn text(t: &Trade) -> String {
    let opt = |d: Option<Decimal>| d.map(|x| x.to_string()).unwrap_or_default();
    format!(
        "{};{};{};{};{};{}",
        opt(t.price),
        t.size,
        t.time_ms,
        t.total_volume,
        opt(t.vwap),
        t.single_market_maker
    )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(5_000))]

    #[test]
    fn a_printed_tick_parses_back(t in trade()) {
        prop_assert_eq!(parse_rt_volume(&text(&t)), Ok(t));
    }

    #[test]
    fn any_text_is_parsed_or_refused_without_panicking(s in ".{0,80}") {
        let _ = parse_rt_volume(&s);
    }

    #[test]
    fn near_misses_are_parsed_or_refused_without_panicking(
        parts in prop::collection::vec("[-0-9.eE;a-z ]{0,12}", 0..9),
    ) {
        let _ = parse_rt_volume(&parts.join(";"));
    }
}
