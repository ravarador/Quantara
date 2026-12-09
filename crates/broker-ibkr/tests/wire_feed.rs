//! The market data feed ([`IbkrFeed`]) through the real ibapi client against a stand-in IB Gateway on 127.0.0.1 that
//! speaks IBKR's wire protocol (protobuf frames, server version 222): the requests it sends (client id 12, one
//! streaming request per instrument with generic tick 375, the cancels, the history request) and what it makes of
//! the ticks, codes and bars a Gateway sends back.
//!
//! The stand-in listens on a port the system picks, never 4001 or 4002, so nothing can reach IBKR, and every test
//! checks that no order message was ever sent. How a real Gateway behaves is the Paper test plan (Doc 8, 8.14).

use broker_ibkr::feed::{Clock, IbkrFeed};
use broker_ibkr::live_gateway::rate_limiter;
use broker_ibkr::paper;
use chrono::{DateTime, Duration as Span, TimeZone, Utc};
use domain::{Bar, GapReason, MarketEvent, PriceLabel, Symbol};
use ports::{HistorySource, MarketDataFeed};
use prost::Message;
use rust_decimal::Decimal;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

// ---- IBKR's protobuf messages, only the fields used here (tags as in ibapi 5.8.0's protobuf.rs) -------------------

#[derive(Clone, PartialEq, Message)]
struct PContract {
    #[prost(int32, optional, tag = "1")]
    con_id: Option<i32>,
    #[prost(string, optional, tag = "2")]
    symbol: Option<String>,
    #[prost(string, optional, tag = "3")]
    sec_type: Option<String>,
    #[prost(string, optional, tag = "8")]
    exchange: Option<String>,
    #[prost(string, optional, tag = "10")]
    currency: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct PMarketDataRequest {
    #[prost(int32, optional, tag = "1")]
    req_id: Option<i32>,
    #[prost(message, optional, tag = "2")]
    contract: Option<PContract>,
    #[prost(string, optional, tag = "3")]
    generic_tick_list: Option<String>,
    #[prost(bool, optional, tag = "4")]
    snapshot: Option<bool>,
}

#[derive(Clone, PartialEq, Message)]
struct PReqId {
    #[prost(int32, optional, tag = "1")]
    req_id: Option<i32>,
}

#[derive(Clone, PartialEq, Message)]
struct PHistoricalDataRequest {
    #[prost(int32, optional, tag = "1")]
    req_id: Option<i32>,
    #[prost(message, optional, tag = "2")]
    contract: Option<PContract>,
    #[prost(string, optional, tag = "3")]
    end_date_time: Option<String>,
    #[prost(string, optional, tag = "4")]
    bar_size_setting: Option<String>,
    #[prost(string, optional, tag = "5")]
    duration: Option<String>,
    #[prost(bool, optional, tag = "6")]
    use_rth: Option<bool>,
    #[prost(string, optional, tag = "7")]
    what_to_show: Option<String>,
    #[prost(bool, optional, tag = "9")]
    keep_up_to_date: Option<bool>,
}

#[derive(Clone, PartialEq, Message)]
struct PHistoricalDataBar {
    #[prost(string, optional, tag = "1")]
    date: Option<String>,
    #[prost(double, optional, tag = "2")]
    open: Option<f64>,
    #[prost(double, optional, tag = "3")]
    high: Option<f64>,
    #[prost(double, optional, tag = "4")]
    low: Option<f64>,
    #[prost(double, optional, tag = "5")]
    close: Option<f64>,
    #[prost(string, optional, tag = "6")]
    volume: Option<String>,
    #[prost(string, optional, tag = "7")]
    wap: Option<String>,
    #[prost(int32, optional, tag = "8")]
    bar_count: Option<i32>,
}

#[derive(Clone, PartialEq, Message)]
struct PHistoricalData {
    #[prost(int32, optional, tag = "1")]
    req_id: Option<i32>,
    #[prost(message, repeated, tag = "2")]
    bars: Vec<PHistoricalDataBar>,
}

#[derive(Clone, PartialEq, Message)]
struct PHistoricalDataEnd {
    #[prost(int32, optional, tag = "1")]
    req_id: Option<i32>,
    #[prost(string, optional, tag = "2")]
    start: Option<String>,
    #[prost(string, optional, tag = "3")]
    end: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct PTickPrice {
    #[prost(int32, optional, tag = "1")]
    req_id: Option<i32>,
    #[prost(int32, optional, tag = "2")]
    tick_type: Option<i32>,
    #[prost(double, optional, tag = "3")]
    price: Option<f64>,
    #[prost(string, optional, tag = "4")]
    size: Option<String>,
    #[prost(int32, optional, tag = "5")]
    attr_mask: Option<i32>,
}

#[derive(Clone, PartialEq, Message)]
struct PTickSize {
    #[prost(int32, optional, tag = "1")]
    req_id: Option<i32>,
    #[prost(int32, optional, tag = "2")]
    tick_type: Option<i32>,
    #[prost(string, optional, tag = "3")]
    size: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct PTickString {
    #[prost(int32, optional, tag = "1")]
    req_id: Option<i32>,
    #[prost(int32, optional, tag = "2")]
    tick_type: Option<i32>,
    #[prost(string, optional, tag = "3")]
    value: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct PRealTimeBarsRequest {
    #[prost(int32, optional, tag = "1")]
    req_id: Option<i32>,
    #[prost(message, optional, tag = "2")]
    contract: Option<PContract>,
    #[prost(int32, optional, tag = "3")]
    bar_size: Option<i32>,
    #[prost(string, optional, tag = "4")]
    what_to_show: Option<String>,
    #[prost(bool, optional, tag = "5")]
    use_rth: Option<bool>,
}

#[derive(Clone, PartialEq, Message)]
struct PRealTimeBarTick {
    #[prost(int32, optional, tag = "1")]
    req_id: Option<i32>,
    #[prost(int64, optional, tag = "2")]
    time: Option<i64>,
    #[prost(double, optional, tag = "3")]
    open: Option<f64>,
    #[prost(double, optional, tag = "4")]
    high: Option<f64>,
    #[prost(double, optional, tag = "5")]
    low: Option<f64>,
    #[prost(double, optional, tag = "6")]
    close: Option<f64>,
    #[prost(string, optional, tag = "7")]
    volume: Option<String>,
    #[prost(string, optional, tag = "8")]
    wap: Option<String>,
    #[prost(int32, optional, tag = "9")]
    count: Option<i32>,
}

#[derive(Clone, PartialEq, Message)]
struct PNextValidId {
    #[prost(int32, optional, tag = "1")]
    order_id: Option<i32>,
}

#[derive(Clone, PartialEq, Message)]
struct PCurrentTimeInMillis {
    #[prost(int64, optional, tag = "1")]
    current_time_in_millis: Option<i64>,
}

#[derive(Clone, PartialEq, Message)]
struct PManagedAccounts {
    #[prost(string, optional, tag = "1")]
    accounts_list: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct PError {
    #[prost(int32, optional, tag = "1")]
    id: Option<i32>,
    #[prost(int64, optional, tag = "2")]
    error_time: Option<i64>,
    #[prost(int32, optional, tag = "3")]
    error_code: Option<i32>,
    #[prost(string, optional, tag = "4")]
    error_msg: Option<String>,
}

// Message ids, as ibapi 5.8.0's messages.rs numbers them; a protobuf frame carries the id plus 200.
const PROTOBUF: i32 = 200;
const IN_TICK_PRICE: i32 = 1;
const IN_TICK_SIZE: i32 = 2;
const IN_ERROR: i32 = 4;
const IN_NEXT_VALID_ID: i32 = 9;
const IN_MANAGED_ACCOUNTS: i32 = 15;
const IN_HISTORICAL_DATA: i32 = 17;
const IN_TICK_STRING: i32 = 46;
const IN_HISTORICAL_DATA_END: i32 = 108;
const IN_REAL_TIME_BARS: i32 = 50;
const IN_CURRENT_TIME_IN_MILLIS: i32 = 109;
const OUT_REQ_CURRENT_TIME_IN_MILLIS: i32 = 105;
const OUT_REQ_MKT_DATA: i32 = 1;
const OUT_CANCEL_MKT_DATA: i32 = 2;
const OUT_REQ_HISTORICAL_DATA: i32 = 20;
const OUT_MANAGED_ACCOUNTS: i32 = 17;
const OUT_START_API: i32 = 71;
const OUT_REQ_REAL_TIME_BARS: i32 = 50;
const OUT_CANCEL_REAL_TIME_BARS: i32 = 51;
/// Every message that places, changes or cancels an order, or exercises one: none may ever be sent.
const ORDER_MESSAGES: [i32; 4] = [3, 4, 21, 58];

// IBKR's tick types (ibapi's tick_types.rs).
const BID_SIZE: i32 = 0;
const BID: i32 = 1;
const ASK: i32 = 2;
const ASK_SIZE: i32 = 3;
const RT_TRD_VOLUME: i32 = 77;

fn frame(id: i32, m: &impl Message) -> Vec<u8> {
    let body = m.encode_to_vec();
    let mut f = Vec::with_capacity(8 + body.len());
    f.extend_from_slice(&((body.len() + 4) as u32).to_be_bytes());
    f.extend_from_slice(&(id + PROTOBUF).to_be_bytes());
    f.extend_from_slice(&body);
    f
}

// ---- The stand-in Gateway ---------------------------------------------------------------------------------------

#[derive(Default)]
struct Book {
    client_id: Option<i32>,
    /// Every request, by message id, in order.
    requests: Vec<i32>,
    market_data: Vec<PMarketDataRequest>,
    cancels: Vec<i32>,
    history: Vec<(Instant, PHistoricalDataRequest)>,
    /// The bars every history request is answered with.
    history_bars: Vec<PHistoricalDataBar>,
    realtime: Vec<PRealTimeBarsRequest>,
    realtime_cancels: Vec<i32>,
    /// What the stand-in's clock says, in Unix milliseconds, when asked for its time.
    server_ms: i64,
    /// How out of date each of the next answers to that is, in milliseconds, first asked first; none once used up.
    server_ages: std::collections::VecDeque<i64>,
}

struct StandIn {
    addr: String,
    book: Arc<Mutex<Book>>,
    push: mpsc::UnboundedSender<Vec<u8>>,
}

impl StandIn {
    fn send(&self, f: Vec<u8>) {
        self.push.send(f).unwrap();
    }

    /// The request id of the latest market data request for `symbol`.
    fn req_id(&self, symbol: &str) -> i32 {
        self.book
            .lock()
            .unwrap()
            .market_data
            .iter()
            .rev()
            .find(|r| r.contract.as_ref().and_then(|c| c.symbol.as_deref()) == Some(symbol))
            .and_then(|r| r.req_id)
            .unwrap_or_else(|| panic!("no request for {symbol}"))
    }

    fn price(&self, req: i32, tick_type: i32, price: f64) {
        self.send(frame(
            IN_TICK_PRICE,
            &PTickPrice {
                req_id: Some(req),
                tick_type: Some(tick_type),
                price: Some(price),
                size: None,
                attr_mask: Some(0),
            },
        ));
    }

    fn size(&self, req: i32, tick_type: i32, size: &str) {
        self.send(frame(
            IN_TICK_SIZE,
            &PTickSize {
                req_id: Some(req),
                tick_type: Some(tick_type),
                size: Some(size.into()),
            },
        ));
    }

    fn trade(&self, req: i32, text: String) {
        self.send(frame(
            IN_TICK_STRING,
            &PTickString {
                req_id: Some(req),
                tick_type: Some(RT_TRD_VOLUME),
                value: Some(text),
            },
        ));
    }

    /// One of IBKR's 5-second bars on real-time bars request `req`.
    fn rt_bar(&self, req: i32, at: DateTime<Utc>, ohlc: [f64; 4], volume: &str) {
        self.send(frame(
            IN_REAL_TIME_BARS,
            &PRealTimeBarTick {
                req_id: Some(req),
                time: Some(at.timestamp()),
                open: Some(ohlc[0]),
                high: Some(ohlc[1]),
                low: Some(ohlc[2]),
                close: Some(ohlc[3]),
                volume: Some(volume.into()),
                wap: Some(ohlc[3].to_string()),
                count: Some(3),
            },
        ));
    }

    fn code(&self, id: i32, code: i32, text: &str) {
        self.send(frame(
            IN_ERROR,
            &PError {
                id: Some(id),
                error_time: None,
                error_code: Some(code),
                error_msg: Some(text.into()),
            },
        ));
    }

    fn no_orders(&self) {
        let b = self.book.lock().unwrap();
        let sent: Vec<_> = b
            .requests
            .iter()
            .filter(|r| ORDER_MESSAGES.contains(r))
            .collect();
        assert!(sent.is_empty(), "order messages were sent: {sent:?}");
    }
}

async fn stand_in() -> StandIn {
    stand_in_at("127.0.0.1:0").await
}

/// The stand-in on `bind`. It serves every connection; what the test pushes goes to the first one still open.
async fn stand_in_at(bind: &str) -> StandIn {
    let listener = TcpListener::bind(bind).await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let book = Arc::new(Mutex::new(Book::default()));
    let (push, pushed) = mpsc::unbounded_channel::<Vec<u8>>();
    let pushed = Arc::new(tokio::sync::Mutex::new(pushed));
    let shared = book.clone();
    tokio::spawn(async move {
        loop {
            let Ok((sock, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(serve(sock, shared.clone(), pushed.clone()));
        }
    });
    StandIn { addr, book, push }
}

async fn serve(
    sock: tokio::net::TcpStream,
    shared: Arc<Mutex<Book>>,
    pushed: Arc<tokio::sync::Mutex<mpsc::UnboundedReceiver<Vec<u8>>>>,
) {
    {
        let (mut rd, mut wr) = sock.into_split();
        let (out, mut outq) = mpsc::unbounded_channel::<Vec<u8>>();
        let writer = tokio::spawn(async move {
            // The first connection takes what the test pushes; a later one, while it is open, only its answers.
            let mut pushed = pushed.try_lock_owned().ok();
            loop {
                let f = match pushed.as_mut() {
                    Some(p) => tokio::select! {
                        f = outq.recv() => f,
                        f = p.recv() => f,
                    },
                    None => outq.recv().await,
                };
                let Some(f) = f else { break };
                if wr.write_all(&f).await.is_err() {
                    break;
                }
            }
        });

        // The handshake: "API\0", then the client's version range; the reply is the server version and time.
        let mut magic = [0u8; 4];
        rd.read_exact(&mut magic).await.unwrap();
        assert_eq!(&magic, b"API\0");
        let len = rd.read_u32().await.unwrap() as usize;
        let mut range = vec![0u8; len];
        rd.read_exact(&mut range).await.unwrap();
        let ack = "222\x0020261130 09:31:00 America/New_York\0";
        let mut f = (ack.len() as u32).to_be_bytes().to_vec();
        f.extend_from_slice(ack.as_bytes());
        out.send(f).unwrap();

        while let Ok(len) = rd.read_u32().await {
            let mut body = vec![0u8; len as usize];
            if rd.read_exact(&mut body).await.is_err() {
                break;
            }
            let id = i32::from_be_bytes(body[..4].try_into().unwrap());
            let id = if id > PROTOBUF { id - PROTOBUF } else { id };
            let payload = &body[4..];
            let mut b = shared.lock().unwrap();
            b.requests.push(id);
            let send = |f: Vec<u8>| {
                let _ = out.send(f);
            };
            match id {
                OUT_START_API => {
                    b.client_id = PReqId::decode(payload).unwrap().req_id;
                    send(frame(IN_NEXT_VALID_ID, &PNextValidId { order_id: Some(1) }));
                    send(frame(
                        IN_MANAGED_ACCOUNTS,
                        &PManagedAccounts {
                            accounts_list: Some("DU4200002".into()),
                        },
                    ));
                }
                OUT_MANAGED_ACCOUNTS => send(frame(
                    IN_MANAGED_ACCOUNTS,
                    &PManagedAccounts {
                        accounts_list: Some("DU4200002".into()),
                    },
                )),
                OUT_REQ_MKT_DATA => b
                    .market_data
                    .push(PMarketDataRequest::decode(payload).unwrap()),
                OUT_CANCEL_MKT_DATA => b
                    .cancels
                    .push(PReqId::decode(payload).unwrap().req_id.unwrap()),
                OUT_REQ_REAL_TIME_BARS => b
                    .realtime
                    .push(PRealTimeBarsRequest::decode(payload).unwrap()),
                OUT_CANCEL_REAL_TIME_BARS => {
                    b.realtime_cancels
                        .push(PReqId::decode(payload).unwrap().req_id.unwrap());
                }
                OUT_REQ_CURRENT_TIME_IN_MILLIS => send(frame(
                    IN_CURRENT_TIME_IN_MILLIS,
                    &PCurrentTimeInMillis {
                        current_time_in_millis: Some(
                            b.server_ms - b.server_ages.pop_front().unwrap_or(0),
                        ),
                    },
                )),
                OUT_REQ_HISTORICAL_DATA => {
                    let r = PHistoricalDataRequest::decode(payload).unwrap();
                    let req_id = r.req_id;
                    b.history.push((Instant::now(), r));
                    send(frame(
                        IN_HISTORICAL_DATA,
                        &PHistoricalData {
                            req_id,
                            bars: b.history_bars.clone(),
                        },
                    ));
                    send(frame(
                        IN_HISTORICAL_DATA_END,
                        &PHistoricalDataEnd {
                            req_id,
                            start: Some("20261130-14:30:00".into()),
                            end: Some("20261130-14:40:00".into()),
                        },
                    ));
                }
                _ => {}
            }
        }
        writer.abort();
    }
}

// ---- Helpers ----------------------------------------------------------------------------------------------------

/// A whole minute in market hours: 2026-11-30 14:31:00 UTC (9:31 New York).
fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 30, 14, 31, 0).unwrap()
}

fn ms(t: DateTime<Utc>) -> i64 {
    t.timestamp_millis()
}

/// The PC's clock in the tests: a start time plus real time passed, plus jumps the test makes.
struct TestClock {
    jump: Arc<AtomicI64>,
}

impl TestClock {
    fn starting(at: DateTime<Utc>) -> (TestClock, Clock) {
        let jump = Arc::new(AtomicI64::new(0));
        let j = jump.clone();
        let start = Instant::now();
        let base = ms(at);
        let clock: Clock =
            Arc::new(move || base + start.elapsed().as_millis() as i64 + j.load(Ordering::SeqCst));
        (TestClock { jump }, clock)
    }

    fn jump(&self, by: Span) {
        self.jump.fetch_add(by.num_milliseconds(), Ordering::SeqCst);
    }
}

fn sym(s: &str) -> Symbol {
    Symbol::new(s).unwrap()
}

fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}

async fn until(what: &str, mut ok: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ok() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// The next event that `pick` keeps, skipping the others; panics after 10 seconds.
async fn next_where<T>(
    rx: &mut mpsc::Receiver<MarketEvent>,
    mut pick: impl FnMut(&MarketEvent) -> Option<T>,
) -> T {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let e = tokio::time::timeout_at(deadline, rx.recv())
            .await
            .expect("timed out waiting for an event")
            .expect("the feed closed");
        if let Some(t) = pick(&e) {
            return t;
        }
    }
}

async fn connect(s: &StandIn, clock: Clock) -> IbkrFeed {
    IbkrFeed::connect_to(&s.addr, 12, rate_limiter(), clock)
        .await
        .unwrap()
}

// ---- Tests ------------------------------------------------------------------------------------------------------

#[tokio::test]
async fn it_connects_as_client_12_and_asks_for_one_stream_per_instrument() {
    let s = stand_in().await;
    let (_c, clock) = TestClock::starting(t0());
    let feed = connect(&s, clock).await;
    let h = feed.hello().await;
    assert_eq!(
        (h.server_version, h.accounts.clone()),
        (222, vec!["DU4200002".to_string()])
    );
    let _aapl = feed.subscribe(&sym("AAPL")).await.unwrap();
    let _fx = feed.subscribe(&sym("USD.CAD")).await.unwrap();
    until("both requests", || {
        s.book.lock().unwrap().market_data.len() == 2
    })
    .await;
    assert_eq!(feed.lines(), 2);
    let b = s.book.lock().unwrap();
    assert_eq!(
        b.client_id,
        Some(12),
        "the market data client id (Doc 8, 8.2)"
    );
    let mut seen: Vec<_> = b
        .market_data
        .iter()
        .map(|r| {
            let c = r.contract.clone().unwrap();
            (
                c.symbol.unwrap_or_default(),
                c.sec_type.unwrap_or_default(),
                c.exchange.unwrap_or_default(),
                c.currency.unwrap_or_default(),
                r.generic_tick_list.clone().unwrap_or_default(),
                r.snapshot.unwrap_or(false),
            )
        })
        .collect();
    seen.sort();
    assert_eq!(
        seen,
        [
            (
                "AAPL".into(),
                "STK".into(),
                "SMART".into(),
                "USD".into(),
                "375".into(),
                false
            ),
            (
                "USD".into(),
                "CASH".into(),
                "IDEALPRO".into(),
                "CAD".into(),
                String::new(),
                false
            ),
        ],
        "streaming; RT Trade Volume for the stock, quotes only for the pair"
    );
    drop(b);
    s.no_orders();
}

#[tokio::test]
async fn the_clock_skew_is_ibkr_s_time_against_ours() {
    let s = stand_in().await;
    let (_c, clock) = TestClock::starting(t0());
    let feed = connect(&s, clock.clone()).await;
    // IBKR's clock 2.5 s ahead of ours.
    s.book.lock().unwrap().server_ms = ms(t0()) + 2_500;
    let skew = feed.clock_skew_ms().await.unwrap();
    assert!((2_000..=2_500).contains(&skew), "{skew}");
    // Level with ours, give or take the time the test has taken.
    s.book.lock().unwrap().server_ms = ms(t0());
    let skew = feed.clock_skew_ms().await.unwrap();
    assert!(skew <= 500, "{skew}");
    // IB Gateway's time can be up to about a second old. Asked several times, the freshest answer is believed:
    // one reading here would have said 900 ms and gone past Degraded with the PC's 231 ms.
    let asked = |s: &StandIn| {
        s.book
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|r| **r == OUT_REQ_CURRENT_TIME_IN_MILLIS)
            .count()
    };
    let before = asked(&s);
    {
        let mut b = s.book.lock().unwrap();
        // IBKR's clock level with ours now. The stand-in's time stands still, so each later answer is given
        // the 250 ms that have passed as well: the five are 900, 100, 400, 700 and 900 ms old.
        b.server_ms = clock();
        b.server_ages = [900, 100 - 250, 400 - 500, 700 - 750, 900 - 1_000].into();
    }
    let skew = feed.clock_skew_ms().await.unwrap();
    assert_eq!(
        asked(&s) - before,
        broker_ibkr::feed::SKEW_READINGS,
        "asked that many times"
    );
    assert!(skew <= 400, "the freshest, not the first: {skew}");
    assert!(feed.is_connected());
    assert!(asked(&s) > 0);
    s.no_orders();
}

#[tokio::test]
async fn quotes_and_trades_become_our_quotes_bars_and_the_first_gap() {
    let s = stand_in().await;
    // The PC's clock starts 10 seconds before the first trade, so nothing is published early.
    let (clock_ctl, clock) = TestClock::starting(t0() - Span::seconds(10));
    let feed = connect(&s, clock).await;
    let mut rx = feed.subscribe(&sym("AAPL")).await.unwrap();
    until("the request", || {
        !s.book.lock().unwrap().market_data.is_empty()
    })
    .await;
    let req = s.req_id("AAPL");

    s.price(req, BID, 189.12);
    s.size(req, BID_SIZE, "200");
    s.price(req, ASK, 189.14);
    s.size(req, ASK_SIZE, "300");
    let q = next_where(&mut rx, |e| match e {
        MarketEvent::Quote(q) if q.ask_size == d("300") => Some(q.clone()),
        _ => None,
    })
    .await;
    assert_eq!(
        (q.bid, q.ask, q.bid_size),
        (d("189.12"), d("189.14"), d("200"))
    );
    assert_eq!(q.label, PriceLabel::Live);

    // A trade every second for two and a half minutes from 9:31:00.5, 100 shares each.
    let mut total = 50_000u64;
    for i in 0..150 {
        total += 100;
        let at = ms(t0()) + i * 1_000 + 500;
        s.trade(req, format!("189.13;100;{at};{total};189.13;false"));
    }
    // A last quote marks the end of what was sent, then the clock moves to 9:34:00 and on.
    s.price(req, BID, 189.11);
    let mut seen = Vec::new();
    next_where(&mut rx, |e| {
        seen.push(e.clone());
        matches!(e, MarketEvent::Quote(q) if q.bid == d("189.11")).then_some(())
    })
    .await;
    clock_ctl.jump(Span::seconds(200));
    // The clock publishes the rest: up to 9:33:30 with trades, then flat bars until 9:34:00 closes the third minute.
    next_where(&mut rx, |e| {
        seen.push(e.clone());
        matches!(e, MarketEvent::Bar(b) if b.seconds == 60 && b.start == t0() + Span::minutes(2))
            .then_some(())
    })
    .await;

    let mut minutes: Vec<Bar> = Vec::new();
    let mut gaps = Vec::new();
    let mut fives = 0;
    for e in seen {
        match e {
            MarketEvent::Bar(b) if b.seconds == 60 => minutes.push(b),
            MarketEvent::Bar(_) => fives += 1,
            MarketEvent::Gap {
                from, to, reason, ..
            } => gaps.push((from, to, reason)),
            _ => {}
        }
    }
    assert_eq!(
        gaps,
        [(t0(), t0() + Span::minutes(1), GapReason::Subscribed)],
        "the first minute: shares before the first tick are unknown"
    );
    assert_eq!(
        minutes
            .iter()
            .map(|m| (m.start, m.volume))
            .collect::<Vec<_>>(),
        [
            (t0() + Span::minutes(1), d("6000")),
            (t0() + Span::minutes(2), d("3000")),
        ],
        "60 trades of 100 shares, then 30 and a quiet half minute"
    );
    for m in &minutes {
        assert_eq!((m.open, m.close), (d("189.13"), d("189.13")));
        assert_eq!(m.label, PriceLabel::Live);
    }
    assert!(
        fives >= 23,
        "the 5-second bars of the complete minutes, and more: {fives}"
    );
    until("the counts", || {
        feed.stats()
            .get(&sym("AAPL"))
            .is_some_and(|st| st.trade_ticks == 150 && st.bad_trade_ticks == 0)
    })
    .await;
    s.no_orders();
}

/// IBKR's "use this kind of market data" request (reqMarketDataType).
const OUT_REQ_MARKET_DATA_TYPE: i32 = 59;
const DELAYED_BID: i32 = 66;
const DELAYED_ASK: i32 = 67;
const DELAYED_LAST: i32 = 68;
const DELAYED_VOLUME: i32 = 74;

#[tokio::test]
async fn with_delayed_prices_on_the_feed_asks_for_them_and_builds_labelled_bars() {
    let s = stand_in().await;
    let (clock_ctl, clock) = TestClock::starting(t0());
    let feed = connect(&s, clock).await.with_delayed_prices(true);
    let mut rx = feed.subscribe(&sym("AAPL")).await.unwrap();
    until("the request", || {
        s.book.lock().unwrap().market_data.len() == 1
    })
    .await;
    {
        let b = s.book.lock().unwrap();
        let (kind, data) = (
            b.requests
                .iter()
                .position(|r| *r == OUT_REQ_MARKET_DATA_TYPE),
            b.requests.iter().position(|r| *r == OUT_REQ_MKT_DATA),
        );
        assert!(
            matches!((kind, data), (Some(k), Some(d)) if k < d),
            "delayed data is asked for before the prices: {:?}",
            b.requests
        );
        assert_eq!(
            b.market_data[0].generic_tick_list.as_deref().unwrap_or(""),
            "",
            "no RT Trade Volume: delayed data has none"
        );
    }

    // IBKR says it is sending delayed prices, and does: quotes labelled delayed, and the stock is never stale.
    let req = s.req_id("AAPL");
    s.code(
        req,
        10167,
        "Requested market data is not subscribed. Displaying delayed market data.",
    );
    s.price(req, DELAYED_BID, 10.0);
    s.price(req, DELAYED_ASK, 10.02);
    let mut seen = Vec::new();
    let label = next_where(&mut rx, |e| {
        seen.push(e.clone());
        match e {
            MarketEvent::Quote(q) => Some(q.label),
            _ => None,
        }
    })
    .await;
    assert_eq!(label, PriceLabel::Delayed);

    // The day's volume and a last price, then a later 5 seconds with 300 more shares at two prices.
    s.size(req, DELAYED_VOLUME, "50000");
    s.price(req, DELAYED_LAST, 10.01);
    s.price(req, DELAYED_BID, 10.01);
    next_where(&mut rx, |e| {
        seen.push(e.clone());
        matches!(e, MarketEvent::Quote(q) if q.bid == d("10.01")).then_some(())
    })
    .await;
    clock_ctl.jump(Span::seconds(60));
    s.size(req, DELAYED_VOLUME, "50100");
    s.price(req, DELAYED_LAST, 10.03);
    s.size(req, DELAYED_VOLUME, "50300");
    s.price(req, DELAYED_LAST, 10.02);
    s.price(req, DELAYED_BID, 10.0);
    next_where(&mut rx, |e| {
        seen.push(e.clone());
        matches!(e, MarketEvent::Quote(q) if q.bid == d("10")).then_some(())
    })
    .await;
    clock_ctl.jump(Span::seconds(10));
    let bar = next_where(&mut rx, |e| {
        seen.push(e.clone());
        match e {
            MarketEvent::Bar(b) if b.seconds == 5 && b.volume == d("300") => Some(b.clone()),
            _ => None,
        }
    })
    .await;
    assert_eq!(bar.label, PriceLabel::Delayed);
    // It opens where the last one closed, since the volume tick that starts it carries no price.
    assert_eq!(
        (bar.open, bar.low, bar.high, bar.close),
        (d("10.01"), d("10.01"), d("10.03"), d("10.02"))
    );
    assert!(
        !seen.iter().any(|e| matches!(e, MarketEvent::Stale { .. })),
        "delayed prices were asked for, so they make nothing stale: {seen:?}"
    );
    s.no_orders();
}

#[tokio::test]
async fn delayed_prices_and_a_lost_link_make_the_instruments_stale() {
    let s = stand_in().await;
    let (_c, clock) = TestClock::starting(t0());
    let feed = connect(&s, clock).await;
    let mut aapl = feed.subscribe(&sym("AAPL")).await.unwrap();
    let mut msft = feed.subscribe(&sym("MSFT")).await.unwrap();
    until("both requests", || {
        s.book.lock().unwrap().market_data.len() == 2
    })
    .await;

    // 10167 on AAPL's request only: AAPL is stale, and its next quote is labelled delayed.
    let req = s.req_id("AAPL");
    s.code(
        req,
        10167,
        "Requested market data is not subscribed. Displaying delayed market data.",
    );
    next_where(&mut aapl, |e| {
        matches!(e, MarketEvent::Stale { .. }).then_some(())
    })
    .await;
    s.price(req, BID, 10.0);
    s.price(req, ASK, 10.02);
    let label = next_where(&mut aapl, |e| match e {
        MarketEvent::Quote(q) => Some(q.label),
        _ => None,
    })
    .await;
    assert_eq!(label, PriceLabel::Delayed);

    // 1100 for the whole connection: both are stale at once.
    s.code(
        -1,
        1100,
        "Connectivity between IB and Trader Workstation has been lost.",
    );
    for rx in [&mut aapl, &mut msft] {
        next_where(rx, |e| matches!(e, MarketEvent::Stale { .. }).then_some(())).await;
    }
    s.no_orders();
}

#[tokio::test]
async fn a_stock_without_a_live_data_subscription_is_stale() {
    let s = stand_in().await;
    let (_c, clock) = TestClock::starting(t0());
    let feed = connect(&s, clock).await;
    let mut aapl = feed.subscribe(&sym("AAPL")).await.unwrap();
    until("the request", || {
        s.book.lock().unwrap().market_data.len() == 1
    })
    .await;
    // As the paper Gateway sent it before the account had market data subscriptions.
    s.code(
        s.req_id("AAPL"),
        10089,
        "Requested market data requires additional subscription for API. See link in 'Market Data Connections' dialog for more details.Delayed market data is available.AAPL NASDAQ.NMS/TOP/ALL",
    );
    next_where(&mut aapl, |e| {
        matches!(e, MarketEvent::Stale { .. }).then_some(())
    })
    .await;
    s.no_orders();
}

#[tokio::test]
async fn after_1101_every_request_is_sent_again() {
    let s = stand_in().await;
    let (_c, clock) = TestClock::starting(t0());
    let feed = connect(&s, clock).await;
    let mut aapl = feed.subscribe(&sym("AAPL")).await.unwrap();
    let mut msft = feed.subscribe(&sym("MSFT")).await.unwrap();
    until("both requests", || {
        s.book.lock().unwrap().market_data.len() == 2
    })
    .await;
    let first = (s.req_id("AAPL"), s.req_id("MSFT"));

    s.code(
        -1,
        1101,
        "Connectivity between IB and TWS has been restored- data lost.",
    );
    for rx in [&mut aapl, &mut msft] {
        next_where(rx, |e| matches!(e, MarketEvent::Stale { .. }).then_some(())).await;
    }
    until("both requests again", || {
        s.book.lock().unwrap().market_data.len() == 4
    })
    .await;
    let again = (s.req_id("AAPL"), s.req_id("MSFT"));
    assert_ne!(first.0, again.0);
    assert_ne!(first.1, again.1);
    assert_eq!(feed.lines(), 2, "still one line each");

    // The new request is the one that is read.
    s.price(again.0, BID, 50.0);
    s.price(again.0, ASK, 50.01);
    let q = next_where(&mut aapl, |e| match e {
        MarketEvent::Quote(q) => Some(q.clone()),
        _ => None,
    })
    .await;
    assert_eq!((q.bid, q.ask), (d("50"), d("50.01")));

    // 1102, data kept: nothing is sent again.
    s.code(
        -1,
        1102,
        "Connectivity between IB and TWS has been restored- data maintained.",
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(s.book.lock().unwrap().market_data.len(), 4);
    s.no_orders();
}

#[tokio::test]
async fn unsubscribing_cancels_that_request_only() {
    let s = stand_in().await;
    let (_c, clock) = TestClock::starting(t0());
    let feed = connect(&s, clock).await;
    let _aapl = feed.subscribe(&sym("AAPL")).await.unwrap();
    let _msft = feed.subscribe(&sym("MSFT")).await.unwrap();
    until("both requests", || {
        s.book.lock().unwrap().market_data.len() == 2
    })
    .await;
    let (a, m) = (s.req_id("AAPL"), s.req_id("MSFT"));
    feed.unsubscribe(&sym("AAPL")).await;
    until("the cancel", || !s.book.lock().unwrap().cancels.is_empty()).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(s.book.lock().unwrap().cancels, [a]);
    assert_ne!(a, m);
    assert_eq!(feed.lines(), 1);
    // Dropping the hub's receiver ends MSFT's task too, and cancels its request.
    drop(_msft);
    s.price(m, BID, 1.0);
    s.price(m, ASK, 1.01);
    until("MSFT's cancel", || {
        s.book.lock().unwrap().cancels.len() == 2
    })
    .await;
    assert_eq!(s.book.lock().unwrap().cancels, [a, m]);
    s.no_orders();
}

#[tokio::test]
async fn history_asks_for_1_minute_trades_in_regular_hours_and_paces_itself() {
    let s = stand_in().await;
    let base = t0();
    s.book.lock().unwrap().history_bars = (0..4)
        .map(|i| PHistoricalDataBar {
            date: Some(((base + Span::minutes(i - 1)).timestamp()).to_string()),
            open: Some(100.0),
            high: Some(100.5),
            low: Some(99.75),
            close: Some(100.25),
            volume: Some("1200".into()),
            wap: Some("100.1".into()),
            bar_count: Some(12),
        })
        .collect();
    let (_c, clock) = TestClock::starting(base + Span::hours(1));
    let feed = connect(&s, clock).await;

    let from = base;
    let to = base + Span::minutes(2);
    let bars = feed.minute_bars(&sym("AAPL"), from, to).await.unwrap();
    assert_eq!(
        bars.iter().map(|b| b.start).collect::<Vec<_>>(),
        [base, base + Span::minutes(1)],
        "only the bars in [from, to)"
    );
    for b in &bars {
        assert_eq!(b.label, PriceLabel::Historical);
        assert_eq!(b.seconds, 60);
        assert_eq!(
            (b.open, b.high, b.low, b.close),
            (d("100"), d("100.5"), d("99.75"), d("100.25"))
        );
        assert_eq!(b.volume, d("1200"));
    }
    // A second request right after waits for the 500 ms spacing (Doc 8, 8.5).
    feed.minute_bars(&sym("MSFT"), from, to).await.unwrap();
    {
        let b = s.book.lock().unwrap();
        assert_eq!(b.history.len(), 2);
        let (t1, r) = &b.history[0];
        assert_eq!(r.bar_size_setting.as_deref(), Some("1 min"));
        assert_eq!(r.what_to_show.as_deref(), Some("TRADES"));
        assert_eq!(r.use_rth, Some(true));
        assert_ne!(r.keep_up_to_date, Some(true));
        assert_eq!(r.contract.as_ref().unwrap().symbol.as_deref(), Some("AAPL"));
        let (t2, _) = &b.history[1];
        assert!(
            t2.duration_since(*t1) >= Duration::from_millis(480),
            "{:?} apart",
            t2.duration_since(*t1)
        );
    }
    // An empty range asks for nothing.
    assert!(
        feed.minute_bars(&sym("AAPL"), to, from)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(s.book.lock().unwrap().history.len(), 2);
    s.no_orders();
}

// ---- The Paper test plan's market data steps (broker_ibkr::paper), as the PC runs them ---------------------------

#[tokio::test]
async fn the_paper_check_takes_48_lines_and_compares_our_minutes_with_ibkr_history() {
    let s = stand_in().await;
    let (clock_ctl, clock) = TestClock::starting(t0() - Span::seconds(10));
    let feed = connect(&s, clock).await;
    let names: Vec<String> = std::iter::once("AAPL".to_string())
        .chain((1..45).map(|i| format!("S{i}")))
        .collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let universe = paper::universe(&refs).unwrap();

    let rec = paper::record(
        &feed,
        &universe,
        async {
            until("48 requests", || {
                s.book.lock().unwrap().market_data.len() == 48
            })
            .await;
            assert_eq!(feed.lines(), 48, "Doc 8's test 2: 48 lines");
            let req = s.req_id("AAPL");
            s.price(req, BID, 189.12);
            s.price(req, ASK, 189.14);
            let mut total = 50_000u64;
            for i in 0..150 {
                total += 100;
                let at = ms(t0()) + i * 1_000 + 500;
                s.trade(req, format!("189.13;100;{at};{total};189.13;false"));
            }
            until("the trades", || {
                feed.stats()
                    .get(&sym("AAPL"))
                    .is_some_and(|st| st.trade_ticks == 150)
            })
            .await;
            clock_ctl.jump(Span::seconds(200));
            tokio::time::sleep(Duration::from_millis(2_500)).await;
        },
        || feed.stats(),
    )
    .await;
    assert_eq!(rec.subscribed.len(), 48);
    assert!(rec.refused.is_empty());
    let aapl = sym("AAPL");
    assert_eq!(rec.quotes.get(&aapl), Some(&1));
    assert_eq!(
        rec.bars_1m[&aapl]
            .iter()
            .map(|b| (b.start, b.volume))
            .collect::<Vec<_>>(),
        [
            (t0() + Span::minutes(1), d("6000")),
            (t0() + Span::minutes(2), d("3000"))
        ]
    );
    assert!(
        rec.gaps
            .iter()
            .any(|g| g.0 == aapl && g.3 == GapReason::Subscribed)
    );
    let st = &rec.stats[&aapl];
    assert_eq!(rec.stats.len(), 48);
    assert_eq!(
        (st.trade_ticks, st.bad_trade_ticks),
        (150, 0),
        "the trade ticks parse"
    );
    until("every line given back", || {
        s.book.lock().unwrap().cancels.len() == 48
    })
    .await;
    assert_eq!(feed.lines(), 0);

    // IBKR's history: the first minute matches; the second has its open a cent off (inside) and 1.3% more volume.
    let bar = |m: i64, open: f64, volume: &str| PHistoricalDataBar {
        date: Some((t0() + Span::minutes(m)).timestamp().to_string()),
        open: Some(open),
        high: Some(189.2),
        low: Some(189.0),
        close: Some(189.13),
        volume: Some(volume.into()),
        wap: Some("189.13".into()),
        bar_count: Some(60),
    };
    s.book.lock().unwrap().history_bars = vec![bar(1, 189.13, "6000"), bar(2, 189.14, "3040")];
    let checks = paper::against_history(&feed, &rec).await.unwrap();
    {
        let b = s.book.lock().unwrap();
        assert_eq!(b.history.len(), 1, "only AAPL had complete minutes");
        assert_eq!(
            b.history[0].1.contract.as_ref().unwrap().symbol.as_deref(),
            Some("AAPL")
        );
    }
    assert_eq!(checks.len(), 2);
    assert!(checks[0].ok());
    assert!(checks[1].open_ok && checks[1].close_ok && !checks[1].volume_ok);
    let sum = paper::Summary::of(&checks);
    assert_eq!((sum.minutes, sum.ok, sum.volume_off), (2, 1, 1));
    assert!(!sum.passed());
    let csv = paper::to_csv(&checks);
    assert_eq!(paper::summary_of_csv([csv.as_str()]).unwrap(), sum);
    s.no_orders();
}

#[tokio::test]
async fn ibkr_s_own_5_second_bars_are_read_in_regular_hours_and_cancelled_after() {
    let s = stand_in().await;
    let (_c, clock) = TestClock::starting(t0());
    let feed = connect(&s, clock).await;
    let aapl = sym("AAPL");
    let theirs = paper::ibkr_5s_bars(feed.client(), &aapl, async {
        until("the request", || {
            !s.book.lock().unwrap().realtime.is_empty()
        })
        .await;
        let req = s.book.lock().unwrap().realtime[0].req_id.unwrap();
        s.rt_bar(req, t0(), [189.10, 189.20, 189.05, 189.15], "1200");
        s.rt_bar(
            req,
            t0() + Span::seconds(5),
            [189.15, 189.25, 189.10, 189.20],
            "800",
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
    })
    .await
    .unwrap();
    {
        let b = s.book.lock().unwrap();
        let r = &b.realtime[0];
        assert_eq!(r.contract.as_ref().unwrap().symbol.as_deref(), Some("AAPL"));
        assert_eq!(
            r.bar_size,
            Some(0),
            "ibapi sends 0; IBKR's real-time bars are 5 seconds whatever is asked"
        );
        assert_eq!(r.what_to_show.as_deref(), Some("TRADES"));
        assert_eq!(r.use_rth, Some(true));
    }
    assert_eq!(
        theirs
            .iter()
            .map(|b| (b.start, b.seconds, b.open, b.close, b.volume))
            .collect::<Vec<_>>(),
        [
            (t0(), 5, d("189.1"), d("189.15"), d("1200")),
            (
                t0() + Span::seconds(5),
                5,
                d("189.15"),
                d("189.2"),
                d("800")
            ),
        ]
    );
    until("the cancel", || {
        !s.book.lock().unwrap().realtime_cancels.is_empty()
    })
    .await;
    let ours = [Bar {
        symbol: aapl.clone(),
        start: t0(),
        seconds: 5,
        open: d("189.10"),
        high: d("189.20"),
        low: d("189.05"),
        close: d("189.15"),
        volume: d("1200"),
        label: PriceLabel::Live,
    }];
    let c = paper::compare(&ours, &theirs);
    assert!(c.len() == 1 && c[0].ok(), "{c:?}");
    s.no_orders();
}
