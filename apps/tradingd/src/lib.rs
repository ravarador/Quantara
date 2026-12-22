//! The service's wiring (Doc 14, 14.5). It does six things, in this order:
//!
//! 1. Logs its version, commit and features, so every log says which build wrote it (Doc 14, 14.8).
//! 2. Runs the DPAPI self-test (Stage 5, S5.6) and logs `DPAPI_SELFTEST_CREATED`, `_OK` or `_FAIL`.
//! 3. Reads the `db` folder installed next to it, and refuses to start when it is missing or holds no migrations.
//! 4. Starts the dashboard's API on 127.0.0.1:8740 (Doc 4; Stage 5, B40), and refuses to start when it can't listen
//!    there. The API answers its health check at once and asks the database for everything else, so it says
//!    `DB_UNAVAILABLE` until the database answers.
//! 5. Waits for the database, retrying with back-off (Doc 2's start-up flow), and refuses to start when the applied
//!    migrations don't match that folder: a changed, renamed, missing or pending file (Doc 3, 3.14).
//! 6. Records its start and the self-test's result in `ops.SystemEvent`, then writes its `ops.Heartbeat` row every
//!    10 seconds through its own login (Doc 10, 10.5's Database check) until it is asked to stop.
//!
//! Everything here runs the same way in the tests, with a stand-in for DPAPI and a SQL login for the service's.

pub mod ai_calls;
pub mod balances;
pub mod book;
pub mod broker_log;
pub mod day;
pub mod day_ibkr;
pub mod day_sql;
pub mod paper;
pub mod paper_sql;
pub mod picks;

use ops::backoff::{Backoff, Jitter};
use ops::secrets::{DpapiScope, Protector};
use serde_json::json;
use std::future::Future;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use store::StoreError;
use store::migrate::Migration;
use store::tables::{self, BeatStatus};
use tokio::sync::watch;
use tracing::{error, info, warn};

/// The `ops.Heartbeat` row this service writes.
pub const COMPONENT: &str = "tradingd";
/// Doc 10, 10.5: a write and read of the heartbeat row every 10 seconds.
pub const BEAT_EVERY: Duration = Duration::from_secs(10);
/// Doc 10, 10.5: a heartbeat round trip over this counts as degraded.
pub const SLOW_BEAT: Duration = Duration::from_secs(1);
/// The longest one query may take before the connection is treated as lost and opened again.
const QUERY_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a stop waits to record `SERVICE_STOPPED` before giving up on a database that is going away.
const STOP_RECORD_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a stop lets a heartbeat already sent finish, so the connection is left able to record the stop.
const STOP_BEAT_GRACE: Duration = Duration::from_secs(1);
/// How often a database that stays unavailable is logged again.
const UNAVAILABLE_LOG_EVERY: Duration = Duration::from_secs(60);
/// The API's connections to the database, through the service's own login.
const API_POOL_SIZE: u32 = 4;
/// How long a stop waits for the API's open requests to finish before it closes them.
const API_STOP_GRACE: Duration = Duration::from_secs(3);
/// How often the Disk check measures the free space (Doc 10, 10.5).
pub const DISK_EVERY: Duration = Duration::from_secs(5 * 60);

/// What `--version` prints and the first log line says.
pub fn version_line() -> String {
    format!(
        "tradingd {} (commit {}, features: none)",
        env!("CARGO_PKG_VERSION"),
        option_env!("TRADING_COMMIT").unwrap_or("dev")
    )
}

/// Everything the service needs, built from tradingd.toml in production.
pub struct Wiring<P> {
    /// `[paths] data`, where the self-test file lives.
    pub data_dir: PathBuf,
    pub scope: DpapiScope,
    /// DPAPI in production.
    pub protector: P,
    /// `[database]`, with the service's own Windows login in production.
    pub database: store::Settings,
    /// The `db` folder installed next to tradingd.exe, whose migrations must all be applied, unchanged.
    pub db_dir: PathBuf,
    /// The dashboard's API, from `[server]`; `None` runs the service without it.
    pub api: Option<ApiWiring>,
    /// The folder whose disk the Disk check measures: the backups' folder, else `[paths] data`; `None` measures
    /// nothing.
    pub disk: Option<PathBuf>,
    /// The Virtual day (Doc 5, 5.1), from `[virtual] enabled`; `None` trades nothing. It runs only beside the API,
    /// whose halts, alerts, health board and secrets it uses.
    pub day: Option<DayWiring>,
}

/// The Virtual day's market data session and settings.
pub struct DayWiring {
    pub gateway: day_ibkr::IbkrGateway,
    pub settings: day::DaySettings,
    /// The Paper day beside it, from `[ibkr.paper] enabled`. It starts trading only once the Paper account has
    /// a bot, and never while `[virtual] delayed_prices` is on.
    pub paper: Option<PaperWiring>,
    /// The Live day beside it, from `[ibkr.live] enabled` (Stage 5, B80). It starts trading only once the Live
    /// account has a bot, and enters only while Live is armed (ENV-5).
    pub live: Option<PaperWiring>,
}

/// A broker Gateway's order session (Doc 8, 8.2): the paper Gateway's or the live one's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaperWiring {
    pub address: String,
    /// `[ibkr.paper] order_client_id`, or `[ibkr.live]`'s.
    pub client_id: i32,
    /// `expected_account`: the adapter refuses any other login.
    pub account: String,
}

impl paper::OrderGateway for PaperWiring {
    type Gw = broker_ibkr::live_gateway::IbapiGateway;

    async fn connect(
        &self,
    ) -> Result<
        (
            Self::Gw,
            tokio::sync::mpsc::Receiver<broker_ibkr::gateway::Update>,
        ),
        String,
    > {
        broker_ibkr::live_gateway::IbapiGateway::connect_to(
            &self.address,
            self.client_id,
            broker_ibkr::live_gateway::rate_limiter(),
        )
        .await
        .map_err(|e| format!("client {} at {}: {e}", self.client_id, self.address))
    }

    async fn ended(&self, gw: &Self::Gw) -> String {
        gw.ended().await
    }
}

/// The Paper day's connections to the database, and the Live day's.
const PAPER_POOL_SIZE: u32 = 4;

/// The Virtual day's connections to the database.
const DAY_POOL_SIZE: u32 = 4;
/// How long a stop waits for the Virtual day to write what it still holds.
const DAY_STOP_GRACE: Duration = Duration::from_secs(10);

/// Where the API listens, the Host headers it accepts and where the dashboard's files are.
pub struct ApiWiring {
    /// `[server] listen`, a loopback address (ops::config checks it).
    pub listen: SocketAddr,
    pub config: api::Config,
    /// `[paths] secrets`, under DPAPI in production (Doc 10, 10.3); `None` stores nothing.
    pub vault: Option<std::sync::Arc<dyn api::alerts::Vault>>,
    /// The heartbeat to healthchecks.io, with the environments in use (NOT-2).
    pub heartbeat: api::heartbeat::Heartbeat,
    /// The backup copy's status file, from `[backup]` (Doc 11, 11.10); the default watches none.
    pub backups: api::backups::Backups,
}

/// Why the service refused to keep running. Each is a fault a person must fix; retrying can't.
#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The installed `db` folder is missing, unreadable or holds no valid migrations: reinstall the release.
    Install(String),
    /// The applied migrations don't match the installed `db` folder: run `tradingctl migrate`, or find out who
    /// changed the database.
    Schema(String),
    /// The API can't listen on its address, usually because another program has the port.
    Listen(String),
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::Install(m) => write!(f, "the installed db folder is unusable: {m}"),
            Refusal::Schema(m) => write!(f, "the database schema doesn't match this build: {m}"),
            Refusal::Listen(m) => write!(f, "the dashboard's API can't listen: {m}"),
        }
    }
}

fn now_utc() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// Resolves once a stop is asked for, or once nobody can ask any more.
async fn stopped(stop: &mut watch::Receiver<bool>) {
    let _ = stop.wait_for(|s| *s).await;
}

/// Waits `d`, or less if asked to stop. True when asked to stop.
async fn wait(stop: &mut watch::Receiver<bool>, d: Duration) -> bool {
    tokio::select! {
        biased;
        () = stopped(stop) => true,
        () = tokio::time::sleep(d) => false,
    }
}

/// The status the next heartbeat writes, from how long the last one took (Doc 10, 10.5).
pub fn beat_status(last: Option<Duration>) -> (BeatStatus, Option<String>) {
    match last {
        Some(t) if t > SLOW_BEAT => (
            BeatStatus::Degraded,
            Some(format!("the last heartbeat took {} ms", t.as_millis())),
        ),
        _ => (BeatStatus::Ok, None),
    }
}

/// Runs until `stop` turns true (Ok) or a check refuses (Err).
pub async fn run<P: Protector>(
    w: Wiring<P>,
    mut stop: watch::Receiver<bool>,
) -> Result<(), Refusal> {
    let version = version_line();
    info!(event = "SERVICE_STARTING", version = %version, "tradingd starting");

    let outcome = ops::selftest::run(
        &w.data_dir,
        &w.protector,
        w.scope,
        &now_utc(),
        ops::selftest::fill_random,
    );
    let (event, detail) = (outcome.event(), outcome.detail());
    match outcome {
        ops::selftest::Outcome::Fail { .. } => {
            error!(event, scope = w.scope.as_str(), detail = %detail, "DPAPI self-test failed")
        }
        _ => info!(event, scope = w.scope.as_str(), detail = %detail, "DPAPI self-test"),
    }

    // The installed migrations don't change while the service runs, so they are read once.
    let files = match store::migrate::scan(&w.db_dir) {
        Ok(f) if !f.is_empty() => f,
        Ok(_) => {
            return refuse_install(format!("no V###__name.sql files in {}", w.db_dir.display()));
        }
        Err(e) => return refuse_install(e.to_string()),
    };

    // The health board: the heartbeats report the database into it, and the health page reads it (Doc 10, 10.5).
    let monitor = api::Monitor::new(&version);
    // What the heartbeats and the Disk check find, for the Virtual engine's own checks.
    let taps = day::Taps::new();
    let disk = w.disk.clone().map(|path| {
        tokio::spawn(disk_loop_tapped(
            path,
            monitor.clone(),
            stop.clone(),
            ops::disk::space,
            DISK_EVERY,
            Some(taps.clone()),
        ))
    });
    let server = match &w.api {
        Some(a) => Some(ApiServer::start(a, &w.database, monitor.clone()).await?),
        None => None,
    };
    let virtual_day = match (&w.day, &server) {
        (Some(d), Some(server)) => Some(start_day(
            d,
            &w.database,
            &server.state,
            taps.clone(),
            stop.clone(),
        )),
        (Some(_), None) => {
            warn!(
                event = "VIRTUAL_DAY_OFF",
                "the Virtual day needs the dashboard's API, which isn't wired"
            );
            None
        }
        _ => None,
    };

    // Written to ops.SystemEvent once the database answers, in this order.
    let unsent = vec![
        ("SERVICE_STARTED", json!({ "version": version }).to_string()),
        (
            event,
            json!({ "scope": w.scope.as_str(), "detail": detail }).to_string(),
        ),
    ];

    let health = Health {
        monitor: &monitor,
        taps: &taps,
    };
    let result = database_loop(&w, &files, unsent, &mut stop, &health).await;
    if let Some(d) = virtual_day {
        let mut d = d;
        if tokio::time::timeout(DAY_STOP_GRACE, &mut d).await.is_err() {
            warn!(
                event = "VIRTUAL_DAY_STOP_SLOW",
                "the Virtual day didn't stop in time"
            );
            d.abort();
        }
    }
    if let Some(server) = server {
        server.stop().await;
    }
    if let Some(d) = disk {
        d.abort();
    }
    result
}

/// Starts the Virtual day beside the API: IB Gateway's market data, Claude and Alpha Vantage with the stored keys,
/// the dashboard's alerts and health board, and the service's halts. It stops with the service.
fn start_day(
    d: &DayWiring,
    database: &store::Settings,
    api: &api::Api<api::sql::SqlBackend>,
    taps: day::Taps,
    stop: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    let store = day_sql::SqlDayStore::new(store::pool(database.clone(), DAY_POOL_SIZE));
    let notify = std::sync::Arc::new(day_ibkr::ApiNotifier {
        alerts: api.alerts.clone(),
        monitor: api.monitor.clone(),
        hub: api.hub.clone(),
    });
    let deps = day::Deps {
        store: std::sync::Arc::new(store),
        gateway: std::sync::Arc::new(d.gateway.clone()),
        earnings: std::sync::Arc::new(day_ibkr::VaultEarnings {
            vault: api.vault.clone(),
        }),
        notify: notify.clone(),
        halts: api.halts.subscribe(),
        taps,
        now: std::sync::Arc::new(chrono::Utc::now),
        settings: d.settings.clone(),
        desk: api.desks.simulated.clone(),
    };
    let advisor = day_ibkr::VaultClaude {
        vault: api.vault.clone(),
        settings: d.settings.call.clone(),
        base: None,
    };
    info!(
        event = "VIRTUAL_DAY_STARTING",
        gateway = %d.gateway.address,
        client_id = d.gateway.client_id,
        "the Virtual day is starting"
    );
    if d.settings.hub.allow_delayed {
        warn!(
            event = "VIRTUAL_DELAYED_PRICES",
            "[virtual] delayed_prices is on: where IBKR has no live prices for a stock, Virtual trades on its \
             delayed ones, about 15 minutes old. Its results then aren't the real market's"
        );
    }
    // The Paper and Live days beside it: each with its own engine, Claude calls, books and order session.
    let mut brokers: Vec<day::PaperStart<broker_ibkr::feed::IbkrFeed>> = Vec::new();
    if let Some(p) = d.paper.clone() {
        info!(
            event = "PAPER_DAY_WIRED",
            gateway = %p.address,
            client_id = p.client_id,
            account = %p.account,
            "the Paper day starts once the Paper account has a bot"
        );
        let deps = paper::Deps {
            store: std::sync::Arc::new(paper_sql::SqlPaperStore::new(
                store::pool(database.clone(), PAPER_POOL_SIZE),
                database.clone(),
                p.account.clone(),
                p.client_id,
            )),
            orders: std::sync::Arc::new(p.clone()),
            notify: notify.clone(),
            halts: api.halts.subscribe(),
            now: std::sync::Arc::new(chrono::Utc::now) as day::Now,
            settings: d.settings.clone(),
            desk: api.desks.paper.clone(),
            account_code: p.account,
            arming: None,
        };
        let advisor = day_ibkr::VaultClaude {
            vault: api.vault.clone(),
            settings: d.settings.call.clone(),
            base: None,
        };
        brokers.push(Box::new(move |shared| {
            tokio::spawn(async move {
                paper::run::<domain::Paper, _, _, _, _, _>(deps, advisor, shared).await;
            })
        }));
    }
    if let Some(p) = d.live.clone() {
        info!(
            event = "LIVE_DAY_WIRED",
            gateway = %p.address,
            client_id = p.client_id,
            account = %p.account,
            "the Live day starts once the Live account has a bot, and enters only while Live is armed"
        );
        let deps = paper::Deps {
            store: std::sync::Arc::new(paper_sql::SqlPaperStore::live(
                store::pool(database.clone(), PAPER_POOL_SIZE),
                database.clone(),
                p.account.clone(),
                p.client_id,
            )),
            orders: std::sync::Arc::new(p.clone()),
            notify: notify.clone(),
            halts: api.halts.subscribe(),
            now: std::sync::Arc::new(chrono::Utc::now) as day::Now,
            settings: d.settings.clone(),
            desk: api.desks.live.clone(),
            account_code: p.account,
            arming: Some(api.arming.subscribe()),
        };
        let advisor = day_ibkr::VaultClaude {
            vault: api.vault.clone(),
            settings: d.settings.call.clone(),
            base: None,
        };
        brokers.push(Box::new(move |shared| {
            tokio::spawn(async move {
                paper::run::<domain::Live, _, _, _, _, _>(deps, advisor, shared).await;
            })
        }));
    }
    tokio::spawn(async move {
        day::run_with(deps, advisor, brokers, stop).await;
    })
}

/// What measures a disk: [`ops::disk::space`] in the service, a stand-in in the tests.
pub type Measure = fn(&Path) -> std::io::Result<ops::disk::Space>;

/// The Disk check: the free space on `path`'s disk every `every` (Doc 10, 10.5), until a stop. Where nothing can
/// measure it (only Windows is measured) it reports nothing, so the check shows as missing rather than failing.
pub async fn disk_loop(
    path: PathBuf,
    monitor: api::Monitor,
    stop: watch::Receiver<bool>,
    measure: Measure,
    every: Duration,
) {
    disk_loop_tapped(path, monitor, stop, measure, every, None).await;
}

/// [`disk_loop`], also telling the Virtual engine the free space.
async fn disk_loop_tapped(
    path: PathBuf,
    monitor: api::Monitor,
    mut stop: watch::Receiver<bool>,
    measure: Measure,
    every: Duration,
    taps: Option<day::Taps>,
) {
    let mut failed = false;
    loop {
        let p = path.clone();
        match tokio::task::spawn_blocking(move || measure(&p)).await {
            Ok(Ok(s)) => {
                if failed {
                    info!(event = "DISK_MEASURED", path = %path.display(), "the free space can be read again");
                    failed = false;
                }
                monitor.report(ops::health::Check::Disk, ops::disk::status(s));
                if let (Some(t), Some(pct)) = (&taps, day::free_pct(s)) {
                    t.disk(pct);
                }
            }
            Ok(Err(e)) if e.kind() == std::io::ErrorKind::Unsupported => {
                info!(event = "DISK_NOT_MEASURED", detail = %e, "the Disk check isn't measured here");
                return;
            }
            Ok(Err(e)) => {
                if !failed {
                    warn!(event = "DISK_UNREADABLE", path = %path.display(), detail = %e, "the free space can't be read");
                    failed = true;
                }
                monitor.report(
                    ops::health::Check::Disk,
                    ops::health::Status::Down(format!(
                        "the free space on {}'s disk can't be read: {e}",
                        path.display()
                    )),
                );
            }
            Err(_) => {}
        }
        if wait(&mut stop, every).await {
            return;
        }
    }
}

/// The dashboard's API, running beside the heartbeats until the service stops.
struct ApiServer {
    state: api::Api<api::sql::SqlBackend>,
    stop: tokio::sync::oneshot::Sender<()>,
    serve: tokio::task::JoinHandle<()>,
    resets: tokio::task::JoinHandle<()>,
    alerts: tokio::task::JoinHandle<()>,
    telegram: tokio::task::JoinHandle<()>,
    heartbeat: tokio::task::JoinHandle<()>,
    backups: tokio::task::JoinHandle<()>,
    backup_monitor: tokio::task::JoinHandle<()>,
    arming: tokio::task::JoinHandle<()>,
}

impl ApiServer {
    async fn start(
        a: &ApiWiring,
        database: &store::Settings,
        monitor: api::Monitor,
    ) -> Result<ApiServer, Refusal> {
        let listener = match tokio::net::TcpListener::bind(a.listen).await {
            Ok(l) => l,
            Err(e) => {
                let m = format!("{}: {e}", a.listen);
                error!(event = "API_LISTEN_FAILED", detail = %m, "refusing to start: the dashboard's address is taken");
                return Err(Refusal::Listen(m));
            }
        };
        let pool = store::pool(database.clone(), API_POOL_SIZE);
        let mut state =
            api::Api::new(api::sql::SqlBackend::new(pool), a.config.clone()).with_monitor(monitor);
        if let Some(v) = &a.vault {
            state = state.with_vault(v.clone());
        }
        state = state
            .with_heartbeat(a.heartbeat.clone())
            .with_backups(a.backups.clone());
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let app = api::router(state.clone(), true);
        let serve = tokio::spawn(async move {
            let r = api::server::serve(listener, app, async {
                let _ = stopped.await;
            })
            .await;
            if let Err(e) = r {
                error!(event = "API_FAILED", detail = %e, "the dashboard's API stopped");
            }
        });
        let resets = tokio::spawn(api::watch_resets(state.clone(), api::server::RESET_POLL));
        // The alerts: saved in ops.AlertLog, shown on the dashboard, raised from the health board (Doc 10, 10.9).
        let alerts = tokio::spawn(api::alerts::run(state.clone()));
        // Telegram: your alerts, and /status and /halt from your chat, once the token is in Settings (NOT-1).
        let telegram = tokio::spawn(api::telegram::run(state.clone()));
        // The heartbeat: healthchecks.io emails you when the service goes quiet, once its URL is in Settings (NOT-2).
        let heartbeat = tokio::spawn(api::heartbeat::run(state.clone()));
        // The backup alert, from the copy's status file, once tradingd.toml names it (Doc 11, 11.10), and from
        // msdb's backup history every 15 minutes, once it has a [backup] section (Doc 10, 10.8).
        let backups = tokio::spawn(api::backups::run(state.clone()));
        let backup_monitor = tokio::spawn(api::backups::run_monitor(state.clone()));
        // Live starts disarmed, as after every start (ENV-5); this disarms it at 5:00 PM in New York.
        let arming = tokio::spawn(api::arming::run(state.clone(), api::arming::LOOK_EVERY));
        info!(
            event = "API_LISTENING",
            address = %a.listen,
            ui = a.config.ui_dir.as_ref().map(|p| p.display().to_string()).unwrap_or_default(),
            "the dashboard's API is listening"
        );
        Ok(ApiServer {
            state,
            stop,
            serve,
            resets,
            alerts,
            telegram,
            heartbeat,
            backups,
            backup_monitor,
            arming,
        })
    }

    /// Stops taking connections, ends every session so open WebSockets close, and gives open requests a moment.
    async fn stop(self) {
        self.resets.abort();
        self.alerts.abort();
        self.telegram.abort();
        self.heartbeat.abort();
        self.backups.abort();
        self.backup_monitor.abort();
        self.arming.abort();
        let _ = self.stop.send(());
        self.state.sessions.end_all();
        let mut serve = self.serve;
        if tokio::time::timeout(API_STOP_GRACE, &mut serve)
            .await
            .is_err()
        {
            serve.abort();
        }
    }
}

/// Where the heartbeat's Database result goes: the health board, and the Virtual engine's own check.
struct Health<'a> {
    monitor: &'a api::Monitor,
    taps: &'a day::Taps,
}

impl Health<'_> {
    fn database(&self, s: ops::health::Status) {
        self.taps.database(s.clone());
        self.monitor.report(ops::health::Check::Database, s);
    }
}

/// Connects, checks the schema and beats, again after every failure, until a stop (Ok) or a refusal.
async fn database_loop<P>(
    w: &Wiring<P>,
    files: &[Migration],
    mut unsent: Vec<(&'static str, String)>,
    stop: &mut watch::Receiver<bool>,
    health: &Health<'_>,
) -> Result<(), Refusal> {
    let clock = Instant::now();
    let ms = || u64::try_from(clock.elapsed().as_millis()).unwrap_or(u64::MAX);
    let mut backoff = Backoff::new(1_000, 30_000, 250, 60_000);
    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let mut jitter = Jitter::new((u64::from(seed) << 32) | u64::from(std::process::id()));
    let mut last_unavailable_log: Option<Instant> = None;
    let mut failures: u64 = 0;

    loop {
        let failure = match session(w, files, &mut unsent, stop, &mut backoff, ms(), health).await {
            End::Stopped => {
                info!(event = "SERVICE_STOPPED", "tradingd stopped");
                return Ok(());
            }
            End::Refused(m) => {
                error!(
                    event = "SCHEMA_MISMATCH",
                    detail = %m,
                    "refusing to start: the database doesn't match this build's db folder"
                );
                return Err(Refusal::Schema(m));
            }
            End::Failed(e) => e,
        };
        health.database(ops::health::Status::Down(failure.to_string()));
        backoff.disconnected(ms());
        failures += 1;
        if last_unavailable_log.is_none_or(|t| t.elapsed() >= UNAVAILABLE_LOG_EVERY) {
            warn!(
                event = "DATABASE_UNAVAILABLE",
                database = %w.database.describe(),
                failures,
                error = %failure,
                "waiting for the database"
            );
            last_unavailable_log = Some(Instant::now());
        }
        let delay = Duration::from_millis(backoff.next_delay(&mut |n| jitter.uniform(n)));
        if wait(stop, delay).await {
            info!(
                event = "SERVICE_STOPPED",
                "tradingd stopped before the database answered"
            );
            return Ok(());
        }
    }
}

fn refuse_install(m: String) -> Result<(), Refusal> {
    error!(event = "INSTALL_BROKEN", detail = %m, "refusing to start: reinstall the release (Doc 11, 11.7)");
    Err(Refusal::Install(m))
}

/// How one connection's life ended.
enum End {
    /// Asked to stop.
    Stopped,
    /// The schema check failed: nothing to retry.
    Refused(String),
    /// The connection failed or went quiet: open another after a back-off.
    Failed(StoreError),
}

/// One database step, cut short by a stop or by [`QUERY_TIMEOUT`]. A step cut short leaves the connection
/// mid-conversation, so the caller drops it.
async fn step<T>(
    stop: &mut watch::Receiver<bool>,
    limit: Duration,
    f: impl Future<Output = Result<T, StoreError>>,
) -> Result<T, End> {
    tokio::select! {
        biased;
        () = stopped(stop) => Err(End::Stopped),
        r = tokio::time::timeout(limit, f) => match r {
            Ok(r) => r.map_err(End::Failed),
            Err(_) => Err(End::Failed(StoreError::Timeout(limit.as_secs()))),
        },
    }
}

/// One connection's life: the schema check, the unsent events, then heartbeats until a failure or a stop.
async fn session<P>(
    w: &Wiring<P>,
    files: &[Migration],
    unsent: &mut Vec<(&'static str, String)>,
    stop: &mut watch::Receiver<bool>,
    backoff: &mut Backoff,
    now_ms: u64,
    health: &Health<'_>,
) -> End {
    match session_steps(w, files, unsent, stop, backoff, now_ms, health).await {
        Ok(never) => match never {},
        Err(end) => end,
    }
}

async fn session_steps<P>(
    w: &Wiring<P>,
    files: &[Migration],
    unsent: &mut Vec<(&'static str, String)>,
    stop: &mut watch::Receiver<bool>,
    backoff: &mut Backoff,
    now_ms: u64,
    health: &Health<'_>,
) -> Result<std::convert::Infallible, End> {
    // No limit of its own here: store::connect gives up after 15 seconds. Duration::MAX sets no deadline.
    let mut c = step(stop, Duration::MAX, store::connect(&w.database)).await?;
    match step(stop, QUERY_TIMEOUT, store::migrate::verify(&mut c, files)).await {
        Ok(()) => {}
        Err(End::Failed(StoreError::Refused(m) | StoreError::Migration(m))) => {
            return Err(End::Refused(m));
        }
        Err(e) => return Err(e),
    }
    backoff.connected(now_ms);
    info!(
        event = "DATABASE_READY",
        database = %w.database.describe(),
        "database reachable; migrations match this build"
    );
    while let Some((event, details)) = unsent.first() {
        step(
            stop,
            QUERY_TIMEOUT,
            tables::record_event(&mut c, event, None, Some(details)),
        )
        .await?;
        unsent.remove(0);
    }
    let mut last: Option<Duration> = None;
    loop {
        let (status, detail) = beat_status(last);
        let took = match beat_unless_stopped(&mut c, stop, status, detail.as_deref()).await {
            Beat::Done(r) => r.map_err(End::Failed)?,
            Beat::Stopping { finished } => {
                // A beat cut off mid-reply leaves the connection unusable, so then nothing is recorded.
                if finished {
                    record_stop(&mut c).await;
                }
                return Err(End::Stopped);
            }
        };
        let status = match beat_status(Some(took)) {
            (BeatStatus::Degraded, Some(d)) => ops::health::Status::Degraded(d),
            _ => ops::health::Status::Healthy,
        };
        health.database(status);
        if took > SLOW_BEAT {
            warn!(
                event = "DATABASE_SLOW",
                millis = u64::try_from(took.as_millis()).unwrap_or(u64::MAX),
                "the heartbeat took over 1 second"
            );
        }
        last = Some(took);
        if wait(stop, BEAT_EVERY).await {
            record_stop(&mut c).await;
            return Err(End::Stopped);
        }
    }
}

enum Beat {
    Done(Result<Duration, StoreError>),
    /// Asked to stop; `finished` when the beat in flight still completed.
    Stopping {
        finished: bool,
    },
}

/// One heartbeat. A stop that arrives while it is in flight gives it `STOP_BEAT_GRACE` to finish first.
async fn beat_unless_stopped(
    c: &mut store::Client,
    stop: &mut watch::Receiver<bool>,
    status: BeatStatus,
    detail: Option<&str>,
) -> Beat {
    let beat = tokio::time::timeout(QUERY_TIMEOUT, tables::beat(c, COMPONENT, status, detail));
    tokio::pin!(beat);
    tokio::select! {
        biased;
        r = &mut beat => Beat::Done(r.unwrap_or(Err(StoreError::Timeout(QUERY_TIMEOUT.as_secs())))),
        () = stopped(stop) => Beat::Stopping {
            finished: matches!(tokio::time::timeout(STOP_BEAT_GRACE, &mut beat).await, Ok(Ok(Ok(_)))),
        },
    }
}

/// Best effort: a stop must not wait on a database that is going away.
async fn record_stop(c: &mut store::Client) {
    let _ = tokio::time::timeout(
        STOP_RECORD_TIMEOUT,
        tables::record_event(c, "SERVICE_STOPPED", None, None),
    )
    .await;
}

/// The log: JSON lines in `dir`, one file a day named `tradingd.YYYY-MM-DD.log`, the last 30 kept (Doc 11, 11.10).
/// Keep the guard until the service ends; dropping it flushes the last lines.
pub fn file_logger(
    dir: &Path,
) -> Result<
    (
        impl tracing::Subscriber + Send + Sync + 'static,
        tracing_appender::non_blocking::WorkerGuard,
    ),
    String,
> {
    let appender = tracing_appender::rolling::RollingFileAppender::builder()
        .rotation(tracing_appender::rolling::Rotation::DAILY)
        .filename_prefix("tradingd")
        .filename_suffix("log")
        .max_log_files(30)
        .build(dir)
        .map_err(|e| format!("can't write logs in {}: {e}", dir.display()))?;
    let (writer, guard) = tracing_appender::non_blocking(appender);
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_ansi(false)
        .with_current_span(false)
        .with_max_level(tracing::Level::INFO)
        .with_writer(writer)
        .finish();
    Ok((subscriber, guard))
}

/// The environments whose suspended entries make the heartbeat ping `/fail`: Virtual always, Paper and Live once
/// their Gateway is enabled.
pub fn environments_in_use(config: &ops::config::Config) -> Vec<ops::health::Env> {
    let mut v = vec![ops::health::Env::Virtual];
    if config.ibkr.paper.enabled {
        v.push(ops::health::Env::Paper);
    }
    if config.ibkr.live.enabled {
        v.push(ops::health::Env::Live);
    }
    v
}

/// What the service watches of the backups (Doc 10, 10.8; Doc 11, 11.10): their copy off the PC once `[backup]`
/// names its status file, and msdb's backup history once there is a `[backup]` section at all.
pub fn backups_watched(config: &ops::config::Config) -> api::backups::Backups {
    let Some(b) = &config.backup else {
        return api::backups::Backups::default();
    };
    let watched = match &b.copy_status {
        Some(status) => api::backups::Backups::watching(status.clone(), b.copy_stale_minutes),
        None => api::backups::Backups::default(),
    };
    watched.monitoring(&config.database.database)
}

/// The Virtual day from tradingd.toml: `None` unless `[virtual] enabled`. Prices come from the Gateway that
/// `[market_data] session` names, through its `data_client_id`, checked against its `expected_account`. The
/// watchdog is on: a loop that stops going round for a minute aborts the service, which Windows restarts.
pub fn day_wiring(config: &ops::config::Config) -> Option<DayWiring> {
    if !config.virtual_day.enabled {
        return None;
    }
    let (g, session) = match config.market_data.session {
        ops::config::Session::Paper => (&config.ibkr.paper, day_ibkr::Session::Paper),
        ops::config::Session::Live => (&config.ibkr.live, day_ibkr::Session::Live),
    };
    // ops::config refuses a session whose Gateway has no data_client_id.
    let client_id = g.data_client_id?;
    let mut settings = day::DaySettings {
        watchdog: true,
        ..day::DaySettings::default()
    };
    // `max_symbols` leaves three of the hub's lines for SPY, QQQ and USD.CAD (Doc 2).
    settings.hub.max_lines =
        usize::try_from(config.market_data.max_symbols + 3).unwrap_or(marketdata::hub::MAX_LINES);
    // ops::config refuses this with the live Gateway enabled or supplying the prices.
    settings.hub.allow_delayed = config.virtual_day.delayed_prices;
    Some(DayWiring {
        gateway: day_ibkr::IbkrGateway {
            address: format!("{}:{}", g.host, g.port),
            client_id,
            account: g.expected_account.clone(),
            session,
            delayed_prices: config.virtual_day.delayed_prices,
        },
        settings,
        paper: config.ibkr.paper.enabled.then(|| PaperWiring {
            address: format!("{}:{}", config.ibkr.paper.host, config.ibkr.paper.port),
            client_id: config.ibkr.paper.order_client_id,
            account: config.ibkr.paper.expected_account.clone(),
        }),
        live: config.ibkr.live.enabled.then(|| PaperWiring {
            address: format!("{}:{}", config.ibkr.live.host, config.ibkr.live.port),
            client_id: config.ibkr.live.order_client_id,
            account: config.ibkr.live.expected_account.clone(),
        }),
    })
}

/// Production wiring from tradingd.toml: DPAPI, the service's Windows login, and the `db` folder next to the program.
#[cfg(windows)]
pub fn production(
    config: &ops::config::Config,
) -> Result<Wiring<ops::secrets::dpapi::Dpapi>, String> {
    let exe = std::env::current_exe().map_err(|e| format!("can't find tradingd.exe: {e}"))?;
    let db_dir = exe.parent().ok_or("tradingd.exe has no folder")?.join("db");
    Ok(Wiring {
        data_dir: config.paths.data.clone(),
        scope: config.secrets.dpapi_scope,
        protector: ops::secrets::dpapi::Dpapi::new(
            config.secrets.dpapi_scope,
            ops::secrets::ENTROPY,
        ),
        database: store::Settings {
            host: config.database.host.clone(),
            port: config.database.port,
            database: config.database.database.clone(),
            login: store::Login::Windows,
            application_name: COMPONENT.into(),
        },
        db_dir,
        disk: Some(config.disk_path().to_path_buf()),
        day: day_wiring(config),
        api: Some(ApiWiring {
            listen: config.server.listen,
            config: api::Config {
                allowed_hosts: config.server.allowed_hosts.clone(),
                ui_dir: Some(exe.parent().ok_or("tradingd.exe has no folder")?.join("ui")),
            },
            vault: Some(std::sync::Arc::new(ops::secrets::SecretStore::new(
                config.paths.secrets.clone(),
                ops::secrets::dpapi::Dpapi::new(config.secrets.dpapi_scope, ops::secrets::ENTROPY),
            ))),
            heartbeat: api::heartbeat::Heartbeat::new(environments_in_use(config)),
            backups: backups_watched(config),
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_heartbeat_watches_virtual_and_each_gateway_that_is_enabled() {
        use ops::health::Env::{Live, Paper, Virtual};
        let example = include_str!("../../../config/tradingd.example.toml");
        let mut c = ops::config::parse(example, Path::new("tradingd.toml")).unwrap();
        assert_eq!(environments_in_use(&c), [Virtual, Paper]);
        c.ibkr.paper.enabled = false;
        assert_eq!(environments_in_use(&c), [Virtual]);
        c.ibkr.live.enabled = true;
        assert_eq!(environments_in_use(&c), [Virtual, Live]);
    }

    #[test]
    fn the_virtual_day_runs_only_when_turned_on_with_the_data_session_s_gateway() {
        let example = include_str!("../../../config/tradingd.example.toml");
        let mut c = ops::config::parse(example, Path::new("tradingd.toml")).unwrap();
        assert!(day_wiring(&c).is_none());
        c.virtual_day.enabled = true;
        let d = day_wiring(&c).unwrap();
        let p = &c.ibkr.paper;
        assert_eq!(d.gateway.address, format!("{}:{}", p.host, p.port));
        assert_eq!(Some(d.gateway.client_id), p.data_client_id);
        assert_eq!(d.gateway.account, p.expected_account);
        assert_eq!(d.gateway.session, day_ibkr::Session::Paper);
        assert!(d.settings.watchdog);
        assert_eq!(
            d.settings.hub.max_lines,
            c.market_data.max_symbols as usize + 3
        );
        assert!(
            !d.gateway.delayed_prices && !d.settings.hub.allow_delayed,
            "delayed prices stop entries unless tradingd.toml turns them on"
        );
        c.virtual_day.delayed_prices = true;
        let d = day_wiring(&c).unwrap();
        assert!(d.gateway.delayed_prices && d.settings.hub.allow_delayed);
        c.virtual_day.delayed_prices = false;
        c.market_data.session = ops::config::Session::Live;
        c.ibkr.live.data_client_id = Some(13);
        let d = day_wiring(&c).unwrap();
        assert_eq!(d.gateway.session, day_ibkr::Session::Live);
        assert_eq!(d.gateway.client_id, 13);
        assert_eq!(d.gateway.account, c.ibkr.live.expected_account);
    }

    #[test]
    fn the_paper_day_is_wired_to_the_paper_gateways_order_session_when_it_is_enabled() {
        let example = include_str!("../../../config/tradingd.example.toml");
        let mut c = ops::config::parse(example, Path::new("tradingd.toml")).unwrap();
        c.virtual_day.enabled = true;
        let p = day_wiring(&c)
            .unwrap()
            .paper
            .expect("the Paper Gateway is enabled");
        let g = &c.ibkr.paper;
        assert_eq!(p.address, format!("{}:{}", g.host, g.port));
        assert_eq!(p.client_id, g.order_client_id);
        assert_ne!(
            Some(p.client_id),
            g.data_client_id,
            "orders have a session of their own"
        );
        assert_eq!(p.account, g.expected_account);
        // Even with the prices coming from the live Gateway, Paper's orders go to the Paper one.
        c.market_data.session = ops::config::Session::Live;
        c.ibkr.live.data_client_id = Some(13);
        assert_eq!(day_wiring(&c).unwrap().paper, Some(p));
        c.ibkr.paper.enabled = false;
        assert!(day_wiring(&c).unwrap().paper.is_none());
    }

    #[test]
    fn the_live_day_is_wired_to_the_live_gateways_order_session_only_when_it_is_enabled() {
        let example = include_str!("../../../config/tradingd.example.toml");
        let mut c = ops::config::parse(example, Path::new("tradingd.toml")).unwrap();
        c.virtual_day.enabled = true;
        assert!(!c.ibkr.live.enabled, "the example leaves Live off");
        assert!(day_wiring(&c).unwrap().live.is_none());
        c.ibkr.live.enabled = true;
        let l = day_wiring(&c)
            .unwrap()
            .live
            .expect("the live Gateway is enabled");
        let g = &c.ibkr.live;
        assert_eq!(l.address, format!("{}:{}", g.host, g.port));
        assert_eq!(g.port, 4001);
        assert_eq!(l.client_id, g.order_client_id);
        assert_eq!(l.account, g.expected_account);
        // Paper's is its own.
        assert_ne!(day_wiring(&c).unwrap().paper, Some(l));
    }

    #[test]
    fn the_backups_are_watched_as_far_as_the_backup_section_goes() {
        let example = include_str!("../../../config/tradingd.example.toml");
        let parse = |extra: &str| {
            ops::config::parse(&format!("{example}\n{extra}"), Path::new("tradingd.toml")).unwrap()
        };
        let none = backups_watched(&parse(""));
        assert_eq!(
            (none.view(), none.monitor_view()),
            (None, None),
            "before the backups"
        );
        let pc = backups_watched(&parse("[backup]\nbackup_dir = 'C:\\TradingBackup'\n"));
        assert!(
            pc.monitor_view().is_some(),
            "the backups on the PC are watched"
        );
        assert!(pc.view().is_none(), "and no copy off it yet");
        let both = backups_watched(&parse(
            "[backup]\nbackup_dir = 'C:\\TradingBackup'\ncopy_status = 'C:\\ProgramData\\Trading\\status\\backup-copy.json'\n",
        ));
        assert!(both.monitor_view().is_some() && both.view().is_some());
    }

    #[test]
    fn a_heartbeat_over_one_second_makes_the_next_one_degraded() {
        assert_eq!(beat_status(None), (BeatStatus::Ok, None));
        assert_eq!(
            beat_status(Some(Duration::from_millis(1000))),
            (BeatStatus::Ok, None)
        );
        let (s, d) = beat_status(Some(Duration::from_millis(1001)));
        assert_eq!(s, BeatStatus::Degraded);
        assert_eq!(d.as_deref(), Some("the last heartbeat took 1001 ms"));
    }

    #[test]
    fn the_version_line_names_the_build() {
        let v = version_line();
        assert!(
            v.starts_with(&format!("tradingd {} (commit ", env!("CARGO_PKG_VERSION"))),
            "{v}"
        );
        assert!(v.ends_with(", features: none)"), "{v}");
    }

    #[tokio::test]
    async fn wait_ends_early_on_a_stop_and_on_a_dropped_sender() {
        let (tx, mut rx) = watch::channel(false);
        assert!(!wait(&mut rx, Duration::from_millis(5)).await);
        tx.send(true).unwrap();
        assert!(wait(&mut rx, Duration::from_secs(3600)).await);

        let (tx, mut rx) = watch::channel(false);
        drop(tx);
        assert!(wait(&mut rx, Duration::from_secs(3600)).await);
    }
}
