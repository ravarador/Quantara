//! IBKR's market scanner and daily bars ([`IbkrFeed`] as [`ScannerSource`] and [`DailyHistory`]) through the real
//! ibapi client against a stand-in IB Gateway on 127.0.0.1 that speaks IBKR's protobuf protocol (server version 222):
//! the scanner subscription it sends and cancels, the rows it keeps, and the daily history request (B52).
//!
//! The stand-in listens on a port the system picks, never 4001 or 4002, so nothing can reach IBKR, and every test
//! checks that no order message was sent. How a real Gateway's scanner answers is the Paper test plan (b52 PC steps).

use broker_ibkr::feed::{Clock, IbkrFeed};
use broker_ibkr::live_gateway::rate_limiter;
use chrono::{TimeZone, Utc};
use domain::Symbol;
use ports::{DailyHistory, ScanRequest, ScannerSource};
use prost::Message;
use rust_decimal::Decimal;
use std::collections::HashMap;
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
    #[prost(string, optional, tag = "9")]
    primary_exch: Option<String>,
    #[prost(string, optional, tag = "10")]
    currency: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct PScannerSubscription {
    #[prost(int32, optional, tag = "1")]
    number_of_rows: Option<i32>,
    #[prost(string, optional, tag = "2")]
    instrument: Option<String>,
    #[prost(string, optional, tag = "3")]
    location_code: Option<String>,
    #[prost(string, optional, tag = "4")]
    scan_code: Option<String>,
    #[prost(double, optional, tag = "5")]
    above_price: Option<f64>,
    #[prost(double, optional, tag = "6")]
    below_price: Option<f64>,
    #[prost(int64, optional, tag = "7")]
    above_volume: Option<i64>,
    #[prost(map = "string, string", tag = "22")]
    filters: HashMap<String, String>,
}

#[derive(Clone, PartialEq, Message)]
struct PScannerSubscriptionRequest {
    #[prost(int32, optional, tag = "1")]
    req_id: Option<i32>,
    #[prost(message, optional, tag = "2")]
    scanner_subscription: Option<PScannerSubscription>,
}

#[derive(Clone, PartialEq, Message)]
struct PScannerDataElement {
    #[prost(int32, optional, tag = "1")]
    rank: Option<i32>,
    #[prost(message, optional, tag = "2")]
    contract: Option<PContract>,
    #[prost(string, optional, tag = "3")]
    market_name: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct PScannerData {
    #[prost(int32, optional, tag = "1")]
    req_id: Option<i32>,
    #[prost(message, repeated, tag = "2")]
    scanner_data_element: Vec<PScannerDataElement>,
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
struct PNextValidId {
    #[prost(int32, optional, tag = "1")]
    order_id: Option<i32>,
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
const IN_ERROR: i32 = 4;
const IN_NEXT_VALID_ID: i32 = 9;
const IN_MANAGED_ACCOUNTS: i32 = 15;
const IN_HISTORICAL_DATA: i32 = 17;
const IN_SCANNER_DATA: i32 = 20;
const IN_HISTORICAL_DATA_END: i32 = 108;
const OUT_REQ_HISTORICAL_DATA: i32 = 20;
const OUT_MANAGED_ACCOUNTS: i32 = 17;
const OUT_REQ_SCANNER: i32 = 22;
const OUT_CANCEL_SCANNER: i32 = 23;
const OUT_START_API: i32 = 71;
/// Every message that places, changes or cancels an order, or exercises one: none may ever be sent.
const ORDER_MESSAGES: [i32; 4] = [3, 4, 21, 58];

fn frame(id: i32, m: &impl Message) -> Vec<u8> {
    let body = m.encode_to_vec();
    let mut f = Vec::with_capacity(8 + body.len());
    f.extend_from_slice(&((body.len() + 4) as u32).to_be_bytes());
    f.extend_from_slice(&(id + PROTOBUF).to_be_bytes());
    f.extend_from_slice(&body);
    f
}

// ---- The stand-in Gateway ---------------------------------------------------------------------------------------

/// How the stand-in answers a scan.
#[derive(Clone, Default)]
enum Answer {
    /// The rows, at once.
    #[default]
    Rows,
    /// IBKR's error for the request, as Gateway sends it for a scan it can't run.
    Error(i32, &'static str),
}

#[derive(Default)]
struct Book {
    requests: Vec<i32>,
    scans: Vec<PScannerSubscriptionRequest>,
    scan_cancels: Vec<i32>,
    rows: Vec<PScannerDataElement>,
    answer: Answer,
    history: Vec<PHistoricalDataRequest>,
    daily: Vec<PHistoricalDataBar>,
}

struct StandIn {
    addr: String,
    book: Arc<Mutex<Book>>,
}

impl StandIn {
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
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let book = Arc::new(Mutex::new(Book::default()));
    let shared = book.clone();
    tokio::spawn(async move {
        loop {
            let Ok((sock, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(serve(sock, shared.clone()));
        }
    });
    StandIn { addr, book }
}

async fn serve(sock: tokio::net::TcpStream, shared: Arc<Mutex<Book>>) {
    let (mut rd, mut wr) = sock.into_split();
    let (out, mut outq) = mpsc::unbounded_channel::<Vec<u8>>();
    let writer = tokio::spawn(async move {
        while let Some(f) = outq.recv().await {
            if wr.write_all(&f).await.is_err() {
                break;
            }
        }
    });
    let mut magic = [0u8; 4];
    rd.read_exact(&mut magic).await.unwrap();
    assert_eq!(&magic, b"API\0");
    let len = rd.read_u32().await.unwrap() as usize;
    let mut range = vec![0u8; len];
    rd.read_exact(&mut range).await.unwrap();
    let ack = "222\x0020261201 08:30:00 America/New_York\0";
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
            OUT_REQ_SCANNER => {
                let r = PScannerSubscriptionRequest::decode(payload).unwrap();
                let req_id = r.req_id;
                b.scans.push(r);
                match b.answer.clone() {
                    Answer::Rows => send(frame(
                        IN_SCANNER_DATA,
                        &PScannerData {
                            req_id,
                            scanner_data_element: b.rows.clone(),
                        },
                    )),
                    Answer::Error(code, text) => send(frame(
                        IN_ERROR,
                        &PError {
                            id: req_id,
                            error_time: None,
                            error_code: Some(code),
                            error_msg: Some(text.into()),
                        },
                    )),
                }
            }
            OUT_CANCEL_SCANNER => b
                .scan_cancels
                .push(PReqId::decode(payload).unwrap().req_id.unwrap()),
            OUT_REQ_HISTORICAL_DATA => {
                let r = PHistoricalDataRequest::decode(payload).unwrap();
                let req_id = r.req_id;
                b.history.push(r);
                send(frame(
                    IN_HISTORICAL_DATA,
                    &PHistoricalData {
                        req_id,
                        bars: b.daily.clone(),
                    },
                ));
                send(frame(
                    IN_HISTORICAL_DATA_END,
                    &PHistoricalDataEnd {
                        req_id,
                        start: Some("20261020-00:00:00".into()),
                        end: Some("20261201-13:30:00".into()),
                    },
                ));
            }
            _ => {}
        }
    }
    writer.abort();
}

// ---- Helpers ----------------------------------------------------------------------------------------------------

fn element(
    rank: i32,
    con_id: i32,
    symbol: &str,
    sec: &str,
    primary: &str,
    ccy: &str,
) -> PScannerDataElement {
    PScannerDataElement {
        rank: Some(rank),
        contract: Some(PContract {
            con_id: Some(con_id),
            symbol: Some(symbol.into()),
            sec_type: Some(sec.into()),
            exchange: Some("SMART".into()),
            primary_exch: Some(primary.into()),
            currency: Some(ccy.into()),
        }),
        market_name: Some("NMS".into()),
    }
}

fn day_bar(date: &str, close: f64, volume: &str) -> PHistoricalDataBar {
    PHistoricalDataBar {
        date: Some(date.into()),
        open: Some(close - 0.5),
        high: Some(close + 1.0),
        low: Some(close - 1.0),
        close: Some(close),
        volume: Some(volume.into()),
        wap: Some(close.to_string()),
        bar_count: Some(1000),
    }
}

/// 8:30 New York on Tuesday 1 December 2026, plus the real time passed.
fn clock() -> Clock {
    let base = Utc
        .with_ymd_and_hms(2026, 12, 1, 13, 30, 0)
        .unwrap()
        .timestamp_millis();
    let start = Instant::now();
    Arc::new(move || base + start.elapsed().as_millis() as i64)
}

async fn connect(s: &StandIn) -> IbkrFeed {
    IbkrFeed::connect_to(&s.addr, 12, rate_limiter(), clock())
        .await
        .unwrap()
}

fn request(code: &str) -> ScanRequest {
    ScanRequest {
        scan_code: code.into(),
        location: "STK.US.MAJOR".into(),
        rows: 50,
        above_price: Some(Decimal::new(5, 0)),
        below_price: None,
        above_volume: Some(100_000),
        above_usd_volume: None,
        below_usd_volume: None,
    }
}

async fn until(what: &str, mut ok: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ok() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

// ---- Tests ------------------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_scan_asks_for_us_stocks_keeps_the_usd_rows_and_is_cancelled() {
    let s = stand_in().await;
    s.book.lock().unwrap().rows = vec![
        element(1, 272093, "MSFT", "STK", "NASDAQ", "USD"),
        element(0, 265598, "AAPL", "STK", "NASDAQ", "USD"),
        element(2, 4458964, "SHOP", "STK", "TSE", "CAD"),
        element(3, 8314, "IBM", "STK", "NYSE", "USD"),
    ];
    let feed = connect(&s).await;
    let hits = feed.scan(&request("HOT_BY_VOLUME")).await.unwrap();
    let got: Vec<_> = hits
        .iter()
        .map(|h| {
            (
                h.rank,
                h.symbol.as_str(),
                h.primary_exchange.as_str(),
                h.con_id,
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            (0, "AAPL", "NASDAQ", Some(265598)),
            (1, "MSFT", "NASDAQ", Some(272093)),
            (3, "IBM", "NYSE", Some(8314)),
        ]
    );
    let sub = s.book.lock().unwrap().scans[0]
        .scanner_subscription
        .clone()
        .unwrap();
    assert_eq!(sub.scan_code.as_deref(), Some("HOT_BY_VOLUME"));
    assert_eq!(sub.instrument.as_deref(), Some("STK"));
    assert_eq!(sub.location_code.as_deref(), Some("STK.US.MAJOR"));
    assert_eq!(sub.number_of_rows, Some(50));
    assert_eq!(sub.above_price, Some(5.0));
    assert_eq!(sub.above_volume, Some(100_000));
    // The subscription is cancelled once its rows are in.
    until("the scan's cancel", || {
        !s.book.lock().unwrap().scan_cancels.is_empty()
    })
    .await;
    let b = s.book.lock().unwrap();
    assert_eq!(b.scan_cancels, vec![b.scans[0].req_id.unwrap()]);
    drop(b);
    s.no_orders();
}

#[tokio::test]
async fn a_scan_can_be_kept_to_a_range_of_the_dollars_a_stock_trades_a_day() {
    let s = stand_in().await;
    s.book.lock().unwrap().rows = vec![element(0, 265598, "AAPL", "STK", "NASDAQ", "USD")];
    let feed = connect(&s).await;
    let ranged = ScanRequest {
        above_usd_volume: Some(20_000_000),
        below_usd_volume: Some(1_414_213_562),
        ..request("MOST_ACTIVE")
    };
    assert_eq!(feed.scan(&ranged).await.unwrap().len(), 1);
    assert_eq!(feed.scan(&request("MOST_ACTIVE")).await.unwrap().len(), 1);
    let b = s.book.lock().unwrap();
    let filters = |i: usize| b.scans[i].scanner_subscription.clone().unwrap().filters;
    assert_eq!(
        filters(0),
        HashMap::from([
            ("avgUsdVolumeAbove".to_string(), "20000000".to_string()),
            ("avgUsdVolumeBelow".to_string(), "1414213562".to_string()),
        ])
    );
    assert!(filters(1).is_empty(), "the 8:30 list's scans send none");
    drop(b);
    s.no_orders();
}

#[tokio::test]
async fn a_scan_gateway_refuses_is_an_error_not_an_empty_list() {
    let s = stand_in().await;
    s.book.lock().unwrap().answer = Answer::Error(
        162,
        "Historical Market Data Service error message:Scanner type unknown",
    );
    let feed = connect(&s).await;
    let e = feed.scan(&request("NO_SUCH_SCAN")).await.unwrap_err();
    assert!(e.0.contains("NO_SUCH_SCAN"), "{e}");
    s.no_orders();
}

#[tokio::test]
async fn two_scans_in_a_row_each_send_their_own_request() {
    let s = stand_in().await;
    s.book.lock().unwrap().rows = vec![element(0, 265598, "AAPL", "STK", "NASDAQ", "USD")];
    let feed = connect(&s).await;
    for code in ["HOT_BY_VOLUME", "TOP_PERC_GAIN"] {
        assert_eq!(feed.scan(&request(code)).await.unwrap().len(), 1);
    }
    let b = s.book.lock().unwrap();
    let codes: Vec<_> = b
        .scans
        .iter()
        .map(|r| r.scanner_subscription.clone().unwrap().scan_code.unwrap())
        .collect();
    assert_eq!(codes, ["HOT_BY_VOLUME", "TOP_PERC_GAIN"]);
    assert_ne!(b.scans[0].req_id, b.scans[1].req_id);
    drop(b);
    s.no_orders();
}

#[tokio::test]
async fn daily_bars_ask_for_day_trades_in_regular_hours_and_stop_before_today() {
    let s = stand_in().await;
    s.book.lock().unwrap().daily = vec![
        day_bar("20261125", 100.0, "1000000"),
        day_bar("20261127", 101.0, "800000"),
        day_bar("20261130", 102.0, "1200000"),
        // Today, 1 December, unfinished: never one of the days.
        day_bar("20261201", 103.0, "5000"),
    ];
    let feed = connect(&s).await;
    let aapl = Symbol::new("AAPL").unwrap();
    let bars = feed.daily_bars(&aapl, 2).await.unwrap();
    let got: Vec<_> = bars
        .iter()
        .map(|b| {
            (
                b.date.to_string(),
                b.close.to_string(),
                b.volume.to_string(),
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            ("2026-11-27".into(), "101".into(), "800000".into()),
            ("2026-11-30".into(), "102".into(), "1200000".into())
        ]
    );
    let b = s.book.lock().unwrap();
    let r = &b.history[0];
    assert_eq!(r.bar_size_setting.as_deref(), Some("1 day"));
    assert_eq!(r.what_to_show.as_deref(), Some("TRADES"));
    assert_eq!(r.use_rth, Some(true));
    assert_eq!(r.duration.as_deref(), Some("12 D"));
    let c = r.contract.clone().unwrap();
    assert_eq!(
        (
            c.symbol.as_deref(),
            c.exchange.as_deref(),
            c.currency.as_deref()
        ),
        (Some("AAPL"), Some("SMART"), Some("USD"))
    );
    drop(b);
    s.no_orders();
}

#[tokio::test]
async fn daily_history_requests_go_at_least_500_ms_apart() {
    let s = stand_in().await;
    s.book.lock().unwrap().daily = vec![day_bar("20261130", 102.0, "1200000")];
    let feed = connect(&s).await;
    let started = Instant::now();
    for sym in ["AAPL", "MSFT", "IBM"] {
        let b = feed
            .daily_bars(&Symbol::new(sym).unwrap(), 20)
            .await
            .unwrap();
        assert_eq!(b.len(), 1);
    }
    // Three requests: the second and third each wait at least 500 ms after the one before (Doc 8, 8.5).
    assert!(
        started.elapsed() >= Duration::from_millis(1000),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(s.book.lock().unwrap().history.len(), 3);
    s.no_orders();
}
