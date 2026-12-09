//! The router and its security pipeline (Doc 4, 4.2), in the order every request meets it: the Host allowlist, the
//! CSRF layer, the body limit, then under `/api` the rate limit and `Cache-Control: no-store`, and in each handler
//! the session and, where Doc 4, 4.3 asks, the PIN. Everything that isn't `/api` is the dashboard's files.

use crate::alerts::{self, Vault};
use crate::arming;
use crate::auth::{RateLimit, Sessions, SignInLimit};
use crate::backend::Backend;
use crate::backtests;
use crate::calibration;
use crate::cash_plan;
use crate::halts;
use crate::holds;
use crate::problem::ApiError;
use crate::promotions;
use crate::recon;
use crate::routes;
use crate::scanner;
use crate::simulator;
use crate::status::Monitor;
use crate::stocks;
use crate::telegram;
use crate::ws::Hub;
use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, delete, get, post, put};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tower_http::services::{ServeDir, ServeFile};

/// The largest request body (Doc 4, 4.2).
pub const BODY_LIMIT: usize = 64 * 1024;
/// How often the service looks for a `tradingctl user reset` that it must end the sessions for.
pub const RESET_POLL: Duration = Duration::from_secs(2);

/// From tradingd.toml's `[server]`, and where the dashboard's files are.
#[derive(Debug, Clone)]
pub struct Config {
    /// The Host headers accepted, such as `127.0.0.1:8740` (Doc 11, 11.7's `allowed_hosts`).
    pub allowed_hosts: Vec<String>,
    /// The built dashboard, the `ui` folder next to tradingd.exe; `None` serves no files.
    pub ui_dir: Option<PathBuf>,
}

impl Config {
    /// The Origins a WebSocket upgrade may come from: each allowed host over plain HTTP.
    pub fn allowed_origins(&self) -> Vec<String> {
        self.allowed_hosts
            .iter()
            .map(|h| format!("http://{h}"))
            .collect()
    }
}

/// Shared by every request. Cloning it is cheap.
pub struct Api<B> {
    pub backend: Arc<B>,
    pub sessions: Arc<Sessions>,
    pub hub: Hub,
    pub config: Arc<Config>,
    /// The health board the service reports into (Doc 10, 10.5).
    pub monitor: Monitor,
    /// The service's alerts (NOT-1), in memory: the list still answers while the database is down.
    pub alerts: notify::Center,
    /// The changes to the alerts, until [`alerts::run`] takes them.
    alert_changes: Arc<Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<notify::Change>>>>,
    /// The secrets file (Doc 10, 10.3); none in a service without one, which then can't store any.
    pub vault: Option<Arc<dyn Vault>>,
    /// The halts in force (RISK-4), applied the moment they arrive.
    pub halts: crate::halts::Halts,
    /// Live's arming (ENV-5): disarmed at every start, armed with the PIN and `ARM LIVE` until 5:00 PM.
    pub arming: crate::arming::LiveArming,
    /// Each environment's link to its trading day: the reconciliation screens' and the hold panel's.
    pub desks: crate::recon::Desks,
    /// Telegram: the chat, a connection waiting for its code, and what to send (Doc 10, 10.9).
    pub telegram: crate::telegram::Telegram,
    /// The heartbeat to healthchecks.io (NOT-2) and what it last did.
    pub heartbeat: crate::heartbeat::Heartbeat,
    /// The backup copy's status file, once tradingd.toml names it (Doc 11, 11.10).
    pub backups: crate::backups::Backups,
    pub(crate) sign_ins: Arc<Mutex<SignInLimit>>,
    pub(crate) rate: Arc<RateLimit>,
    /// Held while a backtest runs: one at a time (Stage 5, B65).
    pub(crate) backtest: Arc<tokio::sync::Mutex<()>>,
}

impl<B> Clone for Api<B> {
    fn clone(&self) -> Self {
        Api {
            backend: self.backend.clone(),
            sessions: self.sessions.clone(),
            hub: self.hub.clone(),
            config: self.config.clone(),
            monitor: self.monitor.clone(),
            alerts: self.alerts.clone(),
            alert_changes: self.alert_changes.clone(),
            vault: self.vault.clone(),
            halts: self.halts.clone(),
            arming: self.arming.clone(),
            desks: self.desks.clone(),
            telegram: self.telegram.clone(),
            heartbeat: self.heartbeat.clone(),
            backups: self.backups.clone(),
            sign_ins: self.sign_ins.clone(),
            rate: self.rate.clone(),
            backtest: self.backtest.clone(),
        }
    }
}

impl<B: Backend> Api<B> {
    pub fn new(backend: B, config: Config) -> Api<B> {
        let (alerts, changes) = notify::Center::new();
        Api {
            backend: Arc::new(backend),
            sessions: Arc::new(Sessions::default()),
            hub: Hub::default(),
            config: Arc::new(config),
            monitor: Monitor::new(concat!("api ", env!("CARGO_PKG_VERSION"))),
            alerts,
            alert_changes: Arc::new(Mutex::new(Some(changes))),
            vault: None,
            halts: crate::halts::Halts::new(),
            arming: crate::arming::LiveArming::new(),
            desks: crate::recon::Desks::default(),
            telegram: crate::telegram::Telegram::new(),
            heartbeat: crate::heartbeat::Heartbeat::default(),
            backups: crate::backups::Backups::default(),
            sign_ins: Arc::new(Mutex::new(SignInLimit::default())),
            rate: Arc::new(RateLimit::default()),
            backtest: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    /// The service's own health board, so what it reports shows on the health page.
    pub fn with_monitor(mut self, monitor: Monitor) -> Api<B> {
        self.monitor = monitor;
        self
    }

    /// Live's arming on another clock: the tests' own, to reach 5:00 PM without waiting for it.
    pub fn with_arming(mut self, arming: crate::arming::LiveArming) -> Api<B> {
        self.arming = arming;
        self
    }

    /// The secrets file the Settings page stores into.
    pub fn with_vault(mut self, vault: Arc<dyn Vault>) -> Api<B> {
        self.vault = Some(vault);
        self
    }

    /// Telegram at another address than the real Bot API: the tests' own server.
    pub fn with_telegram(mut self, telegram: crate::telegram::Telegram) -> Api<B> {
        self.telegram = telegram;
        self
    }

    /// The heartbeat's settings: the environments in use, and in the tests their own server and times.
    pub fn with_heartbeat(mut self, heartbeat: crate::heartbeat::Heartbeat) -> Api<B> {
        self.heartbeat = heartbeat;
        self
    }

    /// The backup copy's status file to watch (Doc 11, 11.10).
    pub fn with_backups(mut self, backups: crate::backups::Backups) -> Api<B> {
        self.backups = backups;
        self
    }

    /// The changes to the alert list, for the one loop that saves and sends them; `None` once taken.
    pub fn take_alert_changes(
        &self,
    ) -> Option<tokio::sync::mpsc::UnboundedReceiver<notify::Change>> {
        self.alert_changes.lock().unwrap().take()
    }
}

/// Refuses any Host but the loopback names the service listens on. This, not the CSRF layer, stops DNS rebinding:
/// a rebound page is same-origin with itself, so its Origin and Sec-Fetch-Site look fine.
async fn host_allowlist(State(cfg): State<Arc<Config>>, req: Request, next: Next) -> Response {
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("");
    if cfg.allowed_hosts.iter().any(|h| h == host) {
        next.run(req).await
    } else {
        ApiError::HostRejected.into_response()
    }
}

/// Doc 4, 4.2's headers, on every response, refusals included.
async fn security_headers(req: Request, next: Next) -> Response {
    let mut r = next.run(req).await;
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'self'; frame-ancestors 'none'"),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    r
}

async fn no_store(req: Request, next: Next) -> Response {
    let mut r = next.run(req).await;
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

async fn rate_limit<B: Backend>(State(st): State<Api<B>>, req: Request, next: Next) -> Response {
    if st.rate.allow() {
        next.run(req).await
    } else {
        ApiError::RateLimited {
            retry_after_secs: 1,
        }
        .into_response()
    }
}

async fn no_such_route() -> ApiError {
    ApiError::NotFound("API route")
}

async fn no_dashboard() -> Response {
    (
        StatusCode::NOT_FOUND,
        "The dashboard isn't installed: its files go in the ui folder next to tradingd.exe.",
    )
        .into_response()
}

/// The API's routes under `/api`, before the pipeline is put round them.
fn api_routes<B: Backend>(st: &Api<B>) -> Router {
    Router::new()
        .route("/v1/health", get(routes::health))
        .route("/v1/auth/login", post(routes::login::<B>))
        .route("/v1/auth/logout", post(routes::logout::<B>))
        .route("/v1/auth/me", get(routes::me::<B>))
        .route("/v1/auth/password", post(routes::change_password::<B>))
        .route("/v1/auth/pin", post(routes::change_pin::<B>))
        .route("/v1/env/{env}/accounts", get(routes::accounts::<B>))
        .route(
            "/v1/env/{env}/accounts/{account_id}",
            get(routes::account::<B>),
        )
        .route("/v1/env/{env}/orders/{intent_id}", get(routes::order::<B>))
        .route(
            "/v1/env/{env}/limits",
            get(routes::limits::<B>).post(routes::change_limits::<B>),
        )
        .route("/v1/env/{env}/activity", get(routes::activity::<B>))
        .route("/v1/env/{env}/trades", get(routes::trades::<B>))
        .route("/v1/env/{env}/trades.csv", get(routes::trades_csv::<B>))
        .route("/v1/env/{env}/performance", get(routes::performance::<B>))
        .route("/v1/env/{env}/equity-curve", get(routes::equity_curve::<B>))
        .route(
            "/v1/instruments",
            get(stocks::search::<B>).post(stocks::add_stock::<B>),
        )
        .route(
            "/v1/watchlists",
            get(stocks::watchlists::<B>).post(stocks::create_watchlist::<B>),
        )
        .route("/v1/watchlists/{id}", put(stocks::rename_watchlist::<B>))
        .route(
            "/v1/watchlists/{id}/items",
            post(stocks::add_to_watchlist::<B>),
        )
        .route(
            "/v1/watchlists/{id}/items/{instrument_id}",
            delete(stocks::remove_from_watchlist::<B>),
        )
        .route(
            "/v1/env/{env}/universe",
            get(stocks::universe::<B>).post(stocks::approve::<B>),
        )
        .route(
            "/v1/env/{env}/universe/{entry_id}",
            put(stocks::set_permissions::<B>).delete(stocks::revoke::<B>),
        )
        .route("/v1/env/{env}/calibration", get(calibration::report::<B>))
        .route(
            "/v1/env/{env}/scanner/suggestions",
            get(scanner::suggestions::<B>),
        )
        .route(
            "/v1/env/{env}/scanner/suggestions/{id}/approve",
            post(scanner::approve::<B>),
        )
        .route(
            "/v1/env/{env}/scanner/suggestions/{id}/reject",
            post(scanner::reject::<B>),
        )
        .route(
            "/v1/env/{env}/scanner/picks-report",
            get(scanner::picks_report::<B>),
        )
        .route(
            "/v1/env/{env}/scanner/settings",
            get(scanner::settings::<B>).put(scanner::save_settings::<B>),
        )
        .route(
            "/v1/earnings",
            get(scanner::earnings::<B>).post(scanner::enter::<B>),
        )
        .route(
            "/v1/earnings/{instrument_id}/{date}",
            delete(scanner::withdraw::<B>),
        )
        .route(
            "/v1/corporate-actions",
            get(scanner::actions::<B>).post(scanner::record::<B>),
        )
        .route("/v1/market/{symbol}/bars", get(stocks::bars::<B>))
        .route("/v1/market/{symbol}/quote", get(stocks::quote::<B>))
        .route("/v1/status", get(routes::status::<B>))
        .route("/v1/audit", get(routes::audit::<B>))
        .route("/v1/audit/verify", post(routes::audit_verify::<B>))
        .route("/v1/alerts", get(alerts::list::<B>))
        .route("/v1/alerts/{id}/ack", post(alerts::acknowledge::<B>))
        .route("/v1/secrets", get(alerts::secrets::<B>))
        .route(
            "/v1/secrets/{name}",
            put(alerts::store_secret::<B>).delete(alerts::remove_secret::<B>),
        )
        .route("/v1/halts", get(halts::list::<B>).post(halts::create::<B>))
        .route("/v1/halts/resume", post(halts::resume::<B>))
        .route("/v1/promotions/check", get(promotions::check::<B>))
        .route("/v1/promotions", post(promotions::promote::<B>))
        .route("/v1/backtests", post(backtests::run::<B>))
        .route("/v1/backtests/strategies", get(backtests::choices))
        .route(
            "/v1/simulator",
            get(simulator::get::<B>).put(simulator::put::<B>),
        )
        .route(
            "/v1/env/{env}/cash-plan",
            get(cash_plan::get::<B>).put(cash_plan::put::<B>),
        )
        .route("/v1/env/{env}/reconciliation", get(recon::get::<B>))
        .route(
            "/v1/env/{env}/reconciliation/check",
            post(recon::check::<B>),
        )
        .route(
            "/v1/env/{env}/reconciliation/differences/{id}/resolve",
            post(recon::resolve::<B>),
        )
        .route(
            "/v1/env/{env}/reconciliation/holdings",
            post(recon::mark_holding::<B>),
        )
        .route(
            "/v1/env/{env}/reconciliation/cash",
            post(recon::take_cash::<B>),
        )
        .route(
            "/v1/env/{env}/reconciliation/order-block/clear",
            post(recon::clear_order_block::<B>),
        )
        .route(
            "/v1/env/{env}/reconciliation/resume",
            post(recon::resume::<B>),
        )
        .route("/v1/env/{env}/holds", get(holds::get::<B>))
        .route("/v1/env/{env}/holds/clear", post(holds::clear::<B>))
        .route("/v1/env/live/arming", get(arming::get::<B>))
        .route("/v1/env/live/arm", post(arming::arm::<B>))
        .route("/v1/env/live/disarm", post(arming::disarm_route::<B>))
        .route(
            "/v1/telegram",
            get(telegram::get::<B>).delete(telegram::disconnect::<B>),
        )
        .route("/v1/telegram/connect", post(telegram::connect::<B>))
        .route("/v1/telegram/test", post(telegram::test::<B>))
        .route("/v1/ws", get(routes::ws::<B>))
        .fallback(no_such_route)
        .layer(middleware::from_fn_with_state(st.clone(), rate_limit::<B>))
        .layer(middleware::from_fn(no_store))
        .with_state(st.clone())
}

/// The whole service: `/api` and the dashboard's files behind the pipeline. `with_host_check` is false only in the
/// test that shows what the Host allowlist stops.
pub fn router<B: Backend>(st: Api<B>, with_host_check: bool) -> Router {
    let files = match &st.config.ui_dir {
        Some(ui) => Router::new()
            .fallback_service(ServeDir::new(ui).fallback(ServeFile::new(ui.join("index.html")))),
        None => Router::new().fallback(no_dashboard),
    };
    // `nest` takes `/api` but not `/api/`, which would otherwise fall through to the page.
    let app = Router::new()
        .route("/api/", any(no_such_route))
        .nest("/api", api_routes(&st))
        .merge(files)
        .layer(tower_http::limit::RequestBodyLimitLayer::new(BODY_LIMIT))
        .layer(tower_http::csrf::CsrfLayer::new());
    let app = if with_host_check {
        app.layer(middleware::from_fn_with_state(
            st.config.clone(),
            host_allowlist,
        ))
    } else {
        app
    };
    app.layer(middleware::from_fn(security_headers))
}

/// Serves `app` on `listener` until `shutdown` resolves, then lets open requests finish.
pub async fn serve(
    listener: tokio::net::TcpListener,
    app: Router,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown)
        .await
}

/// Watches the audit rows that `tradingctl user reset` and `user set-pin` write (Doc 10, 10.2). After each new reset
/// every session ends; each raises the security alert. Rows from before the service started raise nothing. Runs
/// until the service stops; a database that doesn't answer is asked again at the next poll.
pub async fn watch_resets<B: Backend>(st: Api<B>, poll: Duration) {
    let mut seen_reset: Option<Option<i64>> = None;
    let mut seen_pin: Option<Option<i64>> = None;
    let mut tick = tokio::time::interval(poll);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        if let Ok(latest) = st.backend.latest_reset().await {
            if matches!(seen_reset, Some(before) if before != latest) {
                st.sessions.end_all();
                tracing::warn!(
                    event = "SESSIONS_ENDED",
                    "tradingctl user reset ran: every dashboard session ended"
                );
                st.alerts.event(
                    "security.user_reset",
                    None,
                    "tradingctl user reset set a new password and PIN on the PC, and every dashboard session ended.",
                );
            }
            seen_reset = Some(latest);
        }
        if let Ok(latest) = st.backend.latest_pin_set().await {
            if matches!(seen_pin, Some(before) if before != latest) {
                tracing::warn!(event = "PIN_SET_SEEN", "tradingctl user set-pin ran");
                st.alerts.event(
                    "security.pin_set",
                    None,
                    "tradingctl user set-pin set a new PIN on the PC.",
                );
            }
            seen_pin = Some(latest);
        }
    }
}
