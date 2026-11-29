//! Serves the built dashboard and the API to a real browser, for the Playwright tests in `ui/e2e` (Doc 13; Stage 5,
//! B41). Not the service: the backend is the in-memory one, with one user, `tester`, whose password and PIN the test
//! run generates, one account in each environment with Doc 7, 7.2's default limits, and a health board this program
//! reports into.
//!
//! - 127.0.0.1:18740: the dashboard (`ui/dist`) and the API behind the Host allowlist, as tradingd serves them.
//! - 127.0.0.1:18741: the same API without the Host allowlist, to show what the allowlist stops.
//! - 127.0.0.1:18750: some other web page on this PC; every path returns the same small page.
//! - 127.0.0.1:18760: `GET /log` lists what 18740 and 18741 received and answered. A browser hides the answer to a
//!   refused cross-origin request from the page, so the tests read it here.
//!
//! The ports are tradingd's 8740 plus 10000, so the tests run beside an installed service. The password and PIN come
//! from TRADING_E2E_PASSWORD and TRADING_E2E_PIN; TRADING_E2E_UI names another dashboard folder.
use api::backend::{MemoryBackend, StoredSet};
use api::types::{Account, Env};
use api::{Api, Config, Monitor};
use axum::extract::{Request, State};
use axum::middleware::{self, Next};
use axum::response::{Html, Response};
use axum::routing::get;
use axum::{Json, Router};
use ops::health::{Check, Status};
use ops::secrets::Secret;
use rust_decimal::Decimal;
use serde::Serialize;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use uuid::Uuid;

const GUARDED: u16 = 18740;
const UNGUARDED: u16 = 18741;
const OTHER: u16 = 18750;
const CONTROL: u16 = 18760;

const OTHER_PAGE: &str =
    "<!doctype html><meta charset=\"utf-8\"><title>Another page</title><p>another page</p>";

/// One request as the service saw it, and the status it answered with.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Seen {
    port: u16,
    method: String,
    uri: String,
    host: String,
    origin: Option<String>,
    sec_fetch_site: Option<String>,
    session_cookie: bool,
    status: u16,
}
type Log = Arc<Mutex<Vec<Seen>>>;

async fn record(State((log, port)): State<(Log, u16)>, req: Request, next: Next) -> Response {
    // In its own block: the body isn't Sync, so a borrow of the request can't be held across the await.
    let mut seen = {
        let header = |name: &str| {
            req.headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        };
        Seen {
            port,
            method: req.method().to_string(),
            uri: req.uri().to_string(),
            host: header("host").unwrap_or_default(),
            origin: header("origin"),
            sec_fetch_site: header("sec-fetch-site"),
            session_cookie: header("cookie").is_some_and(|c| {
                c.split(';').any(|p| {
                    p.trim_start()
                        .starts_with(&format!("{}=", api::auth::COOKIE))
                })
            }),
            status: 0,
        }
    };
    let response = next.run(req).await;
    seen.status = response.status().as_u16();
    log.lock().unwrap().push(seen);
    response
}

fn account(n: u128, env: Env) -> Account {
    Account {
        account_id: Uuid::from_u128(n),
        env,
        name: format!("{} test account", env.as_path()),
        base_currency: "CAD".into(),
        broker_account_code: match env {
            Env::Virtual => None,
            Env::Paper => Some("DU1234567".into()),
            Env::Live => Some("U7654321".into()),
        },
        starting_capital: (env == Env::Virtual).then(|| Decimal::new(2_500_000, 2)),
        status: "ACTIVE".into(),
        created_utc: "2026-11-27T14:30:00Z".parse().unwrap(),
    }
}

fn secret(name: &str) -> Secret {
    Secret::new(std::env::var(name).unwrap_or_else(|_| {
        panic!("set {name}; ui/playwright.config.ts generates it for each run")
    }))
}

/// What tradingd's own loops would report: the database and Virtual's account and reconciliation are fine, Paper's
/// Gateway is down, and nothing reports market data, the clock or the disk yet.
async fn report(monitor: Monitor) {
    let mut tick = tokio::time::interval(Duration::from_secs(5));
    loop {
        tick.tick().await;
        monitor.report(Check::Database, Status::Healthy);
        monitor.report(Check::Account(ops::health::Env::Virtual), Status::Healthy);
        monitor.report(
            Check::Reconciled(ops::health::Env::Virtual),
            Status::Healthy,
        );
        monitor.report(
            Check::Gateway(ops::health::Env::Paper),
            Status::Down("no IB Gateway in the browser tests".into()),
        );
    }
}

async fn serve(port: u16, router: Router) {
    let addr = format!("127.0.0.1:{port}");
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .unwrap_or_else(|e| panic!("bind {addr}: {e}"));
    axum::serve(listener, router).await.unwrap();
}

#[tokio::main]
async fn main() {
    let ui = std::env::var_os("TRADING_E2E_UI").map_or_else(
        || PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../ui/dist")),
        PathBuf::from,
    );
    assert!(
        ui.join("index.html").is_file(),
        "no dashboard at {}: run npm run build in ui first",
        ui.display()
    );
    let password = ops::passwords::hash(&secret("TRADING_E2E_PASSWORD")).unwrap();
    let pin = ops::passwords::hash(&secret("TRADING_E2E_PIN")).unwrap();
    let backend = MemoryBackend::with_user("tester", &password, &pin);
    {
        let mut m = backend.0.lock().unwrap();
        for (n, env) in [(1, Env::Virtual), (2, Env::Paper), (3, Env::Live)] {
            let a = account(n, env);
            // Doc 7, 7.2's defaults, in effect since the account was opened.
            let limits = match env {
                Env::Virtual => risk::Limits::virtual_defaults(Decimal::from(25_000)),
                Env::Paper | Env::Live => risk::Limits::broker_defaults(Decimal::from(100_000)),
            };
            m.limit_sets.push(StoredSet {
                seq: i64::try_from(n).unwrap(),
                limit_set_id: Uuid::from_u128(0x100 + n),
                account_id: a.account_id,
                env,
                limits,
                effective_from_utc: a.created_utc,
                created_utc: a.created_utc,
                created_by: "setup".into(),
                reason: None,
            });
            m.accounts.insert(a.account_id, a);
        }
    }
    let config = |port: u16| Config {
        allowed_hosts: vec![format!("127.0.0.1:{port}"), format!("localhost:{port}")],
        ui_dir: Some(ui.clone()),
    };
    let monitor = Monitor::new(concat!("e2e ", env!("CARGO_PKG_VERSION")));
    tokio::spawn(report(monitor.clone()));
    let log: Log = Arc::default();
    // The two APIs keep their own sessions and sign-in counts, so one test's wrong passwords don't slow another's.
    let guarded = Api::new(backend.clone(), config(GUARDED)).with_monitor(monitor.clone());
    let unguarded = Api::new(backend, config(UNGUARDED)).with_monitor(monitor);
    let guarded = api::router(guarded, true).layer(middleware::from_fn_with_state(
        (log.clone(), GUARDED),
        record,
    ));
    let unguarded = api::router(unguarded, false).layer(middleware::from_fn_with_state(
        (log.clone(), UNGUARDED),
        record,
    ));
    let other = Router::new().fallback(|| async { Html(OTHER_PAGE) });
    let control = Router::new().route(
        "/log",
        get(move || async move { Json(log.lock().unwrap().clone()) }),
    );
    println!(
        "serving {} on 127.0.0.1:{GUARDED} (guarded), :{UNGUARDED} (no Host allowlist), :{OTHER} (another page), :{CONTROL} (log)",
        ui.display()
    );
    tokio::join!(
        serve(GUARDED, guarded),
        serve(UNGUARDED, unguarded),
        serve(OTHER, other),
        serve(CONTROL, control)
    );
}
