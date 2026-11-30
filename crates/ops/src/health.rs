//! Fail-closed health board (NFR-2). Every part of the system reports its state, and a report counts only for its
//! time to live. A check with no report, an expired report, a report from the future or a Down report blocks.
//! Degraded is a warning: it raises an alert but does not block.

use crate::Millis;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Env {
    Virtual,
    Paper,
    Live,
}

impl Env {
    /// The three, in the order the dashboard lists them.
    pub const ALL: [Env; 3] = [Env::Virtual, Env::Paper, Env::Live];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Check {
    /// A write and a read succeeded recently.
    Database,
    /// The shared data session is connected and quotes are fresh.
    MarketData,
    /// Skew against IBKR server time: Degraded over 1 s, Down over 2 s (RISK-3).
    Clock,
    /// Free space: Degraded under 15 %, Down under 5 %.
    Disk,
    /// The order session of a broker environment (Paper or Live).
    Gateway(Env),
    /// The last reconciliation of the account found no difference.
    Reconciled(Env),
    /// The account actor answered its last ping.
    Account(Env),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Healthy,
    Degraded(String),
    Down(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Why {
    Missing,
    Stale { age_ms: u64 },
    FromTheFuture,
    Down(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Gate {
    Open,
    /// Every reason, not only the first, so the dashboard can show all of them.
    Blocked(Vec<(Check, Why)>),
}

impl Gate {
    pub fn is_open(&self) -> bool {
        matches!(self, Gate::Open)
    }
}

/// How long a report stays valid: two to three times its reporting interval (Database and Gateway every 10 s,
/// MarketData every 4 s, Account every 2 s, Clock, Disk and Reconciled every 5 minutes), so one late report never blocks.
pub fn ttl_ms(check: Check) -> u64 {
    match check {
        Check::Database => 30_000,
        Check::MarketData => 10_000,
        Check::Clock => 660_000,
        Check::Disk => 660_000,
        Check::Gateway(_) => 30_000,
        Check::Reconciled(_) => 660_000,
        Check::Account(_) => 5_000,
    }
}

/// What a new entry needs. Virtual has no order session at IBKR, but its prices still come from the data session.
pub fn required_for_entries(env: Env) -> Vec<Check> {
    let mut v = vec![
        Check::Database,
        Check::MarketData,
        Check::Clock,
        Check::Disk,
        Check::Reconciled(env),
        Check::Account(env),
    ];
    if env != Env::Virtual {
        v.push(Check::Gateway(env));
    }
    v
}

/// What sending any order needs: an exit, a stop, a cancel or a flatten. The intent is saved before it is sent
/// (NFR-5), so nothing can be sent while the database is down; positions then rely on the stops already at IBKR.
pub fn required_for_sending(env: Env) -> Vec<Check> {
    let mut v = vec![Check::Database, Check::Account(env)];
    if env != Env::Virtual {
        v.push(Check::Gateway(env));
    }
    v
}

#[derive(Clone, Debug, Default)]
pub struct HealthBoard {
    reports: BTreeMap<Check, (Status, Millis)>,
}

impl HealthBoard {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn report(&mut self, check: Check, status: Status, at: Millis) {
        self.reports.insert(check, (status, at));
    }

    /// The last report of `check` and when it was made, if anything has reported it.
    pub fn report_of(&self, check: Check) -> Option<(&Status, Millis)> {
        self.reports.get(&check).map(|(s, at)| (s, *at))
    }

    pub fn entries(&self, env: Env, now: Millis) -> Gate {
        self.evaluate(&required_for_entries(env), now)
    }

    pub fn sending(&self, env: Env, now: Millis) -> Gate {
        self.evaluate(&required_for_sending(env), now)
    }

    fn evaluate(&self, checks: &[Check], now: Millis) -> Gate {
        let mut why = Vec::new();
        for &c in checks {
            match self.reports.get(&c) {
                None => why.push((c, Why::Missing)),
                Some((_, at)) if *at > now => why.push((c, Why::FromTheFuture)),
                Some((_, at)) if now - at > ttl_ms(c) => {
                    why.push((c, Why::Stale { age_ms: now - at }))
                }
                Some((Status::Down(m), _)) => why.push((c, Why::Down(m.clone()))),
                Some(_) => {}
            }
        }
        if why.is_empty() {
            Gate::Open
        } else {
            Gate::Blocked(why)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_healthy(env: Env, at: Millis) -> HealthBoard {
        let mut b = HealthBoard::new();
        for c in required_for_entries(env) {
            b.report(c, Status::Healthy, at);
        }
        b
    }

    #[test]
    fn nothing_reported_blocks_everything_and_lists_every_reason() {
        let b = HealthBoard::new();
        match b.entries(Env::Paper, 1_000) {
            Gate::Blocked(w) => {
                assert_eq!(w.len(), required_for_entries(Env::Paper).len());
                assert!(w.iter().all(|(_, why)| *why == Why::Missing));
            }
            Gate::Open => panic!("must not open with no reports"),
        }
        assert!(!b.sending(Env::Virtual, 1_000).is_open());
    }

    #[test]
    fn fresh_healthy_reports_open_both_gates() {
        let b = all_healthy(Env::Live, 10_000);
        assert!(b.entries(Env::Live, 10_000).is_open());
        assert!(b.sending(Env::Live, 10_000).is_open());
    }

    #[test]
    fn a_report_exactly_at_its_ttl_still_counts_and_one_ms_later_does_not() {
        let b = all_healthy(Env::Virtual, 0);
        assert!(
            b.entries(Env::Virtual, ttl_ms(Check::Account(Env::Virtual)))
                .is_open()
        );
        let g = b.entries(Env::Virtual, ttl_ms(Check::Account(Env::Virtual)) + 1);
        assert_eq!(
            g,
            Gate::Blocked(vec![(
                Check::Account(Env::Virtual),
                Why::Stale { age_ms: 5_001 }
            )])
        );
    }

    #[test]
    fn degraded_warns_but_does_not_block() {
        let mut b = all_healthy(Env::Paper, 0);
        b.report(Check::Disk, Status::Degraded("12% free".into()), 0);
        assert!(b.entries(Env::Paper, 0).is_open());
        b.report(Check::Disk, Status::Down("4% free".into()), 0);
        assert_eq!(
            b.entries(Env::Paper, 0),
            Gate::Blocked(vec![(Check::Disk, Why::Down("4% free".into()))])
        );
    }

    #[test]
    fn virtual_needs_no_gateway_and_paper_does_not_need_live() {
        let b = all_healthy(Env::Virtual, 0);
        assert!(b.entries(Env::Virtual, 0).is_open());
        let mut p = all_healthy(Env::Paper, 0);
        p.report(
            Check::Gateway(Env::Live),
            Status::Down("not running".into()),
            0,
        );
        assert!(p.entries(Env::Paper, 0).is_open());
        assert!(!p.entries(Env::Live, 0).is_open());
    }

    #[test]
    fn a_stale_feed_blocks_entries_but_exits_still_go() {
        let mut b = all_healthy(Env::Paper, 0);
        b.report(
            Check::MarketData,
            Status::Down("no quotes for 15 s".into()),
            0,
        );
        assert!(!b.entries(Env::Paper, 0).is_open());
        assert!(b.sending(Env::Paper, 0).is_open());
    }

    #[test]
    fn a_reconciliation_difference_blocks_entries_but_exits_still_go() {
        let mut b = all_healthy(Env::Live, 0);
        b.report(
            Check::Reconciled(Env::Live),
            Status::Down("AAPL: 100 here, 60 at IBKR".into()),
            0,
        );
        assert!(!b.entries(Env::Live, 0).is_open());
        assert!(b.sending(Env::Live, 0).is_open());
    }

    #[test]
    fn a_database_outage_blocks_exits_too() {
        let mut b = all_healthy(Env::Paper, 0);
        b.report(Check::Database, Status::Down("login timeout".into()), 0);
        assert!(!b.entries(Env::Paper, 0).is_open());
        assert!(!b.sending(Env::Paper, 0).is_open());
    }

    // Only the order session here. A whole paper Gateway outage also takes down the data session (client id 12),
    // which then blocks Virtual entries through MarketData.
    #[test]
    fn a_lost_order_session_blocks_that_environment_only() {
        let mut b = all_healthy(Env::Paper, 0);
        for c in required_for_entries(Env::Virtual) {
            b.report(c, Status::Healthy, 0);
        }
        b.report(Check::Gateway(Env::Paper), Status::Down("1100".into()), 0);
        assert!(!b.sending(Env::Paper, 0).is_open());
        assert!(b.entries(Env::Virtual, 0).is_open());
    }

    #[test]
    fn clock_skew_blocks_entries_but_not_exits() {
        let mut b = all_healthy(Env::Paper, 0);
        b.report(Check::Clock, Status::Down("skew 2.4 s".into()), 0);
        assert!(!b.entries(Env::Paper, 0).is_open());
        assert!(b.sending(Env::Paper, 0).is_open());
    }

    #[test]
    fn the_required_checks_are_exactly_these() {
        use Check::*;
        let common = [Database, MarketData, Clock, Disk];
        let mut v = common.to_vec();
        v.extend([Reconciled(Env::Virtual), Account(Env::Virtual)]);
        assert_eq!(required_for_entries(Env::Virtual), v);
        let mut l = common.to_vec();
        l.extend([
            Reconciled(Env::Live),
            Account(Env::Live),
            Gateway(Env::Live),
        ]);
        assert_eq!(required_for_entries(Env::Live), l);
        assert_eq!(
            required_for_sending(Env::Virtual),
            vec![Database, Account(Env::Virtual)]
        );
        assert_eq!(
            required_for_sending(Env::Paper),
            vec![Database, Account(Env::Paper), Gateway(Env::Paper)]
        );
    }

    #[test]
    fn a_report_from_the_future_blocks() {
        let b = all_healthy(Env::Virtual, 5_000);
        assert!(!b.entries(Env::Virtual, 4_999).is_open());
    }
}
