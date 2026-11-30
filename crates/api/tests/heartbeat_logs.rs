//! The ping URL in no answer, no alert, no audit row and no log line (Doc 10, 10.3 and 10.9), with the heartbeat
//! running against the stand-in for healthchecks.io through a ping, a `/fail`, a check it doesn't know, a refusal and
//! no answer at all.
//!
//! Alone in its binary: the log capture is the test thread's own subscriber, and tracing caches per call site
//! whether anyone listens, which other tests on other threads would race.
mod common;

use api::heartbeat::{self, Heartbeat};
use axum::http::StatusCode;
use common::healthchecks::*;
use common::*;
use ops::health::{Check, Env, Status};
use serde_json::json;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Every log line, as JSON, while the guard lives: the test's own thread runs the service's tasks.
#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Logs {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Logs {
    type Writer = Logs;
    fn make_writer(&'a self) -> Logs {
        self.clone()
    }
}

#[tokio::test]
async fn the_ping_url_is_in_no_answer_no_alert_no_audit_row_and_no_log_line() {
    let logs = Logs::default();
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .json()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(logs.clone())
            .finish(),
    );
    let every = Duration::from_millis(200);
    let fake = FakeHealthchecks::start().await;
    // A port nothing listens on, for pings that get no answer at all.
    let closed = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", l.local_addr().unwrap())
    };
    let mut answers = Vec::new();
    let mut alerts = Vec::new();
    let mut audit = Vec::new();
    for origin in [fake.base.clone(), closed] {
        let (st, b, _dir) = with_vault();
        let st = st.with_heartbeat(
            Heartbeat::new(vec![Env::Virtual])
                .through(&origin)
                .timing(every, Duration::from_millis(500), Duration::from_millis(50))
                .market_hours(|_| true),
        );
        let app = app(&st);
        let cookie = signed_in(&app).await;
        let task = tokio::spawn(heartbeat::run(st.clone()));
        let body = json!({ "value": URL, "pin": PIN }).to_string();
        let a = send(
            &app,
            browser(
                "PUT",
                "/api/v1/secrets/healthchecks_ping_url",
                Some(&cookie),
                &body,
            ),
        )
        .await;
        assert_eq!(a.status, StatusCode::OK, "{}", a.text);
        answers.push(a.text);
        if origin == fake.base {
            fake.wait_ping(0, 3, |_| true).await;
            st.monitor
                .report(Check::Database, Status::Down("login failed".into()));
            fake.wait_ping(0, 3, |p| p.path.ends_with("/fail")).await;
            fake.answer(404);
            let n = fake.pings().len();
            fake.wait_ping(n, 3, |_| true).await;
            fake.answer(500);
            let n = fake.pings().len();
            fake.wait_ping(n + 2, 3, |_| true).await;
        }
        // The misses show on the dashboard: after 3 refused connections here, which Windows takes about 2 s each to
        // refuse, so this waits for the warning rather than for a fixed time.
        let warned = || {
            st.alerts
                .active()
                .iter()
                .any(|a| a.key == heartbeat::ALERT_KEY)
        };
        let end = tokio::time::Instant::now() + Duration::from_secs(30);
        while !warned() {
            assert!(
                tokio::time::Instant::now() < end,
                "the misses never showed on the dashboard"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        for path in ["/api/v1/status", "/api/v1/alerts", "/api/v1/secrets"] {
            answers.push(
                send(&app, browser("GET", path, Some(&cookie), ""))
                    .await
                    .text,
            );
        }
        alerts.extend(st.alerts.recent().into_iter().map(|a| a.message));
        audit.extend(
            b.0.lock()
                .unwrap()
                .chain
                .iter()
                .map(|r| r.event.details_json.clone().unwrap_or_default()),
        );
        task.abort();
    }

    let secret = "5f1c7c2e";
    for a in answers.iter().chain(&alerts).chain(&audit) {
        assert!(!a.contains(secret), "{a}");
    }
    assert!(
        alerts.iter().any(|a| a.contains("(404)"))
            && alerts.iter().any(|a| a.contains("(500)"))
            && alerts.iter().any(|a| a.contains("couldn't connect")),
        "every kind of miss was seen: {alerts:?}"
    );
    let logged = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    // The capture works: the /fail and the misses are there.
    for e in ["HEARTBEAT_FAIL", "HEARTBEAT_MISSED", "couldn't connect"] {
        assert!(logged.contains(e), "{e} not logged");
    }
    assert!(!logged.contains(secret), "the ping URL was logged");
}
