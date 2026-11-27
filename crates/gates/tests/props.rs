//! Property tests for the promotion gates. The `model` below states each hard item's rule again, independently of
//! the code under test, from Doc 12's gate table.

use gates::*;
use proptest::prelude::*;

/// Ages near each limit, so both sides of every boundary come up often; sometimes never, sometimes huge.
fn age(limit: u32) -> impl Strategy<Value = Option<u32>> {
    prop_oneof![1 => Just(None), 12 => (0u32..=limit + limit / 4 + 2).prop_map(Some), 1 => any::<u32>().prop_map(Some)]
}

fn small() -> impl Strategy<Value = u32> {
    prop_oneof![12 => Just(0u32), 3 => 1u32..4, 1 => any::<u32>()]
}

/// Each field is replaced by a passing value with this probability, so that cases where everything passes, or
/// where exactly one or two things fail, come up often; the rest of the time the field is random.
const GOOD: f64 = 0.88;

fn mask<const N: usize>() -> impl Strategy<Value = [bool; N]> {
    prop::array::uniform(prop::bool::weighted(GOOD))
}

fn ops() -> impl Strategy<Value = Ops> {
    (
        (age(60), small(), small(), small(), small()),
        (age(35), age(26), age(8)),
        prop_oneof![
            6 => Just("Standard Edition (64-bit)".to_string()),
            1 => Just("Standard Developer Edition (64-bit)".to_string()),
            1 => Just("Enterprise Developer Edition (64-bit)".to_string()),
            1 => Just(String::new()),
            1 => "[ -~]{0,30}",
            1 => any::<String>(),
        ],
        mask::<9>(),
    )
        .prop_map(
            |((audit, bad, recon, crit, ledger), (log, full, drill), edition, g)| Ops {
                audit_checked_min_ago: if g[0] { Some(5) } else { audit },
                audit_bad_rows: if g[1] { 0 } else { bad },
                open_recon_diffs: if g[2] { 0 } else { recon },
                open_critical_alerts: if g[3] { 0 } else { crit },
                ledger_mismatches: if g[4] { 0 } else { ledger },
                log_backup_min_ago: if g[5] { Some(10) } else { log },
                full_backup_hours_ago: if g[6] { Some(3) } else { full },
                drill_ok_days_ago: if g[7] { Some(2) } else { drill },
                sql_edition: if g[8] {
                    "Standard Edition (64-bit)".to_string()
                } else {
                    edition
                },
            },
        )
}

fn exit() -> impl Strategy<Value = Exit> {
    prop_oneof![
        Just(Exit::Target),
        Just(Exit::Stop),
        Just(Exit::Time),
        Just(Exit::Ai),
        Just(Exit::Manual)
    ]
}

fn trip(net: std::ops::Range<i64>) -> impl Strategy<Value = RoundTrip> {
    (
        prop_oneof![8 => net, 1 => any::<i64>()],
        // the rare branches reach negative and very large values; within 2^40 so the model's exact sums can't overflow
        prop_oneof![8 => 0i64..400, 1 => -(1i64 << 40)..(1i64 << 40)],
        prop_oneof![8 => 1_250_000i64..1_450_000, 1 => -(1i64 << 40)..(1i64 << 40)],
        any::<bool>(),
        exit(),
    )
        .prop_map(|(net, shares, fx, overnight, exit)| RoundTrip {
            net_cad_cents: net,
            shares,
            usdcad_micros: fx,
            overnight,
            exit,
        })
}

fn evidence() -> impl Strategy<Value = Evidence> {
    (
        0u32..40,
        prop_oneof![
            1 => prop::collection::vec(trip(-20_000..30_000), 0..80),
            // a profitable bot: mostly gains, enough trips for every threshold near the defaults
            2 => prop::collection::vec(trip(-5_000..15_000), 60..80),
        ],
        small(),
        mask::<2>(),
    )
        .prop_map(|(s, trips, halts, g)| Evidence {
            sessions_running: if g[0] { 40 } else { s },
            trips,
            loss_halts_last_10_sessions: if g[1] { 0 } else { halts },
        })
}

fn paper() -> impl Strategy<Value = PaperEvidence> {
    (
        prop_oneof![
            // every test passed once, on days spread over 0 to 20 days
            3 => prop::collection::vec(20_000i32..20_021, 21)
                .prop_map(|d| (1u8..=21).zip(d).map(|(test, day)| PlanResult { test, day, passed: true }).collect::<Vec<_>>()),
            // the same with one test missing, an unknown number, and a few extra runs that may pass or fail
            1 => (
                prop::collection::vec(20_000i32..20_021, 21),
                1usize..21,
                prop::collection::vec((1u8..=21, 20_000i32..20_025, prop::bool::weighted(0.7)), 0..5),
            )
                .prop_map(|(d, k, extra)| {
                    let mut v: Vec<PlanResult> =
                        (1u8..=21).zip(d).map(|(test, day)| PlanResult { test, day, passed: true }).collect();
                    v.remove(k);
                    v.push(PlanResult { test: 22, day: 20_030, passed: true });
                    v.extend(extra.into_iter().map(|(test, day, passed)| PlanResult { test, day, passed }));
                    v
                }),
            1 => prop::collection::vec((0u8..24, 20_000i32..20_040, any::<bool>()), 0..30)
                .prop_map(|v| v.into_iter().map(|(test, day, passed)| PlanResult { test, day, passed }).collect()),
        ],
        (40u32..60, prop_oneof![3 => Just(0u32), 1 => 1u32..3]),
        (15u32..25, prop_oneof![3 => Just(0u32), 1 => Just(1u32)]),
        prop_oneof![1 => Just(None), 6 => (3000u32..6000).prop_map(Some)],
        prop_oneof![1 => Just(16u32), 1 => 14u32..18],
        prop_oneof![3 => Just((true, true, true)), 1 => (any::<bool>(), any::<bool>(), any::<bool>())],
        mask::<6>(),
    )
        .prop_map(|(mut plan, (entries, e_miss), (kills, k_miss), flatten, pc, (a, b, c), g)| {
            if g[0] {
                // a full plan whose first and last passes are 14 or more days apart
                plan = (1u8..=21).map(|test| PlanResult { test, day: 20_000 + i32::from(test) - 1, passed: true }).collect();
            }
            PaperEvidence {
                plan_results: plan,
                entries: if g[1] { 55 } else { entries },
                entries_stopped_in_10s: if g[1] { 55 } else { entries.saturating_sub(e_miss) },
                kills: if g[2] { 20 } else { kills },
                kills_clean: if g[2] { 20 } else { kills.saturating_sub(k_miss) },
                flatten_ms: if g[3] { Some(2000) } else { flatten },
                pc_checks_passed: if g[4] { 16 } else { pc },
                market_data_ok_for_ai: g[5] || a,
                day_trading_rule_confirmed: g[5] || b,
                live_account_confirmed: g[5] || c,
            }
        })
}

fn thresholds() -> impl Strategy<Value = Thresholds> {
    // mostly near the evidence the generators produce; sometimes anywhere in the allowed ranges
    let near = (
        5u32..=30,
        10u32..=40,
        10u32..=30,
        20u32..=60,
        1000u32..=3000,
    );
    let wide = (
        5u32..=120,
        10u32..=1000,
        10u32..=250,
        20u32..=2000,
        1000u32..=3000,
    );
    prop_oneof![4 => near, 1 => wide].prop_map(|(a, b, c, d, e)| Thresholds {
        vp_sessions: a,
        vp_trips: b,
        pl_sessions: c,
        pl_trips: d,
        pl_profit_factor_milli: e,
    })
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![Just(Step::VirtualToPaper), Just(Step::PaperToLive)]
}

/// Each hard item's rule, written from the gate table rather than from the code.
fn model(
    step: Step,
    o: &Ops,
    e: &Evidence,
    p: &PaperEvidence,
    th: &Thresholds,
) -> Vec<(&'static str, bool)> {
    let le = |v: Option<u32>, max: u32| v.is_some_and(|n| n <= max);
    let edition = o.sql_edition.to_lowercase();
    let mut out = vec![
        (
            "C1",
            le(o.audit_checked_min_ago, 60) && o.audit_bad_rows == 0,
        ),
        ("C2", o.open_recon_diffs == 0),
        ("C3", o.open_critical_alerts == 0),
        ("C4", o.ledger_mismatches == 0),
        (
            "C5",
            le(o.log_backup_min_ago, 35)
                && le(o.full_backup_hours_ago, 26)
                && le(o.drill_ok_days_ago, 8),
        ),
        (
            "C6",
            !edition.contains("developer") && !edition.trim().is_empty(),
        ),
    ];
    let n = e.trips.len() as u64;
    let net: i128 = e.trips.iter().map(|t| i128::from(t.net_cad_cents)).sum();
    match step {
        Step::VirtualToPaper => {
            out.push((
                "V1",
                e.sessions_running >= th.vp_sessions && n >= u64::from(th.vp_trips),
            ));
        }
        Step::PaperToLive => {
            // for each test, its runs sorted by day with failures after passes on the same day; the last one counts
            let mut runs: std::collections::BTreeMap<u8, Vec<(i32, u8, bool)>> = Default::default();
            for r in &p.plan_results {
                if (1..=21).contains(&r.test) {
                    runs.entry(r.test)
                        .or_default()
                        .push((r.day, u8::from(!r.passed), r.passed));
                }
            }
            let latest: Vec<(i32, bool)> = runs
                .values_mut()
                .map(|v| {
                    v.sort();
                    let &(day, _, passed) = v.last().unwrap();
                    (day, passed)
                })
                .collect();
            let all_passed = latest.len() == 21 && latest.iter().all(|&(_, ok)| ok);
            let span = match (
                latest.iter().map(|x| x.0).min(),
                latest.iter().map(|x| x.0).max(),
            ) {
                (Some(a), Some(b)) => b - a,
                _ => 0,
            };
            out.push(("L1", all_passed && span >= 14));
            out.push((
                "L2",
                p.entries >= 50 && p.entries_stopped_in_10s == p.entries,
            ));
            out.push(("L3", p.kills >= 20 && p.kills_clean == p.kills));
            out.push(("L4", le(p.flatten_ms, 5000)));
            out.push(("L5", p.pc_checks_passed == 16));
            out.push((
                "L6",
                e.sessions_running >= th.pl_sessions && n >= u64::from(th.pl_trips),
            ));
            out.push(("L7", net > 0));
            let wins: i128 = e
                .trips
                .iter()
                .map(|t| i128::from(t.net_cad_cents))
                .filter(|&v| v > 0)
                .sum();
            let losses: i128 = -e
                .trips
                .iter()
                .map(|t| i128::from(t.net_cad_cents))
                .filter(|&v| v < 0)
                .sum::<i128>();
            let pf_ok = if losses == 0 {
                wins > 0
            } else {
                wins * 1000 >= losses * i128::from(th.pl_profit_factor_milli)
            };
            out.push(("L8", pf_ok));
            let cost: i128 = e
                .trips
                .iter()
                .map(|t| {
                    let c = i128::from(t.shares.max(0)) * i128::from(t.usdcad_micros.max(0));
                    // ceiling division, written differently from the code: whole part plus one if anything is left
                    c / 1_000_000 + i128::from(c % 1_000_000 != 0)
                })
                .sum();
            out.push(("L9", net - cost > 0));
            out.push(("L10", e.loss_halts_last_10_sessions == 0));
            out.push((
                "L11",
                p.market_data_ok_for_ai && p.day_trading_rule_confirmed && p.live_account_confirmed,
            ));
        }
    }
    out
}

/// F2's flag: L7, L8 and L9 of the model, whatever the step.
fn live_bar(e: &Evidence, th: &Thresholds) -> bool {
    let ok_ops = Ops {
        audit_checked_min_ago: Some(0),
        audit_bad_rows: 0,
        open_recon_diffs: 0,
        open_critical_alerts: 0,
        ledger_mismatches: 0,
        log_backup_min_ago: Some(0),
        full_backup_hours_ago: Some(0),
        drill_ok_days_ago: Some(0),
        sql_edition: "Standard".into(),
    };
    model(Step::PaperToLive, &ok_ops, e, &PaperEvidence::default(), th)
        .iter()
        .filter(|(id, _)| ["L7", "L8", "L9"].contains(id))
        .all(|(_, ok)| *ok)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(3000))]

    #[test]
    fn the_order_of_test_runs_doesnt_matter(
        o in ops(), e in evidence(), p in paper(), th in thresholds(), seed in any::<u64>()
    ) {
        let before = check(Step::PaperToLive, &o, &e, &p, &th);
        let mut p2 = p.clone();
        // a deterministic shuffle from the seed
        let mut s = seed | 1;
        for i in (1..p2.plan_results.len()).rev() {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            p2.plan_results.swap(i, (s % (i as u64 + 1)) as usize);
        }
        prop_assert_eq!(before, check(Step::PaperToLive, &o, &e, &p2, &th));
    }

    #[test]
    fn every_hard_item_matches_the_model_and_allowed_means_all_passed(
        st in step(), o in ops(), e in evidence(), p in paper(), th in thresholds()
    ) {
        let v = check(st, &o, &e, &p, &th);
        let hard: Vec<(&str, bool)> = v.items.iter().filter(|i| i.kind == Kind::Hard).map(|i| (i.id, i.passed)).collect();
        prop_assert_eq!(&hard, &model(st, &o, &e, &p, &th));
        prop_assert_eq!(v.allowed(), hard.iter().all(|(_, ok)| *ok));
        let blocking: Vec<&str> = v.blocking().iter().map(|i| i.id).collect();
        let expected: Vec<&str> = hard.iter().filter(|(_, ok)| !ok).map(|(id, _)| *id).collect();
        prop_assert_eq!(blocking, expected);
        let shown: Vec<(&str, bool)> = v.items.iter().filter(|i| i.kind == Kind::Shown).map(|i| (i.id, i.passed)).collect();
        prop_assert_eq!(shown, vec![("F1", true), ("F2", live_bar(&e, &th))]);
    }

    #[test]
    fn the_json_parses_and_agrees(st in step(), o in ops(), e in evidence(), p in paper(), th in thresholds()) {
        let v = check(st, &o, &e, &p, &th);
        let j: serde_json::Value = serde_json::from_str(&v.to_json()).unwrap();
        prop_assert_eq!(j["version"].as_i64(), Some(1));
        prop_assert_eq!(j["allowed"].as_bool(), Some(v.allowed()));
        let items = j["items"].as_array().unwrap();
        prop_assert_eq!(items.len(), v.items.len());
        for (ji, i) in items.iter().zip(&v.items) {
            prop_assert_eq!(ji["id"].as_str(), Some(i.id));
            prop_assert_eq!(ji["passed"].as_bool(), Some(i.passed));
            prop_assert_eq!(ji["detail"].as_str(), Some(i.detail.as_str()));
        }
    }

    #[test]
    fn a_winning_trip_or_more_sessions_never_turns_a_pass_into_a_fail(
        st in step(), o in ops(), e in evidence(), p in paper(), th in thresholds(), gain in 1i64..100_000
    ) {
        let before = check(st, &o, &e, &p, &th);
        let mut e2 = e.clone();
        e2.sessions_running += 1;
        e2.trips.push(RoundTrip { net_cad_cents: gain, shares: 0, usdcad_micros: 1_391_200, overnight: false, exit: Exit::Target });
        let after = check(st, &o, &e2, &p, &th);
        for (b, a) in before.items.iter().zip(&after.items) {
            prop_assert_eq!(b.id, a.id);
            prop_assert!(!b.passed || a.passed, "{} passed before a winning trip and failed after", b.id);
        }
    }

    #[test]
    fn older_backups_or_more_problems_never_turn_a_fail_into_a_pass(
        st in step(), o in ops(), e in evidence(), p in paper(), th in thresholds(), k in 0usize..8
    ) {
        let before = check(st, &o, &e, &p, &th);
        let mut o2 = o.clone();
        let older = |v: Option<u32>| v.map(|n| n.saturating_add(1));
        match k {
            0 => o2.audit_checked_min_ago = older(o.audit_checked_min_ago),
            1 => o2.audit_bad_rows = o.audit_bad_rows.saturating_add(1),
            2 => o2.open_recon_diffs = o.open_recon_diffs.saturating_add(1),
            3 => o2.open_critical_alerts = o.open_critical_alerts.saturating_add(1),
            4 => o2.ledger_mismatches = o.ledger_mismatches.saturating_add(1),
            5 => o2.log_backup_min_ago = older(o.log_backup_min_ago),
            6 => o2.full_backup_hours_ago = older(o.full_backup_hours_ago),
            _ => o2.drill_ok_days_ago = older(o.drill_ok_days_ago),
        }
        let after = check(st, &o2, &e, &p, &th);
        for (b, a) in before.items.iter().zip(&after.items) {
            prop_assert!(b.passed || !a.passed, "{} failed before and passed after a worse state", b.id);
        }
        prop_assert!(before.allowed() || !after.allowed());
    }
}

#[test]
fn the_item_lists_are_fixed() {
    let ops = Ops {
        audit_checked_min_ago: None,
        audit_bad_rows: 0,
        open_recon_diffs: 0,
        open_critical_alerts: 0,
        ledger_mismatches: 0,
        log_backup_min_ago: None,
        full_backup_hours_ago: None,
        drill_ok_days_ago: None,
        sql_edition: String::new(),
    };
    let ev = Evidence {
        sessions_running: 0,
        trips: vec![],
        loss_halts_last_10_sessions: 0,
    };
    let ids = |st| -> Vec<&'static str> {
        check(
            st,
            &ops,
            &ev,
            &PaperEvidence::default(),
            &Thresholds::default(),
        )
        .items
        .iter()
        .map(|i| i.id)
        .collect()
    };
    assert_eq!(
        ids(Step::VirtualToPaper),
        ["C1", "C2", "C3", "C4", "C5", "C6", "V1", "F1", "F2"]
    );
    assert_eq!(
        ids(Step::PaperToLive),
        [
            "C1", "C2", "C3", "C4", "C5", "C6", "L1", "L2", "L3", "L4", "L5", "L6", "L7", "L8",
            "L9", "L10", "L11", "F1", "F2"
        ]
    );
}

/// The generators must reach both sides of every item, and a full pass, often enough for the properties to mean
/// something.
#[test]
fn the_generators_reach_both_sides_of_every_item() {
    use proptest::strategy::ValueTree;
    use proptest::test_runner::TestRunner;
    use std::collections::BTreeMap;
    let mut runner = TestRunner::deterministic();
    let inputs = (ops(), evidence(), paper(), thresholds());
    for st in [Step::VirtualToPaper, Step::PaperToLive] {
        let mut seen: BTreeMap<&str, (u32, u32)> = BTreeMap::new();
        let mut allowed = 0u32;
        let n = 4000u32;
        for _ in 0..n {
            let (o, e, p, th) = inputs.new_tree(&mut runner).unwrap().current();
            let v = check(st, &o, &e, &p, &th);
            allowed += u32::from(v.allowed());
            for i in v.items.iter().filter(|i| i.kind == Kind::Hard) {
                let c = seen.entry(i.id).or_default();
                if i.passed { c.0 += 1 } else { c.1 += 1 }
            }
        }
        for (id, (pass, fail)) in &seen {
            assert!(
                *pass >= n / 20 && *fail >= n / 50,
                "{st:?} {id}: {pass} passes, {fail} fails of {n}"
            );
        }
        assert!(
            allowed >= n / 200,
            "{st:?}: only {allowed} of {n} cases allowed"
        );
        println!("{st:?}: {allowed} of {n} allowed; {seen:?}");
    }
}
