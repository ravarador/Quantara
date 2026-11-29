//! The bot token in no answer, no alert, no audit row, no message and no log line (Doc 10, 10.3 and 10.9), with the
//! service's Telegram loop running against the fake Bot API through connecting, a halt, a refusal and a conflict.
//!
//! Alone in its binary: the log capture is the test thread's own subscriber, and tracing caches per call site
//! whether anyone listens, which other tests on other threads would race.
mod common;

use api::telegram::{CONFLICT_KEY, REFUSED_KEY};
use common::service::*;
use common::*;
use std::sync::{Arc, Mutex};

fn active_keys(st: &api::Api<api::backend::MemoryBackend>) -> Vec<String> {
    st.alerts.active().into_iter().map(|a| a.key).collect()
}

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
async fn the_token_is_in_no_answer_no_alert_no_audit_row_and_no_log_line() {
    let logs = Logs::default();
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .json()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(logs.clone())
            .finish(),
    );
    let s = service(true, false).await;
    let cookie = signed_in(&s.app).await;
    let mut answers = vec![ready(&s, &cookie).await.to_string()];
    let a = send(
        &s.app,
        browser(
            "POST",
            "/api/v1/telegram/connect",
            Some(&cookie),
            &pin(Some(PIN)),
        ),
    )
    .await;
    answers.push(a.text.clone());
    let code = a.json["pairing"]["code"].as_str().unwrap().to_string();
    s.tg.says(ME, "trader", &format!("/start {code}"));
    s.tg.wait_sent(ME, "Connected.", 5).await;
    s.tg.says(ME, "trader", "/halt");
    s.tg.wait_sent(ME, "Halted every environment", 5).await;
    answers.push(
        send(
            &s.app,
            browser("POST", "/api/v1/telegram/test", Some(&cookie), ""),
        )
        .await
        .text,
    );
    // Every kind of trouble the loop logs and shows.
    s.tg.refuse_token(true);
    s.st.telegram.token_changed();
    eventually(5, "refused", || {
        active_keys(&s.st).contains(&REFUSED_KEY.to_string())
    })
    .await;
    answers.push(
        send(
            &s.app,
            browser("GET", "/api/v1/telegram", Some(&cookie), ""),
        )
        .await
        .text,
    );
    answers.push(
        send(
            &s.app,
            browser("POST", "/api/v1/telegram/test", Some(&cookie), ""),
        )
        .await
        .text,
    );
    s.tg.refuse_token(false);
    s.tg.conflict(true);
    s.st.telegram.token_changed();
    eventually(10, "conflict", || {
        active_keys(&s.st).contains(&CONFLICT_KEY.to_string())
    })
    .await;
    answers.push(
        send(&s.app, browser("GET", "/api/v1/halts", Some(&cookie), ""))
            .await
            .text,
    );
    answers.push(
        send(&s.app, browser("GET", "/api/v1/alerts", Some(&cookie), ""))
            .await
            .text,
    );

    let secret = "AAH-d1zZ9x";
    for a in &answers {
        assert!(!a.contains(secret), "{a}");
    }
    for a in s.st.alerts.recent() {
        assert!(!a.message.contains(secret), "{}", a.message);
    }
    for r in &s.b.0.lock().unwrap().chain {
        let d = r.event.details_json.clone().unwrap_or_default();
        assert!(!d.contains(secret), "{d}");
    }
    for (_, t) in s.tg.sent() {
        assert!(!t.contains(secret), "{t}");
    }
    let logged = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    // The capture works: the connect, the halt and the refusal are there.
    for e in [
        "TELEGRAM_CONNECTED",
        "HALT",
        "TELEGRAM_RETRY",
        "TELEGRAM_CONFLICT",
    ] {
        assert!(logged.contains(e), "{e} not logged");
    }
    assert!(!logged.contains(secret), "the token was logged");
    assert!(!logged.contains(TOKEN));
    s.tg.conflict(false);
}
