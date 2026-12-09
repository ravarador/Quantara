//! The log alone tells a trade ([`tradingd::book`]): one Paper round trip through the stand-in IBKR of the
//! engine's tests, with each fill's commission arriving after its fill, and the lines the books write for it.
//!
//! Alone in its binary: the log capture is the test thread's own subscriber, and tracing caches per call site
//! whether anyone listens, which other tests on other threads would race. Nothing here can reach IBKR.

#[path = "../../../crates/engine/tests/standin/mod.rs"]
mod standin;

use standin::desk::{World, at, enter};
use store::book::Step;
use tradingd::book::Books;

/// The session of `paper_books.rs`, and the step the books took after each thing that happened: the account as it
/// starts, the bracket sent, the entry filled, its commission, the take-profit filled, that fill's commission.
async fn session(bot: u128) -> Vec<Step> {
    let mut w = World::new(vec![(0, enter("99", Some("102")))]).await;
    w.ibkr.with(|b| b.hold_commissions = true);
    let mut books = Books::new(bot, at(-600), "tradingd test");
    let mut steps = Vec::new();
    let mut take = |w: &World, books: &mut Books| {
        steps.push(books.step_of(&w.desk, &[], w.desk.kept().to_string()));
    };
    take(&w, &mut books);
    w.minute("100").await;
    take(&w, &mut books);
    let [entry, target, _] = w.bracket();
    let qty = w.at_ibkr(entry).3;
    w.fill(entry, qty, None).await;
    take(&w, &mut books);
    w.ibkr.send_late_commissions();
    w.sync().await;
    take(&w, &mut books);
    w.minute("101").await;
    w.fill(target, qty, None).await;
    w.sync().await;
    take(&w, &mut books);
    w.ibkr.send_late_commissions();
    w.sync().await;
    take(&w, &mut books);
    w.finish(0);
    steps
}

#[derive(Clone, Default)]
struct Logs(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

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

/// The log alone tells the trade: each risk check, each order, each fill, and the round trip opening and closing,
/// once each however often the books save the trade again (a late commission saves it twice more here).
#[tokio::test]
async fn the_log_tells_each_order_fill_and_trade_once() {
    let logs = Logs::default();
    let guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .json()
            .with_max_level(tracing::Level::INFO)
            .with_writer(logs.clone())
            .finish(),
    );
    let steps = session(7).await;
    drop(guard);
    assert!(steps.iter().filter(|s| !s.trades.is_empty()).count() > 2);
    let text = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    let lines: Vec<serde_json::Value> = text
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap()["fields"].clone())
        .filter(|f| {
            matches!(
                f["event"].as_str(),
                Some("RISK_DECISION" | "ORDER_SENT" | "FILL" | "TRADE_OPENED" | "TRADE_CLOSED")
            )
        })
        .collect();
    let told: Vec<String> = lines
        .iter()
        .map(|f| {
            let s = |k: &str| f[k].as_str().unwrap_or("").to_string();
            match f["event"].as_str().unwrap() {
                "RISK_DECISION" => format!("RISK {} {} {}", s("kind"), s("outcome"), s("symbol")),
                "ORDER_SENT" => format!("ORDER {} {} {}", s("purpose"), s("side"), s("order_type")),
                "FILL" => format!("FILL {} {}", s("side"), s("symbol")),
                other => format!("{other} {}", s("symbol")),
            }
        })
        .collect();
    assert_eq!(
        told,
        [
            "RISK ENTRY APPROVE AAPL",
            "ORDER ENTRY BUY LMT",
            "RISK EXIT APPROVE AAPL",
            "ORDER TARGET SELL LMT",
            "RISK EXIT APPROVE AAPL",
            "ORDER STOP SELL STP",
            "FILL BUY AAPL",
            "TRADE_OPENED AAPL",
            "FILL SELL AAPL",
            "TRADE_CLOSED AAPL",
        ]
    );
    assert!(lines.iter().all(|f| f["env"] == "PAPER"), "{lines:?}");
    let closed = lines.last().unwrap();
    assert_eq!(closed["exit_reason"], "TARGET");
    assert!(closed["net_cad"].as_str().is_some_and(|n| !n.is_empty()));
}
