//! The heartbeat in the service (NOT-2; Doc 10, 10.9): healthchecks.io emails you when tradingd goes quiet.
//!
//! * **Every minute, around the clock.** tradingd pings the URL stored in Settings → Secrets, so a stopped service,
//!   a crash loop or a PC that is off overnight all end in silence, and healthchecks.io emails you once its grace
//!   time (5 minutes) has passed. Storing the URL pings at once.
//! * **Failures too, in market hours.** Once an environment in use has had its entries suspended for 5 minutes
//!   while the market is open, the ping goes to `/fail` instead, with what suspends it, so the email comes at once
//!   and even when Telegram is what's broken. Suspended means a check that is down, has gone quiet or is dated in the
//!   future: a check nothing reports yet (a part that doesn't exist yet) doesn't count, nor does a halt you made.
//! * **The URL is a secret.** It is read from the vault for each ping and never logged or shown.
//! * When healthchecks.io doesn't take pings, the dashboard says so (the `heartbeat` warning, never Telegram's): at
//!   once for a check it doesn't know, after 3 misses otherwise.

use crate::backend::Backend;
use crate::server::Api;
use crate::types::HeartbeatView;
use chrono::{DateTime, Utc};
use notify::heartbeat::{PingError, Pinger, target};
use ops::health::Env as HealthEnv;
use ops::secrets::Secret;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::Instant;

/// The secret that holds the ping URL.
pub const URL: &str = "healthchecks_ping_url";
/// How often tradingd pings.
pub const EVERY: Duration = Duration::from_secs(60);
/// How long entries must have been suspended, in market hours, before the ping goes to `/fail`: the same delay as
/// the gateway alert.
pub const FAIL_AFTER: Duration = Duration::from_secs(5 * 60);
/// How often the health board is looked at, so a suspension is timed to within this.
pub const SAMPLE: Duration = Duration::from_secs(10);
/// How long a ping may wait for its answer.
pub const PING_TIMEOUT: Duration = Duration::from_secs(10);
/// Misses in a row before the dashboard says healthchecks.io isn't taking the pings.
pub const MISSES: u32 = 3;
/// The dashboard's warning, which never goes to Telegram (Doc 10, 10.9's "anything else").
pub const ALERT_KEY: &str = "heartbeat";

type MarketOpen = Arc<dyn Fn(DateTime<Utc>) -> bool + Send + Sync>;

/// The heartbeat's settings and what it last did, shared with the health page.
#[derive(Clone)]
pub struct Heartbeat {
    /// The environments in use: Virtual always, Paper and Live once their Gateway is enabled in tradingd.toml.
    pub envs: Vec<HealthEnv>,
    every: Duration,
    fail_after: Duration,
    sample: Duration,
    /// Another origin to send every ping to, keeping the URL's path: the tests' own server.
    through: Option<String>,
    market_open: MarketOpen,
    view: Arc<Mutex<HeartbeatView>>,
    wake: Arc<Notify>,
}

impl Default for Heartbeat {
    fn default() -> Self {
        Heartbeat::new(vec![HealthEnv::Virtual])
    }
}

/// Whether NYSE's regular session is open at `at`, by the built-in calendar.
pub fn nyse_open(cal: &calendar::Calendar, at: DateTime<Utc>) -> bool {
    matches!(cal.day_at(at), Ok(calendar::Day::Open(s)) if s.open <= at && at < s.close)
}

impl Heartbeat {
    pub fn new(envs: Vec<HealthEnv>) -> Heartbeat {
        let cal = Arc::new(calendar::Calendar::nyse());
        Heartbeat {
            envs,
            every: EVERY,
            fail_after: FAIL_AFTER,
            sample: SAMPLE,
            through: None,
            market_open: Arc::new(move |at| nyse_open(&cal, at)),
            view: Arc::default(),
            wake: Arc::new(Notify::new()),
        }
    }

    /// Shorter times, for the tests.
    pub fn timing(mut self, every: Duration, fail_after: Duration, sample: Duration) -> Heartbeat {
        self.every = every;
        self.fail_after = fail_after;
        self.sample = sample;
        self
    }

    /// Every ping to `origin` (such as `http://127.0.0.1:18780`) with the stored URL's path: the tests' own server.
    pub fn through(mut self, origin: &str) -> Heartbeat {
        self.through = Some(origin.trim_end_matches('/').to_string());
        self
    }

    /// Market hours from `f` instead of NYSE's calendar, for the tests.
    pub fn market_hours(
        mut self,
        f: impl Fn(DateTime<Utc>) -> bool + Send + Sync + 'static,
    ) -> Heartbeat {
        self.market_open = Arc::new(f);
        self
    }

    pub fn view(&self) -> HeartbeatView {
        self.view.lock().unwrap().clone()
    }

    /// The URL was stored, replaced or removed: ping at once.
    pub fn url_changed(&self) {
        self.wake.notify_one();
    }

    /// Where a ping goes: the URL, or `/fail` after it, through the tests' server when there is one.
    fn route(&self, url: &str, fail: bool) -> String {
        let t = target(url, fail);
        match &self.through {
            None => t,
            Some(origin) => {
                let path = t
                    .split_once("://")
                    .and_then(|(_, rest)| rest.find('/').map(|i| rest[i..].to_string()))
                    .unwrap_or_default();
                format!("{origin}{path}")
            }
        }
    }
}

/// Since when each environment's entries have been suspended, and why, as the board was sampled.
#[derive(Debug, Default)]
pub struct Suspensions {
    since: BTreeMap<HealthEnv, (Instant, Vec<String>)>,
}

impl Suspensions {
    /// What suspends `env` now; empty when nothing does, which ends its suspension.
    pub fn update(&mut self, env: HealthEnv, failing: Vec<String>, now: Instant) {
        if failing.is_empty() {
            self.since.remove(&env);
        } else {
            self.since
                .entry(env)
                .and_modify(|e| e.1.clone_from(&failing))
                .or_insert((now, failing));
        }
    }

    /// Each environment suspended for at least `after`, in words, for the `/fail` ping's body.
    pub fn long(&self, now: Instant, after: Duration) -> Vec<String> {
        self.since
            .iter()
            .filter(|(_, (since, _))| now.duration_since(*since) >= after)
            .map(|(env, (since, why))| {
                format!(
                    "{}: entries suspended for {} min: {}",
                    crate::telegram::env_words(Some(*env)),
                    now.duration_since(*since).as_secs() / 60,
                    why.join("; ")
                )
            })
            .collect()
    }
}

async fn read_url<B: Backend>(st: &Api<B>) -> Option<Secret> {
    let v = st.vault.clone()?;
    match tokio::task::spawn_blocking(move || v.get(URL)).await {
        Ok(Ok(u)) => u,
        Ok(Err(e)) => {
            tracing::error!(event = "HEARTBEAT_URL_UNREADABLE", detail = %e, "the ping URL couldn't be read");
            None
        }
        Err(_) => None,
    }
}

/// The service's heartbeat: runs until the service stops.
pub async fn run<B: Backend>(st: Api<B>) {
    let hb = st.heartbeat.clone();
    let pinger = match Pinger::new(PING_TIMEOUT, hb.through.is_some()) {
        Ok(p) => p,
        Err(e) => {
            tracing::error!(event = "HEARTBEAT_CLIENT", detail = %e, "no client for healthchecks.io");
            return;
        }
    };
    let mut suspended = Suspensions::default();
    let mut next = Instant::now();
    let mut misses = 0u32;
    let mut was_failing = false;
    loop {
        let now = Instant::now();
        for env in &hb.envs {
            suspended.update(*env, st.monitor.failing_for_entries(*env), now);
        }
        if now >= next {
            next = now + hb.every;
            match read_url(&st).await {
                None => {
                    *hb.view.lock().unwrap() = HeartbeatView::default();
                    st.alerts.condition(ALERT_KEY, None, false, "");
                }
                Some(url) => {
                    let utc = Utc::now();
                    let why: Vec<String> = if (hb.market_open)(utc) {
                        suspended
                            .long(now, hb.fail_after)
                            .iter()
                            .map(|w| crate::telegram::mask_accounts(w))
                            .collect()
                    } else {
                        Vec::new()
                    };
                    let failing = !why.is_empty();
                    if failing != was_failing {
                        if failing {
                            tracing::warn!(event = "HEARTBEAT_FAIL", why = %why.join(" | "), "pinging /fail: entries have been suspended for 5 minutes");
                        } else {
                            tracing::info!(event = "HEARTBEAT_OK", "pinging as usual again");
                        }
                        was_failing = failing;
                    }
                    let body = if failing {
                        why.join("\n")
                    } else {
                        format!("{} is running", st.monitor.status().version)
                    };
                    let r = pinger.ping(&hb.route(url.expose(), failing), &body).await;
                    let problem = match &r {
                        Ok(()) => {
                            misses = 0;
                            None
                        }
                        Err(e) => {
                            misses += 1;
                            tracing::warn!(event = "HEARTBEAT_MISSED", detail = %e, misses, "healthchecks.io didn't take a ping");
                            Some(e.to_string())
                        }
                    };
                    let warn = matches!(r, Err(PingError::UnknownCheck)) || misses >= MISSES;
                    st.alerts.condition(
                        ALERT_KEY,
                        None,
                        warn,
                        &format!(
                            "healthchecks.io isn't taking the heartbeat, so a stopped service may email you late or not at all: {}",
                            problem.clone().unwrap_or_default()
                        ),
                    );
                    *hb.view.lock().unwrap() = HeartbeatView {
                        configured: true,
                        last_ping_utc: Some(utc),
                        failing,
                        why,
                        answered: r.is_ok(),
                        problem,
                    };
                }
            }
        }
        let wait = hb
            .sample
            .min(next.saturating_duration_since(Instant::now()));
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            () = hb.wake.notified() => next = Instant::now(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn a_suspension_counts_from_when_it_was_first_seen_and_ends_when_nothing_suspends() {
        let t0 = Instant::now();
        let mut s = Suspensions::default();
        s.update(
            HealthEnv::Virtual,
            vec!["Database is down: gone".into()],
            t0,
        );
        let min = Duration::from_secs(60);
        assert!(s.long(t0 + 4 * min, FAIL_AFTER).is_empty());
        s.update(
            HealthEnv::Virtual,
            vec!["Disk is down: 4% free".into()],
            t0 + 4 * min,
        );
        assert_eq!(
            s.long(t0 + 5 * min, FAIL_AFTER),
            ["Virtual: entries suspended for 5 min: Disk is down: 4% free"]
        );
        s.update(HealthEnv::Virtual, vec![], t0 + 6 * min);
        s.update(
            HealthEnv::Virtual,
            vec!["Database is down: gone".into()],
            t0 + 7 * min,
        );
        assert!(
            s.long(t0 + 11 * min, FAIL_AFTER).is_empty(),
            "a new suspension starts again"
        );
    }

    #[test]
    fn market_hours_are_nyse_s_regular_session() {
        let cal = calendar::Calendar::nyse();
        // Tuesday 1 December 2026: 9:30 to 4:00 PM in New York, 14:30 to 21:00 UTC.
        let at = |h, m| Utc.with_ymd_and_hms(2026, 12, 1, h, m, 0).unwrap();
        assert!(!nyse_open(&cal, at(14, 29)));
        assert!(nyse_open(&cal, at(14, 30)));
        assert!(nyse_open(&cal, at(20, 59)));
        assert!(!nyse_open(&cal, at(21, 0)));
        // A Saturday and Christmas Day.
        assert!(!nyse_open(
            &cal,
            Utc.with_ymd_and_hms(2026, 12, 5, 16, 0, 0).unwrap()
        ));
        assert!(!nyse_open(
            &cal,
            Utc.with_ymd_and_hms(2026, 12, 25, 16, 0, 0).unwrap()
        ));
    }

    #[test]
    fn a_ping_goes_through_the_tests_server_with_the_url_s_path() {
        let hb = Heartbeat::default();
        assert_eq!(
            hb.route("https://hc-ping.com/abc", false),
            "https://hc-ping.com/abc"
        );
        let hb = hb.through("http://127.0.0.1:18780/");
        assert_eq!(
            hb.route("https://hc-ping.com/abc", true),
            "http://127.0.0.1:18780/abc/fail"
        );
    }
}
