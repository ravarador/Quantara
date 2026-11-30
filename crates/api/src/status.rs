//! The health board the service reports into and the health page reads (Doc 10, 10.5 and 10.9). Every part of the
//! service reports its check here; `GET /api/v1/status` shows every check with its age and time to live, and each
//! environment's gates with every reason they are blocked. A check nobody has reported yet shows as missing, and
//! blocks, as the board's rules say.

use crate::types::{CheckRow, CheckState, Env, EnvGates, GateView, StatusReport};
use chrono::{DateTime, Utc};
use ops::health::{Check, Gate, HealthBoard, Status, Why, ttl_ms};
use std::sync::{Arc, Mutex};
use tokio::time::Instant;

/// Every check of the board, in the order the health page lists them.
pub const ALL_CHECKS: [Check; 12] = [
    Check::Database,
    Check::MarketData,
    Check::Clock,
    Check::Disk,
    Check::Gateway(ops::health::Env::Paper),
    Check::Gateway(ops::health::Env::Live),
    Check::Account(ops::health::Env::Virtual),
    Check::Account(ops::health::Env::Paper),
    Check::Account(ops::health::Env::Live),
    Check::Reconciled(ops::health::Env::Virtual),
    Check::Reconciled(ops::health::Env::Paper),
    Check::Reconciled(ops::health::Env::Live),
];

/// The board, shared by whoever reports and the API. Its clock is monotonic (Tokio's, so tests can move it), so a
/// change to the Windows clock can neither stretch a report nor fake one.
#[derive(Clone)]
pub struct Monitor {
    board: Arc<Mutex<HealthBoard>>,
    origin: Instant,
    started_utc: DateTime<Utc>,
    version: Arc<str>,
}

impl Monitor {
    /// A board with nothing reported yet, for the build `version`.
    pub fn new(version: &str) -> Monitor {
        Monitor {
            board: Arc::default(),
            origin: Instant::now(),
            started_utc: Utc::now(),
            version: version.into(),
        }
    }

    fn now_ms(&self) -> u64 {
        u64::try_from(self.origin.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// Reports `check` as `status`, now.
    pub fn report(&self, check: Check, status: Status) {
        let at = self.now_ms();
        self.board.lock().unwrap().report(check, status, at);
    }

    /// Everything on the health page, as of now.
    pub fn status(&self) -> StatusReport {
        let now = self.now_ms();
        let board = self.board.lock().unwrap();
        let checks = ALL_CHECKS
            .iter()
            .map(|&c| row(c, board.report_of(c), now))
            .collect();
        let environments = Env::ALL
            .iter()
            .map(|&env| {
                let e = health_env(env);
                EnvGates {
                    env,
                    entries: gate_view(&board.entries(e, now)),
                    sending: gate_view(&board.sending(e, now)),
                }
            })
            .collect();
        StatusReport {
            version: self.version.to_string(),
            started_utc: self.started_utc,
            checks,
            environments,
            heartbeat: crate::types::HeartbeatView::default(),
            backup_copy: None,
            backup_monitor: None,
        }
    }

    /// What suspends `env`'s entries now, in the health page's words, leaving out checks nothing reports yet: a part
    /// that doesn't exist yet isn't a failure (Doc 10, 10.9). Empty when nothing does.
    pub fn failing_for_entries(&self, env: ops::health::Env) -> Vec<String> {
        let now = self.now_ms();
        match self.board.lock().unwrap().entries(env, now) {
            Gate::Open => Vec::new(),
            Gate::Blocked(why) => {
                let failing: Vec<_> = why
                    .into_iter()
                    .filter(|(_, w)| *w != Why::Missing)
                    .collect();
                if failing.is_empty() {
                    Vec::new()
                } else {
                    gate_view(&Gate::Blocked(failing)).reasons
                }
            }
        }
    }
}

const fn health_env(e: Env) -> ops::health::Env {
    match e {
        Env::Virtual => ops::health::Env::Virtual,
        Env::Paper => ops::health::Env::Paper,
        Env::Live => ops::health::Env::Live,
    }
}

const fn api_env(e: ops::health::Env) -> Env {
    match e {
        ops::health::Env::Virtual => Env::Virtual,
        ops::health::Env::Paper => Env::Paper,
        ops::health::Env::Live => Env::Live,
    }
}

fn env_name(e: ops::health::Env) -> &'static str {
    match e {
        ops::health::Env::Virtual => "Virtual",
        ops::health::Env::Paper => "Paper",
        ops::health::Env::Live => "Live",
    }
}

/// The stable key, the page's name and the environment of a check.
pub fn describe(c: Check) -> (String, String, Option<Env>) {
    match c {
        Check::Database => ("database".into(), "Database".into(), None),
        Check::MarketData => ("marketData".into(), "Market data".into(), None),
        Check::Clock => ("clock".into(), "Clock".into(), None),
        Check::Disk => ("disk".into(), "Disk".into(), None),
        Check::Gateway(e) => (
            format!("gateway.{}", api_env(e).as_path()),
            format!("Gateway ({})", env_name(e)),
            Some(api_env(e)),
        ),
        Check::Account(e) => (
            format!("account.{}", api_env(e).as_path()),
            format!("Account ({})", env_name(e)),
            Some(api_env(e)),
        ),
        Check::Reconciled(e) => (
            format!("reconciled.{}", api_env(e).as_path()),
            format!("Reconciliation ({})", env_name(e)),
            Some(api_env(e)),
        ),
    }
}

/// One check as the board judges it: the same order of rules as the gates, so the row and the reasons agree.
fn row(c: Check, report: Option<(&Status, u64)>, now: u64) -> CheckRow {
    let (key, name, env) = describe(c);
    let ttl = ttl_ms(c);
    let (state, detail, age_ms) = match report {
        None => (CheckState::Missing, None, None),
        Some((_, at)) if at > now => (CheckState::FromTheFuture, None, None),
        Some((s, at)) => {
            let age = now - at;
            let detail = match s {
                Status::Healthy => None,
                Status::Degraded(m) | Status::Down(m) => Some(m.clone()),
            };
            let state = if age > ttl {
                CheckState::Stale
            } else {
                match s {
                    Status::Healthy => CheckState::Healthy,
                    Status::Degraded(_) => CheckState::Degraded,
                    Status::Down(_) => CheckState::Down,
                }
            };
            (state, detail, Some(age))
        }
    };
    CheckRow {
        key,
        name,
        env,
        state,
        detail,
        age_ms,
        ttl_ms: ttl,
    }
}

fn seconds(ms: u64) -> String {
    format!("{} s", ms.div_ceil(1000))
}

/// A blocked gate's reasons in words, every one of them.
pub fn gate_view(g: &Gate) -> GateView {
    match g {
        Gate::Open => GateView {
            open: true,
            reasons: Vec::new(),
        },
        Gate::Blocked(why) => GateView {
            open: false,
            reasons: why
                .iter()
                .map(|(c, w)| {
                    let (_, name, _) = describe(*c);
                    match w {
                        Why::Missing => format!("{name}: nothing has reported it yet"),
                        Why::Stale { age_ms } => format!(
                            "{name}: its last report is {} old, over its {} limit",
                            seconds(*age_ms),
                            seconds(ttl_ms(*c))
                        ),
                        Why::FromTheFuture => {
                            format!("{name}: its last report is dated in the future")
                        }
                        Why::Down(m) => format!("{name} is down: {m}"),
                    }
                })
                .collect(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn state_of(r: &StatusReport, key: &str) -> CheckState {
        r.checks.iter().find(|c| c.key == key).unwrap().state
    }

    /// The monitor's clock only moves forward, so only the board's own times can be in the future; the row must
    /// still say so rather than count a negative age.
    #[test]
    fn a_report_dated_after_now_shows_as_from_the_future() {
        let r = row(Check::Database, Some((&Status::Healthy, 2_000)), 1_000);
        assert_eq!(
            (r.state, r.age_ms, r.detail),
            (CheckState::FromTheFuture, None, None)
        );
        let r = row(Check::Database, Some((&Status::Healthy, 1_000)), 1_000);
        assert_eq!((r.state, r.age_ms), (CheckState::Healthy, Some(0)));
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_reported_shows_every_check_missing_and_every_gate_blocked() {
        let m = Monitor::new("tradingd test");
        let r = m.status();
        assert_eq!(r.checks.len(), ALL_CHECKS.len());
        assert!(r.checks.iter().all(|c| c.state == CheckState::Missing));
        for g in &r.environments {
            assert!(!g.entries.open && !g.sending.open, "{g:?}");
        }
        let virt = &r.environments[0];
        assert_eq!(virt.env, Env::Virtual);
        // Every reason, not only the first: six checks for a Virtual entry, two for sending.
        assert_eq!(virt.entries.reasons.len(), 6, "{:?}", virt.entries.reasons);
        assert_eq!(
            virt.sending.reasons,
            vec![
                "Database: nothing has reported it yet",
                "Account (Virtual): nothing has reported it yet"
            ]
        );
        assert_eq!(r.environments[1].sending.reasons.len(), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn a_report_counts_until_its_time_to_live_and_no_longer() {
        let m = Monitor::new("tradingd test");
        m.report(Check::Database, Status::Healthy);
        m.report(Check::Account(ops::health::Env::Virtual), Status::Healthy);
        let r = m.status();
        assert_eq!(state_of(&r, "database"), CheckState::Healthy);
        assert!(r.environments[0].sending.open);
        assert!(
            !r.environments[1].sending.open,
            "Paper has no account report"
        );

        tokio::time::advance(Duration::from_millis(30_000)).await;
        let r = m.status();
        assert_eq!(state_of(&r, "database"), CheckState::Healthy, "at its TTL");
        tokio::time::advance(Duration::from_millis(1)).await;
        let r = m.status();
        assert_eq!(state_of(&r, "database"), CheckState::Stale);
        let row = r.checks.iter().find(|c| c.key == "database").unwrap();
        assert_eq!((row.age_ms, row.ttl_ms), (Some(30_001), 30_000));
        assert!(!r.environments[0].sending.open);
        assert!(
            r.environments[0]
                .sending
                .reasons
                .iter()
                .any(|w| w == "Database: its last report is 31 s old, over its 30 s limit")
        );
    }

    #[tokio::test(start_paused = true)]
    async fn down_blocks_and_degraded_only_warns() {
        let m = Monitor::new("tradingd test");
        m.report(
            Check::Database,
            Status::Degraded("the last heartbeat took 1500 ms".into()),
        );
        m.report(
            Check::Account(ops::health::Env::Virtual),
            Status::Down("no answer to its ping".into()),
        );
        let r = m.status();
        let db = r.checks.iter().find(|c| c.key == "database").unwrap();
        assert_eq!(db.state, CheckState::Degraded);
        assert_eq!(
            db.detail.as_deref(),
            Some("the last heartbeat took 1500 ms")
        );
        assert_eq!(state_of(&r, "account.virtual"), CheckState::Down);
        assert_eq!(
            r.environments[0].sending.reasons,
            vec!["Account (Virtual) is down: no answer to its ping"]
        );
    }

    #[test]
    fn keys_and_names_name_the_environment() {
        assert_eq!(
            describe(Check::Gateway(ops::health::Env::Paper)),
            (
                "gateway.paper".into(),
                "Gateway (Paper)".into(),
                Some(Env::Paper)
            )
        );
        assert_eq!(
            describe(Check::Reconciled(ops::health::Env::Live)).0,
            "reconciled.live"
        );
    }
}
