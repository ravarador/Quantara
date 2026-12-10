//! Serves the built dashboard and the API to a real browser, for the Playwright tests in `ui/e2e` (Doc 13; Stage 5,
//! B41). Not the service: the backend is the in-memory one, with one user, `tester`, whose password and PIN the test
//! run generates, one account in each environment with Doc 7, 7.2's default limits, closed trades and daily snapshots
//! in Virtual and Paper for the journal and the review (B42), stocks to search with a bot in each environment to
//! approve them for, stored bars for Apple's chart, and a health board this program reports into. The alerts loop
//! runs as in tradingd, so Paper's Gateway being down is an alert, and the Settings page can store secrets in a file
//! in a temporary folder, scrambled by a stand-in for Windows DPAPI (B43).
//!
//! - 127.0.0.1:18740: the dashboard (`ui/dist`) and the API behind the Host allowlist, as tradingd serves them.
//! - 127.0.0.1:18741: the same API without the Host allowlist, to show what the allowlist stops.
//! - 127.0.0.1:18750: some other web page on this PC; every path returns the same small page.
//! - 127.0.0.1:18760: `GET /log` lists what 18740 and 18741 received and answered. A browser hides the answer to a
//!   refused cross-origin request from the page, so the tests read it here. `POST /telegram/says` is a message typed
//!   in a Telegram chat, and `GET /telegram/sent` what the bot sent (B43 part 2).
//! - 127.0.0.1:18770: a stand-in for the Telegram Bot API, the one the API tests use, for the bot token the tests
//!   store. The service's real Telegram loop talks to it.
//! - 127.0.0.1:18780: a stand-in for healthchecks.io, the one the API tests use. The service's real heartbeat sends
//!   every ping here, keeping the stored URL's path. On 18760, `GET /healthchecks/pings` lists the pings and
//!   `POST /healthchecks/answer` sets what it answers (B43 part 3).
//!   `POST /market/price` and `POST /market/bar` on 18760 are a price and a complete minute bar from the market data
//!   session, which the stock page shows as they come, and `POST /market/forget` forgets every price kept.
//! - The backups' copy status file, in the same temporary folder as the secrets, as the scheduled copy writes it: it
//!   says a copy finished a minute ago as the server starts, and `POST /backup/status` on 18760 writes another, which
//!   the service reads every second here instead of every minute.
//!
//! The ports are tradingd's 8740 plus 10000, so the tests run beside an installed service. The password and PIN come
//! from TRADING_E2E_PASSWORD and TRADING_E2E_PIN; TRADING_E2E_UI names another dashboard folder.
use api::backend::{
    MemoryBackend, PriceBar, StoredBar, StoredBot, StoredDay, StoredSet, StoredStock,
    StoredSuggestion, StoredTrade,
};
use api::types::{Account, Env, Interval, Stock, Suggestion};
use api::{Api, Config, Monitor};
use axum::extract::{Request, State};
use axum::middleware::{self, Next};
use axum::response::{Html, Response};
use axum::routing::get;
use axum::{Json, Router};
use chrono::{DateTime, Datelike, Utc, Weekday};
use ops::health::{Check, Status};
use ops::secrets::{Protector, Secret, SecretError, SecretStore};
use rust_decimal::Decimal;
use serde::Serialize;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use uuid::Uuid;
use zeroize::Zeroizing;

const GUARDED: u16 = 18740;
const UNGUARDED: u16 = 18741;
const OTHER: u16 = 18750;
const CONTROL: u16 = 18760;
const TELEGRAM: u16 = 18770;
const HEALTHCHECKS: u16 = 18780;
/// The bot token `ui/e2e` stores, shaped like BotFather's.
const TELEGRAM_TOKEN: &str = "123456789:AAH-d1zZ9x_EXAMPLE-only-for-e2e_000";

#[path = "../tests/common/telegram.rs"]
mod fake_telegram;

#[path = "../tests/common/healthchecks.rs"]
mod fake_healthchecks;

/// What the stand-in for healthchecks.io received.
#[derive(Serialize)]
struct Pinged {
    path: String,
    body: String,
}

/// The answer healthchecks.io gives from now on.
#[derive(serde::Deserialize)]
struct GatewayUp {
    up: bool,
}

#[derive(serde::Deserialize)]
struct Answer {
    code: u16,
}

/// A status file as the scheduled copy writes it, finished `minutes_ago`.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct CopyRun {
    minutes_ago: i64,
    ok: bool,
    #[serde(default)]
    errors: Vec<String>,
}

fn write_copy_status(path: &std::path::Path, run: &CopyRun) {
    let text = serde_json::json!({
        "version": 1,
        "finishedUtc": Utc::now() - chrono::Duration::minutes(run.minutes_ago),
        "ok": run.ok,
        "copied": if run.ok { 2 } else { 0 },
        "errors": run.errors,
    });
    std::fs::write(path, text.to_string()).expect("the copy's status file");
}

/// A message typed in a chat with the bot.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Says {
    chat_id: i64,
    username: String,
    text: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Sent {
    chat_id: i64,
    text: String,
}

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

/// A stand-in for Paper's trading day, for the reconciliation screen: it runs, its bot waits for you over a
/// difference, and AAPL waits on an order of yours. Each check you cause is written down as one that agreed, a
/// cleared order block goes, and a resume lets the bot run. Live has no day.
/// A message on `reset` puts the day back as it started, so each browser of a run finds it so.
async fn paper_day(
    link: api::recon::DeskLink,
    backend: MemoryBackend,
    mut reset: tokio::sync::mpsc::UnboundedReceiver<tokio::sync::oneshot::Sender<()>>,
) {
    use api::recon::{Ask, DeskState};
    let mut asks = link.listen();
    let seeded = DeskState {
        running: true,
        blocked_by_your_orders: vec!["AAPL".into()],
        mismatch: true,
        unexpected: false,
        holds: vec![],
    };
    let mut state = seeded.clone();
    link.publish(state.clone());
    let mut n = 0x7010_u128;
    loop {
        let ask = tokio::select! {
            ask = asks.recv() => match ask {
                Ok(ask) => ask,
                Err(_) => return,
            },
            Some(done) = reset.recv() => {
                state = seeded.clone();
                link.publish(state.clone());
                let _ = done.send(());
                continue;
            }
        };
        match ask {
            Ask::Check | Ask::Reload | Ask::TakeCash { .. } => {}
            Ask::ClearOrderBlock { symbol, .. } => {
                state.blocked_by_your_orders.retain(|s| *s != symbol)
            }
            Ask::Resume { .. } => state.mismatch = false,
            Ask::ClearHold { trigger, .. } => state.holds.retain(|h| *h != trigger),
        }
        n += 1;
        let now = Utc::now();
        let mut m = backend.0.lock().unwrap();
        if let Some((_, s)) = m.recon.iter_mut().find(|(e, _)| *e == Env::Paper) {
            s.runs.insert(
                0,
                store::recon::RunSummary {
                    run_id: n,
                    trigger: "MANUAL".into(),
                    started_utc: now,
                    finished_utc: Some(now),
                    result: Some("OK".into()),
                    diff_count: 0,
                },
            );
        }
        drop(m);
        link.publish(state.clone());
    }
}

/// A stand-in for Virtual's trading day, for the hold panel: the drawdown limit holds its bot until you clear it.
/// A message on `reset` puts the hold back, so each browser of a run finds it.
async fn virtual_day(
    link: api::recon::DeskLink,
    mut reset: tokio::sync::mpsc::UnboundedReceiver<tokio::sync::oneshot::Sender<()>>,
) {
    use api::recon::{Ask, DeskState};
    let mut asks = link.listen();
    let seeded = DeskState {
        running: true,
        holds: vec!["DRAWDOWN".into()],
        ..DeskState::default()
    };
    let mut state = seeded.clone();
    link.publish(state.clone());
    loop {
        tokio::select! {
            ask = asks.recv() => match ask {
                Ok(Ask::ClearHold { trigger, .. }) => state.holds.retain(|h| *h != trigger),
                Ok(_) => {}
                Err(_) => return,
            },
            Some(done) = reset.recv() => {
                state = seeded.clone();
                link.publish(state.clone());
                let _ = done.send(());
                continue;
            }
        }
        link.publish(state.clone());
    }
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

/// 36 closed trades in Virtual and 12 in Paper from 2 to 27 November 2026, with every strategy, a trade with no
/// strategy, stocks in USD and one in CAD, losses, a flat trade and an overnight hold, so each filter and grouping
/// of the review has something to show. Live has none.
/// Ten whole sessions from 2 to 13 November 2026 and twenty round trips, with nothing in the way.
fn promotion_facts() -> store::promotion::Facts {
    let trip = |net: &str, exit: &str| store::promotion::TripRow {
        net_cad: Some(net.parse().unwrap()),
        max_qty: Decimal::from(10),
        fx_rate_at_close: Some(Decimal::new(14, 1)),
        held_overnight: false,
        exit_reason: exit.into(),
    };
    store::promotion::Facts {
        counted_from: "2026-10-30T00:00:00Z".parse().unwrap(),
        open_recon_diffs: 0,
        ledger_mismatches: 0,
        sql_edition: "Standard Edition (64-bit)".into(),
        drill_ok_utc: Some(chrono::Utc::now() - chrono::Duration::days(1)),
        trips: (0..20)
            .map(|i| {
                if i % 4 == 0 {
                    trip("-8.00", "STOP")
                } else {
                    trip("12.50", "TARGET")
                }
            })
            .collect(),
        snapshot_days: [2, 3, 4, 5, 6, 9, 10, 11, 12, 13]
            .into_iter()
            .map(|d| chrono::NaiveDate::from_ymd_opt(2026, 11, d).unwrap())
            .collect(),
        service_starts: vec!["2026-11-02T12:00:00Z".parse().unwrap()],
        halts: Vec::new(),
        loss_halts: Vec::new(),
        test_runs: Vec::new(),
        entries: 0,
        entries_stopped_in_10s: 0,
    }
}

fn trades() -> Vec<StoredTrade> {
    const SYMBOLS: [(&str, &str); 4] = [
        ("AAPL", "USD"),
        ("MSFT", "USD"),
        ("NVDA", "USD"),
        ("SHOP", "CAD"),
    ];
    const STRATEGIES: [Option<(&str, i32)>; 5] = [
        Some(("ORB", 1)),
        Some(("VWAP_RECLAIM", 1)),
        Some(("TREND_PULLBACK", 1)),
        Some(("BREAKOUT_SWING", 1)),
        None,
    ];
    const REGIMES: [Option<&str>; 3] = [Some("TREND_UP"), Some("RANGE"), None];
    let start: chrono::DateTime<chrono::Utc> = "2026-11-02T15:00:00Z".parse().unwrap();
    (0..48_u32)
        .map(|n| {
            let (env, account) = if n < 36 {
                (Env::Virtual, 1)
            } else {
                (Env::Paper, 2)
            };
            let i = usize::try_from(n).unwrap();
            let (symbol, currency) = SYMBOLS[i % 4];
            let strategy = STRATEGIES[(i / 2) % 5];
            let overnight = n % 7 == 3;
            let held = if overnight {
                1_110
            } else {
                25 + i64::from(n % 5) * 30
            };
            // 17 hours apart, so the closes walk through every weekday and hour of the session
            let closed = start + chrono::Duration::hours(i64::from(n % 36) * 17);
            let cents = [1_234_i64, -875, 4_210, 0, -1_590, 655, 2_005, -3_120, 990][i % 9];
            let cad = Decimal::new(cents * 100 + i64::from(n % 3) * 25, 4);
            StoredTrade {
                trade_id: Uuid::from_u128(0x7000 + u128::from(n)),
                account_id: Uuid::from_u128(account),
                account_name: format!("{} test account", env.as_path()),
                env,
                bot_name: Some("Bot 1".into()),
                symbol: symbol.into(),
                currency: currency.into(),
                strategy: strategy.map(|(c, _)| c.to_string()),
                strategy_version: strategy.map(|(_, v)| v),
                regime: REGIMES[i % 3].map(str::to_string),
                opened_utc: closed - chrono::Duration::minutes(held),
                closed_utc: closed,
                max_qty: Decimal::from(10 + n % 4 * 5),
                avg_entry_price: Decimal::new(23_145 + i64::from(n) * 100, 2),
                avg_exit_price: Decimal::new(23_145 + i64::from(n) * 100 + cents / 10, 2),
                gross_pnl: Some(Decimal::new(cents + 207, 2)),
                fees: Decimal::new(207, 2),
                net_pnl: Decimal::new(cents, 2),
                trading_pnl_cad: (currency == "USD").then_some(cad),
                fx_rate_at_close: (currency == "USD").then(|| Decimal::new(13_987, 4)),
                holding_minutes: Some(i32::try_from(held).unwrap()),
                held_overnight: overnight,
                entry_reason: "Scripted for the browser tests".into(),
                exit_reason: if cents < 0 { "STOP" } else { "TARGET" }.into(),
                exit_note: None,
                mae_pct: Some(Decimal::new(-41, 2)),
                mfe_pct: Some(Decimal::new(93, 2)),
            }
        })
        .collect()
}

/// Virtual's and Paper's equity for the weekdays from 23 to 27 November 2026.
fn days() -> Vec<StoredDay> {
    let mut v = Vec::new();
    for (i, day) in [
        "2026-11-23",
        "2026-11-24",
        "2026-11-25",
        "2026-11-26",
        "2026-11-27",
    ]
    .iter()
    .enumerate()
    {
        let i = i64::try_from(i).unwrap();
        for (n, env, equity) in [(1_u128, Env::Virtual, 25_000_i64), (2, Env::Paper, 100_000)] {
            let pnl = [12_340_i64, -8_750, 42_100, 0, -15_900][usize::try_from(i).unwrap()];
            v.push(StoredDay {
                account_id: Uuid::from_u128(n),
                account_name: format!("{} test account", env.as_path()),
                env,
                as_of: day.parse().unwrap(),
                equity_cad: Decimal::new(equity * 10_000 + i * 2_970_000, 4),
                realized_trading_pnl_cad: Decimal::new(pnl, 4),
                unrealized_pnl_cad: Decimal::ZERO,
                fx_pnl_cad: Decimal::new(-1_250 + i * 300, 4),
                fees_cad: Decimal::new(57_900, 4),
                high_water_mark_cad: Decimal::new(equity * 10_000 + i * 2_970_000, 4),
                drawdown_pct: Decimal::ZERO,
                open_positions: 0,
                trades_closed: 2,
            });
        }
    }
    v
}

/// Stocks to search, the same symbol on two exchanges, a delisted one and a currency, which search never shows.
fn stocks() -> Vec<StoredStock> {
    let stock =
        |n: u128, symbol: &str, exchange: &str, currency: &str, name: Option<&str>| StoredStock {
            stock: Stock {
                instrument_id: Uuid::from_u128(0x5000 + n),
                symbol: symbol.into(),
                exchange: exchange.into(),
                currency: currency.into(),
                name: name.map(str::to_string),
            },
            sec_type: "STK".into(),
            active: true,
        };
    vec![
        stock(1, "AAPL", "NASDAQ", "USD", Some("Apple Inc")),
        stock(2, "MSFT", "NASDAQ", "USD", Some("Microsoft Corp")),
        stock(3, "NVDA", "NASDAQ", "USD", Some("NVIDIA Corp")),
        stock(4, "SHOP", "NYSE", "USD", Some("Shopify Inc")),
        stock(5, "SHOP", "TSX", "CAD", Some("Shopify Inc")),
        stock(6, "SPY", "ARCA", "USD", Some("SPDR S&P 500 ETF Trust")),
        StoredStock {
            active: false,
            ..stock(7, "OLDCO", "NYSE", "USD", Some("Old Apple Farms"))
        },
        StoredStock {
            sec_type: "CASH".into(),
            ..stock(8, "USD.CAD", "IDEALPRO", "CAD", None)
        },
    ]
}

/// Apple's 1-minute bars for a backtest (B65): ten sessions of flat volume from 2 November 2026, then five built
/// sessions, Monday 16 to Friday 20 November. The dates are fixed, so they are always finished sessions.
fn backtest_bars() -> Vec<StoredBar> {
    let apple = Uuid::from_u128(0x5001);
    let cal = calendar::Calendar::nyse();
    let day = |n: u32| chrono::NaiveDate::from_ymd_opt(2026, 11, n).expect("a day of November");
    let session = |n: u32| cal.day(day(n)).ok().and_then(|d| d.session().cloned());
    let stored =
        |start: DateTime<Utc>, o: Decimal, h: Decimal, l: Decimal, c: Decimal, v: Decimal| {
            StoredBar {
                instrument_id: apple,
                interval: Interval::OneMinute,
                bar: PriceBar {
                    start_utc: start,
                    open: o,
                    high: h,
                    low: l,
                    close: c,
                    volume: v,
                    label: "HISTORICAL".into(),
                },
            }
        };
    let mut out = Vec::new();
    let flat = Decimal::new(14_940, 2);
    for s in (2..=13).filter_map(session) {
        for m in 0..(s.close - s.open).num_minutes() {
            out.push(stored(
                s.open + chrono::Duration::minutes(m),
                flat,
                flat,
                flat,
                flat,
                Decimal::from(10_000),
            ));
        }
    }
    let mut open_cents = 14_940_i64;
    for (i, s) in (16..=20).filter_map(session).enumerate() {
        let built = testkit::DaySpec {
            open: s.open,
            close: s.close,
            bar_seconds: 60,
            seed: 7 + i as u64,
            symbols: vec![testkit::SymbolSpec::new("AAPL", open_cents)],
        }
        .build();
        for b in built.bars() {
            out.push(stored(b.start, b.open, b.high, b.low, b.close, b.volume));
            open_cents = (b.close * Decimal::ONE_HUNDRED)
                .try_into()
                .unwrap_or(open_cents);
        }
    }
    out
}

/// Apple's stored bars: 320 trading days to today, and a minute bar for each minute of the last day's session.
/// The prices wander by a fixed rule, so every run draws the same chart.
fn bars() -> Vec<StoredBar> {
    let apple = Uuid::from_u128(0x5001);
    // The last session that has closed: a chart shows bars only up to now, so before 4 PM in New York today's
    // minute bars would still be in the future.
    let today = api::review::session_date(Utc::now() - chrono::Duration::hours(16));
    let mut days = Vec::new();
    let mut d = today;
    while days.len() < 320 {
        if !matches!(d.weekday(), Weekday::Sat | Weekday::Sun) {
            days.push(d);
        }
        d = d.pred_opt().unwrap();
    }
    days.reverse();
    let mut out = Vec::new();
    let mut price = Decimal::new(18_000, 2);
    for (i, d) in days.iter().enumerate() {
        let step = i64::try_from((i * 7919) % 23).unwrap() - 10;
        let open = price;
        let close = (open + Decimal::new(step * 37, 2)).max(Decimal::new(5_000, 2));
        let high = open.max(close) + Decimal::new(85 + step.abs() * 9, 2);
        let low = open.min(close) - Decimal::new(70 + (step * 3).abs(), 2);
        let volume = Decimal::from(40_000_000 + (i * 1_234_567) % 25_000_000);
        out.push(StoredBar {
            instrument_id: apple,
            interval: Interval::OneDay,
            bar: PriceBar {
                start_utc: d.and_hms_opt(0, 0, 0).unwrap().and_utc(),
                open,
                high,
                low,
                close,
                volume,
                label: "HISTORICAL".into(),
            },
        });
        price = close;
    }
    let last = days[days.len() - 1];
    let open: DateTime<Utc> = api::review::day_start(last) + chrono::Duration::minutes(9 * 60 + 30);
    let mut price = price - Decimal::new(250, 2);
    for m in 0..390i64 {
        let step = (m * 31) % 13 - 6;
        let o = price;
        let c = o + Decimal::new(step * 3, 2);
        out.push(StoredBar {
            instrument_id: apple,
            interval: Interval::OneMinute,
            bar: PriceBar {
                start_utc: open + chrono::Duration::minutes(m),
                open: o,
                high: o.max(c) + Decimal::new(4, 2),
                low: o.min(c) - Decimal::new(5, 2),
                close: c,
                volume: Decimal::from(50_000 + (m * 7_919) % 90_000),
                label: "HISTORICAL".into(),
            },
        });
        price = c;
    }
    out
}

/// DPAPI's stand-in, as in the API tests: the bytes turned round and flipped, so the file never holds a value as it
/// was typed. DPAPI itself exists only on Windows.
struct Scramble;

impl Protector for Scramble {
    fn protect(&self, plain: &[u8]) -> Result<Vec<u8>, SecretError> {
        Ok(plain.iter().rev().map(|b| b ^ 0x5a).collect())
    }
    fn unprotect(&self, blob: &[u8]) -> Result<Zeroizing<Vec<u8>>, SecretError> {
        Ok(Zeroizing::new(
            blob.iter().rev().map(|b| b ^ 0x5a).collect(),
        ))
    }
}

fn secret(name: &str) -> Secret {
    Secret::new(std::env::var(name).unwrap_or_else(|_| {
        panic!("set {name}; ui/playwright.config.ts generates it for each run")
    }))
}

/// What tradingd's own loops would report: the database and Virtual's account and reconciliation are fine, Paper's
/// Gateway is down, and nothing reports market data, the clock or the disk yet.
/// `paper_gateway_up` is false as the server starts; `POST /gateway/paper` on 18760 changes it.
async fn report(monitor: Monitor, paper_gateway_up: Arc<std::sync::atomic::AtomicBool>) {
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    loop {
        tick.tick().await;
        monitor.report(Check::Database, Status::Healthy);
        monitor.report(Check::Account(ops::health::Env::Virtual), Status::Healthy);
        monitor.report(
            Check::Reconciled(ops::health::Env::Virtual),
            Status::Healthy,
        );
        let gateway = if paper_gateway_up.load(std::sync::atomic::Ordering::SeqCst) {
            Status::Healthy
        } else {
            Status::Down("no IB Gateway in the browser tests".into())
        };
        monitor.report(Check::Gateway(ops::health::Env::Paper), gateway);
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
        // B63: a Virtual bot with ten whole sessions and twenty round trips behind it, so the promotion page has a
        // promotion that passes its gate. The Paper account above is where it goes.
        m.promotion_bots = vec![(
            Env::Virtual,
            store::promotion::BotRow {
                bot_id: 0xb07,
                name: "Momentum".into(),
                status: "RUNNING".into(),
                account_id: 1,
                account_name: account(1, Env::Virtual).name,
                promoted_from: None,
            },
        )];
        m.promotion_facts = Some(promotion_facts());
        m.trades = trades();
        m.days = days();
        m.stocks = stocks();
        m.bars = bars();
        m.bars.extend(backtest_bars());
        m.bots = [(1, Env::Virtual), (2, Env::Paper), (3, Env::Live)]
            .into_iter()
            .map(|(n, env)| StoredBot {
                bot_id: Uuid::from_u128(0x6000 + n),
                env,
                name: format!("{} momentum", env.as_path()),
                status: "RUNNING".into(),
            })
            .collect();
        // Paper's shadowed orders of Wednesday 2 December 2026 (B64): a buy IBKR filled 150 ms late and 0.02 a share
        // worse, a stop it filled 400 ms late and 0.05 worse, and a resting sell only the simulator filled. Two
        // orders were acknowledged, after 280 and 320 ms.
        {
            use chrono::TimeZone;
            use sim::calibration::{Fill, Sample};
            use sim::engine::Basis;
            let at = Utc.with_ymd_and_hms(2026, 12, 2, 15, 0, 0).unwrap();
            let fill = |ms: i64, qty: i64, price: &str| Fill {
                first_fill_ms: at.timestamp_millis() + ms,
                qty: Decimal::from(qty),
                avg_price: price.parse().unwrap(),
            };
            m.shadow = [
                (
                    true,
                    Some((fill(300, 100, "10.00"), Basis::Marketable)),
                    Some(fill(450, 100, "10.02")),
                ),
                (
                    false,
                    Some((fill(9_250, 100, "9.50"), Basis::Stop)),
                    Some(fill(9_650, 100, "9.45")),
                ),
                (false, Some((fill(30_000, 80, "11.00"), Basis::Queue)), None),
            ]
            .into_iter()
            .map(|(buy, predicted, actual)| api::backend::StoredShadow {
                env: Env::Paper,
                ended_utc: at,
                sample: Sample {
                    version: store::book::SIM_MODEL.into(),
                    buy,
                    predicted,
                    actual,
                },
            })
            .collect();
            m.acks = [280, 320]
                .into_iter()
                .map(|ms| api::backend::StoredAck {
                    env: Env::Paper,
                    sent_utc: at,
                    ms,
                })
                .collect();
        }
        // The reconciliation screen (the Paper desk stage, part 5): Paper's account with a start that agreed, a
        // check that found 8 NVDA shares where the books have 10, and that difference still open. The stand-in
        // trading day below says the rest.
        {
            use chrono::TimeZone;
            let at = |h: u32, m: u32| Utc.with_ymd_and_hms(2026, 12, 3, h, m, 0).unwrap();
            let run = |id: u128, trigger: &str, h: u32, m: u32, result: &str, diffs: i32| {
                store::recon::RunSummary {
                    run_id: id,
                    trigger: trigger.into(),
                    started_utc: at(h, m),
                    finished_utc: Some(at(h, m)),
                    result: Some(result.into()),
                    diff_count: diffs,
                }
            };
            m.recon = vec![(
                Env::Paper,
                api::backend::ReconSnapshot {
                    account: store::recon::ScreenAccount {
                        account_id: 2,
                        name: account(2, Env::Paper).name,
                        broker_code: account(2, Env::Paper).broker_account_code,
                    },
                    runs: vec![
                        run(0x7002, "PERIODIC", 15, 5, "MISMATCH", 1),
                        run(0x7001, "STARTUP", 13, 0, "OK", 0),
                    ],
                    open: vec![store::recon::OpenDiff {
                        diff_id: 0x7101,
                        run_id: 0x7002,
                        trigger: "PERIODIC".into(),
                        found_utc: at(15, 5),
                        kind: "POSITION".into(),
                        symbol: Some("NVDA".into()),
                        expected: "10 shares".into(),
                        actual: "8 shares".into(),
                    }],
                    holdings: Vec::new(),
                },
            )];
        }
        // The scanner's list for today in New York (B52): two suggestions for Virtual's bot, waiting for you.
        let today = api::review::session_date(chrono::Utc::now());
        let virtual_bot = Uuid::from_u128(0x6001);
        m.suggestions = [(1, 3, "NVDA"), (2, 4, "SHOP")]
            .into_iter()
            .map(|(n, stock_n, symbol)| StoredSuggestion {
                suggestion: Suggestion {
                    suggestion_id: Uuid::from_u128(0x7000 + n),
                    env: Env::Virtual,
                    bot_id: virtual_bot,
                    bot_name: "virtual momentum".into(),
                    trading_date: today,
                    stock: m
                        .stocks
                        .iter()
                        .find(|s| s.stock.instrument_id == Uuid::from_u128(0x5000 + stock_n))
                        .map(|s| s.stock.clone())
                        .expect("a seeded stock"),
                    scan_code: "HOT_BY_VOLUME".into(),
                    rank: i32::try_from(n).unwrap(),
                    metrics: Some(serde_json::json!({ "atrPct": "2.1", "earnDays": -1 })),
                    reason: format!("Hot by volume #{n}; {symbol}"),
                    status: "PENDING".into(),
                    decided_utc: None,
                    created_utc: chrono::Utc::now(),
                    ai: None,
                },
            })
            .collect();
        // The day before, Claude judged the same two (V004): it picked NVDA, which closed 2% above its open, and
        // passed on SHOP, which closed 1% below, so the picks report has both sides measured.
        let earlier = today - chrono::Duration::days(1);
        let judged: Vec<StoredSuggestion> = m
            .suggestions
            .iter()
            .map(|s| {
                let pick = s.suggestion.stock.symbol == "NVDA";
                let mut s = s.clone();
                s.suggestion.suggestion_id =
                    Uuid::from_u128(s.suggestion.suggestion_id.as_u128() + 0x100);
                s.suggestion.trading_date = earlier;
                s.suggestion.status = if pick { "APPROVED_DAY" } else { "EXPIRED" }.into();
                s.suggestion.ai = Some(api::types::AiVerdict {
                    verdict: if pick { "PICK" } else { "PASS" }.into(),
                    rank: pick.then_some(1),
                    reason: if pick {
                        "Steady climb on rising volume."
                    } else {
                        "Its range is too tight for the day."
                    }
                    .into(),
                    decided_utc: chrono::Utc::now() - chrono::Duration::days(1),
                });
                s
            })
            .collect();
        for s in &judged {
            let pick = s.suggestion.stock.symbol == "NVDA";
            let (open, close) = if pick { ("100", "102") } else { ("50", "49.5") };
            m.daily_moves.push((
                s.suggestion.stock.instrument_id,
                earlier,
                open.parse().unwrap(),
                close.parse().unwrap(),
            ));
        }
        m.suggestions.extend(judged);
    }
    // The overview's activity: Virtual holds one simulated position and Claude has spoken on three stocks.
    {
        let mut m = backend.0.lock().unwrap();
        let now = chrono::Utc::now();
        m.open_trades.push((
            Env::Virtual,
            api::types::OpenTrade {
                trade_id: Uuid::from_u128(0x0A01),
                account_name: "Virtual main".into(),
                bot_name: Some("Momentum".into()),
                symbol: "NCLH".into(),
                currency: "USD".into(),
                opened_utc: now - chrono::Duration::minutes(40),
                qty: "5.0000".parse().unwrap(),
                avg_entry_price: "18.240000".parse().unwrap(),
                entry_reason: "TREND_PULLBACK".into(),
                stop: Some("17.010000".parse().unwrap()),
                target: Some("20.670000".parse().unwrap()),
            },
        ));
        for (symbol, strategy, confidence, why) in [
            (
                "NCLH",
                "TREND_PULLBACK",
                "0.400",
                "Above MA20 and MA50, RSI2 16 pullback.",
            ),
            (
                "CMCSA",
                "BREAKOUT_SWING",
                "0.600",
                "0.88% below its 20-day high.",
            ),
            (
                "TSLA",
                "NO_TRADE",
                "0.700",
                "In a downtrend, below its 50-day average.",
            ),
        ] {
            m.assignments.push((
                Env::Virtual,
                api::types::StockAssignment {
                    symbol: symbol.into(),
                    strategy: strategy.into(),
                    version: (strategy != "NO_TRADE").then_some(1),
                    confidence: Some(confidence.parse().unwrap()),
                    explanation: Some(why.into()),
                    at_utc: now - chrono::Duration::minutes(90),
                },
            ));
        }
    }
    // What the scanner test changes, as seeded, so 18760 can put it back between browsers (check.ps1 runs Chrome,
    // then Edge, against this one server).
    let (seeded_suggestions, seeded_entries): (Vec<StoredSuggestion>, Vec<Uuid>) = {
        let m = backend.0.lock().unwrap();
        (
            m.suggestions.clone(),
            m.universe.iter().map(|e| e.entry_id).collect(),
        )
    };
    // The reconciliation screen's books, as seeded, for the same reason.
    let seeded_recon = backend.0.lock().unwrap().recon.clone();
    let scanner = backend.clone();
    let promotions = backend.clone();
    let desks = backend.clone();
    let (paper_reset, paper_resets) = tokio::sync::mpsc::unbounded_channel();
    let (virtual_reset, virtual_resets) = tokio::sync::mpsc::unbounded_channel();
    let config = |port: u16| Config {
        allowed_hosts: vec![format!("127.0.0.1:{port}"), format!("localhost:{port}")],
        ui_dir: Some(ui.clone()),
    };
    let monitor = Monitor::new(concat!("e2e ", env!("CARGO_PKG_VERSION")));
    let paper_gateway_up = Arc::new(std::sync::atomic::AtomicBool::new(false));
    tokio::spawn(report(monitor.clone(), paper_gateway_up.clone()));
    let log: Log = Arc::default();
    // The two APIs keep their own sessions and sign-in counts, so one test's wrong passwords don't slow another's.
    // One folder for every run, emptied as the server starts: the tests stop the server by killing it, which would
    // leave a fresh temporary folder behind each time.
    let secrets = std::env::temp_dir().join("trading-e2e-secrets");
    std::fs::create_dir_all(&secrets).expect("a folder for the secrets file");
    let file = secrets.join("secrets.dpapi");
    if file.exists() {
        std::fs::remove_file(&file).expect("the last run's secrets file");
    }
    let vault = SecretStore::new(file, Scramble);
    let telegram = fake_telegram::FakeTelegram::start_on(TELEGRAM_TOKEN, TELEGRAM).await;
    let healthchecks = fake_healthchecks::FakeHealthchecks::start_on(HEALTHCHECKS).await;
    let copy_status = secrets.join("backup-copy.json");
    write_copy_status(
        &copy_status,
        &CopyRun {
            minutes_ago: 1,
            ok: true,
            errors: Vec::new(),
        },
    );
    // msdb as it reads on a PC whose backup jobs run, for the backup monitor's row on the health page.
    backend.0.lock().unwrap().backups = {
        use store::backups::{BackupAge, CertificateState, Kind, Reading};
        let age = |db: &str, kind, m| BackupAge {
            database: db.into(),
            kind,
            age_minutes: Some(m),
        };
        Reading {
            ages: vec![
                age("Trading", Kind::Full, 300),
                age("master", Kind::Full, 300),
                age("msdb", Kind::Full, 300),
                age("Trading", Kind::Log, 6),
            ],
            suspect_pages: 0,
            certificate: Some(CertificateState {
                expiry: "2036-12-31".into(),
                days_left: 3_684,
                exported: true,
            }),
        }
    };
    let guarded = Api::new(backend.clone(), config(GUARDED))
        .with_monitor(monitor.clone())
        .with_vault(Arc::new(vault))
        .with_telegram(api::telegram::Telegram::at(&telegram.base))
        .with_heartbeat(
            api::heartbeat::Heartbeat::new(vec![ops::health::Env::Virtual])
                .through(&healthchecks.base),
        )
        .with_backups(
            api::backups::Backups::watching(copy_status.clone(), api::backups::STALE_MINUTES)
                .timing(
                    Duration::from_secs(1),
                    chrono::Duration::minutes(i64::from(api::backups::STALE_MINUTES)),
                    chrono::Duration::minutes(api::backups::FAIL_MINUTES),
                )
                .monitoring("Trading")
                .monitor_every(Duration::from_secs(1)),
        );
    tokio::spawn(api::alerts::run(guarded.clone()));
    tokio::spawn(api::telegram::run(guarded.clone()));
    tokio::spawn(api::heartbeat::run(guarded.clone()));
    tokio::spawn(api::backups::run(guarded.clone()));
    tokio::spawn(api::backups::run_monitor(guarded.clone()));
    tokio::spawn(api::arming::run(guarded.clone(), api::arming::LOOK_EVERY));
    tokio::spawn(paper_day(
        guarded.desks.paper.clone(),
        backend.clone(),
        paper_resets,
    ));
    tokio::spawn(virtual_day(guarded.desks.simulated.clone(), virtual_resets));
    let unguarded = Api::new(backend, config(UNGUARDED)).with_monitor(monitor);
    let gateway_alerts = guarded.alerts.clone();
    let (prices, minutes, forgets) = (
        guarded.hub.clone(),
        guarded.hub.clone(),
        guarded.hub.clone(),
    );
    let guarded = api::router(guarded, true).layer(middleware::from_fn_with_state(
        (log.clone(), GUARDED),
        record,
    ));
    let unguarded = api::router(unguarded, false).layer(middleware::from_fn_with_state(
        (log.clone(), UNGUARDED),
        record,
    ));
    let other = Router::new().fallback(|| async { Html(OTHER_PAGE) });
    let says = telegram.clone();
    let pings = healthchecks.clone();
    let control = Router::new()
        .route(
            "/healthchecks/pings",
            get(move || async move {
                Json(
                    pings
                        .pings()
                        .into_iter()
                        .map(|p| Pinged {
                            path: p.path,
                            body: p.body,
                        })
                        .collect::<Vec<_>>(),
                )
            }),
        )
        .route(
            "/healthchecks/answer",
            axum::routing::post(move |Json(a): Json<Answer>| async move {
                healthchecks.answer(a.code);
                axum::http::StatusCode::NO_CONTENT
            }),
        )
        .route(
            // A price from the market data session, as the service's day passes each one on.
            "/market/price",
            axum::routing::post(move |Json(p): Json<api::types::LivePrice>| async move {
                prices.price(p);
                axum::http::StatusCode::NO_CONTENT
            }),
        )
        .route(
            // No price has come yet: a test that shows prices starts and ends here, so the next sees none.
            "/market/forget",
            axum::routing::post(move || async move {
                forgets.forget_prices();
                axum::http::StatusCode::NO_CONTENT
            }),
        )
        .route(
            // A complete 1-minute bar.
            "/market/bar",
            axum::routing::post(move |Json(b): Json<api::types::LiveBar>| async move {
                minutes.bar(b);
                axum::http::StatusCode::NO_CONTENT
            }),
        )
        .route(
            "/backup/status",
            axum::routing::post(move |Json(run): Json<CopyRun>| async move {
                write_copy_status(&copy_status, &run);
                axum::http::StatusCode::NO_CONTENT
            }),
        )
        .route(
            // The scanner's list waiting for you again, and the approvals made from it gone.
            "/scanner/reset",
            axum::routing::post(move || async move {
                let mut m = scanner.0.lock().unwrap();
                let from_list = |e: &api::backend::StoredEntry| {
                    seeded_suggestions.iter().any(|s| {
                        s.suggestion.bot_id == e.bot_id
                            && s.suggestion.stock.instrument_id == e.instrument_id
                    })
                };
                m.universe
                    .retain(|e| seeded_entries.contains(&e.entry_id) || !from_list(e));
                m.suggestions = seeded_suggestions.clone();
                axum::http::StatusCode::NO_CONTENT
            }),
        )
        .route(
            // The Virtual bot not promoted yet, so each browser can promote it.
            "/promotions/reset",
            axum::routing::post(move || async move {
                let mut m = promotions.0.lock().unwrap();
                m.promotion_bots.retain(|(env, _)| *env == Env::Virtual);
                m.promotions.clear();
                axum::http::StatusCode::NO_CONTENT
            }),
        )
        .route(
            // Paper's Gateway up (`{"up": true}`) or down again, as the health board hears within a second. It answers
            // once the alerts agree: Paper's Gateway alert, a Critical one, gone or back on the list.
            "/gateway/paper",
            axum::routing::post(move |Json(g): Json<GatewayUp>| async move {
                paper_gateway_up.store(g.up, std::sync::atomic::Ordering::SeqCst);
                for _ in 0..300 {
                    let listed = gateway_alerts
                        .active()
                        .iter()
                        .any(|a| a.key == "gateway.paper");
                    if listed != g.up {
                        return axum::http::StatusCode::NO_CONTENT;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                axum::http::StatusCode::INTERNAL_SERVER_ERROR
            }),
        )
        .route(
            // Virtual's hold and Paper's difference back as seeded, with the checks and the shares marked as yours
            // gone, so each browser can clear and settle them again.
            "/desks/reset",
            axum::routing::post(move || async move {
                desks.0.lock().unwrap().recon = seeded_recon.clone();
                for reset in [&paper_reset, &virtual_reset] {
                    let (done, published) = tokio::sync::oneshot::channel();
                    if reset.send(done).is_err() || published.await.is_err() {
                        return axum::http::StatusCode::INTERNAL_SERVER_ERROR;
                    }
                }
                axum::http::StatusCode::NO_CONTENT
            }),
        )
        .route(
            "/log",
            get(move || async move { Json(log.lock().unwrap().clone()) }),
        )
        .route(
            "/telegram/says",
            axum::routing::post(move |Json(m): Json<Says>| async move {
                says.says(m.chat_id, &m.username, &m.text);
                axum::http::StatusCode::NO_CONTENT
            }),
        )
        .route(
            "/telegram/sent",
            get(move || async move {
                Json(
                    telegram
                        .sent()
                        .into_iter()
                        .map(|(chat_id, text)| Sent { chat_id, text })
                        .collect::<Vec<_>>(),
                )
            }),
        );
    println!(
        "serving {} on 127.0.0.1:{GUARDED} (guarded), :{UNGUARDED} (no Host allowlist), :{OTHER} (another page), :{CONTROL} (log), :{TELEGRAM} (Telegram), :{HEALTHCHECKS} (healthchecks.io)",
        ui.display()
    );
    tokio::join!(
        serve(GUARDED, guarded),
        serve(UNGUARDED, unguarded),
        serve(OTHER, other),
        serve(CONTROL, control)
    );
}
