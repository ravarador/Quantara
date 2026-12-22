//! Position sizing (Doc 5, 5.6): the largest whole number of shares that every cap allows, then a cost check.
//! Every amount is a Decimal; prices are in USD, equity and limits in CAD. Total: an input that would overflow
//! is rejected with S99, never a panic.
use rust_decimal::{Decimal, RoundingStrategy};
use std::panic::{AssertUnwindSafe, catch_unwind};

/// What one order for a US stock costs on an IBKR price plan: per share, with a minimum and a cap as a share of
/// trade value, and on Tiered the exchange and clearing fees that come on top of all three.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Commission {
    pub per_share_usd: Decimal,
    pub min_usd: Decimal,
    pub max_pct_of_value: Decimal,
    /// Fees the plan passes on, per share: zero on Fixed, which includes them.
    pub passed_on_per_share_usd: Decimal,
}

impl Commission {
    pub fn ibkr_fixed_us() -> Self {
        Commission {
            per_share_usd: Decimal::new(5, 3),
            min_usd: Decimal::ONE,
            max_pct_of_value: Decimal::ONE,
            passed_on_per_share_usd: Decimal::ZERO,
        }
    }
    /// One side of a trade: max(per share x qty, minimum), never above the cap, and what is passed on.
    pub fn one_side(&self, qty: Decimal, price: Decimal) -> Decimal {
        let by_share = (self.per_share_usd * qty).max(self.min_usd);
        let cap = self.max_pct_of_value * qty * price / Decimal::ONE_HUNDRED;
        (by_share.min(cap) + self.passed_on_per_share_usd * qty)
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

fn inputs_are_positive(i: &SizingInput) -> bool {
    [
        i.equity_cad,
        i.usd_cad,
        i.entry_usd,
        i.stop_usd,
        i.risk_per_trade_pct,
        i.max_position_pct,
        i.max_order_value_cad,
    ]
    .iter()
    .all(|v| *v > Decimal::ZERO)
}

/// What one trade may lose, in USD.
fn risk_budget_usd(i: &SizingInput) -> Decimal {
    i.equity_cad * i.risk_per_trade_pct / Decimal::ONE_HUNDRED / i.usd_cad
}

/// The most shares every cap allows, and the cap that said so. `by_risk` is how many the risk of a trade allows,
/// where the stop is known.
fn most_shares(i: &SizingInput, by_risk: Option<Decimal>) -> (Decimal, &'static str) {
    let hundred = Decimal::ONE_HUNDRED;
    let caps: [(&'static str, Decimal); 4] = [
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
    let (mut binding, mut qty) = ("risk per trade", by_risk.unwrap_or(Decimal::MAX));
    for (name, cap) in caps {
        if cap < qty {
            qty = cap;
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
    (qty, binding)
}

/// Getting in at the entry and out at `exit_usd`: both commissions and the spread.
fn round_trip_usd(i: &SizingInput, qty: Decimal, exit_usd: Decimal) -> Decimal {
    i.commission.one_side(qty, i.entry_usd)
        + i.commission.one_side(qty, exit_usd)
        + i.spread_usd * qty
}

/// What an account's size leaves for one stock, before a strategy has named a stop and a target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Room {
    /// The smallest target, in percent over the entry, at which costs stay within their share of the profit.
    pub min_target_pct: Decimal,
    /// The widest stop, in percent under the entry, at which one share stays within the risk of a trade.
    pub widest_stop_pct: Decimal,
}

/// [`size`]'s caps and cost check turned round, at the most shares the caps allow: `i`'s stop and target aren't
/// looked at. Both are rounded to a tenth, to the safe side. None when the caps allow no share at all.
pub fn room(i: &SizingInput) -> Option<Room> {
    catch_unwind(AssertUnwindSafe(|| room_unguarded(i))).unwrap_or(None)
}

fn room_unguarded(i: &SizingInput) -> Option<Room> {
    if !inputs_are_positive(i) || i.max_cost_share_of_reward_pct <= Decimal::ZERO {
        return None;
    }
    let (qty, _) = most_shares(i, None);
    if qty < Decimal::ONE {
        return None;
    }
    // The commission's cap grows with the exit's price, so the target that pays for it moves a little too: each
    // round adds what the one before it left out, until a target pays for itself.
    let mut target = i.entry_usd;
    for _ in 0..20 {
        let costs = round_trip_usd(i, qty, target);
        let pays =
            i.entry_usd + costs * Decimal::ONE_HUNDRED / i.max_cost_share_of_reward_pct / qty;
        if pays <= target {
            break;
        }
        target = pays;
    }
    let pct = |usd: Decimal| usd / i.entry_usd * Decimal::ONE_HUNDRED;
    Some(Room {
        min_target_pct: pct(target - i.entry_usd)
            .round_dp_with_strategy(1, RoundingStrategy::ToPositiveInfinity),
        widest_stop_pct: pct(risk_budget_usd(i))
            .round_dp_with_strategy(1, RoundingStrategy::ToZero),
    })
}

fn size_unguarded(i: &SizingInput) -> Sizing {
    if !inputs_are_positive(i) {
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
    let by_risk = floor_shares(risk_budget_usd(i) / per_share_risk);
    let (qty, binding) = most_shares(i, Some(by_risk));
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
    let round_trip_cost_usd = round_trip_usd(i, qty, target);
    if reward_usd <= Decimal::ZERO
        || round_trip_cost_usd * hundred > i.max_cost_share_of_reward_pct * reward_usd
    {
        return Sizing::Reject {
            rule: "S03_COSTS_TOO_HIGH",
            detail: format!(
                "getting in and out of {qty} costs USD {round_trip_cost_usd}, over {}% of the planned profit of USD {}",
                i.max_cost_share_of_reward_pct.normalize(),
                reward_usd.round_dp(2)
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

    /// A practice account of CAD 1,000 on Tiered, with orders of at most CAD 200.
    fn small() -> SizingInput {
        SizingInput {
            equity_cad: d("1000"),
            entry_usd: d("100"),
            max_position_pct: d("25"),
            max_order_value_cad: d("200"),
            available_usd: d("714"),
            commission: Commission {
                per_share_usd: d("0.0035"),
                min_usd: d("0.35"),
                passed_on_per_share_usd: d("0.0032"),
                ..Commission::ibkr_fixed_us()
            },
            ..example()
        }
    }

    #[test]
    fn a_small_accounts_room_is_worked_out_from_its_order_size() {
        // CAD 200 is USD 142.86: one share. USD 0.35 each way and 0.02 of spread are USD 0.72, a fifth of 3.60.
        // One share may lose CAD 10, which is USD 7.14.
        let r = room(&small()).unwrap();
        assert_eq!((r.min_target_pct, r.widest_stop_pct), (d("3.6"), d("7.1")));
        // Fourteen shares at USD 10 cost 0.39 each way (0.35 and 14 x 0.0032) and 14 x 0.02: USD 1.06, a fifth
        // of 5.30, which is 3.79% of 140.
        let cheap = SizingInput {
            entry_usd: d("10"),
            ..small()
        };
        let r = room(&cheap).unwrap();
        assert_eq!((r.min_target_pct, r.widest_stop_pct), (d("3.8"), d("71.4")));
        // On Fixed the same share needs 10.1%: USD 1 each way and the spread.
        let fixed = SizingInput {
            commission: Commission::ibkr_fixed_us(),
            ..small()
        };
        assert_eq!(room(&fixed).unwrap().min_target_pct, d("10.1"));
        // One share costs more than an order may be.
        let dear = SizingInput {
            entry_usd: d("142.90"),
            ..small()
        };
        assert_eq!(room(&dear), None);
        // The stop and the target aren't looked at.
        let named = SizingInput {
            stop_usd: d("99"),
            target_usd: Some(d("100.50")),
            ..small()
        };
        assert_eq!(room(&named), room(&small()));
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
        // Fees passed on come on top of the minimum and of the cap.
        let t = Commission {
            per_share_usd: d("0.0035"),
            min_usd: d("0.35"),
            passed_on_per_share_usd: d("0.0032"),
            ..c
        };
        assert_eq!(t.one_side(d("7"), d("187.25")), d("0.37"));
        assert_eq!(t.one_side(d("1000"), d("50")), d("6.70"));
        assert_eq!(t.one_side(d("10"), d("2")), d("0.23"));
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

        /// What [`room`] says is what [`size`] does: a target it calls large enough passes the cost check, one well
        /// under it doesn't, and one share fits the risk at the widest stop and not beyond it.
        #[test]
        fn room_and_size_agree(equity in 500u32..500_000, entry_c in 200u32..100_000, order in 100u32..5_000,
                               spread_c in 0u32..20, tiered in proptest::bool::ANY) {
            let i = SizingInput {
                equity_cad: Decimal::from(equity),
                entry_usd: Decimal::from(entry_c) / d("100"),
                max_position_pct: d("100"),
                max_order_value_cad: Decimal::from(order),
                available_usd: Decimal::from(1_000_000),
                liquidity_cap_shares: Decimal::from(1_000_000),
                spread_usd: Decimal::from(spread_c) / d("100"),
                commission: if tiered { small().commission } else { Commission::ibkr_fixed_us() },
                ..example()
            };
            let one = |stop: Decimal, target: Option<Decimal>| {
                size(&SizingInput { stop_usd: stop, target_usd: target, ..i.clone() })
            };
            let at = |pct: Decimal| i.entry_usd * (Decimal::ONE + pct / d("100"));
            let Some(r) = room(&i) else {
                // No share fits, whatever the stop.
                let s = one(i.entry_usd - d("0.01"), None);
                proptest::prop_assert!(matches!(s, Sizing::Reject { rule: "S02_SIZE_BELOW_ONE_SHARE", .. }), "{s:?}");
                return Ok(());
            };
            // A stop so close that the risk of a trade allows more shares than the other caps.
            let near = i.entry_usd - d("0.0001");
            let enough = one(near, Some(at(r.min_target_pct + d("0.1"))));
            proptest::prop_assert!(matches!(enough, Sizing::Size { .. }), "{r:?} {enough:?}");
            let short = one(near, Some(at(r.min_target_pct - d("0.2"))));
            proptest::prop_assert!(matches!(short, Sizing::Reject { rule: "S03_COSTS_TOO_HIGH", .. }), "{r:?} {short:?}");
            if r.widest_stop_pct > Decimal::ZERO && r.widest_stop_pct < d("90") {
                let far = one(at(-r.widest_stop_pct), None);
                proptest::prop_assert!(!matches!(far, Sizing::Reject { rule: "S02_SIZE_BELOW_ONE_SHARE", .. }), "{far:?}");
                let beyond = one(at(-r.widest_stop_pct - d("0.2")), None);
                proptest::prop_assert!(matches!(beyond, Sizing::Reject { rule: "S02_SIZE_BELOW_ONE_SHARE", .. }), "{beyond:?}");
            }
        }
    }
}
