//! The health gates (Doc 10, 10.5) and the RISK-3 triggers they raise (Doc 5, 5.3).
//!
//! The board in `ops::health` says, at any moment, whether every check an action needs is fresh and up. On top of
//! it the monitor keeps a trigger raised until its own clearing condition holds, so a check that flickers back to
//! healthy doesn't reopen entries at once: the database needs 60 seconds of good writes and a clean reconciliation
//! after the outage, the clock 5 minutes under 1 second of skew, and the disk more than 10% free.
//!
//! Times are milliseconds on a monotonic clock, so changing the wall clock can neither stretch a report nor fake one.

use crate::bot::Trigger;
use ops::Millis;
use ops::health::{Check, Env, Gate, HealthBoard, Status, Why, required_for_entries};
use rust_decimal::Decimal;
use std::collections::BTreeMap;

pub const DATABASE_CLEAR_MS: Millis = 60_000;
pub const CLOCK_CLEAR_MS: Millis = 300_000;
/// Disk: Degraded under 15% free, Down under 5%, and cleared again only over 10%.
pub const DISK_DEGRADED_PCT: Decimal = Decimal::from_parts(15, 0, 0, false, 0);
pub const DISK_DOWN_PCT: Decimal = Decimal::from_parts(5, 0, 0, false, 0);
pub const DISK_CLEAR_PCT: Decimal = Decimal::from_parts(10, 0, 0, false, 0);
/// Clock skew: Degraded over 1 s, Down over 2 s.
pub const SKEW_DEGRADED_MS: u64 = 1_000;
pub const SKEW_DOWN_MS: u64 = 2_000;

/// The trigger a failing check raises. A reconciliation or an account actor that reports a problem raises the
/// trigger that needs you; one that hasn't reported, or not lately, only means its state is unknown, which clears
/// by itself once it reports again (a restart has no reconciliation yet, which is not a mismatch).
pub fn trigger_for(check: Check, why: &Why) -> Trigger {
    match (check, why) {
        (Check::Database, _) => Trigger::Database,
        (Check::MarketData, _) => Trigger::FeedStale,
        (Check::Clock, _) => Trigger::ClockSkew,
        (Check::Disk, _) => Trigger::Disk,
        (Check::Gateway(_), _) => Trigger::Gateway,
        (Check::Reconciled(_), Why::Down(_)) => Trigger::ReconMismatch,
        (Check::Account(_), Why::Down(_)) => Trigger::ActorFault,
        (Check::Reconciled(_) | Check::Account(_), _) => Trigger::Unchecked,
    }
}

pub fn check_name(check: Check) -> String {
    match check {
        Check::Database => "Database".into(),
        Check::MarketData => "MarketData".into(),
        Check::Clock => "Clock".into(),
        Check::Disk => "Disk".into(),
        Check::Gateway(e) => format!("Gateway {}", e.db_name()),
        Check::Reconciled(e) => format!("Reconciled {}", e.db_name()),
        Check::Account(e) => format!("Account {}", e.db_name()),
    }
}

pub fn why_text(why: &Why) -> String {
    match why {
        Why::Missing => "no report".into(),
        Why::Stale { age_ms } => format!("last report {age_ms} ms old"),
        Why::FromTheFuture => "report dated in the future".into(),
        Why::Down(m) => format!("down: {m}"),
    }
}

/// A trigger the monitor holds, with the checks behind it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Raised {
    pub trigger: Trigger,
    pub checks: Vec<(Check, Why)>,
}

#[derive(Debug, Clone)]
struct Latch {
    /// When the check last failed, and so when the outage started.
    since: Millis,
    /// What its last failure raised, which it keeps while it recovers.
    trigger: Trigger,
}

#[derive(Debug, Clone, Default)]
pub struct Monitor {
    board: HealthBoard,
    last: BTreeMap<Check, (Status, Millis)>,
    /// When each check was first reported Healthy again after a report that wasn't: Degraded counts as not
    /// healthy, so the clock must stay under 1 s throughout. A check never unhealthy has no entry.
    recovered: BTreeMap<Check, Option<Millis>>,
    latched: BTreeMap<(Env, Check), Latch>,
    disk_free: Option<Decimal>,
}

impl Monitor {
    pub fn new() -> Monitor {
        Monitor::default()
    }

    pub fn report(&mut self, check: Check, status: Status, at: Millis) {
        if status != Status::Healthy {
            self.recovered.insert(check, None);
        } else if let Some(r @ None) = self.recovered.get_mut(&check) {
            *r = Some(at);
        }
        self.board.report(check, status.clone(), at);
        self.last.insert(check, (status, at));
    }

    /// What `check` last reported, and when.
    pub fn last(&self, check: Check) -> Option<(Status, Millis)> {
        self.last.get(&check).cloned()
    }

    /// The free-space check, from the free share of the disk in percent.
    pub fn report_disk(&mut self, free_pct: Decimal, at: Millis) {
        self.disk_free = Some(free_pct);
        let status = if free_pct < DISK_DOWN_PCT {
            Status::Down(format!("{free_pct}% free"))
        } else if free_pct < DISK_DEGRADED_PCT {
            Status::Degraded(format!("{free_pct}% free"))
        } else {
            Status::Healthy
        };
        self.report(Check::Disk, status, at);
    }

    /// The clock check, from the skew against IBKR's server time.
    pub fn report_skew(&mut self, skew_ms: u64, at: Millis) {
        let status = if skew_ms > SKEW_DOWN_MS {
            Status::Down(format!("{skew_ms} ms of skew"))
        } else if skew_ms > SKEW_DEGRADED_MS {
            Status::Degraded(format!("{skew_ms} ms of skew"))
        } else {
            Status::Healthy
        };
        self.report(Check::Clock, status, at);
    }

    pub fn entries(&self, env: Env, now: Millis) -> Gate {
        self.board.entries(env, now)
    }

    pub fn sending(&self, env: Env, now: Millis) -> Gate {
        self.board.sending(env, now)
    }

    fn healthy_for(&self, check: Check, now: Millis, ms: Millis) -> bool {
        let fresh_healthy = matches!(self.last.get(&check), Some((Status::Healthy, at)) if *at <= now && now - at <= ops::health::ttl_ms(check));
        // Healthy reports for `ms` without a break, counted from the first one after the last failure.
        let quiet = match self.recovered.get(&check) {
            None => true,
            Some(None) => false,
            Some(Some(t)) => now.saturating_sub(*t) >= ms,
        };
        fresh_healthy && quiet
    }

    /// A clean reconciliation of this environment reported after `since`.
    fn reconciled_after(&self, env: Env, since: Millis, now: Millis) -> bool {
        matches!(self.last.get(&Check::Reconciled(env)), Some((Status::Healthy, at)) if *at > since && *at <= now)
    }

    fn may_clear(&self, env: Env, check: Check, latch: &Latch, now: Millis) -> bool {
        match check {
            Check::Database => {
                self.healthy_for(check, now, DATABASE_CLEAR_MS)
                    && self.reconciled_after(env, latch.since, now)
            }
            Check::Clock => self.healthy_for(check, now, CLOCK_CLEAR_MS),
            Check::Disk => {
                self.healthy_for(check, now, 0)
                    || {
                        let fresh = matches!(self.last.get(&check), Some((s, at)) if !matches!(s, Status::Down(_)) && *at <= now && now - at <= ops::health::ttl_ms(check));
                        fresh && self.disk_free.is_some_and(|f| f > DISK_CLEAR_PCT)
                    }
            }
            Check::Gateway(_) => {
                self.healthy_for(check, now, 0) && self.reconciled_after(env, latch.since, now)
            }
            Check::MarketData | Check::Reconciled(_) | Check::Account(_) => {
                !self.board_why(env, check, now).is_some()
            }
        }
    }

    fn board_why(&self, env: Env, check: Check, now: Millis) -> Option<Why> {
        match self.board.entries(env, now) {
            Gate::Open => None,
            Gate::Blocked(v) => v.into_iter().find(|(c, _)| *c == check).map(|(_, w)| w),
        }
    }

    /// The triggers the health checks hold for this environment now: every check an entry needs that is failing,
    /// and every one that failed and hasn't met its clearing condition yet.
    pub fn triggers(&mut self, env: Env, now: Millis) -> Vec<Raised> {
        let failing: Vec<(Check, Why)> = match self.board.entries(env, now) {
            Gate::Open => Vec::new(),
            Gate::Blocked(v) => v,
        };
        for (c, w) in &failing {
            let latch = Latch {
                since: now,
                trigger: trigger_for(*c, w),
            };
            self.latched.insert((env, *c), latch);
        }
        let held: Vec<(Check, Trigger)> = self
            .latched
            .iter()
            .filter(|((e, _), _)| *e == env)
            .map(|((_, c), l)| (*c, l.clone()))
            .filter(|(c, l)| {
                failing.iter().any(|(f, _)| f == c) || !self.may_clear(env, *c, l, now)
            })
            .map(|(c, l)| (c, l.trigger))
            .collect();
        self.latched
            .retain(|(e, c), _| *e != env || held.iter().any(|(h, _)| h == c));
        let mut out: BTreeMap<Trigger, Vec<(Check, Why)>> = BTreeMap::new();
        for c in required_for_entries(env) {
            let Some(&(_, trigger)) = held.iter().find(|(h, _)| *h == c) else {
                continue;
            };
            let why = failing
                .iter()
                .find(|(f, _)| *f == c)
                .map(|(_, w)| w.clone())
                .unwrap_or_else(|| Why::Down("recovering".into()));
            out.entry(trigger).or_default().push((c, why));
        }
        out.into_iter()
            .map(|(trigger, checks)| Raised { trigger, checks })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn healthy(m: &mut Monitor, env: Env, at: Millis) {
        for c in required_for_entries(env) {
            match c {
                Check::Disk => m.report_disk(Decimal::from(50), at),
                Check::Clock => m.report_skew(10, at),
                _ => m.report(c, Status::Healthy, at),
            }
        }
    }

    fn codes(r: &[Raised]) -> Vec<&'static str> {
        r.iter().map(|x| x.trigger.code()).collect()
    }

    #[test]
    fn nothing_reported_raises_every_trigger_and_healthy_raises_none() {
        let mut m = Monitor::new();
        let r = m.triggers(Env::Virtual, 1_000);
        assert_eq!(
            codes(&r),
            ["FEED_STALE", "DATABASE", "CLOCK_SKEW", "DISK", "UNCHECKED"]
        );
        let mut m = Monitor::new();
        healthy(&mut m, Env::Virtual, 1_000);
        assert!(m.triggers(Env::Virtual, 2_000).is_empty());
        assert!(m.entries(Env::Virtual, 2_000).is_open());
    }

    /// Every check fresh and healthy except the ones named.
    fn fresh_except(m: &mut Monitor, env: Env, at: Millis, skip: &[Check]) {
        for c in required_for_entries(env) {
            if skip.contains(&c) {
                continue;
            }
            match c {
                Check::Disk => m.report_disk(Decimal::from(50), at),
                Check::Clock => m.report_skew(10, at),
                _ => m.report(c, Status::Healthy, at),
            }
        }
    }

    #[test]
    fn the_database_clears_after_a_minute_of_good_writes_and_a_clean_reconciliation() {
        let v = Env::Virtual;
        let mut m = Monitor::new();
        healthy(&mut m, v, 0);
        m.report(Check::Database, Status::Down("timeout".into()), 5_000);
        let r = m.triggers(v, 5_000);
        assert_eq!(codes(&r), ["DATABASE"]);
        assert!(matches!(r[0].checks[0].1, Why::Down(_)));
        assert!(!m.entries(v, 5_000).is_open());
        assert!(
            !m.sending(v, 5_000).is_open(),
            "nothing is sent while the database is down"
        );
        m.report(Check::Database, Status::Down("timeout".into()), 9_999);
        m.triggers(v, 9_999);

        // Good writes from 10 s, but the last reconciliation is from before the outage: held however long.
        let mut quiet = m.clone();
        for t in (10_000..=120_000).step_by(1_000) {
            fresh_except(&mut quiet, v, t, &[Check::Reconciled(v)]);
            assert_eq!(codes(&quiet.triggers(v, t)), ["DATABASE"], "at {t}");
        }
        assert!(
            quiet.entries(v, 120_000).is_open(),
            "the board alone would let entries through"
        );
        quiet.report(Check::Reconciled(v), Status::Healthy, 120_500);
        assert!(quiet.triggers(v, 120_500).is_empty());

        // Reconciled after the outage: cleared after exactly 60 s of good writes, counted from the first one at
        // 10 s, not from the last failure at 9.999 s.
        for t in (10_000..70_000).step_by(1_000) {
            fresh_except(&mut m, v, t, &[]);
            assert_eq!(codes(&m.triggers(v, t)), ["DATABASE"], "at {t}");
        }
        fresh_except(&mut m, v, 69_999, &[]);
        assert_eq!(codes(&m.triggers(v, 69_999)), ["DATABASE"]);
        fresh_except(&mut m, v, 70_000, &[]);
        assert!(m.triggers(v, 70_000).is_empty());
        // A failure in the middle starts the minute again.
        let mut again = Monitor::new();
        healthy(&mut again, v, 0);
        again.report(Check::Database, Status::Down("timeout".into()), 1_000);
        again.triggers(v, 1_000);
        fresh_except(&mut again, v, 2_000, &[]);
        again.report(Check::Database, Status::Down("timeout".into()), 30_000);
        again.triggers(v, 30_000);
        for t in (31_000..91_000).step_by(1_000) {
            fresh_except(&mut again, v, t, &[]);
            assert_eq!(codes(&again.triggers(v, t)), ["DATABASE"], "at {t}");
        }
        fresh_except(&mut again, v, 91_000, &[]);
        assert!(again.triggers(v, 91_000).is_empty());
    }

    #[test]
    fn clock_skew_needs_five_quiet_minutes_and_blocks_entries_but_not_exits() {
        let mut m = Monitor::new();
        healthy(&mut m, Env::Virtual, 0);
        m.report_skew(2_500, 1_000);
        assert_eq!(codes(&m.triggers(Env::Virtual, 1_000)), ["CLOCK_SKEW"]);
        assert!(!m.entries(Env::Virtual, 1_000).is_open());
        assert!(m.sending(Env::Virtual, 1_000).is_open());
        // Degraded (1 to 2 s) unblocks the board but doesn't count as quiet.
        healthy(&mut m, Env::Virtual, 2_000);
        m.report_skew(1_500, 2_000);
        assert!(m.entries(Env::Virtual, 2_000).is_open());
        assert_eq!(codes(&m.triggers(Env::Virtual, 2_000)), ["CLOCK_SKEW"]);
        // Under 1 s from 3 s on: five minutes later it clears.
        for t in (3_000..303_000).step_by(1_000) {
            healthy(&mut m, Env::Virtual, t);
            assert_eq!(
                codes(&m.triggers(Env::Virtual, t)),
                ["CLOCK_SKEW"],
                "at {t}"
            );
        }
        healthy(&mut m, Env::Virtual, 303_000);
        assert!(m.triggers(Env::Virtual, 303_000).is_empty());
    }

    #[test]
    fn the_disk_clears_only_above_ten_percent() {
        let mut m = Monitor::new();
        healthy(&mut m, Env::Virtual, 0);
        m.report_disk(Decimal::new(49, 1), 1_000);
        assert_eq!(codes(&m.triggers(Env::Virtual, 1_000)), ["DISK"]);
        m.report_disk(Decimal::from(8), 2_000);
        assert_eq!(
            codes(&m.triggers(Env::Virtual, 2_000)),
            ["DISK"],
            "Degraded but not over 10%"
        );
        m.report_disk(Decimal::from(10), 3_000);
        assert_eq!(codes(&m.triggers(Env::Virtual, 3_000)), ["DISK"]);
        m.report_disk(Decimal::new(101, 1), 4_000);
        assert!(m.triggers(Env::Virtual, 4_000).is_empty());
    }

    #[test]
    fn a_report_that_stops_coming_raises_its_trigger_when_it_expires() {
        let mut m = Monitor::new();
        healthy(&mut m, Env::Virtual, 0);
        // MarketData lasts 10 s.
        for t in (1_000..=10_000).step_by(1_000) {
            for c in required_for_entries(Env::Virtual) {
                if c != Check::MarketData {
                    match c {
                        Check::Disk => m.report_disk(Decimal::from(50), t),
                        Check::Clock => m.report_skew(10, t),
                        _ => m.report(c, Status::Healthy, t),
                    }
                }
            }
            assert!(m.triggers(Env::Virtual, t).is_empty(), "at {t}");
        }
        let r = m.triggers(Env::Virtual, 10_001);
        assert_eq!(codes(&r), ["FEED_STALE"]);
        assert_eq!(r[0].checks[0].1, Why::Stale { age_ms: 10_001 });
        // The feed comes back: clears at once.
        m.report(Check::MarketData, Status::Healthy, 11_000);
        assert!(m.triggers(Env::Virtual, 11_000).is_empty());
    }

    #[test]
    fn a_paper_gateway_problem_never_touches_virtual() {
        let mut m = Monitor::new();
        healthy(&mut m, Env::Virtual, 0);
        healthy(&mut m, Env::Paper, 0);
        m.report(
            Check::Gateway(Env::Paper),
            Status::Down("1100".into()),
            1_000,
        );
        assert_eq!(codes(&m.triggers(Env::Paper, 1_000)), ["GATEWAY"]);
        assert!(m.triggers(Env::Virtual, 1_000).is_empty());
        // Back, but it needs a clean reconciliation after the outage too.
        m.report(Check::Gateway(Env::Paper), Status::Healthy, 2_000);
        assert_eq!(codes(&m.triggers(Env::Paper, 2_000)), ["GATEWAY"]);
        m.report(Check::Reconciled(Env::Paper), Status::Healthy, 3_000);
        assert!(m.triggers(Env::Paper, 3_000).is_empty());
    }

    #[test]
    fn names_for_the_audit_and_the_health_page() {
        assert_eq!(check_name(Check::Gateway(Env::Paper)), "Gateway PAPER");
        assert_eq!(
            why_text(&Why::Stale { age_ms: 31_000 }),
            "last report 31000 ms old"
        );
        for c in required_for_entries(Env::Live) {
            assert!(!trigger_for(c, &Why::Missing).code().is_empty());
        }
    }

    #[test]
    fn a_reconciliation_not_yet_run_is_unknown_but_one_that_differs_needs_you() {
        let v = Env::Virtual;
        let mut m = Monitor::new();
        fresh_except(&mut m, v, 0, &[Check::Reconciled(v), Check::Account(v)]);
        assert_eq!(codes(&m.triggers(v, 0)), ["UNCHECKED"]);
        m.report(Check::Account(v), Status::Healthy, 1_000);
        m.report(
            Check::Reconciled(v),
            Status::Down("AAPL: 10 here, 0 at the broker".into()),
            1_000,
        );
        assert_eq!(codes(&m.triggers(v, 1_000)), ["RECON_MISMATCH"]);
        m.report(
            Check::Account(v),
            Status::Down("the actor stopped".into()),
            2_000,
        );
        assert_eq!(
            codes(&m.triggers(v, 2_000)),
            ["RECON_MISMATCH", "ACTOR_FAULT"]
        );
        // The monitor drops them once the reports are good; the bot keeps them until you resolve them.
        m.report(Check::Account(v), Status::Healthy, 3_000);
        m.report(Check::Reconciled(v), Status::Healthy, 3_000);
        assert!(m.triggers(v, 3_000).is_empty());
    }
}
