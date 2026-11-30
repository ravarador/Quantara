//! Property tests for the historical-data pacing budget.
//!
//! Random request streams are queued in arrival order and each is sent at the first moment the
//! budget allows. The resulting schedule is then checked by brute force against IBKR's own rules
//! (no margin), against the budget's rules with the margin, and for tightness: no request waited
//! longer than the rules with the margin require.

use broker_ibkr::pacing::{HistoryBudget, Request, Size, WINDOW_MS, What};
use proptest::prelude::*;

fn request() -> impl Strategy<Value = Request> {
    (
        1i32..=3,
        prop_oneof![Just(What::Trades), Just(What::Midpoint), Just(What::BidAsk)],
        // Eight durations per series, so the burst rule can bind before the identical one.
        prop_oneof![
            1 => Just("realtime".to_string()),
            6 => (1u32..=8).prop_map(|n| format!("{n}800 S,5 secs,RTH")),
        ],
        prop_oneof![4 => Just(Size::Small), 1 => Just(Size::Large)],
    )
        .prop_map(|(contract_id, what, params, size)| Request {
            contract_id,
            exchange: "SMART".to_string(),
            what,
            params,
            size,
        })
}

fn same_series(a: &Request, b: &Request) -> bool {
    a.contract_id == b.contract_id && a.exchange == b.exchange && a.what == b.what
}

/// The budget's rules, written out directly with their own numbers: IBKR's small-bar limits
/// plus a one-second margin, and half a second between requests for larger bars.
fn allowed(sent: &[(i64, Request)], now: i64, r: &Request) -> bool {
    if r.size == Size::Large {
        return !sent
            .iter()
            .any(|(t, q)| q.size == Size::Large && now - t < 500);
    }
    let small = || sent.iter().filter(|(_, q)| q.size == Size::Small);
    let identical = small().any(|(t, q)| q == r && now - t < 16_000);
    let burst = small()
        .filter(|(t, q)| same_series(q, r) && now - t < 3_000)
        .count()
        >= 5;
    let used: u32 = small()
        .filter(|(t, _)| now - t < 601_000)
        .map(|(_, q)| q.weight())
        .sum();
    !identical && !burst && used + r.weight() <= 60
}

/// IBKR's published rules for small bars, with no margin, and our spacing for larger ones.
fn obeys_ibkr(all: &[(i64, Request)]) -> Result<(), String> {
    let large: Vec<i64> = all
        .iter()
        .filter(|(_, q)| q.size == Size::Large)
        .map(|(t, _)| *t)
        .collect();
    if let Some(w) = large.windows(2).find(|w| w[1] - w[0] < 500) {
        return Err(format!("large-bar requests at {} and {}", w[0], w[1]));
    }
    let sent: Vec<(i64, Request)> = all
        .iter()
        .filter(|(_, q)| q.size == Size::Small)
        .cloned()
        .collect();
    for (j, (tj, rj)) in sent.iter().enumerate() {
        for (ti, ri) in &sent[..j] {
            if ri == rj && tj - ti <= 15_000 {
                return Err(format!("identical requests at {ti} and {tj}"));
            }
        }
    }
    for (i, (ti, ri)) in sent.iter().enumerate() {
        let series: Vec<i64> = sent[i..]
            .iter()
            .filter(|(_, q)| same_series(q, ri))
            .map(|(t, _)| *t)
            .collect();
        if series.len() >= 6 && series[5] - ti <= 2_000 {
            return Err(format!(
                "six requests for one series from {ti} to {}",
                series[5]
            ));
        }
        let weight: u32 = sent[i..]
            .iter()
            .filter(|(t, _)| t - ti <= 600_000)
            .map(|(_, q)| q.weight())
            .sum();
        if weight > 60 {
            return Err(format!("weight {weight} in the ten minutes from {ti}"));
        }
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1_000))]

    #[test]
    fn the_schedule_obeys_ibkr_and_never_waits_longer_than_needed(
        arrivals in prop::collection::vec(
            (prop_oneof![3 => 0i64..=1_500, 1 => 0i64..=40_000], request()),
            1..160,
        ),
    ) {
        let mut budget = HistoryBudget::new();
        let mut sent: Vec<(i64, Request)> = Vec::new();
        let mut arrival = 0i64;
        let mut last = 0i64;
        for (dt, r) in arrivals {
            arrival += dt;
            let ready = arrival.max(last);
            let mut t = ready;
            let mut rounds = 0;
            while let Err(w) = budget.check(t, &r) {
                prop_assert!(w.until_ms > t, "a wait must move time forward");
                t = w.until_ms;
                rounds += 1;
                prop_assert!(rounds <= 1, "one wait is enough when nothing else is sent");
            }
            prop_assert!(allowed(&sent, t, &r), "the budget allowed what its rules forbid");
            if t > ready {
                prop_assert!(!allowed(&sent, t - 1, &r), "waited longer than needed");
            }
            budget.record(t, r.clone());
            sent.push((t, r));
            last = t;
            prop_assert_eq!(
                budget.used(t),
                sent.iter()
                    .filter(|(s, q)| q.size == Size::Small && t - s < WINDOW_MS)
                    .map(|(_, q)| q.weight())
                    .sum::<u32>()
            );
        }
        if let Err(e) = obeys_ibkr(&sent) {
            prop_assert!(false, "{}", e);
        }
    }

    /// Many requests for one series, none identical: only the burst rule can hold one back.
    #[test]
    fn a_burst_wait_is_exact(
        gaps in prop::collection::vec(0i64..=400, 0..14),
        later in 0i64..=3_500,
    ) {
        let series = |params: String| Request {
            contract_id: 1,
            exchange: "SMART".to_string(),
            what: What::Trades,
            params,
            size: Size::Small,
        };
        let mut budget = HistoryBudget::new();
        let mut sent: Vec<(i64, Request)> = Vec::new();
        let mut t = 0i64;
        for (i, dt) in gaps.iter().enumerate() {
            t += dt;
            let r = series(format!("{} D,1 min,RTH", i + 1));
            budget.record(t, r.clone());
            sent.push((t, r));
        }
        let probe = series("30 D,1 min,RTH".to_string());
        let now = t + later;
        match budget.check(now, &probe) {
            Ok(()) => prop_assert!(allowed(&sent, now, &probe)),
            Err(w) => {
                prop_assert!(!allowed(&sent, now, &probe));
                prop_assert!(!allowed(&sent, w.until_ms - 1, &probe));
                prop_assert!(allowed(&sent, w.until_ms, &probe));
            }
        }
    }

    /// `check` agrees with the rules at any later time, not only at the moments it suggests.
    #[test]
    fn check_agrees_with_the_rules(
        history in prop_oneof![
            prop::collection::vec((0i64..=3_000, request()), 0..12),
            prop::collection::vec((0i64..=3_000, request()), 0..90),
            // Dense bursts, so more than five requests for one series can be on record.
            prop::collection::vec((0i64..=200, request()), 0..40),
        ],
        probe in request(),
        fresh_params in any::<bool>(),
        later in prop_oneof![3 => 0i64..=20_000, 1 => 0i64..=700_000],
    ) {
        let mut budget = HistoryBudget::new();
        let mut sent: Vec<(i64, Request)> = Vec::new();
        let mut t = 0i64;
        for (dt, r) in history {
            t += dt;
            // Record without checking, so the history may already break the rules.
            budget.record(t, r.clone());
            sent.push((t, r));
        }
        let mut probe = probe;
        if fresh_params {
            // Same series as some history, never identical to it: lets the burst rule decide.
            probe.params = "900 S,5 secs,RTH".to_string();
        }
        let now = t + later;
        // The budget forgets old requests; that must not change any answer.
        prop_assert_eq!(budget.check(now, &probe).is_ok(), allowed(&sent, now, &probe));
        if let Err(w) = budget.check(now, &probe) {
            // The wait is exact: still held a millisecond before it ends, free when it ends.
            prop_assert!(w.until_ms > now);
            prop_assert!(!allowed(&sent, w.until_ms - 1, &probe));
            prop_assert!(allowed(&sent, w.until_ms, &probe));
        }
    }
}
