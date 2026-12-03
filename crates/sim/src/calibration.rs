//! The calibration report (Doc 9, 9.10; Stage 5, B64): what the shadow simulator predicted for each Paper or
//! Live order next to what IBKR did, added up so you can decide whether to change a setting.
//!
//! [`report`] is pure: the same rows always give the same figures. It reads `trd.SimShadow` rows as [`Sample`]s
//! and the times IBKR took to acknowledge orders, and never changes a setting itself (9.10: changes are yours).
//!
//! The blueprint names the report and what each setting is tuned from, not the figures. These are my choices:
//!
//! - **Outcomes.** Each order is one of: both filled, only the simulator filled, only IBKR filled, neither.
//! - **Late by.** For orders both filled: IBKR's first fill minus the predicted first fill, in milliseconds.
//!   Positive means IBKR was later than the simulator said.
//! - **Worse by.** For orders both filled: how much worse IBKR's average price was, a share. A buy that paid more
//!   and a sell that got less are both positive. In dollars it is that times the shares IBKR filled.
//! - **The middle value** of an even count is the mean of the two middle values.
//! - **A setting is suggested** only from [`MIN_SAMPLES`] measurements or more, and only from orders predicted
//!   with the settings in force now.
//! - **`arrival_ms`** is suggested as the median time from sending to IBKR's acknowledgement, as 9.10 says.
//! - **`stop_ms`** is suggested as the setting now plus the median the stops' fills were late by. 9.10 tunes it
//!   from "the triggering print to the stop's fill"; the shadow's predicted fill is that print plus the setting,
//!   so the two are the same number.
//! - `impact_ticks` and `queue_fraction` get no suggestion from Paper (9.10: Paper fills come from the top of the
//!   book), and none from here at all yet.

use crate::engine::{Basis, Ms, Params};
use rust_decimal::Decimal;
use std::collections::BTreeMap;

/// The fewest measurements a suggested setting is made from.
pub const MIN_SAMPLES: usize = 20;

/// The order the report lists the fill rules in.
pub const BASES: [Basis; 5] = [
    Basis::Marketable,
    Basis::PriceCame,
    Basis::TradeThrough,
    Basis::Queue,
    Basis::Stop,
];

/// The name `trd.SimShadow.PredictedBasis` keeps for a fill rule.
pub fn basis_name(b: Basis) -> &'static str {
    match b {
        Basis::Marketable => "Marketable",
        Basis::PriceCame => "PriceCame",
        Basis::TradeThrough => "TradeThrough",
        Basis::Queue => "Queue",
        Basis::Stop => "Stop",
    }
}

/// The rule a stored name stands for; `None` for one the live simulator doesn't have, such as `BarReplay`.
pub fn basis_of(name: &str) -> Option<Basis> {
    BASES.into_iter().find(|b| basis_name(*b) == name)
}

/// One side of an order's row: its first fill, the shares filled in all and their average price.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fill {
    pub first_fill_ms: Ms,
    pub qty: Decimal,
    pub avg_price: Decimal,
}

/// One order's `trd.SimShadow` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sample {
    /// The simulator version that made the prediction.
    pub version: String,
    pub buy: bool,
    /// The predicted fill and the rule that made it; `None`: the simulator predicted no fill.
    pub predicted: Option<(Fill, Basis)>,
    /// `None`: IBKR filled nothing.
    pub actual: Option<Fill>,
}

/// A set of measurements in short: how many, the middle one, the smallest and the largest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spread {
    pub count: usize,
    pub median: Decimal,
    pub min: Decimal,
    pub max: Decimal,
}

/// `None` for no measurements.
pub fn spread(values: &[Decimal]) -> Option<Spread> {
    let mut v = values.to_vec();
    v.sort();
    let (min, max) = (*v.first()?, *v.last()?);
    let mid = v.len() / 2;
    let median = if v.len() % 2 == 1 {
        v[mid]
    } else {
        (v[mid - 1] + v[mid]) / Decimal::TWO
    };
    Some(Spread {
        count: v.len(),
        median,
        min,
        max,
    })
}

/// The orders one fill rule was predicted for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BasisLine {
    pub basis: Basis,
    /// Orders the simulator predicted a fill for by this rule.
    pub predicted: usize,
    /// Of those, the ones IBKR filled too.
    pub both: usize,
    pub late_ms: Option<Spread>,
    pub worse_per_share: Option<Spread>,
}

/// The orders predicted by one simulator version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub version: String,
    pub orders: usize,
    pub both: usize,
    pub sim_only: usize,
    pub broker_only: usize,
    pub neither: usize,
    /// Over the orders both filled.
    pub late_ms: Option<Spread>,
    pub worse_per_share: Option<Spread>,
    /// What IBKR's fills cost beyond the prediction, over the orders both filled; negative: IBKR was better.
    pub worse_usd: Decimal,
    /// Shares filled, over every order.
    pub predicted_shares: Decimal,
    pub actual_shares: Decimal,
    /// Only the rules that predicted a fill, in [`BASES`]' order.
    pub by_basis: Vec<BasisLine>,
}

/// What the measurements say about one setting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tuning {
    pub setting: &'static str,
    pub now: Ms,
    /// What was measured, in milliseconds: for `arrival_ms` the times to IBKR's acknowledgement, for `stop_ms`
    /// what the stops' fills were late by.
    pub measured: Option<Spread>,
    /// `None` below [`MIN_SAMPLES`] measurements.
    pub suggested: Option<Ms>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// The version in force now first, then the others by name.
    pub versions: Vec<Version>,
    pub arrival: Tuning,
    pub stop: Tuning,
}

/// IBKR's first fill minus the predicted one.
fn late(predicted: &Fill, actual: &Fill) -> Decimal {
    Decimal::from(actual.first_fill_ms) - Decimal::from(predicted.first_fill_ms)
}

/// How much worse a share IBKR's price was.
fn worse(buy: bool, predicted: &Fill, actual: &Fill) -> Decimal {
    if buy {
        actual.avg_price - predicted.avg_price
    } else {
        predicted.avg_price - actual.avg_price
    }
}

fn version(name: &str, rows: &[&Sample]) -> Version {
    let mut v = Version {
        version: name.to_string(),
        orders: rows.len(),
        both: 0,
        sim_only: 0,
        broker_only: 0,
        neither: 0,
        late_ms: None,
        worse_per_share: None,
        worse_usd: Decimal::ZERO,
        predicted_shares: Decimal::ZERO,
        actual_shares: Decimal::ZERO,
        by_basis: Vec::new(),
    };
    let (mut lates, mut worses) = (Vec::new(), Vec::new());
    for s in rows {
        match (&s.predicted, &s.actual) {
            (Some((p, _)), Some(a)) => {
                v.both += 1;
                lates.push(late(p, a));
                worses.push(worse(s.buy, p, a));
                v.worse_usd += worse(s.buy, p, a) * a.qty;
            }
            (Some(_), None) => v.sim_only += 1,
            (None, Some(_)) => v.broker_only += 1,
            (None, None) => v.neither += 1,
        }
        v.predicted_shares += s.predicted.map_or(Decimal::ZERO, |(p, _)| p.qty);
        v.actual_shares += s.actual.map_or(Decimal::ZERO, |a| a.qty);
    }
    v.late_ms = spread(&lates);
    v.worse_per_share = spread(&worses);
    for basis in BASES {
        let of: Vec<(&Sample, &Fill)> = rows
            .iter()
            .filter_map(|s| match &s.predicted {
                Some((p, b)) if *b == basis => Some((*s, p)),
                _ => None,
            })
            .collect();
        if of.is_empty() {
            continue;
        }
        let both: Vec<(bool, &Fill, &Fill)> = of
            .iter()
            .filter_map(|(s, p)| s.actual.as_ref().map(|a| (s.buy, *p, a)))
            .collect();
        let lates: Vec<Decimal> = both.iter().map(|(_, p, a)| late(p, a)).collect();
        let worses: Vec<Decimal> = both.iter().map(|(buy, p, a)| worse(*buy, p, a)).collect();
        v.by_basis.push(BasisLine {
            basis,
            predicted: of.len(),
            both: both.len(),
            late_ms: spread(&lates),
            worse_per_share: spread(&worses),
        });
    }
    v
}

/// A whole number of milliseconds, never below 0, from at least [`MIN_SAMPLES`] measurements.
fn suggest(measured: Option<Spread>, base: Ms) -> Option<Ms> {
    use rust_decimal::prelude::ToPrimitive;
    let m = measured.filter(|m| m.count >= MIN_SAMPLES)?;
    let ms = (Decimal::from(base) + m.median)
        .round_dp_with_strategy(0, rust_decimal::RoundingStrategy::MidpointAwayFromZero)
        .to_i64()?;
    Some(ms.max(0))
}

/// The report over `samples`, with `acks_ms` the times from sending an order to IBKR's acknowledgement.
/// `current` is the simulator version in force now and `params` its settings. An acknowledgement time below 0 is
/// a clock fault and is left out.
pub fn report(samples: &[Sample], acks_ms: &[Ms], current: &str, params: &Params) -> Report {
    let mut by_version: BTreeMap<&str, Vec<&Sample>> = BTreeMap::new();
    for s in samples {
        by_version.entry(s.version.as_str()).or_default().push(s);
    }
    let mut versions: Vec<Version> = Vec::new();
    if let Some(rows) = by_version.remove(current) {
        versions.push(version(current, &rows));
    }
    versions.extend(by_version.iter().map(|(name, rows)| version(name, rows)));

    let acks: Vec<Decimal> = acks_ms
        .iter()
        .filter(|ms| **ms >= 0)
        .map(|ms| Decimal::from(*ms))
        .collect();
    let acks = spread(&acks);
    let stops = versions
        .first()
        .filter(|v| v.version == current)
        .and_then(|v| v.by_basis.iter().find(|l| l.basis == Basis::Stop))
        .and_then(|l| l.late_ms);
    Report {
        versions,
        arrival: Tuning {
            setting: "arrival_ms",
            now: params.arrival_ms,
            measured: acks,
            suggested: suggest(acks, 0),
        },
        stop: Tuning {
            setting: "stop_ms",
            now: params.stop_ms,
            measured: stops,
            suggested: suggest(stops, params.stop_ms),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    fn fill(at: Ms, qty: i64, price: &str) -> Fill {
        Fill {
            first_fill_ms: at,
            qty: Decimal::from(qty),
            avg_price: d(price),
        }
    }

    fn sample(
        version: &str,
        buy: bool,
        predicted: Option<(Fill, Basis)>,
        actual: Option<Fill>,
    ) -> Sample {
        Sample {
            version: version.to_string(),
            buy,
            predicted,
            actual,
        }
    }

    fn sp(count: usize, median: &str, min: &str, max: &str) -> Option<Spread> {
        Some(Spread {
            count,
            median: d(median),
            min: d(min),
            max: d(max),
        })
    }

    /// A scripted week of seven Paper orders, with every figure worked out by hand in the comments.
    fn week() -> Vec<Sample> {
        let t = 1_000_000;
        vec![
            // 1. Buy 100, predicted at 10.00 after 300 ms, IBKR at 10.02 after 450 ms: 150 ms late, 0.02 a share
            //    worse, 2.00 USD.
            sample(
                "sim-1",
                true,
                Some((fill(t + 300, 100, "10.00"), Basis::Marketable)),
                Some(fill(t + 450, 100, "10.02")),
            ),
            // 2. Buy 50, predicted at 20.00, IBKR at 19.99 and 100 ms early: -100 ms, -0.01 a share, -0.50 USD.
            sample(
                "sim-1",
                true,
                Some((fill(t + 5_300, 50, "20.00"), Basis::Marketable)),
                Some(fill(t + 5_200, 50, "19.99")),
            ),
            // 3. A stop selling 100, predicted at 9.50, IBKR at 9.45 and 400 ms late: 0.05 a share worse, 5.00.
            sample(
                "sim-1",
                false,
                Some((fill(t + 9_250, 100, "9.50"), Basis::Stop)),
                Some(fill(t + 9_650, 100, "9.45")),
            ),
            // 4. A stop selling 200, predicted at 30.00, IBKR at 30.00 and 200 ms late, but only 150 shares.
            sample(
                "sim-1",
                false,
                Some((fill(t + 20_250, 200, "30.00"), Basis::Stop)),
                Some(fill(t + 20_450, 150, "30.00")),
            ),
            // 5. A resting sell the simulator filled from the queue and IBKR never did.
            sample(
                "sim-1",
                false,
                Some((fill(t + 30_000, 80, "11.00"), Basis::Queue)),
                None,
            ),
            // 6. A resting buy only IBKR filled.
            sample("sim-1", true, None, Some(fill(t + 40_000, 60, "12.00"))),
            // 7. An order neither filled.
            sample("sim-1", true, None, None),
        ]
    }

    #[test]
    fn the_scripted_week_matches_the_hand_calculation() {
        let r = report(&week(), &[], "sim-1", &Params::default());
        assert_eq!(r.versions.len(), 1);
        let v = &r.versions[0];
        assert_eq!(v.version, "sim-1");
        assert_eq!(
            (v.orders, v.both, v.sim_only, v.broker_only, v.neither),
            (7, 4, 1, 1, 1)
        );
        // Late by: -100, 150, 200, 400. The middle two are 150 and 200, so the median is 175.
        assert_eq!(v.late_ms, sp(4, "175", "-100", "400"));
        // Worse by: -0.01, 0.00, 0.02, 0.05. The median is (0.00 + 0.02) / 2 = 0.01.
        assert_eq!(v.worse_per_share, sp(4, "0.01", "-0.01", "0.05"));
        // 0.02 x 100 - 0.01 x 50 + 0.05 x 100 + 0.00 x 150 = 2.00 - 0.50 + 5.00 + 0 = 6.50.
        assert_eq!(v.worse_usd, d("6.50"));
        // Predicted: 100 + 50 + 100 + 200 + 80 = 530. IBKR: 100 + 50 + 100 + 150 + 60 = 460.
        assert_eq!(v.predicted_shares, d("530"));
        assert_eq!(v.actual_shares, d("460"));
        assert_eq!(
            v.by_basis,
            vec![
                // Orders 1 and 2: late 150 and -100, median 25; worse 0.02 and -0.01, median 0.005.
                BasisLine {
                    basis: Basis::Marketable,
                    predicted: 2,
                    both: 2,
                    late_ms: sp(2, "25", "-100", "150"),
                    worse_per_share: sp(2, "0.005", "-0.01", "0.02"),
                },
                // Order 5 alone, and IBKR never filled it.
                BasisLine {
                    basis: Basis::Queue,
                    predicted: 1,
                    both: 0,
                    late_ms: None,
                    worse_per_share: None,
                },
                // Orders 3 and 4: late 400 and 200, median 300; worse 0.05 and 0.00, median 0.025.
                BasisLine {
                    basis: Basis::Stop,
                    predicted: 2,
                    both: 2,
                    late_ms: sp(2, "300", "200", "400"),
                    worse_per_share: sp(2, "0.025", "0.00", "0.05"),
                },
            ]
        );
        // Two stops are far fewer than 20: what was measured is shown, and nothing is suggested.
        assert_eq!(r.stop.measured, sp(2, "300", "200", "400"));
        assert_eq!((r.stop.now, r.stop.suggested), (250, None));
        assert_eq!(
            (r.arrival.now, r.arrival.measured, r.arrival.suggested),
            (300, None, None)
        );
    }

    #[test]
    fn a_sell_that_got_less_is_worse_and_a_buy_that_paid_less_is_better() {
        let p = fill(0, 10, "10.00");
        assert_eq!(worse(true, &p, &fill(0, 10, "10.03")), d("0.03"));
        assert_eq!(worse(true, &p, &fill(0, 10, "9.98")), d("-0.02"));
        assert_eq!(worse(false, &p, &fill(0, 10, "9.98")), d("0.02"));
        assert_eq!(worse(false, &p, &fill(0, 10, "10.03")), d("-0.03"));
    }

    #[test]
    fn the_cost_is_over_the_shares_ibkr_filled_not_the_shares_predicted() {
        // A sell predicted for 200 shares at 30.00; IBKR filled 150 at 29.90. 0.10 a share worse on 150 shares is
        // 15.00, not the 20.00 that 200 shares would give.
        let rows = [sample(
            "sim-1",
            false,
            Some((fill(0, 200, "30.00"), Basis::Marketable)),
            Some(fill(10, 150, "29.90")),
        )];
        let r = report(&rows, &[], "sim-1", &Params::default());
        assert_eq!(r.versions[0].worse_usd, d("15.00"));
        assert_eq!(r.versions[0].worse_per_share, sp(1, "0.10", "0.10", "0.10"));
        assert_eq!(
            (r.versions[0].predicted_shares, r.versions[0].actual_shares),
            (d("200"), d("150"))
        );
    }

    #[test]
    fn the_middle_value() {
        assert_eq!(spread(&[]), None);
        assert_eq!(spread(&[d("7")]), sp(1, "7", "7", "7"));
        assert_eq!(spread(&[d("9"), d("1"), d("5")]), sp(3, "5", "1", "9"));
        assert_eq!(
            spread(&[d("9"), d("1"), d("5"), d("6")]),
            sp(4, "5.5", "1", "9")
        );
    }

    #[test]
    fn arrival_is_suggested_from_twenty_acknowledgements_and_not_from_nineteen() {
        // 101, 102, ... 120: the middle two are 110 and 111, so the median is 110.5, which rounds to 111.
        let acks: Vec<Ms> = (101..=120).collect();
        let r = report(&[], &acks, "sim-1", &Params::default());
        assert_eq!(r.arrival.measured, sp(20, "110.5", "101", "120"));
        assert_eq!(r.arrival.suggested, Some(111));
        assert!(r.versions.is_empty());

        // 101 ... 119: the median is 110, and 19 are too few.
        let r = report(&[], &acks[..19], "sim-1", &Params::default());
        assert_eq!(r.arrival.measured, sp(19, "110", "101", "119"));
        assert_eq!(r.arrival.suggested, None);
    }

    #[test]
    fn an_acknowledgement_before_the_send_is_left_out() {
        let mut acks: Vec<Ms> = (101..=120).collect();
        acks.push(-5_000);
        acks.push(-1);
        let r = report(&[], &acks, "sim-1", &Params::default());
        assert_eq!(r.arrival.measured, sp(20, "110.5", "101", "120"));
        // 0 ms is a real measurement.
        let r = report(&[], &[0], "sim-1", &Params::default());
        assert_eq!(r.arrival.measured, sp(1, "0", "0", "0"));
    }

    fn stops(version: &str, n: i64, late_by: impl Fn(i64) -> Ms) -> Vec<Sample> {
        (0..n)
            .map(|i| {
                let t = 1_000_000 + i * 60_000;
                sample(
                    version,
                    false,
                    Some((fill(t, 10, "10.00"), Basis::Stop)),
                    Some(fill(t + late_by(i), 10, "10.00")),
                )
            })
            .collect()
    }

    #[test]
    fn stop_ms_is_the_setting_plus_what_twenty_stops_were_late_by() {
        // Late by 80, 81, ... 99: the median is (89 + 90) / 2 = 89.5. 250 + 89.5 = 339.5, which rounds to 340.
        let r = report(
            &stops("sim-1", 20, |i| 80 + i),
            &[],
            "sim-1",
            &Params::default(),
        );
        assert_eq!(r.stop.measured, sp(20, "89.5", "80", "99"));
        assert_eq!(r.stop.suggested, Some(340));

        // With the setting at 100, the same stops say 189.5, which rounds to 190.
        let params = Params {
            stop_ms: 100,
            ..Params::default()
        };
        let r = report(&stops("sim-1", 20, |i| 80 + i), &[], "sim-1", &params);
        assert_eq!((r.stop.now, r.stop.suggested), (100, Some(190)));

        // Nineteen are too few.
        let r = report(
            &stops("sim-1", 19, |i| 80 + i),
            &[],
            "sim-1",
            &Params::default(),
        );
        assert_eq!(r.stop.measured.map(|m| m.count), Some(19));
        assert_eq!(r.stop.suggested, None);
    }

    #[test]
    fn stops_that_fill_much_earlier_than_predicted_never_suggest_a_setting_below_zero() {
        // 400 ms early, every one: 250 - 400 = -150, so 0.
        let r = report(
            &stops("sim-1", 20, |_| -400),
            &[],
            "sim-1",
            &Params::default(),
        );
        assert_eq!(r.stop.measured, sp(20, "-400", "-400", "-400"));
        assert_eq!(r.stop.suggested, Some(0));
        // 100 ms early: 150.
        let r = report(
            &stops("sim-1", 20, |_| -100),
            &[],
            "sim-1",
            &Params::default(),
        );
        assert_eq!(r.stop.suggested, Some(150));
    }

    #[test]
    fn only_marketable_fills_never_move_stop_ms() {
        let rows: Vec<Sample> = stops("sim-1", 25, |_| 500)
            .into_iter()
            .map(|mut s| {
                s.predicted = s.predicted.map(|(f, _)| (f, Basis::Marketable));
                s
            })
            .collect();
        let r = report(&rows, &[], "sim-1", &Params::default());
        assert_eq!((r.stop.measured, r.stop.suggested), (None, None));
    }

    #[test]
    fn each_version_is_reported_apart_and_only_the_one_in_force_tunes() {
        // 25 stops of an older version, 600 ms late; 3 of the one in force, 10 ms late.
        let mut rows = stops("sim-0", 25, |_| 600);
        rows.extend(stops("sim-2", 3, |_| 10));
        rows.extend(stops("sim-1", 3, |_| 10));
        let r = report(&rows, &[], "sim-1", &Params::default());
        let names: Vec<&str> = r.versions.iter().map(|v| v.version.as_str()).collect();
        assert_eq!(names, ["sim-1", "sim-0", "sim-2"]);
        assert_eq!(
            r.versions.iter().map(|v| v.orders).collect::<Vec<_>>(),
            [3, 25, 3]
        );
        assert_eq!(r.versions[1].late_ms, sp(25, "600", "600", "600"));
        assert_eq!(r.stop.measured, sp(3, "10", "10", "10"));
        assert_eq!(r.stop.suggested, None);

        // With no order of the version in force, an older version's stops tune nothing.
        let r = report(
            &stops("sim-0", 25, |_| 600),
            &[],
            "sim-1",
            &Params::default(),
        );
        assert_eq!(r.versions[0].version, "sim-0");
        assert_eq!((r.stop.measured, r.stop.suggested), (None, None));
    }

    #[test]
    fn every_rule_has_the_name_the_table_keeps_and_reads_back() {
        let names: Vec<&str> = BASES.into_iter().map(basis_name).collect();
        assert_eq!(
            names,
            ["Marketable", "PriceCame", "TradeThrough", "Queue", "Stop"]
        );
        for b in BASES {
            assert_eq!(basis_of(basis_name(b)), Some(b));
        }
        assert_eq!(basis_of("BarReplay"), None);
        assert_eq!(basis_of("stop"), None);
        assert_eq!(basis_of(""), None);
    }

    #[test]
    fn no_rows_is_an_empty_report() {
        let r = report(&[], &[], "sim-1", &Params::default());
        assert!(r.versions.is_empty());
        assert_eq!((r.arrival.measured, r.arrival.suggested), (None, None));
        assert_eq!((r.stop.measured, r.stop.suggested), (None, None));
        assert_eq!(
            (r.arrival.setting, r.stop.setting),
            ("arrival_ms", "stop_ms")
        );
    }
}
