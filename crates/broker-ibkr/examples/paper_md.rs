//! Doc 8's Paper test plan for market data (8.14, tests 1 to 4), against the paper IB Gateway on this PC (port
//! 4002). It only reads prices and history: it never places, changes or cancels an order.
//!
//! ```text
//! cargo run --release -p broker-ibkr --example paper_md -- check DU1234567
//! cargo run --release -p broker-ibkr --example paper_md -- session 400 day1.csv [stocks.txt]
//! cargo run --release -p broker-ibkr --example paper_md -- summary day1.csv day2.csv day3.csv day4.csv day5.csv
//! cargo run --release -p broker-ibkr --example paper_md -- fives 10 AAPL MSFT NVDA AMZN META
//! cargo run --release -p broker-ibkr --example paper_md -- scan
//! ```
//!
//! * `check ACCOUNT`, test 1: connects the order client (11) and the market data client (12) and reports, for
//!   each, the server version, the accounts and the settings check. Neither sends anything but the connection's
//!   own start, the account list and the settings request.
//! * `session MINUTES FILE [STOCKS]`, tests 2 and 3: subscribes the 45 stocks (from STOCKS, one per line, or the
//!   list below), SPY, QQQ and USD.CAD for MINUTES minutes, prints the lines and tick counts, then compares every
//!   complete 1-minute bar with IBKR's history and writes the minutes to FILE.
//! * `summary FILE...`, test 3 over five sessions: sums the files.
//! * `fives MINUTES SYMBOL...`, test 4 (optional): IBKR's own 5-second bars next to ours for a few stocks.
//! * `scan` (B52): the 8:30 list's three default scans once each, then 20 sessions of daily bars for each scan's top
//!   stock. Only scanner and history requests.
//!
//! Each command exits with 0 when its test passes and 1 when it doesn't.

use broker_ibkr::feed::IbkrFeed;
use broker_ibkr::gateway::{Gateway, GatewayError};
use broker_ibkr::live_gateway::{IbapiGateway, rate_limiter};
use broker_ibkr::paper::{self, Summary};
use domain::{Paper, Symbol};
use ports::{DailyHistory, ScanRequest, ScannerSource};
use rust_decimal::Decimal;
use std::process::ExitCode;
use std::time::Duration;

/// 45 large, liquid US stocks, used when no list is given.
const STOCKS: [&str; 45] = [
    "AAPL", "MSFT", "NVDA", "AMZN", "GOOGL", "META", "TSLA", "AVGO", "JPM", "V", "MA", "UNH",
    "XOM", "JNJ", "PG", "HD", "COST", "ABBV", "MRK", "CVX", "PEP", "KO", "ADBE", "CRM", "AMD",
    "NFLX", "INTC", "CSCO", "ORCL", "WMT", "BAC", "WFC", "DIS", "MCD", "QCOM", "TXN", "AMAT", "MU",
    "IBM", "GE", "CAT", "BA", "NKE", "PFE", "T",
];

/// How long Gateway may take to send its settings.
const SETTINGS_WAIT: Duration = Duration::from_secs(10);

const USAGE: &str = "usage: paper_md check ACCOUNT | session MINUTES FILE [STOCKS] | summary FILE... | fives MINUTES SYMBOL... | scan";

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match refs.as_slice() {
        ["check", account] => check(account).await,
        ["session", minutes, file] => session(minutes, file, None).await,
        ["session", minutes, file, stocks] => session(minutes, file, Some(stocks)).await,
        ["summary", files @ ..] if !files.is_empty() => summary(files),
        ["fives", minutes, symbols @ ..] if !symbols.is_empty() => fives(minutes, symbols).await,
        ["scan"] => scan().await,
        _ => Err(USAGE.to_string()),
    };
    match result {
        Ok(true) => {
            println!("PASS");
            ExitCode::SUCCESS
        }
        Ok(false) => {
            println!("FAIL");
            ExitCode::from(1)
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(2)
        }
    }
}

fn minutes(text: &str) -> Result<Duration, String> {
    let m: u64 = text
        .parse()
        .map_err(|_| format!("{text}: not a number of minutes"))?;
    if m == 0 || m > 600 {
        return Err(format!("{m} minutes: give 1 to 600"));
    }
    Ok(Duration::from_secs(m * 60))
}

async fn check(account: &str) -> Result<bool, String> {
    let limiter = rate_limiter();
    let (orders, _updates) = IbapiGateway::connect::<Paper>(limiter.clone())
        .await
        .map_err(|e| format!("client 11 did not connect: {e}"))?;
    let feed = IbkrFeed::connect::<Paper>(limiter)
        .await
        .map_err(|e| format!("client 12 did not connect: {e}"))?;
    let wait = |what: &'static str| {
        move |_| {
            GatewayError(format!(
                "{what}: no answer in {} s",
                SETTINGS_WAIT.as_secs()
            ))
        }
    };
    let (c11, c12) = tokio::join!(
        tokio::time::timeout(SETTINGS_WAIT, orders.config()),
        tokio::time::timeout(SETTINGS_WAIT, feed.config())
    );
    let results = [
        paper::connected::<Paper>(
            11,
            account,
            &orders.hello().await,
            c11.map_err(wait("client 11")).and_then(|r| r),
        ),
        paper::connected::<Paper>(
            12,
            account,
            &feed.hello().await,
            c12.map_err(wait("client 12")).and_then(|r| r),
        ),
    ];
    for r in &results {
        println!(
            "client {}: server version {}, accounts {}",
            r.client_id,
            r.server_version,
            r.accounts.join(", ")
        );
        match &r.refused {
            Some(why) => println!("  refused: {why}"),
            None => println!("  version and account: ok"),
        }
        if r.problems.is_empty() {
            println!("  settings: ok");
        }
        for p in &r.problems {
            println!("  settings: {p}");
        }
    }
    Ok(results.iter().all(paper::Connected::passed))
}

async fn session(minutes_text: &str, file: &str, stocks: Option<&str>) -> Result<bool, String> {
    let run = minutes(minutes_text)?;
    let listed: String;
    let names: Vec<&str> = match stocks {
        Some(path) => {
            listed = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
            listed
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .collect()
        }
        None => STOCKS.to_vec(),
    };
    let universe = paper::universe(&names)?;
    let feed = IbkrFeed::connect::<Paper>(rate_limiter())
        .await
        .map_err(|e| format!("client 12 did not connect: {e}"))?;
    println!(
        "Recording {} instruments for {} min. In IB Gateway, the market data lines should show {}.",
        universe.len(),
        run.as_secs() / 60,
        universe.len()
    );
    let rec = paper::record(
        &feed,
        &universe,
        async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            println!("lines held: {}", feed.lines());
            tokio::time::sleep(run.saturating_sub(Duration::from_secs(5))).await;
        },
        || feed.stats(),
    )
    .await;

    // Test 2.
    let (mut ticks, mut trades, mut bad) = (0, 0, 0);
    for st in rec.stats.values() {
        ticks += st.ticks;
        trades += st.trade_ticks;
        bad += st.bad_trade_ticks;
    }
    println!(
        "test 2: {} subscribed, {} refused; {ticks} ticks, {trades} trade ticks, {bad} that didn't parse",
        rec.subscribed.len(),
        rec.refused.len()
    );
    for (s, why) in &rec.refused {
        println!("  refused {s}: {why}");
    }
    let silent: Vec<&str> = universe
        .iter()
        .filter(|s| rec.quotes.get(*s).copied().unwrap_or(0) == 0)
        .map(Symbol::as_str)
        .collect();
    if !silent.is_empty() {
        println!("  no quotes from: {}", silent.join(" "));
    }
    if !rec.delayed.is_empty() {
        let d: Vec<String> = rec
            .delayed
            .iter()
            .map(|(s, n)| format!("{s} {n}"))
            .collect();
        println!(
            "  delayed bars, so no live data for these: {}",
            d.join(", ")
        );
    }
    println!(
        "  gaps: {}, stale marks: {}",
        rec.gaps.len(),
        rec.stale.values().sum::<u64>()
    );
    let test2 =
        rec.subscribed.len() == universe.len() && trades > 0 && bad == 0 && rec.delayed.is_empty();

    // Test 3, this session.
    let checks = paper::against_history(&feed, &rec)
        .await
        .map_err(|e| e.to_string())?;
    std::fs::write(file, paper::to_csv(&checks)).map_err(|e| format!("{file}: {e}"))?;
    let sum = Summary::of(&checks);
    print_summary("test 3 (this session)", &sum);
    println!("  minutes written to {file}");
    println!("test 2: {}", if test2 { "pass" } else { "fail" });
    Ok(test2 && sum.passed())
}

fn print_summary(what: &str, s: &Summary) {
    println!(
        "{what}: {} of {} minutes match ({}%; 99% needed); volume off on {}, open on {}, close on {}, no IBKR bar for {}",
        s.ok,
        s.minutes,
        s.percent_ok(),
        s.volume_off,
        s.open_off,
        s.close_off,
        s.missing
    );
    println!(
        "  volume, ours against IBKR's: {} against {}",
        s.our_volume, s.their_volume
    );
}

fn summary(files: &[&str]) -> Result<bool, String> {
    let texts = files
        .iter()
        .map(|f| std::fs::read_to_string(f).map_err(|e| format!("{f}: {e}")))
        .collect::<Result<Vec<_>, _>>()?;
    let sum = paper::summary_of_csv(texts.iter().map(String::as_str))?;
    print_summary(&format!("test 3 ({} sessions)", files.len()), &sum);
    if files.len() < 5 {
        println!("  Doc 8's test 3 takes 5 sessions; {} given", files.len());
    }
    Ok(files.len() >= 5 && sum.passed())
}

async fn fives(minutes_text: &str, symbols: &[&str]) -> Result<bool, String> {
    let run = minutes(minutes_text)?;
    let symbols = symbols
        .iter()
        .map(|s| Symbol::new(&s.to_uppercase()).map_err(|e| format!("{s}: {e}")))
        .collect::<Result<Vec<_>, _>>()?;
    let feed = IbkrFeed::connect::<Paper>(rate_limiter())
        .await
        .map_err(|e| format!("client 12 did not connect: {e}"))?;
    let client = feed.client().clone();
    let theirs = futures_util::future::join_all(symbols.iter().map(|s| {
        let client = client.clone();
        async move { paper::ibkr_5s_bars(&client, s, tokio::time::sleep(run)).await }
    }));
    let (rec, theirs) = tokio::join!(
        paper::record(&feed, &symbols, tokio::time::sleep(run), || feed.stats()),
        theirs
    );
    let mut checks = Vec::new();
    for (s, t) in symbols.iter().zip(theirs) {
        let t = t.map_err(|e| e.to_string())?;
        let ours = rec.bars_5s.get(s).cloned().unwrap_or_default();
        let c = paper::compare(&ours, &t);
        let sum = Summary::of(&c);
        println!(
            "{s}: ours {}, IBKR's {}, {} of {} match",
            ours.len(),
            t.len(),
            sum.ok,
            sum.minutes
        );
        checks.extend(c);
    }
    let sum = Summary::of(&checks);
    print_summary("test 4 (5-second bars, optional)", &sum);
    Ok(sum.passed())
}

/// The scans the 8:30 list runs with its default filters (marketdata's `scanner::Settings`).
const SCAN_CODES: [&str; 3] = ["HOT_BY_VOLUME", "TOP_PERC_GAIN", "MOST_ACTIVE"];

/// B52 on the paper Gateway: each default scan once, then 20 sessions of daily bars for the top stock of each.
async fn scan() -> Result<bool, String> {
    let feed = IbkrFeed::connect::<Paper>(rate_limiter())
        .await
        .map_err(|e| format!("client 12 did not connect: {e}"))?;
    let today = broker_ibkr::scan::ny_today();
    let mut ok = true;
    let mut tops: Vec<Symbol> = Vec::new();
    for code in SCAN_CODES {
        let request = ScanRequest {
            scan_code: code.to_string(),
            location: "STK.US.MAJOR".to_string(),
            rows: 50,
            above_price: Some(Decimal::new(5, 0)),
            below_price: Some(Decimal::new(500, 0)),
            above_volume: None,
            above_usd_volume: None,
            below_usd_volume: None,
        };
        match feed.scan(&request).await {
            Ok(hits) if hits.is_empty() => {
                println!("{code}: no rows");
                ok = false;
            }
            Ok(hits) => {
                let first: Vec<&str> = hits.iter().take(10).map(|h| h.symbol.as_str()).collect();
                println!("{code}: {} rows, first {}", hits.len(), first.join(" "));
                if let Some(bad) = hits.iter().find(|h| h.currency != "USD") {
                    println!("  {} is in {}, not USD", bad.symbol.as_str(), bad.currency);
                    ok = false;
                }
                if !tops.contains(&hits[0].symbol) {
                    tops.push(hits[0].symbol.clone());
                }
            }
            Err(e) => {
                println!("{code}: {e}");
                ok = false;
            }
        }
    }
    for s in &tops {
        match feed.daily_bars(s, 20).await {
            Ok(bars) => {
                let last = bars.last().map(|b| b.date);
                println!(
                    "{}: {} daily bars, last {}",
                    s.as_str(),
                    bars.len(),
                    last.map_or("none".to_string(), |d| d.to_string())
                );
                if bars.len() < 15 || last.is_none_or(|d| d >= today) {
                    println!("  want at least 15 complete sessions, none of them today ({today})");
                    ok = false;
                }
            }
            Err(e) => {
                println!("{}: {e}", s.as_str());
                ok = false;
            }
        }
    }
    Ok(ok)
}
