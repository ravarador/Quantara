//! The IBKR adapter against a scripted Gateway (Stage 5, B50; Doc 8): the checks at connect, order ids and the
//! save-before-send rule, the order IBKR receives, statuses, fills once per execution id, message codes, and the
//! snapshot a restart is matched against. Nothing here can reach IBKR: the Gateway is a struct in this process.

mod support;

use broker_ibkr::adapter::{
    ConnectError, IbkrAdapter, NO_SUCH_ORDER, Options, REFUSED_BEFORE_SENDING,
};
use broker_ibkr::connect::{Hello, Refusal};
use broker_ibkr::gateway::{GatewayError, Update};
use broker_ibkr::reconcile::{self, Ledger, Saved, Verdict};
use broker_ibkr::settings::Problem;
use domain::{
    AccountId, IntentId, Live, OrderIntent, OrderSpec, OrderType, Paper, Purpose, RiskDecisionId,
    Symbol, TimeInForce,
};
use ibapi::orders::{Action, ExecutionSide, OrderStatusKind as K, TimeInForce as IbTif};
use ports::{AdapterError, BrokerEvent, BrokerOrder, BrokerStatus, Execution, ExecutionAdapter};
use rust_decimal::Decimal;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use support::*;
use tokio::sync::mpsc;

type Paperish = IbkrAdapter<Paper, Arc<ScriptedGateway>>;

fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}

fn id(n: u128) -> IntentId {
    IntentId::from_u128(0x0197_a1b2_0000_7000_8000_0000_0000_0000 + n)
}

fn intent<E: domain::EnvKind>(
    n: u128,
    purpose: Purpose,
    qty: &str,
    ty: OrderType,
) -> OrderIntent<E> {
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
        spec: OrderSpec::new(purpose, d(qty), ty, tif).unwrap(),
        risk_decision: RiskDecisionId::from_u128(2),
    }
}

fn entry(n: u128) -> OrderIntent<Paper> {
    intent(
        n,
        Purpose::Entry,
        "10",
        OrderType::Limit { limit: d("187.43") },
    )
}

fn stop(n: u128) -> OrderIntent<Paper> {
    intent(
        n,
        Purpose::Stop,
        "10",
        OrderType::Stop { stop: d("180.00") },
    )
}

/// Every (intent, order id) the save hook was given, in order.
type Saved_ = Arc<Mutex<Vec<(IntentId, i32)>>>;

struct Run {
    adapter: Arc<Paperish>,
    gw: Arc<ScriptedGateway>,
    saved: Saved_,
    updates: mpsc::Sender<Update>,
    events: mpsc::Receiver<BrokerEvent>,
}

fn opts(last_saved: Option<i32>, saved: &Saved_) -> Options {
    let log = saved.clone();
    let mut o = Options::new(
        PAPER_ACCOUNT,
        last_saved,
        Box::new(move |i, id| {
            log.lock().unwrap().push((i, id));
            Ok(())
        }),
    );
    o.clock_ms = Box::new(|| 1_000_000);
    o
}

async fn start_with(gw: ScriptedGateway, last_saved: Option<i32>) -> Result<Run, ConnectError> {
    let gw = Arc::new(gw);
    let saved: Saved_ = Arc::default();
    let (utx, urx) = mpsc::channel(64);
    let (etx, erx) = mpsc::channel(64);
    let (adapter, _pump) = Paperish::start(gw.clone(), opts(last_saved, &saved), urx, etx).await?;
    Ok(Run {
        adapter,
        gw,
        saved,
        updates: utx,
        events: erx,
    })
}

async fn start(gw: ScriptedGateway) -> Run {
    start_with(gw, None).await.unwrap()
}

impl Run {
    async fn push(&self, u: Update) {
        self.updates.send(u).await.unwrap();
    }

    /// Lets the pump take everything pushed so far: an empty update round trip.
    async fn settle(&self) {
        let mut h = self.adapter.health();
        let before = h.borrow().reconcile_requests;
        // A -6 only asks for a reconciliation; when its count shows, every earlier update was taken.
        self.push(Update::Code {
            code: -6,
            text: String::new(),
            order_id: None,
        })
        .await;
        tokio::time::timeout(
            Duration::from_secs(5),
            h.wait_for(|h| h.reconcile_requests > before),
        )
        .await
        .expect("the pump took the updates")
        .unwrap();
    }

    async fn code(&self, code: i32) {
        self.push(Update::Code {
            code,
            text: format!("code {code}"),
            order_id: None,
        })
        .await;
        self.settle().await;
    }

    fn health(&self) -> broker_ibkr::health::Health {
        self.adapter.health().borrow().clone()
    }
}

// ---- At connect -------------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_wrong_account_or_an_old_gateway_is_refused_before_anything_is_sent() {
    let wrong = ScriptedGateway::paper();
    wrong.with(|s| s.hello.as_mut().unwrap().accounts = vec!["DU999".into()]);
    let e = start_with(wrong, None).await.err().unwrap();
    assert!(
        matches!(e, ConnectError::Refused(Refusal::AccountNotLoggedIn { .. })),
        "{e:?}"
    );

    let old = ScriptedGateway::paper();
    old.with(|s| s.hello.as_mut().unwrap().server_version = 218);
    let e = start_with(old, None).await.err().unwrap();
    assert_eq!(
        e,
        ConnectError::Refused(Refusal::OldGateway {
            have: 218,
            need: 219
        })
    );

    // A live login on the paper Gateway: the configured account isn't even a paper account.
    let gw = Arc::new(ScriptedGateway::live());
    let (_u, urx) = mpsc::channel(1);
    let (etx, _e) = mpsc::channel(1);
    let saved: Saved_ = Arc::default();
    let mut o = opts(None, &saved);
    o.account = LIVE_ACCOUNT.into();
    let e = Paperish::start(gw.clone(), o, urx, etx)
        .await
        .err()
        .unwrap();
    assert!(
        matches!(e, ConnectError::Refused(Refusal::WrongKindOfAccount { .. })),
        "{e:?}"
    );
    assert!(gw.placed().is_empty());
}

#[tokio::test]
async fn live_checks_its_own_gateway() {
    let gw = Arc::new(ScriptedGateway::live());
    let (_u, urx) = mpsc::channel(1);
    let (etx, _e) = mpsc::channel(1);
    let o = Options::new(LIVE_ACCOUNT, None, Box::new(|_, _| Ok(())));
    let (a, _) = IbkrAdapter::<Live, _>::start(gw.clone(), o, urx, etx)
        .await
        .unwrap();
    assert!(a.health().borrow().entries_allowed());
    a.submit(&intent::<Live>(1, Purpose::Entry, "1", OrderType::Market))
        .await
        .unwrap();
    assert_eq!(gw.placed()[0].2.account, LIVE_ACCOUNT);

    // Paper's settings on the live Gateway: port 4002 and master 11 are wrong for Live.
    let gw = Arc::new(ScriptedGateway::live());
    gw.with(|s| s.config = Some(Ok(good_config(4002, 11))));
    let (_u, urx) = mpsc::channel(1);
    let (etx, _e) = mpsc::channel(1);
    let o = Options::new(LIVE_ACCOUNT, None, Box::new(|_, _| Ok(())));
    let (a, _) = IbkrAdapter::<Live, _>::start(gw, o, urx, etx)
        .await
        .unwrap();
    assert_eq!(
        a.health().borrow().settings,
        [
            Problem::WrongPort {
                expected: 4001,
                actual: 4002
            },
            Problem::MasterClientId {
                expected: 21,
                actual: 11
            }
        ]
    );
}

#[tokio::test]
async fn a_settings_difference_suspends_entries_but_stops_still_go() {
    let gw = ScriptedGateway::paper();
    gw.with(|s| {
        s.config
            .as_mut()
            .unwrap()
            .as_mut()
            .unwrap()
            .api
            .as_mut()
            .unwrap()
            .settings
            .as_mut()
            .unwrap()
            .read_only_api = Some(true)
    });
    let r = start(gw).await;
    assert_eq!(r.health().settings, [Problem::ReadOnlyApi]);
    let e = r.adapter.submit(&entry(1)).await.unwrap_err();
    assert!(
        matches!(&e, AdapterError::Unavailable(why) if why.contains("ReadOnlyApi")),
        "{e:?}"
    );
    assert!(r.gw.placed().is_empty() && r.saved.lock().unwrap().is_empty());
    r.adapter.submit(&stop(2)).await.unwrap();
    assert_eq!(r.gw.placed().len(), 1);
}

#[tokio::test]
async fn settings_gateway_does_not_report_count_as_a_difference() {
    let gw = ScriptedGateway::paper();
    gw.with(|s| s.config = Some(Err(GatewayError("timed out".into()))));
    let r = start(gw).await;
    assert_eq!(r.health().settings, [Problem::NotReported("settings")]);
    assert!(r.adapter.submit(&entry(1)).await.is_err());
}

// ---- Order ids and sending --------------------------------------------------------------------------------------

#[tokio::test]
async fn ids_start_after_both_the_gateway_and_the_saved_ones() {
    let gw = ScriptedGateway::paper();
    gw.with(|s| s.hello.as_mut().unwrap().next_order_id = 50);
    assert_eq!(
        start_with(gw, Some(70))
            .await
            .unwrap()
            .adapter
            .next_order_id(),
        71
    );
    let gw = ScriptedGateway::paper();
    gw.with(|s| s.hello.as_mut().unwrap().next_order_id = 50);
    assert_eq!(
        start_with(gw, Some(49))
            .await
            .unwrap()
            .adapter
            .next_order_id(),
        50
    );
    let gw = ScriptedGateway::paper();
    gw.with(|s| s.hello.as_mut().unwrap().next_order_id = 50);
    assert_eq!(
        start_with(gw, None).await.unwrap().adapter.next_order_id(),
        50
    );
}

#[tokio::test]
async fn ids_also_start_after_every_order_ibkr_already_has() {
    // An order from before the restart whose id was never saved (it left, then the service died).
    let gw = ScriptedGateway::paper();
    gw.with(|s| {
        s.hello.as_mut().unwrap().next_order_id = 5;
        s.open.push(order_data(
            90,
            PAPER_ACCOUNT,
            &id(1).to_string(),
            "AAPL",
            Action::Sell,
            "STP",
            K::PreSubmitted,
            10.0,
            0.0,
        ));
    });
    let r = start(gw).await;
    assert_eq!(r.adapter.next_order_id(), 91);
    assert_eq!(r.adapter.order_id_of(id(1)), Some(90));
}

#[tokio::test]
async fn each_order_gets_the_next_id_saved_before_it_is_sent() {
    let gw = ScriptedGateway::paper();
    gw.with(|s| s.hello.as_mut().unwrap().next_order_id = 100);
    let r = start(gw).await;
    let ack = r.adapter.submit(&entry(1)).await.unwrap();
    assert_eq!((ack.env, ack.intent), (domain::Env::Paper, id(1)));
    r.adapter.submit(&stop(2)).await.unwrap();
    assert_eq!(*r.saved.lock().unwrap(), [(id(1), 100), (id(2), 101)]);
    let placed = r.gw.placed();
    assert_eq!(placed.iter().map(|p| p.0).collect::<Vec<_>>(), [100, 101]);
    // The order IBKR receives (8.6).
    let (_, c, o) = &placed[0];
    assert_eq!(c.symbol.to_string(), "AAPL");
    assert_eq!(o.order_ref, id(1).to_string());
    assert_eq!(o.account, PAPER_ACCOUNT);
    assert_eq!(
        (
            o.action,
            o.order_type.as_str(),
            o.total_quantity,
            o.limit_price
        ),
        (Action::Buy, "LMT", 10.0, Some(187.43))
    );
    assert_eq!(o.tif, IbTif::Day);
    assert!(!o.outside_rth && o.transmit);
    let (_, _, s) = &placed[1];
    assert_eq!(
        (s.action, s.order_type.as_str(), s.aux_price, s.tif.clone()),
        (Action::Sell, "STP", Some(180.0), IbTif::GoodTillCanceled)
    );
}

#[tokio::test]
async fn an_order_whose_id_was_not_saved_is_not_sent() {
    let gw = Arc::new(ScriptedGateway::paper());
    let (_u, urx) = mpsc::channel(1);
    let (etx, _e) = mpsc::channel(1);
    let o = Options::new(
        PAPER_ACCOUNT,
        None,
        Box::new(|_, _| Err("database down".into())),
    );
    let (a, _) = Paperish::start(gw.clone(), o, urx, etx).await.unwrap();
    let e = a.submit(&entry(1)).await.unwrap_err();
    assert!(
        matches!(&e, AdapterError::Unavailable(w) if w.contains("database down")),
        "{e:?}"
    );
    assert!(gw.placed().is_empty());
    // The id isn't handed out again, in case it was saved after all.
    assert_eq!(a.next_order_id(), 2);
}

#[tokio::test]
async fn an_intent_is_never_sent_twice() {
    let r = start(ScriptedGateway::paper()).await;
    r.adapter.submit(&entry(1)).await.unwrap();
    let e = r.adapter.submit(&entry(1)).await.unwrap_err();
    assert!(
        matches!(
            e,
            AdapterError::Rejected {
                code: REFUSED_BEFORE_SENDING,
                ..
            }
        ),
        "{e:?}"
    );
    assert_eq!(r.gw.placed().len(), 1);
}

#[tokio::test]
async fn an_intent_ibkr_already_has_is_never_sent_again_after_a_restart() {
    let gw = ScriptedGateway::paper();
    gw.with(|s| {
        s.completed.push(order_data(
            7,
            PAPER_ACCOUNT,
            &id(1).to_string(),
            "AAPL",
            Action::Buy,
            "LMT",
            K::Cancelled,
            10.0,
            0.0,
        ))
    });
    let r = start(gw).await;
    let e = r.adapter.submit(&entry(1)).await.unwrap_err();
    assert!(
        matches!(
            e,
            AdapterError::Rejected {
                code: REFUSED_BEFORE_SENDING,
                ..
            }
        ),
        "{e:?}"
    );
    assert!(r.gw.placed().is_empty());

    // Known by its ref alone: ibapi lists a completed order with id -1, and IBKR may send none of its own.
    let gw = ScriptedGateway::paper();
    gw.with(|s| {
        s.completed.push(completed_data(
            PAPER_ACCOUNT,
            &id(1).to_string(),
            Action::Buy,
            "LMT",
            K::Filled,
            0.0,
            10.0,
        ))
    });
    let r = start(gw).await;
    assert_eq!(r.adapter.order_id_of(id(1)), None);
    assert_eq!(r.adapter.next_order_id(), 1, "-1 and 0 are not ids");
    let e = r.adapter.submit(&entry(1)).await.unwrap_err();
    assert!(
        matches!(
            e,
            AdapterError::Rejected {
                code: REFUSED_BEFORE_SENDING,
                ..
            }
        ),
        "{e:?}"
    );
    assert!(r.gw.placed().is_empty());
    assert_eq!(
        r.adapter.orders().await.unwrap(),
        [BrokerOrder {
            intent: id(1),
            status: BrokerStatus::Filled
        }]
    );
    let snap = r.adapter.snapshot().await.unwrap();
    assert_eq!(snap.completed[0].order_id, 0);
}

#[tokio::test]
async fn an_order_ibkr_would_reject_never_leaves() {
    let r = start(ScriptedGateway::paper()).await;
    let off_tick = intent::<Paper>(
        1,
        Purpose::Entry,
        "10",
        OrderType::Limit {
            limit: d("187.435"),
        },
    );
    let e = r.adapter.submit(&off_tick).await.unwrap_err();
    assert!(
        matches!(&e, AdapterError::Rejected { code: REFUSED_BEFORE_SENDING, message } if message.contains("NotOnTick")),
        "{e:?}"
    );
    let part = intent::<Paper>(2, Purpose::Entry, "0.5", OrderType::Market);
    assert!(matches!(
        r.adapter.submit(&part).await,
        Err(AdapterError::Rejected {
            code: REFUSED_BEFORE_SENDING,
            ..
        })
    ));
    assert!(r.gw.placed().is_empty() && r.saved.lock().unwrap().is_empty());
    // No id was used up.
    assert_eq!(r.adapter.next_order_id(), 1);
}

#[tokio::test]
async fn a_gateway_that_fails_to_send_is_reported_as_unavailable() {
    let r = start(ScriptedGateway::paper()).await;
    r.gw.with(|s| s.place_fails = Some(GatewayError("not connected".into())));
    let e = r.adapter.submit(&entry(1)).await.unwrap_err();
    assert!(
        matches!(&e, AdapterError::Unavailable(w) if w.contains("not connected")),
        "{e:?}"
    );
    // The id was saved, so the intent is never sent again: the reconciliation decides what happened (8.8).
    assert_eq!(r.adapter.order_id_of(id(1)), Some(1));
    assert!(matches!(
        r.adapter.submit(&entry(1)).await,
        Err(AdapterError::Rejected { .. })
    ));
}

// ---- Cancels ----------------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_cancel_goes_to_the_intents_order_and_only_that_one() {
    let r = start(ScriptedGateway::paper()).await;
    r.adapter.submit(&entry(1)).await.unwrap();
    r.adapter.submit(&stop(2)).await.unwrap();
    r.adapter.cancel(id(1)).await.unwrap();
    assert_eq!(r.gw.cancels(), [1]);
    let e = r.adapter.cancel(id(9)).await.unwrap_err();
    assert!(
        matches!(
            e,
            AdapterError::Rejected {
                code: NO_SUCH_ORDER,
                ..
            }
        ),
        "{e:?}"
    );
}

#[tokio::test]
async fn an_order_from_before_a_restart_can_be_cancelled() {
    let gw = ScriptedGateway::paper();
    gw.with(|s| {
        s.open.push(order_data(
            44,
            PAPER_ACCOUNT,
            &id(3).to_string(),
            "AAPL",
            Action::Buy,
            "LMT",
            K::Submitted,
            10.0,
            0.0,
        ))
    });
    let r = start(gw).await;
    r.adapter.cancel(id(3)).await.unwrap();
    assert_eq!(r.gw.cancels(), [44]);
}

// ---- What IBKR reports ------------------------------------------------------------------------------------------

#[tokio::test]
async fn orders_map_every_status_and_an_open_order_wins_over_a_completed_one() {
    let gw = ScriptedGateway::paper();
    let r = |n| id(n).to_string();
    gw.with(|s| {
        s.open = vec![
            order_data(
                1,
                PAPER_ACCOUNT,
                &r(1),
                "AAPL",
                Action::Sell,
                "STP",
                K::PreSubmitted,
                10.0,
                0.0,
            ),
            order_data(
                2,
                PAPER_ACCOUNT,
                &r(2),
                "AAPL",
                Action::Buy,
                "LMT",
                K::PendingCancel,
                10.0,
                0.0,
            ),
            order_data(
                3,
                PAPER_ACCOUNT,
                &r(3),
                "AAPL",
                Action::Buy,
                "LMT",
                K::ApiCancelled,
                10.0,
                0.0,
            ),
            order_data(
                4,
                PAPER_ACCOUNT,
                &r(4),
                "AAPL",
                Action::Buy,
                "LMT",
                K::ApiPending,
                10.0,
                0.0,
            ),
            // Yours, placed by hand: no ref of ours. And another account's.
            order_data(
                5,
                PAPER_ACCOUNT,
                "",
                "AAPL",
                Action::Buy,
                "LMT",
                K::Submitted,
                10.0,
                0.0,
            ),
            order_data(
                6,
                "DU999",
                &r(6),
                "AAPL",
                Action::Buy,
                "LMT",
                K::Submitted,
                10.0,
                0.0,
            ),
        ];
        s.completed = vec![
            order_data(
                1,
                PAPER_ACCOUNT,
                &r(1),
                "AAPL",
                Action::Sell,
                "STP",
                K::Cancelled,
                10.0,
                0.0,
            ),
            order_data(
                7,
                PAPER_ACCOUNT,
                &r(7),
                "AAPL",
                Action::Buy,
                "LMT",
                K::Filled,
                0.0,
                10.0,
            ),
            order_data(
                8,
                PAPER_ACCOUNT,
                &r(8),
                "AAPL",
                Action::Buy,
                "LMT",
                K::ApiCancelled,
                10.0,
                0.0,
            ),
            order_data(
                9,
                PAPER_ACCOUNT,
                &r(9),
                "AAPL",
                Action::Buy,
                "LMT",
                K::Inactive,
                10.0,
                0.0,
            ),
        ];
    });
    let run = start(gw).await;
    let mut got = run.adapter.orders().await.unwrap();
    got.sort_by_key(|o| o.intent);
    let want = |n, status| BrokerOrder {
        intent: id(n),
        status,
    };
    assert_eq!(
        got,
        [
            want(1, BrokerStatus::Working),
            want(2, BrokerStatus::Working),
            want(3, BrokerStatus::Working),
            want(4, BrokerStatus::Unknown),
            want(7, BrokerStatus::Filled),
            want(8, BrokerStatus::Cancelled),
            want(9, BrokerStatus::Cancelled),
        ]
    );
}

#[tokio::test]
async fn executions_are_this_accounts_with_exact_numbers() {
    let gw = ScriptedGateway::paper();
    gw.with(|s| {
        s.executions = vec![
            exec_data(
                "0001.01",
                PAPER_ACCOUNT,
                &id(1).to_string(),
                "AAPL",
                ExecutionSide::Bought,
                7.0,
                187.43,
            ),
            exec_data(
                "0002.01",
                PAPER_ACCOUNT,
                "",
                "AAPL",
                ExecutionSide::Bought,
                1.0,
                187.0,
            ),
            exec_data(
                "0003.01",
                "DU999",
                &id(1).to_string(),
                "AAPL",
                ExecutionSide::Bought,
                1.0,
                187.0,
            ),
        ]
    });
    let r = start(gw).await;
    assert_eq!(
        r.adapter.executions().await.unwrap(),
        [Execution {
            exec_id: "0001.01".into(),
            intent: id(1),
            qty: d("7"),
            price: d("187.43")
        }]
    );
}

#[tokio::test]
async fn an_unreadable_execution_is_an_error_not_a_lost_fill() {
    let gw = ScriptedGateway::paper();
    gw.with(|s| {
        s.executions = vec![exec_data(
            "0001.01",
            PAPER_ACCOUNT,
            &id(1).to_string(),
            "AAPL",
            ExecutionSide::Bought,
            f64::NAN,
            1.0,
        )]
    });
    let r = start_with(gw, None).await;
    // The connect itself only marks it; asking for the executions fails rather than leaving the fill out.
    let r = r.unwrap();
    assert!(matches!(
        r.adapter.executions().await,
        Err(AdapterError::Unavailable(_))
    ));
}

#[tokio::test]
async fn a_gateway_that_does_not_answer_lists_makes_the_adapter_unavailable() {
    let r = start(ScriptedGateway::paper()).await;
    r.gw.with(|s| s.lists_fail = Some(GatewayError("timed out".into())));
    assert!(matches!(
        r.adapter.orders().await,
        Err(AdapterError::Unavailable(_))
    ));
    assert!(matches!(
        r.adapter.executions().await,
        Err(AdapterError::Unavailable(_))
    ));
    assert!(r.adapter.snapshot().await.is_err());
}

// ---- Pushed updates ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn statuses_of_our_orders_reach_the_actor() {
    let mut r = start(ScriptedGateway::paper()).await;
    r.adapter.submit(&entry(1)).await.unwrap();
    r.push(Update::Status(status(1, K::Submitted))).await;
    r.push(Update::Status(status(999, K::Filled))).await; // not ours
    r.push(Update::Status(status(1, K::Cancelled))).await;
    r.settle().await;
    assert_eq!(
        r.events.recv().await.unwrap(),
        BrokerEvent::Status {
            intent: id(1),
            status: BrokerStatus::Working
        }
    );
    assert_eq!(
        r.events.recv().await.unwrap(),
        BrokerEvent::Status {
            intent: id(1),
            status: BrokerStatus::Cancelled
        }
    );
    assert!(r.events.try_recv().is_err());
}

#[tokio::test]
async fn a_fill_is_reported_once_however_often_ibkr_sends_it() {
    let mut r = start(ScriptedGateway::paper()).await;
    r.adapter.submit(&entry(1)).await.unwrap();
    let fill = exec_data(
        "0001f4e8.57427bc1.01.01",
        PAPER_ACCOUNT,
        &id(1).to_string(),
        "AAPL",
        ExecutionSide::Bought,
        4.0,
        187.43,
    );
    r.push(Update::Fill(fill.clone())).await;
    r.push(Update::Fill(fill)).await;
    // Someone else's fill, and a manual one.
    r.push(Update::Fill(exec_data(
        "x.01",
        "DU999",
        &id(1).to_string(),
        "AAPL",
        ExecutionSide::Bought,
        1.0,
        1.0,
    )))
    .await;
    r.push(Update::Fill(exec_data(
        "y.01",
        PAPER_ACCOUNT,
        "",
        "AAPL",
        ExecutionSide::Bought,
        1.0,
        1.0,
    )))
    .await;
    r.settle().await;
    assert_eq!(
        r.events.recv().await.unwrap(),
        BrokerEvent::Fill(Execution {
            exec_id: "0001f4e8.57427bc1.01.01".into(),
            intent: id(1),
            qty: d("4"),
            price: d("187.43")
        })
    );
    assert!(r.events.try_recv().is_err());
}

#[tokio::test]
async fn a_fill_from_before_a_restart_is_not_reported_again_as_new() {
    // The actor asks for the day's executions after a restart; the stream mustn't hand them over a second time.
    let gw = ScriptedGateway::paper();
    let f = exec_data(
        "0009.01",
        PAPER_ACCOUNT,
        &id(1).to_string(),
        "AAPL",
        ExecutionSide::Bought,
        2.0,
        10.0,
    );
    gw.with(|s| s.executions = vec![f.clone()]);
    let mut r = start(gw).await;
    r.push(Update::Fill(f)).await;
    r.settle().await;
    assert!(r.events.try_recv().is_err());
}

#[tokio::test]
async fn an_order_seen_on_the_stream_can_be_cancelled() {
    let r = start(ScriptedGateway::paper()).await;
    r.push(Update::Open(order_data(
        77,
        PAPER_ACCOUNT,
        &id(5).to_string(),
        "AAPL",
        Action::Sell,
        "STP",
        K::PreSubmitted,
        1.0,
        0.0,
    )))
    .await;
    r.settle().await;
    r.adapter.cancel(id(5)).await.unwrap();
    assert_eq!(r.gw.cancels(), [77]);
}

#[tokio::test]
async fn a_lost_link_stops_every_order_until_it_is_back() {
    let r = start(ScriptedGateway::paper()).await;
    r.code(1100).await;
    assert!(matches!(
        r.adapter.submit(&entry(1)).await,
        Err(AdapterError::Unavailable(_))
    ));
    assert!(matches!(
        r.adapter.submit(&stop(2)).await,
        Err(AdapterError::Unavailable(_))
    ));
    assert!(matches!(
        r.adapter.cancel(id(1)).await,
        Err(AdapterError::Unavailable(_))
    ));
    assert!(r.gw.placed().is_empty());
    let before = r.health().reconcile_requests;
    r.code(1102).await;
    assert_eq!(
        r.health().reconcile_requests,
        before + 2,
        "1102 asks for one, and settle's -6 for another"
    );
    r.adapter.submit(&entry(1)).await.unwrap();
}

#[tokio::test]
async fn an_order_bug_stops_entries_only() {
    let r = start(ScriptedGateway::paper()).await;
    r.code(103).await;
    assert!(
        matches!(r.adapter.submit(&entry(1)).await, Err(AdapterError::Unavailable(w)) if w.contains("103"))
    );
    r.adapter.submit(&stop(2)).await.unwrap();
}

/// How many times the hello and the settings were read.
fn reads(r: &Run) -> (usize, usize) {
    let s = r.gw.s.lock().unwrap();
    (s.hellos, s.configs)
}

#[tokio::test]
async fn a_reconnect_reads_the_settings_again() {
    let r = start(ScriptedGateway::paper()).await;
    assert_eq!(reads(&r), (1, 1));
    // Someone turned on Read-Only API while Gateway was restarting.
    r.gw.with(|s| {
        s.config
            .as_mut()
            .unwrap()
            .as_mut()
            .unwrap()
            .api
            .as_mut()
            .unwrap()
            .settings
            .as_mut()
            .unwrap()
            .read_only_api = Some(true)
    });
    r.code(-8).await;
    assert_eq!(reads(&r), (2, 2));
    assert_eq!(r.health().settings, [Problem::ReadOnlyApi]);
    assert!(r.adapter.submit(&entry(1)).await.is_err());
    // Fixed, and Gateway restarted again (1300: socket port reset).
    r.gw.with(|s| s.config = Some(Ok(good_config(4002, 11))));
    r.code(1300).await;
    assert!(r.health().settings.is_empty());
    r.adapter.submit(&entry(1)).await.unwrap();
}

#[tokio::test]
async fn a_reconnect_to_another_login_stops_everything() {
    let r = start(ScriptedGateway::paper()).await;
    r.gw.with(|s| {
        s.hello = Some(Hello {
            server_version: 222,
            accounts: vec!["DU999".into()],
            next_order_id: 1,
        })
    });
    r.code(-8).await;
    assert!(matches!(
        r.health().refused,
        Some(Refusal::AccountNotLoggedIn { .. })
    ));
    assert!(matches!(
        r.adapter.submit(&stop(1)).await,
        Err(AdapterError::Unavailable(_))
    ));
    r.gw.with(|s| s.hello.as_mut().unwrap().accounts = vec![PAPER_ACCOUNT.into()]);
    r.code(-8).await;
    assert_eq!(r.health().refused, None);
    r.adapter.submit(&stop(1)).await.unwrap();
}

#[tokio::test]
async fn a_reconnect_never_lowers_the_next_id() {
    let r = start(ScriptedGateway::paper()).await;
    r.adapter.submit(&entry(1)).await.unwrap();
    r.adapter.submit(&entry(2)).await.unwrap();
    // Both orders are done and IBKR lists them without their ids, so only the adapter remembers them.
    r.gw.with(|s| {
        s.hello.as_mut().unwrap().next_order_id = 1;
        s.open.clear();
    });
    r.code(-8).await;
    assert_eq!(r.adapter.next_order_id(), 3);
    r.gw.with(|s| s.hello.as_mut().unwrap().next_order_id = 40);
    r.code(-8).await;
    assert_eq!(r.adapter.next_order_id(), 40);
}

// ---- Matching after a restart (8.8) -----------------------------------------------------------------------------

#[tokio::test]
async fn the_snapshot_holds_this_accounts_orders_fills_and_positions() {
    let gw = ScriptedGateway::paper();
    let (e, s, t) = (id(1).to_string(), id(2).to_string(), id(3).to_string());
    gw.with(|sc| {
        let mut stop = order_data(
            11,
            PAPER_ACCOUNT,
            &s,
            "AAPL",
            Action::Sell,
            "STP",
            K::PreSubmitted,
            10.0,
            0.0,
        );
        stop.order.parent_id = 10;
        sc.open = vec![
            stop,
            order_data(
                12,
                "DU999",
                &t,
                "AAPL",
                Action::Sell,
                "LMT",
                K::Submitted,
                1.0,
                0.0,
            ),
        ];
        sc.completed = vec![order_data(
            10,
            PAPER_ACCOUNT,
            &e,
            "AAPL",
            Action::Buy,
            "LMT",
            K::Filled,
            0.0,
            10.0,
        )];
        sc.executions = vec![exec_data(
            "0001.01",
            PAPER_ACCOUNT,
            &e,
            "AAPL",
            ExecutionSide::Bought,
            10.0,
            187.43,
        )];
        sc.positions = vec![
            position(PAPER_ACCOUNT, "AAPL", 10.0),
            position("DU999", "AAPL", 99.0),
            position(PAPER_ACCOUNT, "MSFT", -0.0),
        ];
    });
    let r = start(gw).await;
    let snap = r.adapter.snapshot().await.unwrap();
    assert_eq!(snap.started_ms, 1_000_000);
    assert_eq!(snap.open.len(), 1);
    let o = &snap.open[0];
    assert_eq!(
        (
            o.order_id,
            o.order_ref.as_str(),
            o.order_type.as_str(),
            o.status,
            o.parent_id
        ),
        (11, s.as_str(), "STP", reconcile::Status::Working, Some(10))
    );
    assert_eq!(o.side, reconcile::Side::Sell);
    assert_eq!((o.total_quantity, o.filled), (d("10"), d("0")));
    let c = &snap.completed[0];
    assert_eq!(
        (c.status, c.total_quantity, c.filled, c.parent_id, c.side),
        (
            reconcile::Status::Filled,
            d("0"),
            d("10"),
            None,
            reconcile::Side::Buy
        )
    );
    assert_eq!(snap.executions.len(), 1);
    assert_eq!(
        (snap.executions[0].shares, snap.executions[0].side),
        (d("10"), reconcile::Side::Buy)
    );
    assert_eq!(snap.positions.get("AAPL"), Some(&d("10")));
    assert_eq!(snap.positions.get("MSFT"), Some(&d("0")));
}

#[tokio::test]
async fn a_restart_is_matched_from_the_snapshot_alone() {
    // Before the restart: an entry and its stop were sent and the entry filled while the service was down; a
    // second entry was saved but never left.
    let gw = ScriptedGateway::paper();
    let (e, s) = (id(1).to_string(), id(2).to_string());
    gw.with(|sc| {
        let mut stop = order_data(
            11,
            PAPER_ACCOUNT,
            &s,
            "AAPL",
            Action::Sell,
            "STP",
            K::PreSubmitted,
            10.0,
            0.0,
        );
        stop.order.parent_id = 10;
        sc.open = vec![stop];
        sc.completed = vec![order_data(
            10,
            PAPER_ACCOUNT,
            &e,
            "AAPL",
            Action::Buy,
            "LMT",
            K::Filled,
            0.0,
            10.0,
        )];
        sc.executions = vec![exec_data(
            "0001.01",
            PAPER_ACCOUNT,
            &e,
            "AAPL",
            ExecutionSide::Bought,
            10.0,
            187.43,
        )];
        sc.positions = vec![position(PAPER_ACCOUNT, "AAPL", 10.0)];
    });
    let r = start(gw).await;
    let snap = r.adapter.snapshot().await.unwrap();
    let saved = |n, side, state, parent: Option<String>| reconcile::Intent {
        intent_id: id(n).to_string(),
        symbol: "AAPL".into(),
        side,
        qty: d("10"),
        state,
        protective_stop: n == 2,
        parent,
        saved_ms: 0,
    };
    let intents = [
        saved(1, reconcile::Side::Buy, Saved::Working, None),
        saved(2, reconcile::Side::Sell, Saved::Working, Some(e.clone())),
        saved(3, reconcile::Side::Buy, Saved::Unconfirmed, None),
    ];
    let report = reconcile::reconcile(&intents, &Ledger::default(), &snap);
    let v = |n: u128| {
        report
            .verdicts
            .iter()
            .find(|(i, _)| *i == id(n).to_string())
            .unwrap()
            .1
            .clone()
    };
    assert_eq!(v(1), Verdict::Filled { filled: d("10") });
    assert_eq!(v(2), Verdict::Working);
    assert_eq!(v(3), Verdict::NeverSent);
    assert_eq!(report.new_executions, ["0001.01"]);
    assert!(
        report.position_mismatches.is_empty()
            && report.missing_stops.is_empty()
            && report.unknown_orders.is_empty()
    );
    // The intent that never left is not sent again by the reconciliation, and the adapter knows the other two.
    assert!(r.gw.placed().is_empty());
    assert_eq!(
        (
            r.adapter.order_id_of(id(1)),
            r.adapter.order_id_of(id(2)),
            r.adapter.order_id_of(id(3))
        ),
        (Some(10), Some(11), None)
    );
}
