//! A stand-in for healthchecks.io's ping endpoint on 127.0.0.1, for the tests and the browser tests' server. It
//! keeps every ping (its path, so `/fail` shows, its body and when it came) and answers what the test asks: `200`
//! by default, or `404` as for a deleted check.
#![allow(dead_code)]

use axum::extract::State;
use axum::http::{StatusCode, Uri};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;

#[derive(Clone, Debug)]
pub struct Ping {
    pub path: String,
    pub body: String,
    pub at: Instant,
}

#[derive(Clone)]
pub struct FakeHealthchecks {
    pub base: String,
    pings: Arc<Mutex<Vec<Ping>>>,
    answer: Arc<Mutex<u16>>,
}

async fn ping(
    State(f): State<FakeHealthchecks>,
    uri: Uri,
    body: String,
) -> (StatusCode, &'static str) {
    f.pings.lock().unwrap().push(Ping {
        path: uri.path().to_string(),
        body,
        at: Instant::now(),
    });
    let code = *f.answer.lock().unwrap();
    (
        StatusCode::from_u16(code).unwrap(),
        if code == 200 { "OK" } else { "not found" },
    )
}

impl FakeHealthchecks {
    pub async fn start() -> FakeHealthchecks {
        FakeHealthchecks::start_on(0).await
    }

    pub async fn start_on(port: u16) -> FakeHealthchecks {
        let fake = FakeHealthchecks {
            base: String::new(),
            pings: Arc::default(),
            answer: Arc::new(Mutex::new(200)),
        };
        let app = axum::Router::new().fallback(ping).with_state(fake.clone());
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
            .await
            .expect("a port for the fake healthchecks.io");
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        FakeHealthchecks {
            base: format!("http://{addr}"),
            ..fake
        }
    }

    /// Every ping from now on gets `code`.
    pub fn answer(&self, code: u16) {
        *self.answer.lock().unwrap() = code;
    }

    pub fn pings(&self) -> Vec<Ping> {
        self.pings.lock().unwrap().clone()
    }

    /// Waits up to `secs` for a ping after the first `after` that `f` accepts.
    pub async fn wait_ping(&self, after: usize, secs: u64, f: impl Fn(&Ping) -> bool) -> Ping {
        let end = Instant::now() + Duration::from_secs(secs);
        loop {
            if let Some(p) = self.pings().into_iter().skip(after).find(|p| f(p)) {
                return p;
            }
            assert!(
                Instant::now() < end,
                "no such ping in {secs} s: {:?}",
                self.pings()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}
