//! Property tests for the Doc 10 spike: thousands of random histories each.

use ops::alerts::{Alerts, Notice, Rule, Severity, TelegramKind};
use ops::backoff::Backoff;
use ops::health::{
    Check, Env, HealthBoard, Status, required_for_entries, required_for_sending, ttl_ms,
};
use proptest::prelude::*;
use std::collections::BTreeMap;

fn env() -> impl Strategy<Value = Env> {
    prop_oneof![Just(Env::Virtual), Just(Env::Paper), Just(Env::Live)]
}

fn check() -> impl Strategy<Value = Check> {
    prop_oneof![
        Just(Check::Database),
        Just(Check::MarketData),
        Just(Check::Clock),
        Just(Check::Disk),
        env().prop_map(Check::Gateway),
        env().prop_map(Check::Reconciled),
        env().prop_map(Check::Account),
    ]
}

fn status() -> impl Strategy<Value = Status> {
    prop_oneof![
        3 => Just(Status::Healthy),
        1 => Just(Status::Degraded("warn".into())),
        1 => Just(Status::Down("down".into())),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(4000))]

    /// Fail closed: an open entry gate means every required check has a fresh report that is not Down,
    /// and whenever an entry could go, an exit could go too.
    #[test]
    fn an_open_gate_always_has_fresh_reports_behind_it(
        reports in prop::collection::vec((check(), status(), 0u64..2_000_000), 0..40),
        now in 0u64..2_000_000,
        e in env(),
    ) {
        let mut board = HealthBoard::new();
        let mut last: BTreeMap<Check, (Status, u64)> = BTreeMap::new();
        for (c, s, at) in reports {
            board.report(c, s.clone(), at);
            last.insert(c, (s, at));
        }
        if board.entries(e, now).is_open() {
            for c in required_for_entries(e) {
                let (s, at) = last.get(&c).expect("a required check was never reported");
                prop_assert!(*at <= now && now - at <= ttl_ms(c), "{c:?} stale or from the future");
                prop_assert!(!matches!(s, Status::Down(_)), "{c:?} is down");
            }
            prop_assert!(board.sending(e, now).is_open());
        }
        if board.sending(e, now).is_open() {
            for c in required_for_sending(e) {
                prop_assert!(last.contains_key(&c));
            }
        }
    }

    /// The same property on boards that start healthy and are then disturbed, so the gate is open in many cases.
    #[test]
    fn a_mostly_healthy_board_opens_only_when_it_should(
        e in env(),
        now in 700_000u64..2_000_000,
        ages in prop::collection::vec(0u64..40_000, 7),
        noise in prop::collection::vec((check(), status(), 0u64..2_000_000), 0..4),
    ) {
        let mut board = HealthBoard::new();
        let mut last: BTreeMap<Check, (Status, u64)> = BTreeMap::new();
        for (i, c) in required_for_entries(e).into_iter().enumerate() {
            let at = now - ages[i];
            board.report(c, Status::Healthy, at);
            last.insert(c, (Status::Healthy, at));
        }
        for (c, s, at) in noise {
            board.report(c, s.clone(), at);
            last.insert(c, (s, at));
        }
        let expected = required_for_entries(e).into_iter().all(|c| {
            let (s, at) = &last[&c];
            *at <= now && now - at <= ttl_ms(c) && !matches!(s, Status::Down(_))
        });
        prop_assert_eq!(board.entries(e, now).is_open(), expected);
    }

    /// Delays stay between the floor and the cap and under the current ceiling, whatever the jitter returns,
    /// and a connection that stayed up long enough always starts again from the base delay.
    #[test]
    fn backoff_delays_stay_in_bounds(
        ops in prop::collection::vec((0u8..3, any::<u64>(), 0u64..200_000), 1..200),
    ) {
        let (base, cap, min, stable) = (1_000u64, 30_000u64, 250u64, 60_000u64);
        let mut b = Backoff::new(base, cap, min, stable);
        let mut now = 0u64;
        let mut up_since: Option<u64> = None;
        let mut reset_expected = false;
        for (op, draw, step) in ops {
            now += step;
            match op {
                0 => {
                    let ceiling = b.ceiling_ms();
                    let d = b.next_delay(&mut |n| draw % (n.saturating_add(1)).max(1));
                    prop_assert!(d >= min && d <= cap);
                    prop_assert!(d <= ceiling.max(min));
                    if reset_expected {
                        prop_assert_eq!(ceiling, base);
                        reset_expected = false;
                    }
                }
                1 => { b.connected(now); up_since = Some(now); }
                _ => {
                    if let Some(t) = up_since.take() {
                        reset_expected = now - t >= stable;
                    }
                    b.disconnected(now);
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
enum Op {
    Set { key: usize, holds: bool },
    Tick,
}

fn rule() -> impl Strategy<Value = Rule> {
    (
        prop::option::of(0u64..600_000),
        prop::option::of(60_000u64..3_600_000),
    )
        .prop_map(|(after, every)| Rule {
            severity: Severity::Warning,
            telegram_after_ms: after,
            remind_every_ms: every,
        })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(3000))]

    /// Telegram hears about a condition only after it lasted its delay, at most once per episode, with reminders at
    /// least the reminder interval apart, and gets exactly one "resolved" for every alert it was sent.
    #[test]
    fn telegram_alerts_follow_the_rules(
        rules in prop::collection::vec(rule(), 3),
        ops in prop::collection::vec(
            (prop_oneof![
                (0usize..3, any::<bool>()).prop_map(|(key, holds)| Op::Set { key, holds }),
                Just(Op::Tick),
            ], 0u64..900_000),
            1..300),
    ) {
        let keys = ["gateway.paper", "feed.all", "backup.log"];
        let mut a = Alerts::new();
        let mut now = 0u64;
        // Per key: when the episode started, when Telegram was told, when it last heard anything.
        let mut since: [Option<u64>; 3] = [None; 3];
        let mut told: [Option<u64>; 3] = [None; 3];
        let mut last: [Option<u64>; 3] = [None; 3];
        for (op, step) in ops {
            now += step;
            let notices = match op {
                Op::Set { key, holds } => {
                    let was = a.is_active(keys[key]);
                    let n = a.set(keys[key], rules[key], holds, now);
                    if holds && !was { since[key] = Some(now); }
                    n
                }
                Op::Tick => a.tick(now),
            };
            for n in notices {
                match n {
                    Notice::Dashboard { .. } => {}
                    Notice::Telegram { key, kind } => {
                        let k = keys.iter().position(|x| *x == key).unwrap();
                        let r = rules[k];
                        match kind {
                            TelegramKind::Raised => {
                                prop_assert!(told[k].is_none(), "raised twice in one episode");
                                let after = r.telegram_after_ms.expect("a rule without Telegram sent to Telegram");
                                prop_assert!(now - since[k].unwrap() >= after, "sent before its delay");
                                told[k] = Some(now);
                                last[k] = Some(now);
                            }
                            TelegramKind::Reminder => {
                                let every = r.remind_every_ms.expect("a reminder without a reminder interval");
                                prop_assert!(told[k].is_some());
                                prop_assert!(now - last[k].unwrap() >= every, "reminders too close");
                                last[k] = Some(now);
                            }
                            TelegramKind::Resolved => {
                                prop_assert!(told[k].is_some(), "resolved without an alert");
                                prop_assert!(!a.is_active(&key));
                                told[k] = None;
                                last[k] = None;
                                since[k] = None;
                            }
                        }
                    }
                }
            }
            // A cleared condition that Telegram heard about must have been resolved in this same step.
            for k in 0..3 {
                if !a.is_active(keys[k]) {
                    prop_assert!(told[k].is_none(), "Telegram never got the resolved message");
                    since[k] = None;
                }
            }
        }
    }
}
