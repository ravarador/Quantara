//! Doc 8's Paper test 18 (8.14): Alpha Vantage's earnings calendar on a free key. It sends the one request tradingd
//! sends at 8:00 and prints the dates it gives for the stocks you name, to compare with the dates the companies
//! announced.
//!
//! ```text
//! set ALPHAVANTAGE_KEY=your-key
//! cargo run --release -p fx --example earnings -- AAPL MSFT NVDA AMZN GOOGL META TSLA AVGO JPM COST
//! ```
//!
//! The key is read from `ALPHAVANTAGE_KEY` and never printed. `ALPHAVANTAGE_BASE` points it at another server
//! (the tests' stand-in). It exits with 0 when the request worked and every stock named has a date, else 1.

use fx::alphavantage::AlphaVantage;
use marketdata::earnings::parse;
use ops::secrets::Secret;
use std::process::ExitCode;

#[tokio::main]
async fn main() -> ExitCode {
    let symbols: Vec<String> = std::env::args()
        .skip(1)
        .map(|s| s.trim().to_ascii_uppercase())
        .collect();
    if symbols.is_empty() {
        eprintln!("usage: earnings SYMBOL... (with the key in ALPHAVANTAGE_KEY)");
        return ExitCode::FAILURE;
    }
    let Ok(key) = std::env::var("ALPHAVANTAGE_KEY") else {
        eprintln!("FAIL: set ALPHAVANTAGE_KEY to your Alpha Vantage key first");
        return ExitCode::FAILURE;
    };
    let key = Secret::new(key);
    let av = match std::env::var("ALPHAVANTAGE_BASE") {
        Ok(base) => AlphaVantage::at(&base, key),
        Err(_) => AlphaVantage::new(key),
    };
    let av = match av {
        Ok(av) => av,
        Err(e) => {
            eprintln!("FAIL: {e}");
            return ExitCode::FAILURE;
        }
    };
    let text = match av.earnings_calendar().await {
        Ok(t) => t,
        Err(e) => {
            eprintln!("FAIL: the request failed: {e}");
            return ExitCode::FAILURE;
        }
    };
    let rows = match parse(&text) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("FAIL: {e}");
            return ExitCode::FAILURE;
        }
    };
    println!("The calendar has {} rows.", rows.len());
    let mut missing = Vec::new();
    for s in &symbols {
        let mut dates: Vec<_> = rows
            .iter()
            .filter(|r| &r.symbol == s)
            .map(|r| r.report_date)
            .collect();
        dates.sort();
        dates.dedup();
        if dates.is_empty() {
            println!("{s:<6} no date in the next 3 months");
            missing.push(s.as_str());
        } else {
            let text: Vec<String> = dates.iter().map(|d| d.to_string()).collect();
            println!("{s:<6} {}", text.join(", "));
        }
    }
    if missing.is_empty() {
        println!("PASS");
        ExitCode::SUCCESS
    } else {
        println!(
            "FAIL: no date for {}. A stock may simply not report in the next 3 months; check its investor page.",
            missing.join(", ")
        );
        ExitCode::FAILURE
    }
}
