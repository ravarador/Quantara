//! The heartbeat (Stage 5, B43 part 3; NOT-2; Doc 10, 10.9) against a stand-in for healthchecks.io: a ping every
//! interval once the URL is stored, `/fail` with what suspends entries once they have been suspended long enough in
//! market hours, the dashboard's warning when healthchecks.io doesn't take the pings, and the URL in no answer.
//!
//! The service's times are cut down here: a ping every 300 ms instead of a minute, `/fail` after 1 s instead of 5
//! minutes.
mod common;

use api::Api;
use api::backend::MemoryBackend;
use api::heartbeat::{self, Heartbeat};
use axum::Router;
use axum::http::StatusCode;
use common::healthchecks::*;
use common::*;
use ops::health::{Check, Env, Status};
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::time::Instant;

const EVERY: Duration = Duration::from_millis(300);
const FAIL_AFTER: Duration = Duration::from_secs(1);
/// The stored URL's path, which every ping keeps.
const PATH: &str = "/5f1c7c2e-tests-only";
const FAIL: &str = "/5f1c7c2e-tests-only/fail";
/// The part of the URL that makes it a secret.
const UUID: &str = "5f1c7c2e";

struct Running {
    st: Api<MemoryBackend>,
    app: Router,
    cookie: String,
    fake: FakeHealthchecks,
    open: Arc<AtomicBool>,
    task: tokio::task::JoinHandle<()>,
    _dir: tempfile::TempDir,
}

/// The heartbeat for `envs` running against the fake, with the market open until a test closes it.
async fn running(envs: Vec<Env>) -> Running {
    running_every(envs, EVERY).await
}

async fn running_every(envs: Vec<Env>, every: Duration) -> Running {
    let fake = FakeHealthchecks::start().await;
    let open = Arc::new(AtomicBool::new(true));
    let o = open.clone();
    let (st, _b, dir) = with_vault();
    let st = st.with_heartbeat(
        Heartbeat::new(envs)
            .through(&fake.base)
            .timing(every, FAIL_AFTER, Duration::from_millis(50))
            .market_hours(move |_| o.load(Ordering::SeqCst)),
    );
    let app = app(&st);
    let cookie = signed_in(&app).await;
    let task = tokio::spawn(heartbeat::run(st.clone()));
    Running {
        st,
        app,
        cookie,
        fake,
        open,
        task,
        _dir: dir,
    }
}

impl Running {
    async fn store_url(&self) {
        let body = json!({ "value": URL, "pin": PIN }).to_string();
        let a = send(
            &self.app,
            browser(
                "PUT",
                "/api/v1/secrets/healthchecks_ping_url",
                Some(&self.cookie),
                &body,
            ),
        )
        .await;
        assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    }

    async fn status(&self) -> serde_json::Value {
        let a = send(
            &self.app,
            browser("GET", "/api/v1/status", Some(&self.cookie), ""),
        )
        .await;
        assert_eq!(a.status, StatusCode::OK, "{}", a.text);
        assert!(
            !a.text.contains(UUID),
            "the status shows the URL: {}",
            a.text
        );
        a.json
    }

    /// The status's heartbeat once it is as `ready` says. The service writes down what a ping did after
    /// healthchecks.io answers it, so a status read the moment the stand-in took the ping can still be the one
    /// before: this reads until it shows, and gives the last one read if it never does, for the assertion to tell.
    async fn heartbeat_when(
        &self,
        ready: impl Fn(&serde_json::Value) -> bool,
    ) -> serde_json::Value {
        let until = Instant::now() + Duration::from_secs(2);
        loop {
            let hb = self.status().await["heartbeat"].clone();
            if ready(&hb) || Instant::now() >= until {
                return hb;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// The heartbeat's warnings: storing the URL raises the security alert too.
    fn warnings(&self) -> Vec<notify::Alert> {
        self.st
            .alerts
            .active()
            .into_iter()
            .filter(|a| a.key == heartbeat::ALERT_KEY)
            .collect()
    }
}

#[tokio::test]
async fn storing_the_url_pings_at_once_then_every_interval_and_removing_it_stops_the_pings() {
    // A long interval here, so a ping at once can't be the interval's.
    let every = Duration::from_secs(2);
    let r = running_every(vec![Env::Virtual], every).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(r.fake.pings().is_empty(), "no URL, no ping");
    let hb = &r.status().await["heartbeat"];
    assert_eq!(hb["configured"], false);
    assert!(hb["lastPingUtc"].is_null());

    r.store_url().await;
    let stored = Instant::now();
    let first = r.fake.wait_ping(0, 3, |_| true).await;
    assert!(
        first.at.duration_since(stored) < Duration::from_millis(500),
        "storing the URL pings at once, not at the next interval: {:?}",
        first.at.duration_since(stored)
    );
    assert_eq!(first.path, PATH);
    assert_eq!(
        first.body,
        format!("api {} is running", env!("CARGO_PKG_VERSION"))
    );
    let hb = &r.heartbeat_when(|hb| hb["lastPingUtc"].is_string()).await;
    assert_eq!(hb["configured"], true);
    assert_eq!(hb["answered"], true);
    assert_eq!(hb["failing"], false);
    assert!(hb["lastPingUtc"].is_string());
    assert!(hb["problem"].is_null());

    let second = r.fake.wait_ping(1, 4, |_| true).await;
    let gap = second.at.duration_since(first.at);
    assert!(
        gap >= every - Duration::from_millis(60) && gap < every + Duration::from_millis(500),
        "a ping every interval: {gap:?}"
    );
    assert_eq!(second.path, PATH);

    let gone = send(
        &r.app,
        browser(
            "DELETE",
            "/api/v1/secrets/healthchecks_ping_url",
            Some(&r.cookie),
            &format!(r#"{{"pin":"{PIN}"}}"#),
        ),
    )
    .await;
    assert_eq!(gone.status, StatusCode::OK, "{}", gone.text);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        r.status().await["heartbeat"]["configured"],
        false,
        "removing the URL shows at once"
    );
    let n = r.fake.pings().len();
    tokio::time::sleep(every + Duration::from_millis(300)).await;
    assert_eq!(r.fake.pings().len(), n, "no URL, no more pings");
}

#[tokio::test]
async fn a_stopped_service_stops_pinging_so_healthchecks_io_emails() {
    let r = running(vec![Env::Virtual]).await;
    r.store_url().await;
    r.fake.wait_ping(1, 3, |_| true).await;
    r.task.abort();
    tokio::time::sleep(EVERY / 2).await;
    let n = r.fake.pings().len();
    tokio::time::sleep(EVERY * 3).await;
    assert_eq!(
        r.fake.pings().len(),
        n,
        "silence is what healthchecks.io notices"
    );
}

#[tokio::test]
async fn entries_suspended_long_enough_in_market_hours_ping_fail_with_what_suspends_them() {
    let r = running(vec![Env::Virtual]).await;
    r.store_url().await;
    r.fake.wait_ping(0, 2, |_| true).await;

    let down = Instant::now();
    r.st.monitor
        .report(Check::Database, Status::Down("login failed".into()));
    let fail = r.fake.wait_ping(0, 4, |p| p.path == FAIL).await;
    assert!(
        fail.at.duration_since(down) >= FAIL_AFTER,
        "not before the fail time: {:?}",
        fail.at.duration_since(down)
    );
    assert!(fail.at.duration_since(down) < FAIL_AFTER + EVERY * 2);
    assert_eq!(
        fail.body,
        "Virtual: entries suspended for 0 min: Database is down: login failed"
    );
    assert!(
        r.fake
            .pings()
            .iter()
            .filter(|p| p.at < down + FAIL_AFTER)
            .all(|p| p.path == PATH),
        "before the fail time the pings are plain: {:?}",
        r.fake.pings()
    );
    let hb = &r.heartbeat_when(|hb| hb["failing"] == true).await;
    assert_eq!(hb["failing"], true);
    assert_eq!(
        hb["why"],
        json!(["Virtual: entries suspended for 0 min: Database is down: login failed"])
    );

    // Out of market hours, a ping is plain even while entries stay suspended; back in them, /fail comes at once.
    r.open.store(false, Ordering::SeqCst);
    let n = r.fake.pings().len();
    let closed = r.fake.wait_ping(n, 2, |_| true).await;
    assert_eq!(closed.path, PATH);
    assert_eq!(
        r.heartbeat_when(|hb| hb["failing"] == false).await["failing"],
        false
    );
    r.open.store(true, Ordering::SeqCst);
    let n = r.fake.pings().len();
    assert_eq!(r.fake.wait_ping(n, 2, |_| true).await.path, FAIL);

    // Healthy again: plain pings.
    r.st.monitor.report(Check::Database, Status::Healthy);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let n = r.fake.pings().len();
    let back = r.fake.wait_ping(n, 2, |_| true).await;
    assert_eq!(back.path, PATH);
    assert!(back.body.ends_with(" is running"), "{}", back.body);
    let hb = &r.heartbeat_when(|hb| hb["failing"] == false).await;
    assert_eq!(hb["failing"], false);
    assert_eq!(hb["why"], json!([]));
}

#[tokio::test]
async fn a_halt_a_check_nobody_reports_or_an_environment_not_in_use_never_pings_fail() {
    let r = running(vec![Env::Virtual]).await;
    r.store_url().await;
    // Nothing reports yet (every check is missing), and you halted everything.
    let a = send(
        &r.app,
        browser(
            "POST",
            "/api/v1/halts",
            Some(&r.cookie),
            &json!({ "scope": "all" }).to_string(),
        ),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    // Paper's Gateway is down, but only Virtual is in use.
    r.st.monitor.report(
        Check::Gateway(Env::Paper),
        Status::Down("not running".into()),
    );
    tokio::time::sleep(FAIL_AFTER + EVERY * 2).await;
    let pings = r.fake.pings();
    assert!(pings.len() >= 4, "{pings:?}");
    assert!(pings.iter().all(|p| p.path == PATH), "{pings:?}");

    // With Paper in use, its Gateway suspends its entries, and its account codes are masked.
    let r = running(vec![Env::Virtual, Env::Paper]).await;
    r.store_url().await;
    r.st.monitor.report(
        Check::Gateway(Env::Paper),
        Status::Down("DU1234567 isn't logged in".into()),
    );
    let fail = r.fake.wait_ping(0, 4, |p| p.path == FAIL).await;
    assert_eq!(
        fail.body,
        "Paper: entries suspended for 0 min: Gateway (Paper) is down: DU****567 isn't logged in"
    );
}

#[tokio::test]
async fn a_check_healthchecks_io_doesnt_know_warns_the_dashboard_at_once_and_other_misses_after_three()
 {
    let r = running(vec![Env::Virtual]).await;
    r.fake.answer(404);
    r.store_url().await;
    r.fake.wait_ping(0, 2, |_| true).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let a = r.warnings();
    assert_eq!(a.len(), 1, "{:?}", r.st.alerts.active());
    assert_eq!(
        a[0].message,
        "healthchecks.io isn't taking the heartbeat, so a stopped service may email you late or not at all: \
         healthchecks.io doesn't know this check (404): the check was deleted, or the URL was copied wrong"
    );
    assert!(!a[0].message.contains(UUID));
    assert_eq!(
        ops::alerts::rule_for(heartbeat::ALERT_KEY).telegram_after_ms,
        None,
        "the dashboard's warning, never Telegram's"
    );
    let hb = &r
        .heartbeat_when(|hb| hb["answered"] == false && hb["problem"].is_string())
        .await;
    assert_eq!(hb["configured"], true);
    assert_eq!(hb["answered"], false);
    assert!(hb["problem"].as_str().unwrap().contains("(404)"), "{hb}");

    // Counted again: the warning goes.
    r.fake.answer(200);
    let n = r.fake.pings().len();
    r.fake.wait_ping(n, 2, |_| true).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(r.warnings().is_empty(), "{:?}", r.warnings());
    assert_eq!(r.status().await["heartbeat"]["answered"], true);

    // Any other refusal warns only after 3 misses in a row.
    r.fake.answer(500);
    let n = r.fake.pings().len();
    r.fake.wait_ping(n + 1, 2, |_| true).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(r.warnings().is_empty(), "two misses: {:?}", r.warnings());
    assert_eq!(r.status().await["heartbeat"]["answered"], false);
    r.fake.wait_ping(n + 2, 2, |_| true).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let a = r.warnings();
    assert_eq!(a.len(), 1, "three misses");
    assert!(
        a[0].message
            .ends_with("healthchecks.io refused the ping (500)"),
        "{}",
        a[0].message
    );
    r.fake.answer(200);
    let n = r.fake.pings().len();
    r.fake.wait_ping(n, 2, |_| true).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(r.warnings().is_empty());
}
