//! The running hub on a scripted feed, history and store: what reaches the engines, what reaches the store and when,
//! how a store outage and a failed backfill are survived, and how it stops. Time is tokio's paused clock, so a
//! minute of the hub takes no time.

use chrono::{DateTime, Duration, TimeZone, Utc};
use domain::{Bar, GapReason, MarketEvent, PriceLabel, Quote, Symbol};
use marketdata::hub::GapKey;
use marketdata::{Batch, Clock, HubEvent, Settings, Sink, SinkError};
use ops::health::Status;
use ports::{FeedError, HistorySource, MarketDataFeed};
use rust_decimal::Decimal;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use tokio::time::Instant;

const T0: i64 = 1_796_049_060_000;

fn t0() -> DateTime<Utc> {
    Utc.timestamp_millis_opt(T0).unwrap()
}

fn sym(s: &str) -> Symbol {
    Symbol::new(s).unwrap()
}

fn quote(s: &str) -> MarketEvent {
    MarketEvent::Quote(Quote {
        symbol: sym(s),
        bid: Decimal::from(10),
        ask: Decimal::from(11),
        bid_size: Decimal::ONE,
        ask_size: Decimal::ONE,
        last: None,
        at: t0(),
        label: PriceLabel::Live,
    })
}

fn bar(s: &str, start_s: i64, seconds: u32) -> Bar {
    Bar {
        symbol: sym(s),
        start: t0() + Duration::seconds(start_s),
        seconds,
        open: Decimal::from(10),
        high: Decimal::from(11),
        low: Decimal::from(9),
        close: Decimal::from(10),
        volume: Decimal::from(100),
        label: PriceLabel::Live,
    }
}

fn gap(s: &str, from_s: i64, to_s: i64) -> MarketEvent {
    MarketEvent::Gap {
        symbol: sym(s),
        from: t0() + Duration::seconds(from_s),
        to: t0() + Duration::seconds(to_s),
        reason: GapReason::LinkLost,
    }
}

/// A feed whose subscriptions the test drives; `REFUSED` is refused.
#[derive(Default)]
struct Feed {
    senders: Mutex<HashMap<Symbol, mpsc::Sender<MarketEvent>>>,
    unsubscribed: Mutex<Vec<Symbol>>,
}

impl Feed {
    fn sender(&self, s: &str) -> mpsc::Sender<MarketEvent> {
        self.senders.lock().unwrap()[&sym(s)].clone()
    }
}

impl MarketDataFeed for Feed {
    async fn subscribe(&self, symbol: &Symbol) -> Result<mpsc::Receiver<MarketEvent>, FeedError> {
        if symbol.as_str() == "REFUSED" {
            return Err(FeedError("no security definition".into()));
        }
        let (tx, rx) = mpsc::channel(200_000);
        self.senders.lock().unwrap().insert(symbol.clone(), tx);
        Ok(rx)
    }

    async fn unsubscribe(&self, symbol: &Symbol) {
        self.senders.lock().unwrap().remove(symbol);
        self.unsubscribed.lock().unwrap().push(symbol.clone());
    }
}

/// One history request: the instrument, its range, and when it came.
type Asked = (Symbol, DateTime<Utc>, DateTime<Utc>, Instant);

/// History that takes `delay` to answer, fails its first `fail` requests, then gives one bar per minute of the range.
#[derive(Default)]
struct History {
    delay: std::time::Duration,
    fail: AtomicUsize,
    asked: Mutex<Vec<Asked>>,
}

impl HistorySource for History {
    async fn minute_bars(
        &self,
        symbol: &Symbol,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Vec<Bar>, FeedError> {
        self.asked
            .lock()
            .unwrap()
            .push((symbol.clone(), from, to, Instant::now()));
        tokio::time::sleep(self.delay).await;
        if self
            .fail
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            return Err(FeedError("pacing violation".into()));
        }
        let mut bars = Vec::new();
        let mut t = from;
        while t < to {
            bars.push(Bar {
                start: t,
                label: PriceLabel::Historical,
                ..bar(symbol.as_str(), 0, 60)
            });
            t += Duration::minutes(1);
        }
        Ok(bars)
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Call {
    Write(Batch),
    Backfilled(GapKey, Vec<Bar>),
}

/// A store that refuses its first `fail` writes and records every call it takes, in order.
#[derive(Default)]
struct Store {
    fail: AtomicUsize,
    calls: Mutex<Vec<Call>>,
}

impl Store {
    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }

    fn written(&self) -> Batch {
        let mut all = Batch::default();
        for c in self.calls() {
            if let Call::Write(b) = c {
                all.bars_5s.extend(b.bars_5s);
                all.bars_1m.extend(b.bars_1m);
                all.gaps.extend(b.gaps);
            }
        }
        all
    }
}

impl Sink for Store {
    async fn write(&self, batch: &Batch) -> Result<(), SinkError> {
        if self
            .fail
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            return Err(SinkError("login failed".into()));
        }
        self.calls.lock().unwrap().push(Call::Write(batch.clone()));
        Ok(())
    }

    async fn backfilled(&self, key: GapKey, bars: &[Bar]) -> Result<(), SinkError> {
        self.calls
            .lock()
            .unwrap()
            .push(Call::Backfilled(key, bars.to_vec()));
        Ok(())
    }
}

/// T0 plus tokio's (paused) time since the test began; always regular hours.
fn clock() -> Clock {
    let start = Instant::now();
    Arc::new(move || (T0 + start.elapsed().as_millis() as i64, true))
}

struct Running {
    feed: Arc<Feed>,
    history: Arc<History>,
    store: Arc<Store>,
    handle: marketdata::Handle,
    task: tokio::task::JoinHandle<marketdata::Counts>,
    out: mpsc::Receiver<HubEvent>,
}

fn start(history: History, store: Store) -> Running {
    let (feed, history, store) = (
        Arc::new(Feed::default()),
        Arc::new(history),
        Arc::new(store),
    );
    let (tx, out) = mpsc::channel(1024);
    let (handle, task) = marketdata::start(
        feed.clone(),
        history.clone(),
        store.clone(),
        Settings::default(),
        clock(),
        tx,
    );
    Running {
        feed,
        history,
        store,
        handle,
        task,
        out,
    }
}

impl Running {
    /// Everything the engines get in the next `secs` seconds, without the health reports.
    async fn events_for(&mut self, secs: u64) -> (Vec<HubEvent>, Vec<Status>) {
        let until = Instant::now() + std::time::Duration::from_secs(secs);
        let (mut events, mut health) = (Vec::new(), Vec::new());
        loop {
            match tokio::time::timeout_at(until, self.out.recv()).await {
                Ok(Some(HubEvent::Health(s))) => health.push(s),
                Ok(Some(e)) => events.push(e),
                Ok(None) | Err(_) => return (events, health),
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn the_universe_is_followed_and_prices_reach_the_engines_and_bars_the_store_once_a_second() {
    let mut r = start(History::default(), Store::default());
    let f = r
        .handle
        .universe(vec![sym("AAPL"), sym("MSFT"), sym("REFUSED")])
        .await
        .unwrap();
    assert_eq!(f.added, vec![sym("AAPL"), sym("MSFT")]);
    assert_eq!(
        f.refused,
        vec![(sym("REFUSED"), "no security definition".to_string())]
    );

    let aapl = r.feed.sender("AAPL");
    aapl.send(quote("AAPL")).await.unwrap();
    for i in 0..12 {
        aapl.send(MarketEvent::Bar(bar("AAPL", i * 5, 5)))
            .await
            .unwrap();
    }
    aapl.send(MarketEvent::Bar(bar("AAPL", 0, 60)))
        .await
        .unwrap();
    let (events, health) = r.events_for(2).await;
    assert_eq!(
        events,
        vec![
            HubEvent::Quote(match quote("AAPL") {
                MarketEvent::Quote(q) => q,
                _ => unreachable!(),
            }),
            HubEvent::Bar(bar("AAPL", 0, 60))
        ]
    );
    assert!(
        !health.is_empty(),
        "the MarketData check comes every second"
    );

    // Written together on the second, not one by one.
    let writes: Vec<Batch> = r
        .store
        .calls()
        .into_iter()
        .map(|c| match c {
            Call::Write(b) => b,
            c => panic!("{c:?}"),
        })
        .collect();
    assert_eq!(writes.len(), 1, "{writes:?}");
    assert_eq!(writes[0].bars_5s.len(), 12);
    assert_eq!(writes[0].bars_1m, vec![bar("AAPL", 0, 60)]);

    // One followed aside takes a line, and one that is a stock too takes no second.
    let f = r
        .handle
        .universe_and(
            vec![sym("AAPL"), sym("MSFT")],
            vec![sym("SPY"), sym("AAPL")],
        )
        .await
        .unwrap();
    assert_eq!((f.added, f.removed), (vec![sym("SPY")], vec![]));
    let f = r
        .handle
        .universe(vec![sym("AAPL"), sym("MSFT")])
        .await
        .unwrap();
    assert_eq!(f.removed, vec![sym("SPY")]);
    r.feed.unsubscribed.lock().unwrap().clear();

    // A smaller universe gives MSFT's line back; a bigger one than the budget is refused whole.
    let f = r.handle.universe(vec![sym("AAPL")]).await.unwrap();
    assert_eq!(f.removed, vec![sym("MSFT")]);
    assert_eq!(*r.feed.unsubscribed.lock().unwrap(), vec![sym("MSFT")]);
    let too_many: Vec<Symbol> = (0..91).map(|i| sym(&format!("S{i}"))).collect();
    let e = r.handle.universe(too_many).await.unwrap_err();
    assert_eq!((e.wanted, e.max), (91, 90));
    assert_eq!(
        r.feed.senders.lock().unwrap().len(),
        1,
        "nothing was subscribed"
    );

    // Dropping the handle stops the hub: every line given back, the counts returned.
    drop(r.handle);
    let counts = r.task.await.unwrap();
    assert_eq!(counts.written, 13);
    assert_eq!(counts.write_failures, 0);
    assert_eq!(
        *r.feed.unsubscribed.lock().unwrap(),
        vec![sym("MSFT"), sym("AAPL")]
    );
}

#[tokio::test(start_paused = true)]
async fn the_feed_is_well_without_the_prices_of_one_followed_aside() {
    let mut r = start(History::default(), Store::default());
    r.handle
        .universe_and(vec![sym("AAPL")], vec![sym("SPY")])
        .await
        .unwrap();
    // AAPL's prices come every second and SPY's never do.
    let aapl = r.feed.sender("AAPL");
    let (mut events, mut health) = (Vec::new(), Vec::new());
    for _ in 0..15 {
        aapl.send(quote("AAPL")).await.unwrap();
        let (e, h) = r.events_for(1).await;
        events.extend(e);
        health.extend(h);
    }
    assert!(events.contains(&HubEvent::Stale(sym("SPY"))), "{events:?}");
    assert_eq!(health.last(), Some(&Status::Healthy), "{health:?}");

    // As a stock you trade, it holds the feed.
    r.handle
        .universe(vec![sym("AAPL"), sym("SPY")])
        .await
        .unwrap();
    aapl.send(quote("AAPL")).await.unwrap();
    let (_, health) = r.events_for(1).await;
    assert!(
        matches!(health.last(), Some(Status::Degraded(m)) if m.contains("SPY")),
        "{health:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_gap_is_stored_before_its_backfill_and_the_backfill_brings_the_stock_back() {
    let history = History {
        delay: std::time::Duration::from_secs(3),
        ..History::default()
    };
    let mut r = start(history, Store::default());
    r.handle.universe(vec![sym("AAPL")]).await.unwrap();
    let aapl = r.feed.sender("AAPL");
    aapl.send(quote("AAPL")).await.unwrap();
    aapl.send(gap("AAPL", 0, 180)).await.unwrap();
    let (events, health) = r.events_for(2).await;
    assert!(events.contains(&HubEvent::Stale(sym("AAPL"))), "{events:?}");
    assert!(
        health
            .iter()
            .any(|s| matches!(s, Status::Degraded(m) if m.contains("AAPL"))),
        "{health:?}"
    );

    assert_eq!(
        r.store.calls().len(),
        1,
        "the gap's row, while the history is asked"
    );
    r.events_for(2).await;
    let calls = r.store.calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    let Call::Write(b) = &calls[0] else {
        panic!("{calls:?}")
    };
    assert_eq!(b.gaps.len(), 1);
    assert_eq!(b.gaps[0].reason, GapReason::LinkLost);
    let Call::Backfilled(key, bars) = &calls[1] else {
        panic!("{calls:?}")
    };
    assert_eq!(*key, b.gaps[0].key);
    assert_eq!(bars.len(), 3, "three minutes of history");
    assert!(bars.iter().all(|b| b.label == PriceLabel::Historical));

    // Backfilled and quoting: only healthy again.
    aapl.send(quote("AAPL")).await.unwrap();
    let (_, health) = r.events_for(2).await;
    assert_eq!(health.last(), Some(&Status::Healthy));
    drop(r.handle);
    let counts = r.task.await.unwrap();
    assert_eq!((counts.backfills, counts.backfill_failures), (1, 0));
}

#[tokio::test(start_paused = true)]
async fn a_store_outage_loses_nothing_and_a_gap_waits_for_its_row_before_the_backfill() {
    let store = Store::default();
    store.fail.store(3, Ordering::SeqCst);
    let mut r = start(History::default(), store);
    r.handle.universe(vec![sym("AAPL")]).await.unwrap();
    let aapl = r.feed.sender("AAPL");
    for i in 0..12 {
        aapl.send(MarketEvent::Bar(bar("AAPL", i * 5, 5)))
            .await
            .unwrap();
    }
    aapl.send(gap("AAPL", 60, 120)).await.unwrap();
    // One refusal for the gap's flush and one a second for two seconds; then the store is back.
    r.events_for(1).await;
    assert!(
        r.history.asked.lock().unwrap().is_empty(),
        "no backfill before the gap's row"
    );
    assert!(r.store.calls().is_empty());
    r.events_for(3).await;
    let calls = r.store.calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    let Call::Write(b) = &calls[0] else {
        panic!("{calls:?}")
    };
    assert_eq!((b.bars_5s.len(), b.gaps.len()), (12, 1), "all of it, once");
    assert!(matches!(&calls[1], Call::Backfilled(k, _) if *k == b.gaps[0].key));
    assert_eq!(r.store.written().bars_5s.len(), 12);
    drop(r.handle);
    let counts = r.task.await.unwrap();
    assert_eq!(
        (counts.written, counts.write_failures, counts.dropped),
        (13, 3, 0)
    );
}

#[tokio::test(start_paused = true)]
async fn a_failed_backfill_is_tried_again_a_minute_later() {
    let history = History::default();
    history.fail.store(1, Ordering::SeqCst);
    let mut r = start(history, Store::default());
    r.handle.universe(vec![sym("AAPL")]).await.unwrap();
    let aapl = r.feed.sender("AAPL");
    aapl.send(gap("AAPL", 0, 60)).await.unwrap();
    // Keep the stock quoting so only the gap blocks it.
    for _ in 0..70 {
        aapl.send(quote("AAPL")).await.unwrap();
        r.events_for(1).await;
    }
    let asked = r.history.asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 2, "{asked:?}");
    let wait = asked[1].3 - asked[0].3;
    assert!(
        (std::time::Duration::from_secs(60)..std::time::Duration::from_secs(63)).contains(&wait),
        "{wait:?}"
    );
    assert!(matches!(r.store.calls().last(), Some(Call::Backfilled(_, b)) if b.len() == 1));
    drop(r.handle);
    let counts = r.task.await.unwrap();
    assert_eq!((counts.backfills, counts.backfill_failures), (1, 1));
}

#[tokio::test(start_paused = true)]
async fn a_long_store_outage_drops_the_oldest_five_second_bars_and_keeps_every_gap() {
    let store = Store::default();
    store.fail.store(usize::MAX, Ordering::SeqCst);
    let mut r = start(History::default(), store);
    r.handle.universe(vec![sym("AAPL")]).await.unwrap();
    let aapl = r.feed.sender("AAPL");
    let n = marketdata::run::MAX_PENDING as i64 + 10;
    for i in 0..n {
        aapl.send(MarketEvent::Bar(bar("AAPL", i * 5, 5)))
            .await
            .unwrap();
    }
    aapl.send(gap("AAPL", 0, 60)).await.unwrap();
    r.events_for(2).await;
    r.store.fail.store(0, Ordering::SeqCst);
    r.events_for(2).await;
    let w = r.store.written();
    assert_eq!(w.gaps.len(), 1);
    assert_eq!(w.bars_5s.len() + w.gaps.len(), marketdata::run::MAX_PENDING);
    assert_eq!(
        w.bars_5s[0].start,
        t0() + Duration::seconds(11 * 5),
        "the oldest went first"
    );
    drop(r.handle);
    let counts = r.task.await.unwrap();
    assert_eq!(counts.dropped, 11);
}

#[tokio::test(start_paused = true)]
async fn the_hub_stops_when_the_engines_stop_listening() {
    let r = start(History::default(), Store::default());
    r.handle.universe(vec![sym("AAPL")]).await.unwrap();
    drop(r.out);
    r.feed.sender("AAPL").send(quote("AAPL")).await.unwrap();
    let counts = tokio::time::timeout(std::time::Duration::from_secs(5), r.task)
        .await
        .expect("stopped")
        .unwrap();
    assert_eq!(counts, marketdata::Counts::default());
    assert_eq!(*r.feed.unsubscribed.lock().unwrap(), vec![sym("AAPL")]);
}
