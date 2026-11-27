//! Position sizing (Doc 5, 5.6): the largest whole number of shares that every cap allows, then a cost check.
//! Every amount is a Decimal; prices are in USD, equity and limits in CAD. Total: an input that would overflow
//! is rejected with S99, never a panic.
use rust_decimal::{Decimal, RoundingStrategy};
use std::panic::{AssertUnwindSafe, catch_unwind};

/// IBKR Pro Fixed style schedule for US stocks: per share, with a minimum and a cap as a share of trade value.
#[derive(Debug, Clone, Copy)]
pub struct Commission {
    pub per_share_usd: Decimal,
    pub min_usd: Decimal,
    pub max_pct_of_value: Decimal,
}

impl Commission {
    pub fn ibkr_fixed_us() -> Self {
        Commission {
            per_share_usd: Decimal::new(5, 3),
            min_usd: Decimal::ONE,
            max_pct_of_value: Decimal::ONE,
        }
    }
    /// One side of a trade: max(per share x qty, minimum), never above the cap.
    pub fn one_side(&self, qty: Decimal, price: Decimal) -> Decimal {
        let by_share = (self.per_share_usd * qty).max(self.min_usd);
        let cap = self.max_pct_of_value * qty * price / Decimal::ONE_HUNDRED;
        by_share
            .min(cap)
            .round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero)
    }
}

#[derive(Debug, Clone)]
pub struct SizingInput {
    pub equity_cad: Decimal,
    /// CAD for one USD.
    pub usd_cad: Decimal,
    pub entry_usd: Decimal,
    pub stop_usd: Decimal,
    pub target_usd: Option<Decimal>,
    pub spread_usd: Decimal,
    pub risk_per_trade_pct: Decimal,
    pub max_position_pct: Decimal,
    pub max_order_value_cad: Decimal,
    /// USD the bot may spend now, after open reservations.
    pub available_usd: Decimal,
    /// Max share of volume times the median 1-minute volume, in shares.
    pub liquidity_cap_shares: Decimal,
    /// Skip the trade when costs exceed this share of the planned profit at the target.
    pub max_cost_share_of_reward_pct: Decimal,
    pub commission: Commission,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Sizing {
    Size {
        qty: Decimal,
        binding: &'static str,
        risk_usd: Decimal,
        value_usd: Decimal,
        value_cad: Decimal,
        round_trip_cost_usd: Decimal,
        reward_usd: Decimal,
    },
    Reject {
        rule: &'static str,
        detail: String,
    },
}

fn floor_shares(x: Decimal) -> Decimal {
    x.floor().max(Decimal::ZERO)
}

/// Sizes an entry. A panic inside, which only an overflow on absurd inputs can cause, becomes a rejection.
pub fn size(i: &SizingInput) -> Sizing {
    catch_unwind(AssertUnwindSafe(|| size_unguarded(i))).unwrap_or_else(|_| Sizing::Reject {
        rule: "S99_ENGINE_ERROR",
        detail: "the sizing calculation overflowed".into(),
    })
}

fn size_unguarded(i: &SizingInput) -> Sizing {
    let positive = [
        i.equity_cad,
        i.usd_cad,
        i.entry_usd,
        i.stop_usd,
        i.risk_per_trade_pct,
        i.max_position_pct,
        i.max_order_value_cad,
    ];
    if positive.iter().any(|v| *v <= Decimal::ZERO) {
        return Sizing::Reject {
            rule: "S00_BAD_INPUT",
            detail: "inputs must be positive".into(),
        };
    }
    let per_share_risk = i.entry_usd - i.stop_usd;
    if per_share_risk <= Decimal::ZERO {
        return Sizing::Reject {
            rule: "S01_STOP_NOT_BELOW_ENTRY",
            detail: format!("stop {} is not below entry {}", i.stop_usd, i.entry_usd),
        };
    }
    let hundred = Decimal::ONE_HUNDRED;
    let risk_budget_usd = i.equity_cad * i.risk_per_trade_pct / hundred / i.usd_cad;
    let caps: [(&'static str, Decimal); 5] = [
        (
            "risk per trade",
            floor_shares(risk_budget_usd / per_share_risk),
        ),
        (
            "max position",
            floor_shares(i.equity_cad * i.max_position_pct / hundred / i.usd_cad / i.entry_usd),
        ),
        (
            "max order value",
            floor_shares(i.max_order_value_cad / i.usd_cad / i.entry_usd),
        ),
        (
            "available cash",
            floor_shares(i.available_usd / i.entry_usd),
        ),
        ("share of volume", floor_shares(i.liquidity_cap_shares)),
    ];
    let (binding, mut qty) = caps[0];
    let mut binding = binding;
    for (name, cap) in caps.iter().skip(1) {
        if *cap < qty {
            qty = *cap;
            binding = name;
        }
    }
    // Cash must also cover the entry commission. Cost grows with the quantity, so the largest quantity that fits
    // is found by halving, in at most about 100 steps whatever the size.
    let fits =
        |q: Decimal| q * i.entry_usd + i.commission.one_side(q, i.entry_usd) <= i.available_usd;
    if !fits(qty) {
        let (mut lo, mut hi) = (Decimal::ZERO, qty - Decimal::ONE);
        while lo < hi {
            let mid = ((lo + hi + Decimal::ONE) / Decimal::TWO).floor();
            if fits(mid) {
                lo = mid;
            } else {
                hi = mid - Decimal::ONE;
            }
        }
        qty = lo;
        binding = "available cash";
    }
    if qty < Decimal::ONE {
        return Sizing::Reject {
            rule: "S02_SIZE_BELOW_ONE_SHARE",
            detail: format!("limited by {binding}"),
        };
    }
    let target = i
        .target_usd
        .unwrap_or(i.entry_usd + per_share_risk * Decimal::TWO);
    let reward_usd = (target - i.entry_usd) * qty;
    let exit_price = target;
    let round_trip_cost_usd = i.commission.one_side(qty, i.entry_usd)
        + i.commission.one_side(qty, exit_price)
        + i.spread_usd * qty;
    if reward_usd <= Decimal::ZERO
        || round_trip_cost_usd * hundred > i.max_cost_share_of_reward_pct * reward_usd
    {
        return Sizing::Reject {
            rule: "S03_COSTS_TOO_HIGH",
            detail: format!(
                "costs {round_trip_cost_usd} USD against a planned profit of {reward_usd} USD"
            ),
        };
    }
    let value_usd = qty * i.entry_usd;
    Sizing::Size {
        qty,
        binding,
        risk_usd: qty * per_share_risk,
        value_usd,
        value_cad: (value_usd * i.usd_cad)
            .round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero),
        round_trip_cost_usd,
        reward_usd,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::prelude::FromPrimitive;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    /// The worked example in Doc 5.
    fn example() -> SizingInput {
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
            max_cost_share_of_reward_pct: d("20"),
            commission: Commission::ibkr_fixed_us(),
        }
    }

    #[test]
    fn worked_example_matches_doc5() {
        let i = example();
        // risk budget: CAD 100 = USD 71.43; 71.43 / 2.25 = 31.7 shares
        assert_eq!(
            (i.equity_cad / d("100") / i.usd_cad).round_dp(2),
            d("71.43")
        );
        match size(&i) {
            Sizing::Size {
                qty,
                binding,
                risk_usd,
                value_usd,
                value_cad,
                round_trip_cost_usd,
                reward_usd,
            } => {
                assert_eq!(qty, d("7"));
                assert_eq!(binding, "max position");
                assert_eq!(value_usd, d("1310.75"));
                assert_eq!(value_cad, d("1835.05"));
                assert_eq!(risk_usd, d("15.75"));
                assert_eq!((risk_usd * i.usd_cad).round_dp(2), d("22.05"));
                assert_eq!(reward_usd, d("31.50"));
                // USD 1 minimum on each side plus 7 x 0.02 spread
                assert_eq!(round_trip_cost_usd, d("2.14"));
                assert_eq!((d("2") / value_usd * d("100")).round_dp(2), d("0.15"));
                assert_eq!((d("2") / reward_usd * d("100")).round_dp(1), d("6.3"));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn risk_binds_when_the_position_cap_is_loose() {
        let mut i = example();
        i.max_position_pct = d("100");
        i.max_order_value_cad = d("100000");
        i.available_usd = d("100000");
        match size(&i) {
            Sizing::Size { qty, binding, .. } => {
                assert_eq!(qty, d("31"));
                assert_eq!(binding, "risk per trade");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn small_account_is_rejected_on_costs() {
        let mut i = example();
        i.equity_cad = d("2000");
        // 20% of CAD 2,000 is USD 285.71, so 1 share; USD 4.50 of profit at 2R against USD 2.02 of costs
        assert!(matches!(
            size(&i),
            Sizing::Reject {
                rule: "S03_COSTS_TOO_HIGH",
                ..
            }
        ));
    }

    #[test]
    fn stop_at_or_above_entry_is_rejected() {
        let mut i = example();
        i.stop_usd = i.entry_usd;
        assert!(matches!(
            size(&i),
            Sizing::Reject {
                rule: "S01_STOP_NOT_BELOW_ENTRY",
                ..
            }
        ));
    }

    #[test]
    fn cash_must_cover_the_commission() {
        let mut i = example();
        i.available_usd = d("1310.75"); // exactly 7 shares, nothing left for the USD 1 commission
        match size(&i) {
            Sizing::Size { qty, binding, .. } => {
                assert_eq!(qty, d("6"));
                assert_eq!(binding, "available cash");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn commission_schedule() {
        let c = Commission::ibkr_fixed_us();
        assert_eq!(c.one_side(d("7"), d("187.25")), d("1.00")); // minimum
        assert_eq!(c.one_side(d("1000"), d("50")), d("5.00")); // per share
        assert_eq!(c.one_side(d("1"), d("50")), d("0.50")); // 1% cap below the minimum
    }

    /// Guards against a vacuous property test: most generated cases must produce a size.
    #[test]
    fn property_cases_mostly_size() {
        let (mut sized, mut seed) = (0u32, 42u64);
        let mut next = |m: u64| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) % m
        };
        for _ in 0..5000 {
            let mut i = example();
            i.equity_cad = Decimal::from(500 + next(499_500));
            i.risk_per_trade_pct = Decimal::from(1 + next(499)) / d("100");
            i.max_position_pct = Decimal::from(1 + next(99));
            let entry_c = 500 + next(99_500);
            i.entry_usd = Decimal::from(entry_c) / d("100");
            i.stop_usd = i.entry_usd - Decimal::from((1 + next(1_999)).min(entry_c - 1)) / d("100");
            i.available_usd = Decimal::from(next(200_000));
            i.liquidity_cap_shares = Decimal::from(next(10_000));
            i.max_cost_share_of_reward_pct = d("100");
            if matches!(size(&i), Sizing::Size { .. }) {
                sized += 1;
            }
        }
        assert!(sized > 2500, "only {sized} of 5000 cases sized");
        println!("{sized} of 5000 cases produced a size");
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(5000))]
        #[test]
        fn never_breaks_a_cap(equity in 500u32..500_000, risk_bp in 1u32..500, pos_pct in 1u32..100,
                              entry_c in 500u32..100_000, stop_gap_c in 1u32..2_000, cash in 0u32..200_000, liq in 0u32..10_000) {
            let entry = Decimal::from(entry_c) / d("100");
            let stop = entry - Decimal::from(stop_gap_c.min(entry_c - 1)) / d("100");
            let mut i = example();
            i.equity_cad = Decimal::from(equity);
            i.risk_per_trade_pct = Decimal::from(risk_bp) / d("100");
            i.max_position_pct = Decimal::from(pos_pct);
            i.entry_usd = entry;
            i.stop_usd = stop;
            i.available_usd = Decimal::from(cash);
            i.liquidity_cap_shares = Decimal::from(liq);
            i.max_cost_share_of_reward_pct = Decimal::from_u32(100).unwrap();
            if let Sizing::Size { qty, risk_usd, value_usd, .. } = size(&i) {
                let budget_usd = i.equity_cad * i.risk_per_trade_pct / d("100") / i.usd_cad;
                proptest::prop_assert!(qty >= Decimal::ONE && qty.fract().is_zero());
                proptest::prop_assert!(risk_usd <= budget_usd);
                proptest::prop_assert!(value_usd * i.usd_cad <= i.equity_cad * i.max_position_pct / d("100"));
                proptest::prop_assert!(value_usd * i.usd_cad <= i.max_order_value_cad);
                proptest::prop_assert!(value_usd + i.commission.one_side(qty, entry) <= i.available_usd);
                proptest::prop_assert!(qty <= i.liquidity_cap_shares);
            }
        }
    }
}
