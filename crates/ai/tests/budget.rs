//! The spend cap (Stage 5, B28; criterion 6; Doc 6, 6.8): calls stop at the cap, the month is New York's, alerts
//! come once each, and past the second alert Virtual gives way to the environment with more at stake.
use ai::Purpose;
use ai::budget::{BudgetAlert, BudgetPolicy, CallRequest, Skip, SpendCounter, budget_month};
use ai::cost::{Ttl, Usage, call_cost, prices_for, worst_case};
use chrono::{DateTime, TimeZone, Utc};
use domain::Env;
use proptest::prelude::*;
use rust_decimal::Decimal;

fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}

/// A moment in New York, as UTC.
fn et(y: i32, mo: u32, day: u32, h: u32, mi: u32) -> DateTime<Utc> {
    chrono_tz::America::New_York
        .with_ymd_and_hms(y, mo, day, h, mi, 0)
        .unwrap()
        .with_timezone(&Utc)
}

fn call(env: Env, purpose: Purpose, worst: &str) -> CallRequest {
    CallRequest {
        env,
        purpose,
        worst_usd: d(worst),
    }
}

/// The morning call's worst case from Doc 6: about 9,000 input tokens and 16,000 of output on Opus 5.5.
fn morning_worst() -> Decimal {
    worst_case(
        &prices_for("claude-opus-5-5").unwrap(),
        9_000,
        16_000,
        Ttl::OneHour,
    )
}

#[test]
fn calls_stop_at_the_cap() {
    let worst = morning_worst();
    assert_eq!(worst, d("0.392"));
    let now = et(2026, 12, 1, 9, 0);
    let mut c = SpendCounter::new(BudgetPolicy::default(), now, Decimal::ZERO);
    // Each call costs what a real usage block says it cost, which is below its worst case.
    let usage = Usage {
        input_tokens: 8_200,
        output_tokens: 6_500,
        ..Usage::default()
    };
    let cost = call_cost("claude-opus-5-5", &usage, Ttl::OneHour).usd;
    assert_eq!(cost, d("0.1628"));
    let mut made = 0;
    let first_skip = loop {
        match c.permit(
            call(Env::Virtual, Purpose::Morning, &worst.to_string()),
            &[Env::Virtual],
            now,
        ) {
            Ok(p) => {
                c.book(p, cost, now);
                made += 1;
            }
            Err(skip) => break skip,
        }
        assert!(made < 1_000, "the cap never stopped the calls");
    };
    // 182 calls of USD 0.1628 is 29.6296; one more could cost up to 0.392 and pass 30.
    assert_eq!(made, 182);
    assert_eq!(c.spent_usd(now), d("29.6296"));
    assert_eq!(
        first_skip,
        Skip::Cap {
            committed_usd: d("29.6296"),
            worst_usd: worst,
            cap_usd: d("30"),
            first: true
        }
    );
    assert_eq!(first_skip.outcome(), "SKIPPED_BUDGET");
    // Every later call that month is skipped too, without another alert; a cheaper one still fits.
    let again = c.permit(
        call(Env::Live, Purpose::HoldExit, "0.38"),
        &[Env::Live],
        now,
    );
    assert!(
        matches!(again, Err(Skip::Cap { first: false, .. })),
        "{again:?}"
    );
    let small = c
        .permit(
            call(Env::Live, Purpose::HoldExit, "0.3704"),
            &[Env::Live],
            now,
        )
        .unwrap();
    c.book(small, d("0.3704"), now);
    assert_eq!(c.spent_usd(now), d("30"));
    assert!(
        c.permit(
            call(Env::Live, Purpose::HoldExit, "0.0001"),
            &[Env::Live],
            now
        )
        .is_err()
    );
    assert!(
        c.permit(call(Env::Live, Purpose::HoldExit, "0"), &[Env::Live], now)
            .is_ok()
    );
}

#[test]
fn calls_still_running_count_at_their_worst_case() {
    let now = et(2026, 12, 1, 9, 0);
    let mut c = SpendCounter::new(BudgetPolicy::default(), now, d("10"));
    let mut running = Vec::new();
    while let Ok(p) = c.permit(
        call(Env::Virtual, Purpose::Morning, "0.35"),
        &[Env::Virtual],
        now,
    ) {
        running.push(p);
        assert!(
            running.len() < 1_000,
            "calls still running never stopped new ones"
        );
    }
    // USD 20 of room holds 57 worst cases of 0.35 (19.95), not 58.
    assert_eq!(running.len(), 57);
    assert_eq!(c.committed_usd(now), d("29.95"));
    // A call that ends releases the rest of its worst case.
    let p = running.pop().unwrap();
    c.book(p, d("0.10"), now);
    assert_eq!(c.committed_usd(now), d("29.70"));
    assert!(
        c.permit(
            call(Env::Virtual, Purpose::Morning, "0.30"),
            &[Env::Virtual],
            now
        )
        .is_ok()
    );
    // A timeout is booked at its worst case, because it may still be billed.
    let p = running.pop().unwrap();
    c.book_worst(p, now);
    assert_eq!(c.spent_usd(now), d("10.45"));
    // A negative cost or worst case counts as nothing, never as money back.
    let p = running.pop().unwrap();
    c.book(p, d("-5"), now);
    assert_eq!(c.spent_usd(now), d("10.45"));
    let before = c.committed_usd(now);
    let p = c
        .permit(
            call(Env::Virtual, Purpose::Event, "-3"),
            &[Env::Virtual],
            now,
        )
        .unwrap();
    assert_eq!(p.worst_usd(), Decimal::ZERO);
    assert_eq!(c.committed_usd(now), before);
    c.book(p, Decimal::ZERO, now);
}

#[test]
fn alerts_come_once_each_at_50_and_80_percent() {
    let now = et(2026, 12, 3, 10, 0);
    let mut c = SpendCounter::new(BudgetPolicy::default(), now, d("14"));
    let book = |c: &mut SpendCounter, cost: &str| {
        let p = c
            .permit(call(Env::Paper, Purpose::Hourly, "1"), &[Env::Paper], now)
            .unwrap();
        c.book(p, d(cost), now)
    };
    assert_eq!(book(&mut c, "0.99"), []);
    assert_eq!(
        book(&mut c, "0.01"),
        [BudgetAlert::Crossed {
            pct: 50,
            spent_usd: d("15"),
            cap_usd: d("30")
        }]
    );
    assert_eq!(book(&mut c, "0.5"), []);
    // One call can pass both.
    let mut jump = SpendCounter::new(BudgetPolicy::default(), now, d("14"));
    let p = jump
        .permit(call(Env::Paper, Purpose::Morning, "12"), &[Env::Paper], now)
        .unwrap();
    let alerts: Vec<u32> = jump
        .book(p, d("11"), now)
        .into_iter()
        .map(|BudgetAlert::Crossed { pct, .. }| pct)
        .collect();
    assert_eq!(alerts, [50, 80]);
    // After a restart, alerts already passed aren't raised again.
    let mut restarted = SpendCounter::new(BudgetPolicy::default(), now, d("20"));
    let p = restarted
        .permit(call(Env::Paper, Purpose::Morning, "5"), &[Env::Paper], now)
        .unwrap();
    let alerts: Vec<u32> = restarted
        .book(p, d("4"), now)
        .into_iter()
        .map(|BudgetAlert::Crossed { pct, .. }| pct)
        .collect();
    assert_eq!(alerts, [80]);
}

#[test]
fn the_month_is_new_yorks() {
    // 11:30 PM on 30 November in New York is already 1 December in UTC, and still November's budget.
    let late = et(2026, 11, 30, 23, 30);
    assert_eq!(late, Utc.with_ymd_and_hms(2026, 12, 1, 4, 30, 0).unwrap());
    assert_eq!(budget_month(late), (2026, 11));
    assert_eq!(budget_month(et(2026, 12, 1, 0, 0)), (2026, 12));
    let mut c = SpendCounter::new(BudgetPolicy::default(), late, d("29.90"));
    assert!(
        c.permit(
            call(Env::Virtual, Purpose::Morning, "0.35"),
            &[Env::Virtual],
            late
        )
        .is_err()
    );
    let running = c
        .permit(
            call(Env::Virtual, Purpose::Event, "0.05"),
            &[Env::Virtual],
            late,
        )
        .unwrap();
    // At midnight in New York the spend starts again, with the alerts.
    let december = et(2026, 12, 1, 0, 1);
    assert_eq!(c.spent_usd(december), Decimal::ZERO);
    assert_eq!(
        c.committed_usd(december),
        Decimal::ZERO,
        "November's call isn't December's"
    );
    // November's call ends in December: it counts in November, not now.
    assert_eq!(c.book(running, d("0.04"), december), []);
    assert_eq!(c.spent_usd(december), Decimal::ZERO);
    let p = c
        .permit(
            call(Env::Virtual, Purpose::Morning, "16"),
            &[Env::Virtual],
            december,
        )
        .unwrap();
    assert_eq!(c.book(p, d("15"), december).len(), 1, "the 50% alert again");
    // Across the change from daylight time: 31 October 11 PM EDT is October, 1 November 12:30 AM EDT is November.
    assert_eq!(budget_month(et(2026, 10, 31, 23, 0)), (2026, 10));
    assert_eq!(budget_month(et(2026, 11, 1, 0, 30)), (2026, 11));
}

#[test]
fn past_80_percent_virtual_gives_way() {
    let now = et(2026, 12, 15, 11, 0);
    let both = [Env::Virtual, Env::Live];
    let mut c = SpendCounter::new(BudgetPolicy::default(), now, d("23.99"));
    // Below 80%: everyone calls.
    let p = c
        .permit(call(Env::Virtual, Purpose::Hourly, "0.01"), &both, now)
        .unwrap();
    assert_eq!(c.book(p, d("0.01"), now).len(), 1, "80% reached");
    // At 80%: Virtual keeps only its morning and hold-or-exit calls; Live keeps everything.
    for purpose in [Purpose::Hourly, Purpose::Event, Purpose::DailyReview] {
        assert_eq!(
            c.permit(call(Env::Virtual, purpose, "0.1"), &both, now),
            Err(Skip::Priority {
                env: Env::Virtual,
                keeps: Env::Live
            }),
            "{purpose:?}"
        );
    }
    for purpose in [Purpose::Morning, Purpose::HoldExit, Purpose::Picks] {
        let p = c
            .permit(call(Env::Virtual, purpose, "0.1"), &both, now)
            .unwrap();
        c.book(p, Decimal::ZERO, now);
    }
    for purpose in Purpose::ALL {
        let p = c
            .permit(call(Env::Live, purpose, "0.1"), &both, now)
            .unwrap();
        c.book(p, Decimal::ZERO, now);
    }
    // With Paper and Virtual, Paper keeps them; alone, Virtual keeps them.
    let pv = [Env::Paper, Env::Virtual];
    assert!(matches!(
        c.permit(call(Env::Virtual, Purpose::Event, "0.1"), &pv, now),
        Err(Skip::Priority {
            keeps: Env::Paper,
            ..
        })
    ));
    let p = c
        .permit(call(Env::Paper, Purpose::Event, "0.1"), &pv, now)
        .unwrap();
    c.book(p, Decimal::ZERO, now);
    let p = c
        .permit(
            call(Env::Virtual, Purpose::Event, "0.1"),
            &[Env::Virtual],
            now,
        )
        .unwrap();
    c.book(p, Decimal::ZERO, now);
}

#[test]
fn a_raised_cap_lets_calls_resume_and_re_arms_the_alerts() {
    let now = et(2026, 12, 20, 9, 0);
    let mut c = SpendCounter::new(BudgetPolicy::default(), now, d("29.80"));
    assert!(matches!(
        c.permit(call(Env::Live, Purpose::Morning, "0.35"), &[Env::Live], now),
        Err(Skip::Cap { first: true, .. })
    ));
    c.set_policy(BudgetPolicy::new(d("60"), 50, 80).unwrap());
    let p = c
        .permit(call(Env::Live, Purpose::Morning, "0.35"), &[Env::Live], now)
        .unwrap();
    let alerts = c.book(p, d("0.2"), now);
    assert_eq!(
        alerts,
        [BudgetAlert::Crossed {
            pct: 50,
            spent_usd: d("30.00"),
            cap_usd: d("60")
        }]
    );
}

#[test]
fn policies_follow_the_databases_rules() {
    assert_eq!(BudgetPolicy::default().cap_usd(), d("30"));
    assert_eq!(BudgetPolicy::default().alerts(), [50, 80]);
    assert!(BudgetPolicy::new(d("1000"), 1, 99).is_ok());
    assert!(BudgetPolicy::new(d("0.01"), 50, 80).is_ok());
    for (cap, a, b) in [
        ("0", 50, 80),
        ("-5", 50, 80),
        ("1000.01", 50, 80),
        ("30.001", 50, 80),
        ("30", 0, 80),
        ("30", 80, 80),
        ("30", 90, 80),
        ("30", 50, 100),
    ] {
        assert!(BudgetPolicy::new(d(cap), a, b).is_err(), "{cap} {a} {b}");
    }
}

#[test]
fn every_purpose_is_one_the_database_takes() {
    let sql = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../db/V001__baseline.sql"
    ))
    .unwrap();
    // V004 replaced the baseline's list of purposes.
    let v004 = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../db/V004__ai_picks.sql"
    ))
    .unwrap();
    let line = v004
        .lines()
        .find(|l| l.contains("ADD CONSTRAINT CK_AiCall_Purpose"))
        .unwrap();
    for p in Purpose::ALL {
        assert!(
            line.contains(&format!("'{}'", p.db_name())),
            "{}",
            p.db_name()
        );
    }
    assert_eq!(line.matches('\'').count(), 2 * Purpose::ALL.len());
    let outcome = sql
        .lines()
        .find(|l| l.contains("CK_AiCall_Outcome"))
        .unwrap();
    for o in ["SKIPPED_BUDGET", "INVALID_SCHEMA", "INVALID_ENVELOPE"] {
        assert!(outcome.contains(&format!("'{o}'")), "{o}");
    }
}

#[derive(Debug, Clone)]
enum Op {
    Ask {
        env: usize,
        purpose: usize,
        worst: u32,
    },
    End {
        which: usize,
        share: u32,
    },
    Timeout {
        which: usize,
    },
    Later {
        hours: u32,
    },
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        6 => (0..3usize, 0..5usize, 0..60_000u32).prop_map(|(env, purpose, worst)| Op::Ask { env, purpose, worst }),
        4 => (0..8usize, 0..=100u32).prop_map(|(which, share)| Op::End { which, share }),
        1 => (0..8usize).prop_map(|which| Op::Timeout { which }),
        1 => (1..200u32).prop_map(|hours| Op::Later { hours }),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 300, failure_persistence: None, ..ProptestConfig::default() })]

    /// Whatever calls are asked for and however they end, when every call costs at most its worst case the month's
    /// spend never passes the cap, and the spend is the sum of what this month's calls cost.
    #[test]
    fn the_spend_never_passes_the_cap(ops in prop::collection::vec(op(), 1..300)) {
        let envs = [Env::Virtual, Env::Paper, Env::Live];
        let mut now = et(2026, 12, 28, 9, 0);
        let mut c = SpendCounter::new(BudgetPolicy::default(), now, d("12"));
        let mut open: Vec<(ai::budget::Permit, (i32, u32))> = Vec::new();
        let mut booked: std::collections::BTreeMap<(i32, u32), Decimal> = [((2026, 12), d("12"))].into();
        for op in ops {
            match op {
                Op::Ask { env, purpose, worst } => {
                    let req = call(envs[env], Purpose::ALL[purpose], &format!("{}", Decimal::new(worst as i64, 4)));
                    let before = c.committed_usd(now);
                    match c.permit(req, &envs, now) {
                        Ok(p) => {
                            prop_assert!(before + p.worst_usd() <= d("30"));
                            open.push((p, budget_month(now)));
                        }
                        Err(Skip::Cap { committed_usd, worst_usd, .. }) => {
                            prop_assert!(committed_usd + worst_usd > d("30"));
                        }
                        Err(Skip::Priority { env, keeps }) => {
                            prop_assert!(env != keeps);
                            prop_assert!(before >= d("24"));
                        }
                    }
                }
                Op::End { which, share } if !open.is_empty() => {
                    let (p, month) = open.remove(which % open.len());
                    let cost = p.worst_usd() * Decimal::from(share) / Decimal::ONE_HUNDRED;
                    c.book(p, cost, now);
                    *booked.entry(month).or_default() += cost;
                }
                Op::Timeout { which } if !open.is_empty() => {
                    let (p, month) = open.remove(which % open.len());
                    *booked.entry(month).or_default() += p.worst_usd();
                    c.book_worst(p, now);
                }
                Op::Later { hours } => now += chrono::TimeDelta::hours(hours as i64),
                _ => {}
            }
            let month = budget_month(now);
            prop_assert!(c.committed_usd(now) <= d("30"));
            prop_assert_eq!(c.spent_usd(now), booked.get(&month).copied().unwrap_or_default());
        }
    }
}

#[test]
fn a_budget_month_runs_from_midnight_on_the_1st_in_new_york() {
    use ai::budget::month_bounds;
    let utc = |y, m, d, h, mi| Utc.with_ymd_and_hms(y, m, d, h, mi, 0).unwrap();
    // Winter: New York is 5 hours behind. 1 December 04:59 UTC is still 30 November there.
    assert_eq!(
        month_bounds(utc(2026, 12, 1, 4, 59)),
        (utc(2026, 11, 1, 4, 0), utc(2026, 12, 1, 5, 0)),
        "November began in summer time and ends in winter time"
    );
    assert_eq!(
        month_bounds(utc(2026, 12, 1, 5, 0)),
        (utc(2026, 12, 1, 5, 0), utc(2027, 1, 1, 5, 0))
    );
    // Summer: 4 hours behind; and December rolls into next January.
    assert_eq!(
        month_bounds(utc(2026, 7, 15, 12, 0)),
        (utc(2026, 7, 1, 4, 0), utc(2026, 8, 1, 4, 0))
    );
    assert_eq!(
        month_bounds(utc(2026, 3, 20, 12, 0)),
        (utc(2026, 3, 1, 5, 0), utc(2026, 4, 1, 4, 0)),
        "March begins in winter time and ends in summer time"
    );
    for at in [
        utc(2026, 1, 1, 0, 0),
        utc(2026, 6, 30, 23, 59),
        utc(2026, 12, 31, 12, 0),
    ] {
        let (from, to) = month_bounds(at);
        assert!(from <= at && at < to, "{at}");
    }
}
