//! Sizing finds the same quantity as trimming one share at a time would, for any size, and an input that would
//! overflow is rejected rather than crashing.
use proptest::prelude::*;
use risk::sizing::{Commission, Sizing, SizingInput, size};
use rust_decimal::Decimal;

fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}

fn input() -> SizingInput {
    SizingInput {
        equity_cad: d("10000"),
        usd_cad: d("1.40"),
        entry_usd: d("187.25"),
        stop_usd: d("185.00"),
        target_usd: None,
        spread_usd: d("0.02"),
        risk_per_trade_pct: d("1"),
        max_position_pct: d("20"),
        max_order_value_cad: d("5000"),
        available_usd: d("5000"),
        liquidity_cap_shares: d("500"),
        max_cost_share_of_reward_pct: d("100"),
        commission: Commission::ibkr_fixed_us(),
    }
}

/// The plain reading of "cash must also cover the commission": take shares off one at a time until it does.
fn trimmed(i: &SizingInput, mut qty: Decimal) -> Decimal {
    while qty > Decimal::ZERO
        && qty * i.entry_usd + i.commission.one_side(qty, i.entry_usd) > i.available_usd
    {
        qty -= Decimal::ONE;
    }
    qty
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 3000, failure_persistence: None, ..ProptestConfig::default() })]
    #[test]
    fn cash_trimming_matches_one_share_at_a_time(entry_c in 1u32..50_000, cash_c in 0u64..5_000_000) {
        let mut i = input();
        i.entry_usd = Decimal::new(i64::from(entry_c), 2);
        i.stop_usd = i.entry_usd / Decimal::TWO;
        i.available_usd = Decimal::new(cash_c as i64, 2);
        // Every other cap loose, so cash decides.
        i.equity_cad = d("100000000");
        i.risk_per_trade_pct = d("5");
        i.max_position_pct = d("100");
        i.max_order_value_cad = d("100000000");
        i.liquidity_cap_shares = d("100000000");
        let untrimmed = (i.available_usd / i.entry_usd).floor();
        let want = trimmed(&i, untrimmed);
        match size(&i) {
            Sizing::Size { qty, .. } => prop_assert_eq!(qty, want),
            Sizing::Reject { rule, .. } => {
                // Too little cash for one share, or a target too small to pay for the trade.
                prop_assert!(want < Decimal::ONE || rule == "S03_COSTS_TOO_HIGH", "{} with {} shares possible", rule, want);
            }
        }
    }
}

#[test]
fn a_very_large_size_is_found_quickly() {
    let mut i = input();
    i.entry_usd = d("1.00");
    i.stop_usd = d("0.50");
    i.equity_cad = d("1000000000000000");
    i.risk_per_trade_pct = d("5");
    i.max_position_pct = d("100");
    i.max_order_value_cad = d("1000000000000000");
    i.liquidity_cap_shares = d("1000000000000000");
    i.available_usd = d("1000000000000");
    let start = std::time::Instant::now();
    match size(&i) {
        // 1e12 USD buys 1e12 shares at USD 1, less the 0.5% commission on them.
        Sizing::Size { qty, binding, .. } => {
            assert_eq!(binding, "available cash");
            assert_eq!(qty, d("995024875621"));
            assert!(qty * i.entry_usd + i.commission.one_side(qty, i.entry_usd) <= i.available_usd);
            let one_more = qty + Decimal::ONE;
            assert!(
                one_more * i.entry_usd + i.commission.one_side(one_more, i.entry_usd)
                    > i.available_usd
            );
        }
        other => panic!("{other:?}"),
    }
    assert!(start.elapsed() < std::time::Duration::from_secs(1));
}

#[test]
fn an_overflow_is_rejected_not_a_crash() {
    let mut i = input();
    i.equity_cad = Decimal::MAX;
    i.risk_per_trade_pct = d("5");
    assert!(matches!(
        size(&i),
        Sizing::Reject {
            rule: "S99_ENGINE_ERROR",
            ..
        }
    ));
}

#[test]
fn costs_at_the_limit_pass_and_a_hundredth_past_fail() {
    // One share: USD 1 of commission each way and no spread, against USD 10 of planned profit, so costs are 20%.
    let mut i = input();
    i.entry_usd = d("100");
    i.stop_usd = d("99");
    i.target_usd = Some(d("110"));
    i.spread_usd = Decimal::ZERO;
    i.available_usd = d("101");
    i.max_cost_share_of_reward_pct = d("20");
    match size(&i) {
        Sizing::Size {
            qty,
            round_trip_cost_usd,
            reward_usd,
            ..
        } => {
            assert_eq!(
                (qty, round_trip_cost_usd, reward_usd),
                (d("1"), d("2.00"), d("10"))
            );
        }
        other => panic!("{other:?}"),
    }
    i.max_cost_share_of_reward_pct = d("19.99");
    assert!(matches!(
        size(&i),
        Sizing::Reject {
            rule: "S03_COSTS_TOO_HIGH",
            ..
        }
    ));
}
