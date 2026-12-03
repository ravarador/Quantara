//! The real ibapi client, through [`IbapiGateway`] and the adapter, against a stand-in IB Gateway on 127.0.0.1
//! that speaks IBKR's wire protocol: the handshake, then length-prefixed protobuf frames, as ibapi 5.8.0 sends
//! and reads them (server version 213 and later). It answers the requests the adapter makes and records what it
//! was sent, so these tests check the frames that would reach a real Gateway: the order id, `orderRef`, account,
//! prices and time in force, the cancel, and the replies the adapter reads back.
//!
//! The stand-in listens on a port the system picks, never 4001 or 4002, and accepts only from this process, so
//! nothing can reach IBKR. It knows only the messages below; the Paper test plan (Doc 8, 8.14) covers the real
//! Gateway.

use broker_ibkr::adapter::{ConnectError, IbkrAdapter, Options};
use broker_ibkr::connect::Refusal;
use broker_ibkr::gateway::Gateway;
use broker_ibkr::live_gateway::{IbapiGateway, rate_limiter};
use broker_ibkr::settings::Problem;
use broker_ibkr::snapshot as reconcile;
use domain::{
    AccountId, IntentId, OrderIntent, OrderSpec, OrderType, Paper, Purpose, RiskDecisionId, Symbol,
    TimeInForce,
};
use ports::{BrokerEvent, BrokerStatus, Commission, Execution, ExecutionAdapter};
use prost::Message;
use rust_decimal::Decimal;
use std::sync::{Arc, Mutex};
use std::time::Duration;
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
struct POrder {
    #[prost(int32, optional, tag = "1")]
    client_id: Option<i32>,
    #[prost(int32, optional, tag = "2")]
    order_id: Option<i32>,
    #[prost(int32, optional, tag = "4")]
    parent_id: Option<i32>,
    #[prost(string, optional, tag = "5")]
    action: Option<String>,
    #[prost(string, optional, tag = "6")]
    total_quantity: Option<String>,
    #[prost(string, optional, tag = "8")]
    order_type: Option<String>,
    #[prost(double, optional, tag = "9")]
    lmt_price: Option<f64>,
    #[prost(double, optional, tag = "10")]
    aux_price: Option<f64>,
    #[prost(string, optional, tag = "11")]
    tif: Option<String>,
    #[prost(string, optional, tag = "12")]
    account: Option<String>,
    #[prost(bool, optional, tag = "19")]
    outside_rth: Option<bool>,
    #[prost(string, optional, tag = "28")]
    order_ref: Option<String>,
    #[prost(bool, optional, tag = "66")]
    transmit: Option<bool>,
    #[prost(string, optional, tag = "115")]
    filled_quantity: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct POrderState {
    #[prost(string, optional, tag = "1")]
    status: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct POpenOrder {
    #[prost(int32, optional, tag = "1")]
    order_id: Option<i32>,
    #[prost(message, optional, tag = "2")]
    contract: Option<PContract>,
    #[prost(message, optional, tag = "3")]
    order: Option<POrder>,
    #[prost(message, optional, tag = "4")]
    order_state: Option<POrderState>,
}

#[derive(Clone, PartialEq, Message)]
struct PCompletedOrder {
    #[prost(message, optional, tag = "1")]
    contract: Option<PContract>,
    #[prost(message, optional, tag = "2")]
    order: Option<POrder>,
    #[prost(message, optional, tag = "3")]
    order_state: Option<POrderState>,
}

#[derive(Clone, PartialEq, Message)]
struct POrderStatus {
    #[prost(int32, optional, tag = "1")]
    order_id: Option<i32>,
    #[prost(string, optional, tag = "2")]
    status: Option<String>,
    #[prost(string, optional, tag = "3")]
    filled: Option<String>,
    #[prost(string, optional, tag = "4")]
    remaining: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct PExecution {
    #[prost(int32, optional, tag = "1")]
    order_id: Option<i32>,
    #[prost(string, optional, tag = "2")]
    exec_id: Option<String>,
    #[prost(string, optional, tag = "4")]
    acct_number: Option<String>,
    #[prost(string, optional, tag = "6")]
    side: Option<String>,
    #[prost(string, optional, tag = "7")]
    shares: Option<String>,
    #[prost(double, optional, tag = "8")]
    price: Option<f64>,
    #[prost(string, optional, tag = "14")]
    order_ref: Option<String>,
}

/// IBKR's commission report (ibapi's `CommissionAndFeesReport`).
#[derive(Clone, PartialEq, Message)]
struct PCommission {
    #[prost(string, optional, tag = "1")]
    exec_id: Option<String>,
    #[prost(double, optional, tag = "2")]
    commission_and_fees: Option<f64>,
    #[prost(string, optional, tag = "3")]
    currency: Option<String>,
    #[prost(double, optional, tag = "4")]
    realized_pnl: Option<f64>,
}

fn pcommission(exec_id: &str, amount: f64, realized: Option<f64>) -> PCommission {
    PCommission {
        exec_id: Some(exec_id.into()),
        commission_and_fees: Some(amount),
        currency: Some("USD".into()),
        realized_pnl: realized,
    }
}

#[derive(Clone, PartialEq, Message)]
struct PExecutionDetails {
    #[prost(int32, optional, tag = "1")]
    req_id: Option<i32>,
    #[prost(message, optional, tag = "2")]
    contract: Option<PContract>,
    #[prost(message, optional, tag = "3")]
    execution: Option<PExecution>,
}

#[derive(Clone, PartialEq, Message)]
struct PReqId {
    #[prost(int32, optional, tag = "1")]
    req_id: Option<i32>,
}

/// The request for a contract's details, and IBKR's answer: one row for each contract that matches.
#[derive(Clone, PartialEq, Message)]
struct PContractRequest {
    #[prost(int32, optional, tag = "1")]
    req_id: Option<i32>,
    #[prost(message, optional, tag = "2")]
    contract: Option<PContract>,
}

#[derive(Clone, PartialEq, Message)]
struct PContractDetails {
    #[prost(string, optional, tag = "2")]
    min_tick: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct PContractData {
    #[prost(int32, optional, tag = "1")]
    req_id: Option<i32>,
    #[prost(message, optional, tag = "2")]
    contract: Option<PContract>,
    #[prost(message, optional, tag = "3")]
    contract_details: Option<PContractDetails>,
}

#[derive(Clone, PartialEq, Message)]
struct PPosition {
    #[prost(string, optional, tag = "1")]
    account: Option<String>,
    #[prost(message, optional, tag = "2")]
    contract: Option<PContract>,
    #[prost(string, optional, tag = "3")]
    position: Option<String>,
    #[prost(double, optional, tag = "4")]
    avg_cost: Option<f64>,
}

#[derive(Clone, PartialEq, Message)]
struct PSummaryRequest {
    #[prost(int32, optional, tag = "1")]
    req_id: Option<i32>,
    #[prost(string, optional, tag = "2")]
    group: Option<String>,
    #[prost(string, optional, tag = "3")]
    tags: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct PSummary {
    #[prost(int32, optional, tag = "1")]
    req_id: Option<i32>,
    #[prost(string, optional, tag = "2")]
    account: Option<String>,
    #[prost(string, optional, tag = "3")]
    tag: Option<String>,
    #[prost(string, optional, tag = "4")]
    value: Option<String>,
    #[prost(string, optional, tag = "5")]
    currency: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct PEmpty {}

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

#[derive(Clone, PartialEq, Message)]
struct PApiSettings {
    #[prost(bool, optional, tag = "1")]
    read_only_api: Option<bool>,
    #[prost(int32, optional, tag = "8")]
    socket_port: Option<i32>,
    #[prost(int32, optional, tag = "18")]
    master_client_id: Option<i32>,
    #[prost(bool, optional, tag = "26")]
    reject_messages_above_max_rate: Option<bool>,
    #[prost(bool, optional, tag = "31")]
    maintain_and_resubmit_orders_on_reconnect: Option<bool>,
    #[prost(bool, optional, tag = "35")]
    allow_localhost_only: Option<bool>,
    #[prost(string, repeated, tag = "36")]
    trusted_ips: Vec<String>,
}

#[derive(Clone, PartialEq, Message)]
struct PApiPrecautions {
    #[prost(bool, optional, tag = "1")]
    bypass_order_precautions: Option<bool>,
}

#[derive(Clone, PartialEq, Message)]
struct PApiConfig {
    #[prost(message, optional, tag = "1")]
    precautions: Option<PApiPrecautions>,
    #[prost(message, optional, tag = "2")]
    settings: Option<PApiSettings>,
}

#[derive(Clone, PartialEq, Message)]
struct PConfigResponse {
    #[prost(int32, optional, tag = "1")]
    req_id: Option<i32>,
    #[prost(message, optional, tag = "4")]
    api: Option<PApiConfig>,
}

#[derive(Clone, PartialEq, Message)]
struct PPlaceOrder {
    #[prost(int32, optional, tag = "1")]
    order_id: Option<i32>,
    #[prost(message, optional, tag = "2")]
    contract: Option<PContract>,
    #[prost(message, optional, tag = "3")]
    order: Option<POrder>,
}

#[derive(Clone, PartialEq, Message)]
struct PCancelOrder {
    #[prost(int32, optional, tag = "1")]
    order_id: Option<i32>,
}

// Message ids, as ibapi 5.8.0's messages.rs numbers them; a protobuf frame carries the id plus 200.
const PROTOBUF: i32 = 200;
const IN_ORDER_STATUS: i32 = 3;
const IN_ERROR: i32 = 4;
const IN_OPEN_ORDER: i32 = 5;
const IN_NEXT_VALID_ID: i32 = 9;
const IN_CONTRACT_DATA: i32 = 10;
const IN_EXECUTION: i32 = 11;
const IN_MANAGED_ACCOUNTS: i32 = 15;
const IN_CONTRACT_DATA_END: i32 = 52;
const IN_OPEN_ORDER_END: i32 = 53;
const IN_EXECUTION_END: i32 = 55;
const IN_COMMISSION: i32 = 59;
const IN_POSITION: i32 = 61;
const IN_POSITION_END: i32 = 62;
const IN_SUMMARY: i32 = 63;
const IN_SUMMARY_END: i32 = 64;
const IN_COMPLETED_ORDER: i32 = 101;
const IN_COMPLETED_END: i32 = 102;
const IN_CONFIG: i32 = 110;
const OUT_PLACE_ORDER: i32 = 3;
const OUT_CANCEL_ORDER: i32 = 4;
const OUT_OPEN_ORDERS: i32 = 5;
const OUT_EXECUTIONS: i32 = 7;
const OUT_IDS: i32 = 8;
const OUT_CONTRACT_DATA: i32 = 9;
const OUT_ALL_OPEN_ORDERS: i32 = 16;
const OUT_MANAGED_ACCOUNTS: i32 = 17;
const OUT_POSITIONS: i32 = 61;
const OUT_SUMMARY: i32 = 62;
const OUT_START_API: i32 = 71;
const OUT_COMPLETED_ORDERS: i32 = 99;
const OUT_CONFIG: i32 = 108;

fn frame(id: i32, m: &impl Message) -> Vec<u8> {
    let body = m.encode_to_vec();
    let mut f = Vec::with_capacity(8 + body.len());
    f.extend_from_slice(&((body.len() + 4) as u32).to_be_bytes());
    f.extend_from_slice(&(id + PROTOBUF).to_be_bytes());
    f.extend_from_slice(&body);
    f
}

// ---- The stand-in Gateway ---------------------------------------------------------------------------------------

#[derive(Clone)]
struct Book {
    server_version: i32,
    accounts: String,
    next_id: i32,
    settings: PApiSettings,
    open: Vec<POpenOrder>,
    completed: Vec<PCompletedOrder>,
    executions: Vec<PExecution>,
    /// Sent with the executions, each after its own, as IBKR does.
    commissions: Vec<PCommission>,
    positions: Vec<PPosition>,
    /// Every request, by message id, in order.
    requests: Vec<i32>,
    placed: Vec<PPlaceOrder>,
    cancels: Vec<i32>,
    client_id: Option<i32>,
    /// What the completed-orders requests asked for: API orders only, or every order.
    completed_api_only: Vec<Option<bool>>,
    /// Whether the positions dump ends with its end marker, as Gateway's does.
    positions_end: bool,
    /// The account summary's rows: (account, tag, value, currency).
    summary: Vec<(String, String, String, String)>,
    /// What each account summary request asked for: (group, tags).
    summary_asked: Vec<(String, String)>,
    summary_end: bool,
    /// The price increments of the contracts IBKR finds for a details request, as it prints them.
    ticks: Vec<String>,
    /// The contracts details were asked for.
    details_asked: Vec<PContract>,
    details_end: bool,
}

fn paper_book() -> Book {
    Book {
        server_version: 222,
        accounts: "DU4200002".into(),
        next_id: 100,
        settings: PApiSettings {
            read_only_api: Some(false),
            socket_port: Some(4002),
            master_client_id: Some(11),
            reject_messages_above_max_rate: Some(false),
            maintain_and_resubmit_orders_on_reconnect: Some(true),
            allow_localhost_only: Some(true),
            trusted_ips: vec![],
        },
        open: vec![],
        completed: vec![],
        executions: vec![],
        commissions: vec![],
        positions: vec![],
        requests: vec![],
        placed: vec![],
        cancels: vec![],
        client_id: None,
        completed_api_only: vec![],
        positions_end: true,
        summary: vec![],
        summary_asked: vec![],
        summary_end: true,
        ticks: vec![],
        details_asked: vec![],
        details_end: true,
    }
}

struct StandIn {
    addr: String,
    book: Arc<Mutex<Book>>,
    /// Frames to push to the client, as Gateway pushes notices and fills.
    push: mpsc::UnboundedSender<Vec<u8>>,
}

fn stock(symbol: &str) -> PContract {
    PContract {
        con_id: Some(265598),
        symbol: Some(symbol.into()),
        sec_type: Some("STK".into()),
        exchange: Some("SMART".into()),
        currency: Some("USD".into()),
    }
}

async fn stand_in(book: Book) -> StandIn {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let book = Arc::new(Mutex::new(book));
    let (push, mut pushed) = mpsc::unbounded_channel::<Vec<u8>>();
    let shared = book.clone();
    tokio::spawn(async move {
        let (sock, _) = listener.accept().await.unwrap();
        let (mut rd, mut wr) = sock.into_split();
        let (out, mut outq) = mpsc::unbounded_channel::<Vec<u8>>();
        tokio::spawn(async move {
            loop {
                let f = tokio::select! {
                    f = outq.recv() => f,
                    f = pushed.recv() => f,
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
        let version = shared.lock().unwrap().server_version;
        let ack = format!("{version}\0{}\0", "20261130 09:31:00 America/New_York");
        let mut f = (ack.len() as u32).to_be_bytes().to_vec();
        f.extend_from_slice(ack.as_bytes());
        out.send(f).unwrap();

        loop {
            let Ok(len) = rd.read_u32().await else { return };
            let mut body = vec![0u8; len as usize];
            if rd.read_exact(&mut body).await.is_err() {
                return;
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
                    send(frame(
                        IN_NEXT_VALID_ID,
                        &PNextValidId {
                            order_id: Some(b.next_id),
                        },
                    ));
                    send(frame(
                        IN_MANAGED_ACCOUNTS,
                        &PManagedAccounts {
                            accounts_list: Some(b.accounts.clone()),
                        },
                    ));
                    send(frame(
                        IN_ERROR,
                        &PError {
                            id: Some(-1),
                            error_time: None,
                            error_code: Some(2104),
                            error_msg: Some("Market data farm connection is OK:usfarm".into()),
                        },
                    ));
                }
                OUT_MANAGED_ACCOUNTS => send(frame(
                    IN_MANAGED_ACCOUNTS,
                    &PManagedAccounts {
                        accounts_list: Some(b.accounts.clone()),
                    },
                )),
                OUT_IDS => send(frame(
                    IN_NEXT_VALID_ID,
                    &PNextValidId {
                        order_id: Some(b.next_id),
                    },
                )),
                OUT_CONFIG => {
                    let req = PReqId::decode(payload).unwrap();
                    send(frame(
                        IN_CONFIG,
                        &PConfigResponse {
                            req_id: req.req_id,
                            api: Some(PApiConfig {
                                precautions: Some(PApiPrecautions {
                                    bypass_order_precautions: Some(true),
                                }),
                                settings: Some(b.settings.clone()),
                            }),
                        },
                    ));
                }
                OUT_PLACE_ORDER => {
                    let p = PPlaceOrder::decode(payload).unwrap();
                    let order_id = p.order_id.unwrap();
                    b.next_id = b.next_id.max(order_id + 1);
                    let open = POpenOrder {
                        order_id: Some(order_id),
                        contract: p.contract.clone(),
                        order: p.order.clone(),
                        order_state: Some(POrderState {
                            status: Some("Submitted".into()),
                        }),
                    };
                    b.open.push(open.clone());
                    b.placed.push(p.clone());
                    send(frame(IN_OPEN_ORDER, &open));
                    send(frame(
                        IN_ORDER_STATUS,
                        &POrderStatus {
                            order_id: Some(order_id),
                            status: Some("Submitted".into()),
                            filled: Some("0".into()),
                            remaining: p.order.and_then(|o| o.total_quantity),
                        },
                    ));
                }
                OUT_CANCEL_ORDER => {
                    let c = PCancelOrder::decode(payload).unwrap();
                    let order_id = c.order_id.unwrap();
                    b.cancels.push(order_id);
                    b.open.retain(|o| o.order_id != Some(order_id));
                    send(frame(
                        IN_ORDER_STATUS,
                        &POrderStatus {
                            order_id: Some(order_id),
                            status: Some("Cancelled".into()),
                            filled: Some("0".into()),
                            remaining: Some("0".into()),
                        },
                    ));
                }
                // This client's open orders only, in IBKR; the stand-in answers alike, and the tests check which
                // request was made.
                OUT_ALL_OPEN_ORDERS | OUT_OPEN_ORDERS => {
                    for o in &b.open {
                        send(frame(IN_OPEN_ORDER, o));
                    }
                    send(frame(IN_OPEN_ORDER_END, &PEmpty {}));
                }
                OUT_COMPLETED_ORDERS => {
                    #[derive(Clone, PartialEq, Message)]
                    struct PCompletedRequest {
                        #[prost(bool, optional, tag = "1")]
                        api_only: Option<bool>,
                    }
                    let api_only = PCompletedRequest::decode(payload).unwrap().api_only;
                    b.completed_api_only.push(api_only);
                    for o in &b.completed {
                        send(frame(IN_COMPLETED_ORDER, o));
                    }
                    send(frame(IN_COMPLETED_END, &PEmpty {}));
                }
                OUT_EXECUTIONS => {
                    let req = PReqId::decode(payload).unwrap();
                    for e in &b.executions {
                        send(frame(
                            IN_EXECUTION,
                            &PExecutionDetails {
                                req_id: req.req_id,
                                contract: Some(stock("AAPL")),
                                execution: Some(e.clone()),
                            },
                        ));
                        for c in b.commissions.iter().filter(|c| c.exec_id == e.exec_id) {
                            send(frame(IN_COMMISSION, c));
                        }
                    }
                    send(frame(IN_EXECUTION_END, &PReqId { req_id: req.req_id }));
                }
                OUT_CONTRACT_DATA => {
                    let req = PContractRequest::decode(payload).unwrap();
                    let asked = req.contract.unwrap_or_default();
                    b.details_asked.push(asked.clone());
                    for tick in &b.ticks {
                        send(frame(
                            IN_CONTRACT_DATA,
                            &PContractData {
                                req_id: req.req_id,
                                contract: Some(asked.clone()),
                                contract_details: Some(PContractDetails {
                                    min_tick: Some(tick.clone()),
                                }),
                            },
                        ));
                    }
                    if b.details_end {
                        send(frame(IN_CONTRACT_DATA_END, &PReqId { req_id: req.req_id }));
                    }
                }
                OUT_POSITIONS => {
                    for p in &b.positions {
                        send(frame(IN_POSITION, p));
                    }
                    if b.positions_end {
                        send(frame(IN_POSITION_END, &PEmpty {}));
                    }
                }
                OUT_SUMMARY => {
                    let req = PSummaryRequest::decode(payload).unwrap();
                    b.summary_asked
                        .push((req.group.unwrap_or_default(), req.tags.unwrap_or_default()));
                    for (account, tag, value, currency) in &b.summary {
                        send(frame(
                            IN_SUMMARY,
                            &PSummary {
                                req_id: req.req_id,
                                account: Some(account.clone()),
                                tag: Some(tag.clone()),
                                value: Some(value.clone()),
                                currency: Some(currency.clone()),
                            },
                        ));
                    }
                    if b.summary_end {
                        send(frame(IN_SUMMARY_END, &PReqId { req_id: req.req_id }));
                    }
                }
                _ => {}
            }
        }
    });
    StandIn { addr, book, push }
}

// ---- Helpers ----------------------------------------------------------------------------------------------------

fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}

fn id(n: u128) -> IntentId {
    IntentId::from_u128(0x0197_a1b2_0000_7000_8000_0000_0000_0000 + n)
}

fn intent(n: u128, purpose: Purpose, ty: OrderType) -> OrderIntent<Paper> {
    let tif = if purpose == Purpose::Entry {
        TimeInForce::Day
    } else {
        TimeInForce::Gtc
    };
    OrderIntent {
        id: id(n),
        account: AccountId::from_u128(1),
        bot: None,
        symbol: Symbol::new("AAPL").unwrap(),
        spec: OrderSpec::new(purpose, d("10"), ty, tif).unwrap(),
        risk_decision: RiskDecisionId::from_u128(2),
    }
}

fn po(
    order_id: i32,
    r: &str,
    action: &str,
    ty: &str,
    total: &str,
    filled: &str,
    parent: i32,
) -> POrder {
    POrder {
        client_id: Some(11),
        order_id: Some(order_id),
        parent_id: Some(parent),
        action: Some(action.into()),
        total_quantity: Some(total.into()),
        order_type: Some(ty.into()),
        lmt_price: None,
        aux_price: None,
        tif: Some("GTC".into()),
        account: Some("DU4200002".into()),
        outside_rth: Some(false),
        order_ref: Some(r.into()),
        transmit: Some(true),
        filled_quantity: Some(filled.into()),
    }
}

fn pexec(exec_id: &str, order_id: i32, r: &str, shares: &str, price: f64) -> PExecution {
    PExecution {
        order_id: Some(order_id),
        exec_id: Some(exec_id.into()),
        acct_number: Some("DU4200002".into()),
        side: Some("BOT".into()),
        shares: Some(shares.into()),
        price: Some(price),
        order_ref: Some(r.into()),
    }
}

const WAIT: Duration = Duration::from_secs(10);

async fn connect(s: &StandIn) -> (IbapiGateway, mpsc::Receiver<broker_ibkr::gateway::Update>) {
    tokio::time::timeout(WAIT, IbapiGateway::connect_to(&s.addr, 11, rate_limiter()))
        .await
        .expect("connected in time")
        .expect("connected")
}

type Adapter = IbkrAdapter<Paper, IbapiGateway>;

async fn adapter(s: &StandIn) -> Result<(Arc<Adapter>, mpsc::Receiver<BrokerEvent>), ConnectError> {
    let (gw, updates) = connect(s).await;
    let (etx, erx) = mpsc::channel(64);
    let opts = Options::new("DU4200002", None, Box::new(|_, _| Ok(())));
    let (a, _pump) = tokio::time::timeout(WAIT, Adapter::start(gw, opts, updates, etx))
        .await
        .expect("started in time")?;
    Ok((a, erx))
}

async fn next_event(e: &mut mpsc::Receiver<BrokerEvent>) -> BrokerEvent {
    tokio::time::timeout(WAIT, e.recv())
        .await
        .expect("an event in time")
        .expect("an event")
}

// ---- Tests ------------------------------------------------------------------------------------------------------

#[tokio::test]
async fn the_client_connects_and_reads_the_hello_and_the_settings() {
    let s = stand_in(paper_book()).await;
    let (gw, _u) = connect(&s).await;
    let hello = gw.hello().await;
    assert_eq!(hello.server_version, 222);
    assert_eq!(hello.accounts, ["DU4200002"]);
    assert_eq!(hello.next_order_id, 100);
    let config = gw.config().await.unwrap();
    assert_eq!(
        broker_ibkr::connect::check_settings::<Paper>(Some(&config)),
        []
    );
    // It connected on Paper's order client id.
    assert_eq!(s.book.lock().unwrap().client_id, Some(11));
}

#[tokio::test]
async fn a_wrong_setting_on_the_wire_is_found() {
    let mut b = paper_book();
    b.settings.read_only_api = Some(true);
    b.settings.trusted_ips = vec!["192.168.1.20".into()];
    b.settings.master_client_id = Some(0);
    let s = stand_in(b).await;
    let (a, _e) = adapter(&s).await.unwrap();
    assert_eq!(
        a.health().borrow().settings,
        [
            Problem::ReadOnlyApi,
            Problem::TrustedIps(vec!["192.168.1.20".into()]),
            Problem::MasterClientId {
                expected: 11,
                actual: 0
            }
        ]
    );
    assert!(
        a.submit(&intent(1, Purpose::Entry, OrderType::Market))
            .await
            .is_err()
    );
    assert!(s.book.lock().unwrap().placed.is_empty());
}

#[tokio::test]
async fn a_live_login_on_the_wire_is_refused() {
    let mut b = paper_book();
    b.accounts = "U4200003".into();
    let s = stand_in(b).await;
    let e = adapter(&s).await.err().unwrap();
    assert!(
        matches!(e, ConnectError::Refused(Refusal::AccountNotLoggedIn { .. })),
        "{e:?}"
    );
    assert!(!s.book.lock().unwrap().requests.contains(&OUT_PLACE_ORDER));
}

#[tokio::test]
async fn a_gateway_too_old_for_the_settings_request_is_refused() {
    let mut b = paper_book();
    b.server_version = 218;
    let s = stand_in(b).await;
    let e = adapter(&s).await.err().unwrap();
    assert_eq!(
        e,
        ConnectError::Refused(Refusal::OldGateway {
            have: 218,
            need: 219
        })
    );
    // ibapi itself refuses anything older than 213, before the adapter is asked.
    let mut b = paper_book();
    b.server_version = 212;
    let s = stand_in(b).await;
    let r = tokio::time::timeout(WAIT, IbapiGateway::connect_to(&s.addr, 11, rate_limiter()))
        .await
        .unwrap();
    assert!(r.is_err());
}

#[tokio::test]
async fn an_order_reaches_the_wire_as_doc_8_says_and_its_status_comes_back() {
    let s = stand_in(paper_book()).await;
    let (a, mut events) = adapter(&s).await.unwrap();
    a.submit(&intent(
        1,
        Purpose::Entry,
        OrderType::Limit { limit: d("187.43") },
    ))
    .await
    .unwrap();
    a.submit(&intent(
        2,
        Purpose::Stop,
        OrderType::Stop { stop: d("180") },
    ))
    .await
    .unwrap();
    assert_eq!(
        next_event(&mut events).await,
        BrokerEvent::Status {
            intent: id(1),
            status: BrokerStatus::Working
        }
    );
    assert_eq!(
        next_event(&mut events).await,
        BrokerEvent::Status {
            intent: id(2),
            status: BrokerStatus::Working
        }
    );

    let placed = s.book.lock().unwrap().placed.clone();
    assert_eq!(placed.len(), 2);
    let (e, st) = (&placed[0], &placed[1]);
    assert_eq!(e.order_id, Some(100));
    let c = e.contract.as_ref().unwrap();
    assert_eq!(
        (
            c.symbol.as_deref(),
            c.sec_type.as_deref(),
            c.exchange.as_deref(),
            c.currency.as_deref()
        ),
        (Some("AAPL"), Some("STK"), Some("SMART"), Some("USD"))
    );
    let o = e.order.as_ref().unwrap();
    assert_eq!(o.order_ref.as_deref(), Some(id(1).to_string().as_str()));
    assert_eq!(o.account.as_deref(), Some("DU4200002"));
    assert_eq!(
        (
            o.action.as_deref(),
            o.order_type.as_deref(),
            o.lmt_price,
            o.tif.as_deref()
        ),
        (Some("BUY"), Some("LMT"), Some(187.43), Some("DAY"))
    );
    assert_eq!(
        o.total_quantity
            .as_deref()
            .map(|q| q.parse::<Decimal>().unwrap()),
        Some(d("10"))
    );
    assert_ne!(o.outside_rth, Some(true));
    assert_ne!(o.transmit, Some(false));
    assert_eq!(st.order_id, Some(101));
    let so = st.order.as_ref().unwrap();
    assert_eq!(
        (
            so.action.as_deref(),
            so.order_type.as_deref(),
            so.aux_price,
            so.tif.as_deref()
        ),
        (Some("SELL"), Some("STP"), Some(180.0), Some("GTC"))
    );
}

#[tokio::test]
async fn a_cancel_reaches_the_wire_and_its_confirmation_comes_back() {
    let s = stand_in(paper_book()).await;
    let (a, mut events) = adapter(&s).await.unwrap();
    a.submit(&intent(1, Purpose::Entry, OrderType::Market))
        .await
        .unwrap();
    assert_eq!(
        next_event(&mut events).await,
        BrokerEvent::Status {
            intent: id(1),
            status: BrokerStatus::Working
        }
    );
    a.cancel(id(1)).await.unwrap();
    assert_eq!(
        next_event(&mut events).await,
        BrokerEvent::Status {
            intent: id(1),
            status: BrokerStatus::Cancelled
        }
    );
    assert_eq!(s.book.lock().unwrap().cancels, [100]);
}

#[tokio::test]
async fn a_pushed_fill_reaches_the_actor_once() {
    let s = stand_in(paper_book()).await;
    let (a, mut events) = adapter(&s).await.unwrap();
    a.submit(&intent(1, Purpose::Entry, OrderType::Market))
        .await
        .unwrap();
    assert!(matches!(
        next_event(&mut events).await,
        BrokerEvent::Status { .. }
    ));
    let fill = frame(
        IN_EXECUTION,
        &PExecutionDetails {
            req_id: Some(-1),
            contract: Some(stock("AAPL")),
            execution: Some(pexec(
                "0001f4e8.57427bc1.01.01",
                100,
                &id(1).to_string(),
                "10",
                187.43,
            )),
        },
    );
    s.push.send(fill.clone()).unwrap();
    s.push.send(fill).unwrap();
    assert_eq!(
        next_event(&mut events).await,
        BrokerEvent::Fill(Execution {
            exec_id: "0001f4e8.57427bc1.01.01".into(),
            intent: id(1),
            qty: d("10"),
            price: d("187.43")
        })
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(300), events.recv())
            .await
            .is_err(),
        "the second copy is not reported"
    );
    // Its commission report follows, by execution id (8.7), and is passed on once.
    let report = frame(
        IN_COMMISSION,
        &pcommission("0001f4e8.57427bc1.01.01", 1.0, Some(f64::MAX)),
    );
    s.push.send(report.clone()).unwrap();
    s.push.send(report).unwrap();
    assert_eq!(
        next_event(&mut events).await,
        BrokerEvent::Commission(Commission {
            exec_id: "0001f4e8.57427bc1.01.01".into(),
            amount: d("1"),
            currency: "USD".into(),
            // IBKR sends the largest double for "no figure".
            realized_pnl: None,
        })
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(300), events.recv())
            .await
            .is_err(),
        "the second copy is not reported"
    );
}

#[tokio::test]
async fn the_days_commissions_come_with_the_days_executions() {
    let (e, x) = (id(1).to_string(), id(2).to_string());
    let mut b = paper_book();
    b.executions = vec![
        pexec("0001.01", 90, &e, "4", 187.43),
        pexec("0002.01", 90, &e, "6", 187.5),
        pexec("0003.01", 91, &x, "10", 190.0),
    ];
    b.commissions = vec![
        pcommission("0001.01", 1.0, None),
        pcommission("0002.01", 0.35, None),
        pcommission("0003.01", 1.0, Some(25.65)),
    ];
    let s = stand_in(b).await;
    let (a, _events) = adapter(&s).await.unwrap();
    let c = |id: &str, amount: &str, realized: Option<&str>| Commission {
        exec_id: id.into(),
        amount: d(amount),
        currency: "USD".into(),
        realized_pnl: realized.map(d),
    };
    assert_eq!(
        a.commissions().await.unwrap(),
        [
            c("0001.01", "1", None),
            c("0002.01", "0.35", None),
            c("0003.01", "1", Some("25.65"))
        ]
    );
    // The executions themselves still arrive whole with the reports in between.
    assert_eq!(a.executions().await.unwrap().len(), 3);
}

#[tokio::test]
async fn a_lost_connection_code_on_the_wire_stops_orders() {
    let s = stand_in(paper_book()).await;
    let (a, _events) = adapter(&s).await.unwrap();
    s.push
        .send(frame(
            IN_ERROR,
            &PError {
                id: Some(-1),
                error_time: None,
                error_code: Some(1100),
                error_msg: Some(
                    "Connectivity between IB and Trader Workstation has been lost.".into(),
                ),
            },
        ))
        .unwrap();
    let mut h = a.health();
    tokio::time::timeout(WAIT, h.wait_for(|h| !h.link_up))
        .await
        .expect("1100 arrived")
        .unwrap();
    assert!(
        a.submit(&intent(
            1,
            Purpose::Stop,
            OrderType::Stop { stop: d("180") }
        ))
        .await
        .is_err()
    );
    s.push
        .send(frame(
            IN_ERROR,
            &PError {
                id: Some(-1),
                error_time: None,
                error_code: Some(1102),
                error_msg: Some("Connectivity restored - data maintained".into()),
            },
        ))
        .unwrap();
    tokio::time::timeout(WAIT, h.wait_for(|h| h.link_up))
        .await
        .expect("1102 arrived")
        .unwrap();
    a.submit(&intent(
        1,
        Purpose::Stop,
        OrderType::Stop { stop: d("180") },
    ))
    .await
    .unwrap();
}

#[tokio::test]
async fn a_restart_learns_ibkrs_orders_and_the_snapshot_reads_back_from_the_wire() {
    let mut b = paper_book();
    let (e, st) = (id(1).to_string(), id(2).to_string());
    b.completed = vec![PCompletedOrder {
        contract: Some(stock("AAPL")),
        order: Some(po(90, &e, "BUY", "LMT", "0", "10", 0)),
        order_state: Some(POrderState {
            status: Some("Filled".into()),
        }),
    }];
    b.open = vec![POpenOrder {
        order_id: Some(91),
        contract: Some(stock("AAPL")),
        order: Some(po(91, &st, "SELL", "STP", "10", "0", 90)),
        order_state: Some(POrderState {
            status: Some("PreSubmitted".into()),
        }),
    }];
    b.executions = vec![pexec("0001.01", 90, &e, "10", 187.43)];
    b.positions = vec![PPosition {
        account: Some("DU4200002".into()),
        contract: Some(stock("AAPL")),
        position: Some("10".into()),
        avg_cost: Some(187.43),
    }];
    let s = stand_in(b).await;
    let (a, _events) = adapter(&s).await.unwrap();
    assert_eq!(
        (a.order_id_of(id(1)), a.order_id_of(id(2))),
        (Some(90), Some(91))
    );
    assert_eq!(a.next_order_id(), 100);

    let mut orders = a.orders().await.unwrap();
    orders.sort_by_key(|o| o.intent);
    assert_eq!(
        orders
            .iter()
            .map(|o| (o.intent, o.status))
            .collect::<Vec<_>>(),
        [
            (id(1), BrokerStatus::Filled),
            (id(2), BrokerStatus::Working)
        ]
    );
    assert_eq!(
        a.executions().await.unwrap(),
        [Execution {
            exec_id: "0001.01".into(),
            intent: id(1),
            qty: d("10"),
            price: d("187.43")
        }]
    );
    let snap = a.snapshot().await.unwrap();
    assert_eq!(snap.open[0].parent_id, Some(90));
    assert_eq!(snap.open[0].status, reconcile::Status::Working);
    assert_eq!(
        (snap.completed[0].filled, snap.completed[0].total_quantity),
        (d("10"), d("0"))
    );
    assert_eq!(snap.positions.get("AAPL"), Some(&d("10")));
    // The order already at IBKR is never sent again.
    assert!(
        a.submit(&intent(1, Purpose::Entry, OrderType::Market))
            .await
            .is_err()
    );
    assert!(s.book.lock().unwrap().placed.is_empty());
}

#[tokio::test]
async fn the_lists_are_the_whole_accounts_not_only_this_clients() {
    let s = stand_in(paper_book()).await;
    let (a, _events) = adapter(&s).await.unwrap();
    a.orders().await.unwrap();
    let b = s.book.lock().unwrap();
    // Every open order in the account, the ones you placed by hand included (8.2), and every completed order,
    // not only the API's (8.8).
    assert!(b.requests.contains(&OUT_ALL_OPEN_ORDERS));
    assert!(!b.requests.contains(&OUT_OPEN_ORDERS));
    assert!(!b.completed_api_only.is_empty());
    assert!(
        b.completed_api_only.iter().all(|a| *a != Some(true)),
        "{:?}",
        b.completed_api_only
    );
}

#[tokio::test]
async fn positions_without_their_end_marker_are_not_a_snapshot() {
    let mut b = paper_book();
    b.positions_end = false;
    b.positions = vec![PPosition {
        account: Some("DU4200002".into()),
        contract: Some(stock("AAPL")),
        position: Some("10".into()),
        avg_cost: Some(1.0),
    }];
    let s = stand_in(b).await;
    let (gw, _u) = connect(&s).await;
    let gw = gw.with_list_timeout(Duration::from_millis(500));
    let e = gw.positions().await.unwrap_err();
    assert!(e.0.contains("end marker"), "{e}");
}

fn summary_row(
    account: &str,
    tag: &str,
    value: &str,
    currency: &str,
) -> (String, String, String, String) {
    (account.into(), tag.into(), value.into(), currency.into())
}

#[tokio::test]
async fn the_cash_figure_is_asked_for_by_currency_and_read_back_from_the_wire() {
    let mut b = paper_book();
    b.summary = vec![
        summary_row("DU4200002", "CashBalance", "98450.25", "USD"),
        summary_row("DU4200002", "TotalCashBalance", "98450.25", "USD"),
        summary_row("DU4200002", "CashBalance", "1200.00", "CAD"),
        // Another account under the same login is not this account's cash.
        summary_row("DU9999999", "CashBalance", "5.00", "USD"),
    ];
    let s = stand_in(b).await;
    let (a, _events) = adapter(&s).await.unwrap();
    let cash = a.cash().await.unwrap();
    assert_eq!(cash.usd, d("98450.25"));
    assert_eq!(cash.cad, Some(d("1200.00")));
    let b = s.book.lock().unwrap();
    // 8.8: the per-currency ledger rows, which is where IBKR reports cash by currency.
    assert_eq!(
        b.summary_asked,
        vec![("All".to_string(), "$LEDGER:USD,$LEDGER:CAD".to_string())]
    );
    // Reading cash never places or cancels anything.
    assert!(b.placed.is_empty() && b.cancels.is_empty());
}

#[tokio::test]
async fn a_cash_reply_without_its_end_marker_is_not_a_figure() {
    let mut b = paper_book();
    b.summary = vec![summary_row("DU4200002", "CashBalance", "98450.25", "USD")];
    b.summary_end = false;
    let s = stand_in(b).await;
    let (gw, _u) = connect(&s).await;
    let gw = gw.with_list_timeout(Duration::from_millis(500));
    let e = gw.ledger().await.unwrap_err();
    assert!(e.0.contains("end marker"), "{e}");
}

#[tokio::test]
async fn the_usd_cad_tick_is_read_from_the_contract_details_on_the_wire() {
    let mut b = paper_book();
    b.ticks = vec!["0.00005".into()];
    let s = stand_in(b).await;
    let (a, _events) = adapter(&s).await.unwrap();
    assert_eq!(a.fx_tick().await.unwrap(), d("0.00005"));
    let b = s.book.lock().unwrap();
    // The pair itself was asked for: USD.CAD as a currency pair on IDEALPRO.
    assert_eq!(b.details_asked.len(), 1);
    let c = &b.details_asked[0];
    assert_eq!(
        (
            c.symbol.as_deref(),
            c.sec_type.as_deref(),
            c.currency.as_deref(),
            c.exchange.as_deref()
        ),
        (Some("USD"), Some("CASH"), Some("CAD"), Some("IDEALPRO"))
    );
    // Asking for the tick never places or cancels anything.
    assert!(b.placed.is_empty() && b.cancels.is_empty());
}

#[tokio::test]
async fn a_details_reply_with_no_contract_or_no_end_is_not_a_tick() {
    // IBKR knows no such pair: the reply ends with no row.
    let s = stand_in(paper_book()).await;
    let (gw, _u) = connect(&s).await;
    let e = gw.usd_cad_tick().await.unwrap_err();
    assert!(e.0.contains("no USD.CAD"), "{e}");
    // A reply that never ends is not waited for.
    let mut b = paper_book();
    b.ticks = vec!["0.00005".into()];
    b.details_end = false;
    let s = stand_in(b).await;
    let (gw, _u) = connect(&s).await;
    let gw = gw.with_list_timeout(Duration::from_millis(500));
    assert!(gw.usd_cad_tick().await.is_err());
}
