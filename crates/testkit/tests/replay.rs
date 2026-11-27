//! Stage 5's B20: a built day replays to the same result twice (Doc 13, 13.5). The replay subscribes to each stock,
//! merges the feed's events in time order, moves the test clock to each event and records what it saw at what time.
use chrono::{DateTime, TimeZone, Utc};
use domain::{Clock, MarketEvent, Symbol};
use ports::MarketDataFeed;
use std::sync::Arc;
use testkit::{DaySpec, ScriptedFeed, SymbolSpec, TestClock};

fn spec() -> DaySpec {
    DaySpec {
        // 25 Nov 2026, a full session: 9:30 to 16:00 New York time.
        open: Utc.with_ymd_and_hms(2026, 11, 25, 14, 30, 0).unwrap(),
        close: Utc.with_ymd_and_hms(2026, 11, 25, 21, 0, 0).unwrap(),
        bar_seconds: 60,
        seed: 0x2026_1125,
        symbols: ["AAPL", "MSFT", "NVDA", "SPY"]
            .iter()
            .zip([19_000, 41_000, 15_000, 60_000])
            .map(|(s, c)| SymbolSpec::new(s, c))
            .collect(),
    }
}

async fn replay(spec: &DaySpec) -> Vec<(DateTime<Utc>, MarketEvent)> {
    let day = spec.build();
    let feed = ScriptedFeed::from_day(&day);
    let clock = Arc::new(TestClock::at(spec.open));
    let symbols: Vec<Symbol> = spec.symbols.iter().map(|s| s.symbol.clone()).collect();
    let mut events = Vec::new();
    for (i, s) in symbols.iter().enumerate() {
        let mut rx = feed.subscribe(s).await.unwrap();
        while let Some(e) = rx.recv().await {
            events.push((e.at(), i, events.len(), e));
        }
    }
    // By time, then by the stock's place in the list, then in the order the feed sent them.
    events.sort_by_key(|(at, i, n, _)| (*at, *i, *n));
    let mut seen = Vec::new();
    for (at, _, _, e) in events {
        clock.advance_to(at);
        seen.push((clock.now(), e));
    }
    seen
}

#[tokio::test]
async fn a_built_day_replays_to_the_same_result_twice() {
    let s = spec();
    let first = replay(&s).await;
    let second = replay(&s).await;
    assert_eq!(
        first.len(),
        4 * 390 * 2,
        "a bar and a quote a minute for each stock"
    );
    assert_eq!(first, second);
    assert!(first.windows(2).all(|w| w[0].0 <= w[1].0));
    assert!(
        first.iter().all(|(seen_at, e)| *seen_at == e.at()),
        "each event seen at its own time"
    );
    assert_eq!(first.last().unwrap().0, s.close);
    // The replay sees what the day holds, in the day's own order.
    assert_eq!(
        first.iter().map(|(_, e)| e.clone()).collect::<Vec<_>>(),
        s.build().events
    );
}
