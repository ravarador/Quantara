//! The morning's wide search against IB Gateway, on your PC: the same scans, daily bars and ranking that the service
//! makes before the 8:30 list. The tests' IBKR is a stand-in, so this is what shows whether the real one goes by the
//! dollars a stock trades a day.
//!
//! ```text
//! cargo run --release --locked -p tradingd --example wide_search [ADDRESS]
//! ```
//!
//! ADDRESS is the Gateway's; without one it is the paper Gateway's, 127.0.0.1:4002. It connects as client 19, beside
//! the service's own connection, so the service can go on running. It takes about six minutes, and twelve at most.
//!
//! It only asks for scans and daily bars: it never places, changes or cancels an order, and it saves nothing. Exits
//! with 0 when the bot would have had a ranking, and with 1 when it wouldn't.

use broker_ibkr::feed::{IbkrFeed, wall_clock};
use broker_ibkr::live_gateway::rate_limiter;
use calendar::Calendar;
use marketdata::strength;
use std::process::ExitCode;
use tokio::time::Instant;
use tradingd::day::{SEARCH_FOR, previous_session};

/// None of the service's own ids: IB Gateway takes each only once at a time.
const CLIENT_ID: i32 = 19;

#[tokio::main]
async fn main() -> ExitCode {
    let address = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1:4002".into());
    match search(&address).await {
        Ok(true) => {
            println!("PASS");
            ExitCode::SUCCESS
        }
        Ok(false) => {
            println!("FAIL: too few stocks to rank, so Trend Pullback would buy nothing new");
            ExitCode::from(1)
        }
        Err(why) => {
            eprintln!("{why}");
            ExitCode::from(2)
        }
    }
}

async fn search(address: &str) -> Result<bool, String> {
    let cal = Calendar::nyse();
    let today = cal.exchange_date(chrono::Utc::now());
    let last = previous_session(&cal, today).ok_or("the calendar has no session before today")?;
    let feed = IbkrFeed::connect_to(address, CLIENT_ID, rate_limiter(), wall_clock())
        .await
        .map_err(|e| format!("client {CLIENT_ID} at {address}: {e}"))?;
    println!("Connected to {address}. The search takes about six minutes.");
    let started = Instant::now();
    let found = strength::search(&feed, &feed, last, started + SEARCH_FOR).await;
    println!("{}", found.summary());
    println!("It took {} seconds.", started.elapsed().as_secs());
    if found.by_price {
        println!(
            "By the dollars a stock trades a day IBKR showed fewer than {} stocks, so the ranges of prices were used too.",
            strength::RANKED
        );
    }
    if let Some(first) = found.errors.first() {
        println!(
            "Requests that failed: {}. The first: {first}",
            found.errors.len()
        );
    }
    for r in found.ranked.iter().take(10) {
        println!(
            "{:<6} {:+}% in six months, strength {}",
            r.stock.listing.symbol.as_str(),
            r.stock.gain_pct.round_dp(1),
            r.strength.round_dp(1)
        );
    }
    Ok(!found.ranked.is_empty())
}
