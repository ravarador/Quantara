//! The IBKR adapter against a scripted Gateway (Stage 5, B50; Doc 8): the checks at connect, order ids and the
//! save-before-send rule, the order IBKR receives, statuses, fills once per execution id, message codes, and the
//! snapshot a restart is matched against. Nothing here can reach IBKR: the Gateway is a struct in this process.

mod support;

use broker_ibkr::adapter::{
    ConnectError, IbkrAdapter, NO_SUCH_ORDER, Options, REFUSED_BEFORE_SENDING,
};
use broker_ibkr::connect::{Hello, Refusal};
use broker_ibkr::gateway::{GatewayError, Update};
use broker_ibkr::health::Rejection;
use broker_ibkr::settings::Problem;
use broker_ibkr::snapshot::{self as reconcile, Side, Status};
use domain::{
    AccountId, IntentId, Live, OrderIntent, OrderSpec, OrderType, Paper, Purpose, RiskDecisionId,
    Symbol, TimeInForce,
};
use ibapi::orders::{Action, ExecutionSide, OrderStatusKind as K, TimeInForce as IbTif};
use ports::{
    AdapterError, BrokerEvent, BrokerOrder, BrokerStatus, Commission, Execution, ExecutionAdapter,
};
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
        // A -6 asks for a reconciliation and reads IBKR's lists again. When the second one's count shows, every
        // earlier update was taken and whatever the first one's reading found is on its way to the actor.
        for _ in 0..2 {
            self.push(Update::Code {
                code: -6,
                text: String::new(),
                order_id: None,
            })
            .await;
        }
        tokio::time::timeout(
            Duration::from_secs(5),
            h.wait_for(|h| h.reconcile_requests > before + 1),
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
    // IBKR's lists agree with what it said: the order is no longer open.
    r.gw.with(|s| s.open.clear());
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
        before + 3,
        "1102 asks for one, and each of settle's two -6 for another"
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
    // Everything a reconciliation needs to match the three intents is in the snapshot (the rules themselves are
    // the engine's, and whole sessions are judged in its tests).
    assert_eq!(snap.open.len(), 1);
    let o = &snap.open[0];
    assert_eq!(
        (
            o.order_ref.as_str(),
            o.order_id,
            o.status,
            o.side,
            o.parent_id
        ),
        (s.as_str(), 11, Status::Working, Side::Sell, Some(10))
    );
    assert_eq!((o.total_quantity, o.filled), (d("10"), d("0")));
    assert_eq!(snap.completed.len(), 1);
    let c = &snap.completed[0];
    assert_eq!(
        (c.order_ref.as_str(), c.status, c.side, c.filled),
        (e.as_str(), Status::Filled, Side::Buy, d("10"))
    );
    assert_eq!(
        snap.executions
            .iter()
            .map(|x| (x.exec_id.as_str(), x.order_ref.as_str(), x.shares))
            .collect::<Vec<_>>(),
        [("0001.01", e.as_str(), d("10"))]
    );
    assert_eq!(snap.positions.get("AAPL"), Some(&d("10")));
    assert!(
        !snap
            .open
            .iter()
            .chain(&snap.completed)
            .any(|o| o.order_ref == id(3).to_string()),
        "the intent that never left is in neither list"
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

// ---- Paper orders (B61) -----------------------------------------------------------------------------------------

fn target(n: u128) -> OrderIntent<Paper> {
    intent(
        n,
        Purpose::Target,
        "10",
        OrderType::Limit { limit: d("195.00") },
    )
}

fn refused_before_sending<T: std::fmt::Debug>(r: Result<T, AdapterError>, says: &str) {
    match r {
        Err(AdapterError::Rejected { code, message }) => {
            assert_eq!(code, REFUSED_BEFORE_SENDING, "{message}");
            assert!(message.contains(says), "{message}");
        }
        other => panic!("expected a refusal saying {says:?}, got {other:?}"),
    }
}

fn our_fill(exec_id: &str, n: u128, shares: f64) -> ibapi::orders::ExecutionData {
    exec_data(
        exec_id,
        PAPER_ACCOUNT,
        &id(n).to_string(),
        "AAPL",
        ExecutionSide::Bought,
        shares,
        187.43,
    )
}

fn fill_event(exec_id: &str, n: u128, qty: &str) -> BrokerEvent {
    BrokerEvent::Fill(Execution {
        exec_id: exec_id.into(),
        intent: id(n),
        qty: d(qty),
        price: d("187.43"),
    })
}

fn commission_event(exec_id: &str, amount: &str, realized: Option<&str>) -> BrokerEvent {
    BrokerEvent::Commission(Commission {
        exec_id: exec_id.into(),
        amount: d(amount),
        currency: "USD".into(),
        realized_pnl: realized.map(d),
    })
}

impl Run {
    /// A code about one order.
    async fn order_code(&self, code: i32, order_id: i32, text: &str) {
        self.push(Update::Code {
            code,
            text: text.to_string(),
            order_id: Some(order_id),
        })
        .await;
        self.settle().await;
    }

    /// Everything the actor was told so far.
    fn told(&mut self) -> Vec<BrokerEvent> {
        std::iter::from_fn(|| self.events.try_recv().ok()).collect()
    }
}

#[tokio::test]
async fn a_bracket_goes_as_three_legs_with_only_the_last_transmitting() {
    let gw = ScriptedGateway::paper();
    gw.with(|s| s.hello.as_mut().unwrap().next_order_id = 500);
    let r = start(gw).await;
    let acks = r
        .adapter
        .submit_bracket(&entry(1), &target(2), &stop(3))
        .await
        .unwrap();
    assert!(acks.iter().all(|a| a.env == domain::Env::Paper));
    assert_eq!(acks.map(|a| a.intent), [id(1), id(2), id(3)]);
    // All three ids were saved, in order.
    assert_eq!(
        *r.saved.lock().unwrap(),
        [(id(1), 500), (id(2), 501), (id(3), 502)]
    );
    let placed = r.gw.placed();
    assert_eq!(placed.len(), 3);
    let leg = |k: usize| &placed[k].2;
    assert_eq!(
        placed.iter().map(|p| p.0).collect::<Vec<_>>(),
        [500, 501, 502]
    );
    assert_eq!(
        [leg(0).transmit, leg(1).transmit, leg(2).transmit],
        [false, false, true],
        "IBKR acts on none of them before it has all three"
    );
    assert_eq!(
        [leg(0).parent_id, leg(1).parent_id, leg(2).parent_id],
        [0, 500, 500]
    );
    assert_eq!(
        [leg(0).action, leg(1).action, leg(2).action],
        [Action::Buy, Action::Sell, Action::Sell]
    );
    assert_eq!(
        [
            leg(0).order_type.as_str(),
            leg(1).order_type.as_str(),
            leg(2).order_type.as_str()
        ],
        ["LMT", "LMT", "STP"]
    );
    assert_eq!(leg(0).limit_price, Some(187.43));
    assert_eq!(leg(1).limit_price, Some(195.0));
    assert_eq!(leg(2).aux_price, Some(180.0));
    assert_eq!(
        [leg(0).tif.clone(), leg(1).tif.clone(), leg(2).tif.clone()],
        [IbTif::Day, IbTif::GoodTillCanceled, IbTif::GoodTillCanceled]
    );
    for (k, n) in [(0, 1u128), (1, 2), (2, 3)] {
        assert_eq!(leg(k).order_ref, id(n).to_string());
        assert_eq!(leg(k).account, PAPER_ACCOUNT);
        assert_eq!(leg(k).total_quantity, 10.0);
        assert!(!leg(k).outside_rth);
        assert_eq!(placed[k].1.symbol.to_string(), "AAPL");
    }
    assert_eq!(r.adapter.next_order_id(), 503);
    assert_eq!(r.adapter.order_id_of(id(3)), Some(502));
}

#[tokio::test]
async fn every_bracket_id_is_saved_before_the_first_leg_goes() {
    let gw = Arc::new(ScriptedGateway::paper());
    let seen: Arc<Mutex<Vec<usize>>> = Arc::default();
    let (log, watch) = (seen.clone(), gw.clone());
    let mut o = Options::new(
        PAPER_ACCOUNT,
        None,
        Box::new(move |_, _| {
            // How many orders had left when this id was saved.
            log.lock().unwrap().push(watch.placed().len());
            Ok(())
        }),
    );
    o.clock_ms = Box::new(|| 0);
    let (_utx, urx) = mpsc::channel(8);
    let (etx, _erx) = mpsc::channel(8);
    let (adapter, _pump) = Paperish::start(gw.clone(), o, urx, etx).await.unwrap();
    adapter
        .submit_bracket(&entry(1), &target(2), &stop(3))
        .await
        .unwrap();
    assert_eq!(*seen.lock().unwrap(), [0, 0, 0]);
    assert_eq!(gw.placed().len(), 3);
}

#[tokio::test]
async fn a_bracket_whose_id_was_not_saved_does_not_go_and_its_saved_legs_never_go_again() {
    let gw = Arc::new(ScriptedGateway::paper());
    let calls = Arc::new(Mutex::new(0));
    let n = calls.clone();
    let o = Options::new(
        PAPER_ACCOUNT,
        None,
        Box::new(move |_, _| {
            let mut n = n.lock().unwrap();
            *n += 1;
            if *n == 2 {
                Err("database down".into())
            } else {
                Ok(())
            }
        }),
    );
    let (_utx, urx) = mpsc::channel(8);
    let (etx, _erx) = mpsc::channel(8);
    let (adapter, _pump) = Paperish::start(gw.clone(), o, urx, etx).await.unwrap();
    match adapter
        .submit_bracket(&entry(1), &target(2), &stop(3))
        .await
    {
        Err(AdapterError::Unavailable(m)) => assert!(m.contains("database down"), "{m}"),
        other => panic!("{other:?}"),
    }
    assert!(gw.placed().is_empty());
    // The entry has a saved id, so it may never be sent under another one.
    refused_before_sending(adapter.submit(&entry(1)).await, "never sent again");
    refused_before_sending(
        adapter
            .submit_bracket(&entry(1), &target(2), &stop(3))
            .await,
        "never sent again",
    );
    assert!(gw.placed().is_empty());
    // The legs whose ids weren't saved can still go, under new ids.
    adapter.submit(&stop(3)).await.unwrap();
    assert_eq!(gw.placed()[0].0, 4, "ids 1 to 3 were used up");
}

#[tokio::test]
async fn a_bracket_that_stops_part_way_is_cancelled_and_never_sent_again() {
    for failing in [1usize, 2, 3] {
        let gw = ScriptedGateway::paper();
        gw.with(|s| s.place_number_fails = Some(failing));
        let r = start(gw).await;
        let before = r.health().reconcile_requests;
        match r
            .adapter
            .submit_bracket(&entry(1), &target(2), &stop(3))
            .await
        {
            Err(AdapterError::Unavailable(m)) => {
                assert!(m.contains(&format!("leg {failing} of 3")), "{m}")
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(r.gw.placed().len(), failing, "nothing after the failed leg");
        // The failed leg is cancelled too: it may have left all the same.
        let up_to_it: Vec<i32> = (1..=failing as i32).collect();
        assert_eq!(r.gw.cancels(), up_to_it, "failing leg {failing}");
        assert_eq!(r.health().reconcile_requests, before + 1);
        // None of the three goes again: not as a bracket, not alone.
        refused_before_sending(
            r.adapter
                .submit_bracket(&entry(1), &target(2), &stop(3))
                .await,
            "never sent again",
        );
        for i in [entry(1), target(2), stop(3)] {
            refused_before_sending(r.adapter.submit(&i).await, "never sent again");
        }
        assert_eq!(r.gw.placed().len(), failing);
    }
}

#[tokio::test]
async fn a_bracket_that_is_not_one_is_refused_before_anything_is_saved() {
    let r = start(ScriptedGateway::paper()).await;
    let market_entry = intent::<Paper>(1, Purpose::Entry, "10", OrderType::Market);
    let stop_limit = intent::<Paper>(
        3,
        Purpose::Stop,
        "10",
        OrderType::StopLimit {
            stop: d("180.00"),
            limit: d("179.00"),
        },
    );
    let nine = intent::<Paper>(3, Purpose::Stop, "9", OrderType::Stop { stop: d("180.00") });
    let mut other_stock = stop(3);
    other_stock.symbol = Symbol::new("MSFT").unwrap();
    let high_stop = intent::<Paper>(
        3,
        Purpose::Stop,
        "10",
        OrderType::Stop { stop: d("190.00") },
    );
    let off_tick = intent::<Paper>(
        2,
        Purpose::Target,
        "10",
        OrderType::Limit {
            limit: d("195.005"),
        },
    );
    let cases: Vec<([OrderIntent<Paper>; 3], &str)> = vec![
        ([stop(1), target(2), stop(3)], "Day entry"),
        ([entry(1), stop(2), stop(3)], "Day entry"),
        ([entry(1), target(2), target(3)], "Day entry"),
        ([market_entry, target(2), stop(3)], "limit entry"),
        ([entry(1), target(2), stop_limit], "limit entry"),
        ([entry(1), target(2), nine], "different numbers of shares"),
        ([entry(1), target(2), other_stock], "different stocks"),
        ([entry(1), target(1), stop(3)], "share an intent"),
        ([entry(1), target(2), stop(2)], "share an intent"),
        ([entry(1), target(2), high_stop], "WrongSide"),
        ([entry(1), off_tick, stop(3)], "NotOnTick"),
    ];
    for ([e, t, s], says) in cases {
        refused_before_sending(r.adapter.submit_bracket(&e, &t, &s).await, says);
    }
    assert!(r.saved.lock().unwrap().is_empty());
    assert!(r.gw.placed().is_empty());
    assert_eq!(r.adapter.next_order_id(), 1, "no id was used up");
    // And a good one still goes afterwards.
    r.adapter
        .submit_bracket(&entry(1), &target(2), &stop(3))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_bracket_is_an_entry_so_whatever_stops_entries_stops_it() {
    // A settings difference.
    let gw = ScriptedGateway::paper();
    gw.with(|s| s.config = Some(Ok(good_config(4001, 11))));
    let r = start(gw).await;
    assert!(matches!(
        r.adapter.submit_bracket(&entry(1), &target(2), &stop(3)).await,
        Err(AdapterError::Unavailable(m)) if m.contains("entries suspended")
    ));
    // An order bug.
    let r2 = start(ScriptedGateway::paper()).await;
    r2.code(103).await;
    assert!(matches!(
        r2.adapter.submit_bracket(&entry(1), &target(2), &stop(3)).await,
        Err(AdapterError::Unavailable(m)) if m.contains("entries suspended")
    ));
    // A lost link.
    let r3 = start(ScriptedGateway::paper()).await;
    r3.code(1100).await;
    assert!(matches!(
        r3.adapter
            .submit_bracket(&entry(1), &target(2), &stop(3))
            .await,
        Err(AdapterError::Unavailable(_))
    ));
    for run in [&r, &r2, &r3] {
        assert!(run.gw.placed().is_empty());
        assert!(run.saved.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn the_account_is_checked_before_every_order_change_and_cancel() {
    let r = start(ScriptedGateway::paper()).await;
    let hellos = |r: &Run| r.gw.s.lock().unwrap().hellos;
    let at_start = hellos(&r);
    r.adapter.submit(&entry(1)).await.unwrap();
    assert_eq!(hellos(&r), at_start + 1, "one order, one check");
    r.adapter
        .submit_bracket(&entry(2), &target(3), &stop(4))
        .await
        .unwrap();
    assert_eq!(hellos(&r), at_start + 4, "one check for each leg");
    r.adapter.raise_stop(id(4), d("181.00")).await.unwrap();
    r.adapter.reprice_target(id(3), d("194.00")).await.unwrap();
    r.adapter.resize(id(4), d("1")).await.unwrap();
    r.adapter.cancel(id(1)).await.unwrap();
    assert_eq!(hellos(&r), at_start + 8);
}

#[tokio::test]
async fn nothing_goes_while_the_gateway_reports_another_account() {
    let r = start(ScriptedGateway::paper()).await;
    r.adapter
        .submit_bracket(&entry(1), &target(2), &stop(3))
        .await
        .unwrap();
    // Someone logs the Gateway in to another paper account. No code announces it.
    r.gw.with(|s| s.hello.as_mut().unwrap().accounts = vec!["DU7777777".into()]);
    let unavailable = |r: Result<(), AdapterError>| match r {
        Err(AdapterError::Unavailable(m)) => {
            assert!(m.contains("account check failed"), "{m}");
            assert!(m.contains("DU7777777"), "{m}");
        }
        other => panic!("{other:?}"),
    };
    unavailable(r.adapter.submit(&entry(4)).await.map(drop));
    unavailable(
        r.adapter
            .submit_bracket(&entry(5), &target(6), &stop(7))
            .await
            .map(drop),
    );
    unavailable(r.adapter.raise_stop(id(3), d("181.00")).await);
    unavailable(r.adapter.reprice_target(id(2), d("194.00")).await);
    unavailable(r.adapter.resize(id(2), d("1")).await);
    unavailable(r.adapter.cancel(id(1)).await);
    assert_eq!(r.gw.placed().len(), 3, "only the first bracket ever left");
    assert!(r.gw.cancels().is_empty());
    assert_eq!(r.saved.lock().unwrap().len(), 3, "no id was saved for them");
    assert!(matches!(
        r.health().refused,
        Some(Refusal::AccountNotLoggedIn { .. })
    ));
    assert!(!r.health().exits_allowed());
    // The right login is back: the next check passes and orders go again.
    r.gw.with(|s| s.hello.as_mut().unwrap().accounts = vec![PAPER_ACCOUNT.into()]);
    r.adapter.submit(&entry(4)).await.unwrap();
    assert_eq!(r.health().refused, None);
    assert_eq!(r.gw.placed().len(), 4);
}

#[tokio::test]
async fn a_login_that_changes_between_legs_stops_the_bracket_and_cancels_nothing() {
    for after in [1usize, 2] {
        let gw = ScriptedGateway::paper();
        gw.with(|s| s.other_login_after = Some(after));
        let r = start(gw).await;
        let before = r.health().reconcile_requests;
        assert!(matches!(
            r.adapter.submit_bracket(&entry(1), &target(2), &stop(3)).await,
            Err(AdapterError::Unavailable(m)) if m.contains("account check failed")
        ));
        assert_eq!(r.gw.placed().len(), after);
        assert!(
            r.gw.placed().iter().all(|p| !p.2.transmit),
            "the transmitting leg never left"
        );
        assert!(
            r.gw.cancels().is_empty(),
            "a cancel would go to the other login's orders"
        );
        assert_eq!(r.health().reconcile_requests, before + 1);
        assert!(r.health().refused.is_some());
    }
}

#[tokio::test]
async fn raising_a_stop_sends_the_same_order_id_with_the_new_price() {
    let r = start(ScriptedGateway::paper()).await;
    r.adapter
        .submit_bracket(&entry(1), &target(2), &stop(3))
        .await
        .unwrap();
    r.adapter.raise_stop(id(3), d("182.50")).await.unwrap();
    let placed = r.gw.placed();
    assert_eq!(placed.len(), 4);
    let (order_id, contract, o) = &placed[3];
    assert_eq!(*order_id, 3);
    assert_eq!(contract.symbol.to_string(), "AAPL");
    assert_eq!(o.order_id, 3);
    assert_eq!(o.aux_price, Some(182.5));
    assert!(o.transmit);
    // Nothing else about the order changed.
    let first = &placed[2].2;
    assert_eq!(
        (
            &o.order_type,
            o.action,
            o.total_quantity,
            &o.tif,
            &o.order_ref,
            &o.account,
            o.parent_id
        ),
        (
            &first.order_type,
            first.action,
            first.total_quantity,
            &first.tif,
            &first.order_ref,
            &first.account,
            first.parent_id
        )
    );
    assert_eq!(r.saved.lock().unwrap().len(), 3, "a change needs no new id");
    // The same price again is allowed; lower than where it stands now is not, even if above the first stop.
    r.adapter.raise_stop(id(3), d("182.50")).await.unwrap();
    refused_before_sending(r.adapter.raise_stop(id(3), d("181.00")).await, "StopDown");
    refused_before_sending(r.adapter.raise_stop(id(3), d("183.001")).await, "NotOnTick");
    refused_before_sending(r.adapter.raise_stop(id(2), d("183.00")).await, "NotAStop");
    refused_before_sending(r.adapter.raise_stop(id(1), d("183.00")).await, "NotAStop");
    assert_eq!(r.gw.placed().len(), 5);
    assert!(matches!(
        r.adapter.raise_stop(id(9), d("183.00")).await,
        Err(AdapterError::Rejected { code, .. }) if code == NO_SUCH_ORDER
    ));
}

#[tokio::test]
async fn repricing_a_take_profit_keeps_it_a_limit_order() {
    let r = start(ScriptedGateway::paper()).await;
    r.adapter
        .submit_bracket(&entry(1), &target(2), &stop(3))
        .await
        .unwrap();
    // Down towards the bid, and back up: either way is a change of price only.
    r.adapter.reprice_target(id(2), d("187.10")).await.unwrap();
    r.adapter.reprice_target(id(2), d("187.90")).await.unwrap();
    let placed = r.gw.placed();
    assert_eq!(placed.len(), 5);
    for (k, price) in [(3, 187.1), (4, 187.9)] {
        let (order_id, _, o) = &placed[k];
        assert_eq!((*order_id, o.order_id), (2, 2));
        assert_eq!(o.order_type, "LMT");
        assert_eq!(o.limit_price, Some(price));
        assert_eq!(o.aux_price, None);
        assert!(o.transmit);
        assert_eq!(o.parent_id, 1);
        assert_eq!(o.order_ref, id(2).to_string());
    }
    // Not a stop, and not the entry: a buy is never re-priced this way.
    refused_before_sending(
        r.adapter.reprice_target(id(3), d("187.00")).await,
        "NotASellLimit",
    );
    refused_before_sending(
        r.adapter.reprice_target(id(1), d("187.00")).await,
        "NotASellLimit",
    );
    refused_before_sending(
        r.adapter.reprice_target(id(2), d("187.005")).await,
        "NotOnTick",
    );
    refused_before_sending(r.adapter.reprice_target(id(2), d("0")).await, "NotPositive");
    assert_eq!(r.gw.placed().len(), 5);
}

#[tokio::test]
async fn resizing_a_child_sends_the_same_order_with_fewer_shares() {
    let r = start(ScriptedGateway::paper()).await;
    r.adapter
        .submit_bracket(&entry(1), &target(2), &stop(3))
        .await
        .unwrap();
    let whole = r.gw.placed()[2].2.total_quantity;
    assert!(whole >= 3.0, "the bracket is for three shares or more");
    let fewer = Decimal::try_from(whole).unwrap() - d("1");
    r.adapter.resize(id(3), fewer).await.unwrap();
    r.adapter.resize(id(2), fewer).await.unwrap();
    let placed = r.gw.placed();
    assert_eq!(placed.len(), 5);
    for (k, n) in [(3, 3), (4, 2)] {
        let (order_id, contract, o) = &placed[k];
        let first = &placed[n as usize - 1].2;
        assert_eq!((*order_id, o.order_id), (n, n));
        assert_eq!(contract.symbol.to_string(), "AAPL");
        assert_eq!(o.total_quantity, whole - 1.0);
        assert!(o.transmit);
        // Nothing else about the order changed.
        assert_eq!(
            (
                &o.order_type,
                o.action,
                o.limit_price,
                o.aux_price,
                &o.tif,
                &o.order_ref,
                &o.account,
                o.parent_id
            ),
            (
                &first.order_type,
                first.action,
                first.limit_price,
                first.aux_price,
                &first.tif,
                &first.order_ref,
                &first.account,
                first.parent_id
            )
        );
    }
    assert_eq!(r.saved.lock().unwrap().len(), 3, "a change needs no new id");
    // A later change starts from the smaller order: the stop goes up with the new size, and the old size is
    // now a larger one.
    r.adapter.raise_stop(id(3), d("182.50")).await.unwrap();
    assert_eq!(r.gw.placed()[5].2.total_quantity, whole - 1.0);
    refused_before_sending(
        r.adapter
            .resize(id(3), Decimal::try_from(whole).unwrap())
            .await,
        "QuantityUp",
    );
    refused_before_sending(r.adapter.resize(id(2), d("0")).await, "Quantity");
    refused_before_sending(r.adapter.resize(id(2), d("1.5")).await, "Quantity");
    // The entry is a buy: its size is never changed this way.
    refused_before_sending(r.adapter.resize(id(1), d("1")).await, "NotASell");
    assert_eq!(r.gw.placed().len(), 6);
    assert!(matches!(
        r.adapter.resize(id(9), d("1")).await,
        Err(AdapterError::Rejected { code, .. }) if code == NO_SUCH_ORDER
    ));
}

#[tokio::test]
async fn an_order_that_finished_is_not_changed() {
    let r = start(ScriptedGateway::paper()).await;
    r.adapter
        .submit_bracket(&entry(1), &target(2), &stop(3))
        .await
        .unwrap();
    r.push(Update::Status(status(3, K::Cancelled))).await;
    r.push(Update::Status(status(2, K::Filled))).await;
    r.gw.with(|s| s.open.clear());
    r.settle().await;
    for res in [
        r.adapter.raise_stop(id(3), d("181.00")).await,
        r.adapter.reprice_target(id(2), d("194.00")).await,
    ] {
        match res {
            Err(AdapterError::Rejected { code, message }) => {
                assert_eq!(code, NO_SUCH_ORDER);
                assert!(message.contains("no longer working"), "{message}");
            }
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(r.gw.placed().len(), 3);
}

#[tokio::test]
async fn a_change_that_may_not_have_left_asks_for_a_reconciliation() {
    let r = start(ScriptedGateway::paper()).await;
    r.adapter.submit(&stop(1)).await.unwrap();
    r.gw.with(|s| s.place_fails = Some(GatewayError("timed out".into())));
    let before = r.health().reconcile_requests;
    assert!(matches!(
        r.adapter.raise_stop(id(1), d("185.00")).await,
        Err(AdapterError::Unavailable(_))
    ));
    assert_eq!(r.health().reconcile_requests, before + 1);
    // The adapter still counts the stop where it last knew it: 181 is above 180, so it may go.
    r.adapter.raise_stop(id(1), d("181.00")).await.unwrap();
}

#[tokio::test]
async fn a_stop_from_before_a_restart_is_raised_from_what_ibkr_lists() {
    let gw = ScriptedGateway::paper();
    gw.with(|s| {
        let mut o = order_data(
            41,
            PAPER_ACCOUNT,
            &id(3).to_string(),
            "AAPL",
            Action::Sell,
            "STP",
            K::PreSubmitted,
            10.0,
            0.0,
        );
        o.order.aux_price = Some(180.0);
        o.order.parent_id = 39;
        o.order.tif = IbTif::GoodTillCanceled;
        // What IBKR fills in on its side and the adapter never sends.
        o.order.perm_id = 987_654;
        o.order.client_id = 11;
        o.order.limit_price = Some(0.0);
        o.order.transmit = false;
        s.open = vec![o];
    });
    let r = start(gw).await;
    refused_before_sending(r.adapter.raise_stop(id(3), d("179.00")).await, "StopDown");
    r.adapter.raise_stop(id(3), d("184.00")).await.unwrap();
    let placed = r.gw.placed();
    assert_eq!(placed.len(), 1);
    let (order_id, contract, o) = &placed[0];
    assert_eq!((*order_id, o.order_id), (41, 41));
    assert_eq!(contract.symbol.to_string(), "AAPL");
    assert_eq!(o.aux_price, Some(184.0));
    assert_eq!(o.limit_price, None, "a stop carries no limit price");
    assert_eq!(o.order_type, "STP");
    assert_eq!(o.action, Action::Sell);
    assert_eq!(o.total_quantity, 10.0);
    assert_eq!(o.tif, IbTif::GoodTillCanceled);
    assert_eq!(o.parent_id, 39);
    assert_eq!(o.order_ref, id(3).to_string());
    assert_eq!(o.account, PAPER_ACCOUNT);
    assert!(o.transmit && !o.outside_rth);
    assert_eq!((o.perm_id, o.client_id), (0, 0));
}

#[tokio::test]
async fn an_order_as_ibkr_reports_it_replaces_what_the_adapter_thought() {
    let r = start(ScriptedGateway::paper()).await;
    r.adapter.submit(&stop(1)).await.unwrap();
    r.adapter.raise_stop(id(1), d("185.00")).await.unwrap();
    // IBKR refused that change and says the stop is still at 180.
    let mut o = order_data(
        1,
        PAPER_ACCOUNT,
        &id(1).to_string(),
        "AAPL",
        Action::Sell,
        "STP",
        K::PreSubmitted,
        10.0,
        0.0,
    );
    o.order.aux_price = Some(180.0);
    r.push(Update::Open(o)).await;
    r.gw.with(|s| s.lists_fail = Some(GatewayError("busy".into())));
    r.settle().await;
    // So 182 is a raise, though it is below the 185 the adapter sent.
    r.adapter.raise_stop(id(1), d("182.00")).await.unwrap();
    assert_eq!(r.gw.placed().last().unwrap().2.aux_price, Some(182.0));
}

#[tokio::test]
async fn a_commission_follows_its_fill_once() {
    let mut r = start(ScriptedGateway::paper()).await;
    r.adapter.submit(&entry(1)).await.unwrap();
    r.gw.with(|s| s.lists_fail = Some(GatewayError("not asked".into())));
    // In IBKR's order: the fill, then its commission. And the commission of the second fill before that fill.
    r.push(Update::Fill(our_fill("0001.01", 1, 4.0))).await;
    r.push(Update::Commission(commission("0001.01", 1.0, None)))
        .await;
    r.push(Update::Commission(commission("0001.01", 1.0, None)))
        .await;
    r.push(Update::Commission(commission("0002.01", 0.35, Some(-12.5))))
        .await;
    r.settle().await;
    assert_eq!(
        r.told(),
        [
            fill_event("0001.01", 1, "4"),
            commission_event("0001.01", "1", None)
        ],
        "the early one waits for its fill"
    );
    r.push(Update::Fill(our_fill("0002.01", 1, 6.0))).await;
    r.settle().await;
    assert_eq!(
        r.told(),
        [
            fill_event("0002.01", 1, "6"),
            commission_event("0002.01", "0.35", Some("-12.5"))
        ],
        "the one that was held goes right after its fill"
    );
    // And if IBKR sends it again in its usual place, it is not passed on a second time.
    r.push(Update::Commission(commission("0002.01", 0.35, Some(-12.5))))
        .await;
    r.settle().await;
    assert_eq!(r.told(), []);
}

#[tokio::test]
async fn a_commission_for_someone_elses_fill_is_never_passed_on() {
    let mut r = start(ScriptedGateway::paper()).await;
    r.adapter.submit(&entry(1)).await.unwrap();
    r.gw.with(|s| s.lists_fail = Some(GatewayError("not asked".into())));
    // A fill of an order placed by hand, and one on another account, each with its commission.
    r.push(Update::Fill(exec_data(
        "m.01",
        PAPER_ACCOUNT,
        "",
        "AAPL",
        ExecutionSide::Bought,
        1.0,
        1.0,
    )))
    .await;
    r.push(Update::Commission(commission("m.01", 1.0, None)))
        .await;
    r.push(Update::Fill(exec_data(
        "o.01",
        "DU999",
        &id(1).to_string(),
        "AAPL",
        ExecutionSide::Bought,
        1.0,
        1.0,
    )))
    .await;
    r.push(Update::Commission(commission("o.01", 1.0, None)))
        .await;
    r.settle().await;
    assert_eq!(r.told(), []);
}

#[tokio::test]
async fn a_commission_that_cannot_be_read_asks_for_a_reconciliation() {
    let mut r = start(ScriptedGateway::paper()).await;
    r.adapter.submit(&entry(1)).await.unwrap();
    r.gw.with(|s| s.lists_fail = Some(GatewayError("not asked".into())));
    r.push(Update::Fill(our_fill("0001.01", 1, 4.0))).await;
    r.settle().await;
    let before = r.health().reconcile_requests;
    r.push(Update::Commission(commission("0001.01", f64::NAN, None)))
        .await;
    r.settle().await;
    assert_eq!(
        r.health().reconcile_requests,
        before + 3,
        "one for the report, two for settle"
    );
    assert_eq!(r.told(), [fill_event("0001.01", 1, "4")]);
    // IBKR's unset profit, the largest f64, reads as no figure; the commission still arrives.
    r.push(Update::Commission(commission(
        "0001.01",
        1.25,
        Some(f64::MAX),
    )))
    .await;
    r.settle().await;
    assert_eq!(r.told(), [commission_event("0001.01", "1.25", None)]);
}

#[tokio::test]
async fn a_corrected_execution_is_not_a_second_fill() {
    let mut r = start(ScriptedGateway::paper()).await;
    r.adapter.submit(&entry(1)).await.unwrap();
    r.gw.with(|s| s.lists_fail = Some(GatewayError("not asked".into())));
    r.push(Update::Fill(our_fill("0001f4e8.57427bc1.01.01", 1, 10.0)))
        .await;
    r.settle().await;
    let before = r.health().reconcile_requests;
    // IBKR corrects it: the same id but for the digits after the last period (8.7).
    r.push(Update::Fill(our_fill("0001f4e8.57427bc1.01.02", 1, 9.0)))
        .await;
    r.push(Update::Fill(our_fill("0001f4e8.57427bc1.01.02", 1, 9.0)))
        .await;
    r.push(Update::Commission(commission(
        "0001f4e8.57427bc1.01.02",
        1.0,
        None,
    )))
    .await;
    r.settle().await;
    assert_eq!(
        r.told(),
        [fill_event("0001f4e8.57427bc1.01.01", 1, "10")],
        "neither the correction nor its commission is reported as new"
    );
    assert_eq!(
        r.health().reconcile_requests,
        before + 3,
        "one for the correction, seen once, and two for settle"
    );
    // A different execution of the same order is a fill of its own.
    r.push(Update::Fill(our_fill("0001f4e8.57427bc1.02.01", 1, 1.0)))
        .await;
    r.settle().await;
    assert_eq!(r.told(), [fill_event("0001f4e8.57427bc1.02.01", 1, "1")]);
}

#[tokio::test]
async fn a_correction_found_at_the_start_is_not_a_fill_later() {
    let gw = ScriptedGateway::paper();
    gw.with(|s| {
        s.completed = vec![completed_data(
            PAPER_ACCOUNT,
            &id(1).to_string(),
            Action::Buy,
            "LMT",
            K::Filled,
            0.0,
            10.0,
        )];
        s.executions = vec![our_fill("0001.01", 1, 10.0)];
    });
    let mut r = start(gw).await;
    let before = r.health().reconcile_requests;
    r.push(Update::Fill(our_fill("0001.02", 1, 9.0))).await;
    r.settle().await;
    assert_eq!(r.told(), []);
    assert_eq!(r.health().reconcile_requests, before + 3);
}

#[tokio::test]
async fn what_happened_while_the_link_was_down_arrives_when_it_is_back() {
    for back in [1101, 1102, 1300, -8, -6, -7] {
        let mut r = start(ScriptedGateway::paper()).await;
        r.adapter
            .submit_bracket(&entry(1), &target(2), &stop(3))
            .await
            .unwrap();
        r.push(Update::Status(status(1, K::Submitted))).await;
        r.settle().await;
        assert_eq!(r.told().len(), 1);
        r.push(Update::Code {
            code: 1100,
            text: "Connectivity between IBKR and TWS has been lost".into(),
            order_id: None,
        })
        .await;
        // While nothing was heard: the entry filled in two parts and the take-profit was cancelled.
        r.gw.with(|s| {
            let e = s.open.remove(0);
            let t = s.open.remove(0);
            let mut done = e.clone();
            done.order_state.status = K::Filled;
            done.order.filled_quantity = 10.0;
            done.order.total_quantity = 0.0;
            let mut gone = t.clone();
            gone.order_state.status = K::Cancelled;
            s.completed = vec![done, gone];
            s.executions = vec![our_fill("0001.01", 1, 4.0), our_fill("0002.01", 1, 6.0)];
            s.commissions = vec![
                commission("0002.01", 0.35, None),
                commission("0001.01", 1.0, None),
                commission("zzzz.01", 9.0, None),
            ];
        });
        r.code(back).await;
        assert_eq!(
            r.told(),
            [
                fill_event("0001.01", 1, "4"),
                fill_event("0002.01", 1, "6"),
                commission_event("0002.01", "0.35", None),
                commission_event("0001.01", "1", None),
                BrokerEvent::Status {
                    intent: id(1),
                    status: BrokerStatus::Filled
                },
                BrokerEvent::Status {
                    intent: id(2),
                    status: BrokerStatus::Cancelled
                },
            ],
            "after {back}: fills first, then their commissions, then the statuses that changed"
        );
        // A second look finds nothing new, and neither does IBKR sending the same fill late.
        r.push(Update::Fill(our_fill("0001.01", 1, 4.0))).await;
        r.push(Update::Commission(commission("0001.01", 1.0, None)))
            .await;
        r.code(1102).await;
        assert_eq!(r.told(), [], "after {back}");
        assert!(r.health().link_up);
    }
}

#[tokio::test]
async fn a_rejected_order_ibkr_no_longer_lists_is_reported_cancelled() {
    let mut r = start(ScriptedGateway::paper()).await;
    r.adapter.submit(&entry(1)).await.unwrap();
    r.adapter.submit(&stop(2)).await.unwrap();
    // IBKR rejects the entry outright: it is in neither list.
    r.gw.with(|s| drop(s.open.remove(0)));
    let before = r.health().reconcile_requests;
    r.order_code(201, 1, "Order rejected - reason: insufficient funds")
        .await;
    assert_eq!(
        r.told(),
        [BrokerEvent::Status {
            intent: id(1),
            status: BrokerStatus::Cancelled
        }]
    );
    assert_eq!(
        r.health().rejections,
        [Rejection {
            intent: id(1),
            order_id: 1,
            code: 201,
            text: "Order rejected - reason: insufficient funds".into()
        }]
    );
    assert_eq!(r.health().reconcile_requests, before + 3);
    assert!(
        r.health().entries_allowed(),
        "a rejection is not a bug of ours"
    );
    // Told once, however often IBKR repeats it.
    r.order_code(201, 1, "Order rejected - reason: insufficient funds")
        .await;
    assert_eq!(r.told(), []);
    assert_eq!(r.health().rejections.len(), 2);
    // It is never sent again.
    refused_before_sending(r.adapter.submit(&entry(1)).await, "never sent again");
}

#[tokio::test]
async fn a_refused_change_leaves_the_order_working() {
    let mut r = start(ScriptedGateway::paper()).await;
    r.adapter.submit(&stop(1)).await.unwrap();
    r.adapter.raise_stop(id(1), d("181.00")).await.unwrap();
    // IBKR refuses the change with the same code it rejects an order with. The stop is still open.
    r.order_code(201, 1, "Order rejected - reason: price too close")
        .await;
    assert_eq!(r.told(), [], "a working stop is never reported cancelled");
    assert_eq!(r.health().rejections.len(), 1);
    // 399 without "Warning:" is a rejection too; with it, it is only a warning.
    r.order_code(399, 1, "Order Message:\nSELL 10 AAPL").await;
    assert_eq!(r.health().rejections.len(), 2);
    r.order_code(
        399,
        1,
        "Order Message:\nWarning: your order will not be placed",
    )
    .await;
    assert_eq!(r.health().rejections.len(), 2);
    assert_eq!(r.told(), []);
}

#[tokio::test]
async fn a_code_about_an_order_that_is_not_ours_records_nothing() {
    let mut r = start(ScriptedGateway::paper()).await;
    r.adapter.submit(&entry(1)).await.unwrap();
    r.order_code(201, 77, "Order rejected").await;
    r.push(Update::Code {
        code: 201,
        text: "Order rejected".into(),
        order_id: None,
    })
    .await;
    r.settle().await;
    assert_eq!(r.told(), []);
    assert!(r.health().rejections.is_empty());
}

#[tokio::test]
async fn an_order_bug_names_its_order_and_stops_entries() {
    for code in [103, 105, 110, 404] {
        let mut r = start(ScriptedGateway::paper()).await;
        r.adapter.submit(&entry(1)).await.unwrap();
        r.adapter.submit(&stop(2)).await.unwrap();
        r.gw.with(|s| drop(s.open.remove(0)));
        r.order_code(code, 1, "malformed").await;
        assert_eq!(r.health().order_bugs, [code]);
        assert_eq!(
            r.health()
                .rejections
                .iter()
                .map(|x| (x.intent, x.code))
                .collect::<Vec<_>>(),
            [(id(1), code)]
        );
        assert_eq!(
            r.told(),
            [BrokerEvent::Status {
                intent: id(1),
                status: BrokerStatus::Cancelled
            }],
            "{code}"
        );
        assert!(!r.health().entries_allowed());
        // The stop still goes up: exits don't depend on it.
        r.adapter.raise_stop(id(2), d("181.00")).await.unwrap();
    }
}

#[tokio::test]
async fn a_cancel_code_reports_the_order_as_ibkr_now_lists_it() {
    let mut r = start(ScriptedGateway::paper()).await;
    r.adapter.submit(&entry(1)).await.unwrap();
    r.gw.with(|s| {
        let mut o = s.open.remove(0);
        o.order_state.status = K::Cancelled;
        s.completed = vec![o];
    });
    r.order_code(202, 1, "Order Canceled - reason:").await;
    assert_eq!(
        r.told(),
        [BrokerEvent::Status {
            intent: id(1),
            status: BrokerStatus::Cancelled
        }]
    );
    assert!(
        r.health().rejections.is_empty(),
        "a cancel is not a rejection"
    );
}

#[tokio::test]
async fn code_10197_on_the_order_connection_changes_nothing_about_orders() {
    let mut r = start(ScriptedGateway::paper()).await;
    r.adapter
        .submit_bracket(&entry(1), &target(2), &stop(3))
        .await
        .unwrap();
    let before = r.health();
    let hellos = r.gw.s.lock().unwrap().hellos;
    let placed = r.gw.placed().len();
    r.gw.with(|s| s.lists_fail = Some(GatewayError("must not be asked".into())));
    for order_id in [None, Some(1), Some(77)] {
        r.push(Update::Code {
            code: 10197,
            text: "No market data during competing live session".into(),
            order_id,
        })
        .await;
    }
    r.gw.with(|s| s.lists_fail = None);
    r.settle().await;
    let mut after = r.health();
    // Only settle's own two requests.
    assert_eq!(after.reconcile_requests, before.reconcile_requests + 2);
    after.reconcile_requests = before.reconcile_requests;
    assert_eq!(after, before);
    assert_eq!(r.told(), []);
    assert_eq!(r.gw.s.lock().unwrap().hellos, hellos, "no recheck");
    assert_eq!(r.gw.placed().len(), placed);
    assert!(r.gw.cancels().is_empty());
    // Orders still go: the feed, not the adapter, blocks the stock that has no live data.
    r.adapter.submit(&entry(4)).await.unwrap();
    r.adapter.raise_stop(id(3), d("181.00")).await.unwrap();
}

#[tokio::test]
async fn an_intent_with_a_saved_order_id_is_never_sent_again_though_ibkr_lists_nothing() {
    // The service stopped after saving the ids of a bracket and before sending it. IBKR has nothing.
    let gw = Arc::new(ScriptedGateway::paper());
    let saved: Saved_ = Arc::default();
    let mut o = opts(Some(3), &saved);
    o.sent_before = vec![id(1), id(2), id(3)];
    let (_utx, urx) = mpsc::channel(8);
    let (etx, _erx) = mpsc::channel(8);
    let (adapter, _pump) = Paperish::start(gw.clone(), o, urx, etx).await.unwrap();
    for i in [entry(1), target(2), stop(3)] {
        refused_before_sending(adapter.submit(&i).await, "never sent again");
    }
    refused_before_sending(
        adapter
            .submit_bracket(&entry(1), &target(2), &stop(3))
            .await,
        "never sent again",
    );
    // One old leg spoils a new bracket too.
    refused_before_sending(
        adapter
            .submit_bracket(&entry(4), &target(5), &stop(3))
            .await,
        "never sent again",
    );
    assert!(gw.placed().is_empty());
    assert!(saved.lock().unwrap().is_empty());
    // A new bracket starts after the saved ids.
    adapter
        .submit_bracket(&entry(4), &target(5), &stop(6))
        .await
        .unwrap();
    assert_eq!(
        gw.placed().iter().map(|p| p.0).collect::<Vec<_>>(),
        [4, 5, 6]
    );
}

#[tokio::test]
async fn the_days_commissions_are_ours_once_each() {
    let gw = ScriptedGateway::paper();
    gw.with(|s| {
        s.executions = vec![
            our_fill("0001.01", 1, 4.0),
            our_fill("0002.01", 1, 6.0),
            exec_data(
                "m.01",
                PAPER_ACCOUNT,
                "",
                "AAPL",
                ExecutionSide::Bought,
                1.0,
                1.0,
            ),
        ];
        s.commissions = vec![
            commission("0001.01", 1.0, Some(0.0)),
            commission("m.01", 1.0, None),
            commission("0001.01", 1.0, Some(0.0)),
            commission("0002.01", 0.35, None),
        ];
    });
    let mut r = start(gw).await;
    let c = |e: &str, a: &str, p: Option<&str>| Commission {
        exec_id: e.into(),
        amount: d(a),
        currency: "USD".into(),
        realized_pnl: p.map(d),
    };
    assert_eq!(
        r.adapter.commissions().await.unwrap(),
        [c("0001.01", "1", Some("0")), c("0002.01", "0.35", None)]
    );
    // Handed over that way, they don't come again on the stream.
    r.push(Update::Commission(commission("0001.01", 1.0, Some(0.0))))
        .await;
    r.settle().await;
    assert_eq!(r.told(), []);
    r.gw.with(|s| s.commissions[3].commission = f64::INFINITY);
    assert!(matches!(
        r.adapter.commissions().await,
        Err(AdapterError::Unavailable(m)) if m.contains("0002.01")
    ));
    r.gw.with(|s| s.lists_fail = Some(GatewayError("down".into())));
    assert!(matches!(
        r.adapter.commissions().await,
        Err(AdapterError::Unavailable(_))
    ));
}

#[tokio::test]
async fn the_days_executions_hold_one_fill_for_an_execution_and_its_correction() {
    let gw = ScriptedGateway::paper();
    gw.with(|s| {
        s.executions = vec![
            our_fill("0001.01", 1, 10.0),
            our_fill("0001.02", 1, 9.0),
            our_fill("0002.01", 1, 1.0),
        ];
    });
    let r = start(gw).await;
    let ids = |v: Vec<Execution>| v.into_iter().map(|e| e.exec_id).collect::<Vec<_>>();
    assert_eq!(
        ids(r.adapter.executions().await.unwrap()),
        ["0001.01", "0002.01"]
    );
    // Asked again, and with only the correction left in IBKR's list: still nothing the actor would count twice.
    r.gw.with(|s| drop(s.executions.remove(0)));
    assert_eq!(ids(r.adapter.executions().await.unwrap()), ["0002.01"]);
}

#[tokio::test]
async fn an_order_that_may_not_have_left_is_never_changed() {
    // A single order whose send failed.
    let gw = ScriptedGateway::paper();
    gw.with(|s| s.place_fails = Some(GatewayError("the socket closed".into())));
    let r = start(gw).await;
    assert!(r.adapter.submit(&stop(1)).await.is_err());
    // To IBKR its order id sent again would be a new order, so the change is refused.
    assert!(matches!(
        r.adapter.raise_stop(id(1), d("181.00")).await,
        Err(AdapterError::Rejected { code, .. }) if code == NO_SUCH_ORDER
    ));
    assert_eq!(r.gw.placed().len(), 1);

    // A bracket cut short at any leg, or by a login that changed.
    for failing in [1usize, 2, 3] {
        let gw = ScriptedGateway::paper();
        gw.with(|s| s.place_number_fails = Some(failing));
        let r = start(gw).await;
        assert!(
            r.adapter
                .submit_bracket(&entry(1), &target(2), &stop(3))
                .await
                .is_err()
        );
        r.gw.with(|s| s.open.clear());
        let placed = r.gw.placed().len();
        for res in [
            r.adapter.raise_stop(id(3), d("181.00")).await,
            r.adapter.reprice_target(id(2), d("194.00")).await,
        ] {
            assert!(
                matches!(res, Err(AdapterError::Rejected { code, .. }) if code == NO_SUCH_ORDER),
                "failing leg {failing}"
            );
        }
        assert_eq!(r.gw.placed().len(), placed, "failing leg {failing}");
    }
    let gw = ScriptedGateway::paper();
    gw.with(|s| s.other_login_after = Some(2));
    let r = start(gw).await;
    assert!(
        r.adapter
            .submit_bracket(&entry(1), &target(2), &stop(3))
            .await
            .is_err()
    );
    r.gw.with(|s| {
        s.other_login_after = None;
        s.open.clear();
    });
    assert!(matches!(
        r.adapter.reprice_target(id(2), d("194.00")).await,
        Err(AdapterError::Rejected { code, .. }) if code == NO_SUCH_ORDER
    ));
    assert_eq!(r.gw.placed().len(), 2);
}

// ---- IBKR's cash (B62; 8.8) -------------------------------------------------------------------------------------

#[tokio::test]
async fn cash_is_this_accounts_cash_balance_rows() {
    let gw = ScriptedGateway::paper();
    gw.with(|s| {
        s.ledger = vec![
            ledger_row("DU999", "CashBalance", "USD", "1.00"),
            ledger_row(PAPER_ACCOUNT, "TotalCashBalance", "USD", "2.00"),
            ledger_row(PAPER_ACCOUNT, "CashBalance", "BASE", "3.00"),
            ledger_row(PAPER_ACCOUNT, "CashBalance", "USD", " 25431.87 "),
            ledger_row(PAPER_ACCOUNT, "CashBalance", "CAD", "-12.5"),
        ];
    });
    let r = start(gw).await;
    let c = r.adapter.cash().await.unwrap();
    assert_eq!(c.usd, d("25431.87"));
    assert_eq!(c.cad, Some(d("-12.5")));
    assert_eq!(c.at_ms, 1_000_000, "the time IBKR answered, from the clock");
    // No CAD row is no CAD figure, not zero.
    r.gw.with(|s| drop(s.ledger.pop()));
    assert_eq!(r.adapter.cash().await.unwrap().cad, None);
}

#[tokio::test]
async fn cash_that_is_missing_or_unreadable_is_an_error_never_a_zero() {
    let r = start(ScriptedGateway::paper()).await;
    let err = |r: Result<broker_ibkr::adapter::Balances, GatewayError>| r.unwrap_err().to_string();
    assert!(err(r.adapter.cash().await).contains("no USD cash row"));
    // Another account's row, or another figure of ours, is not our cash.
    r.gw.with(|s| {
        s.ledger = vec![
            ledger_row("DU999", "CashBalance", "USD", "1.00"),
            ledger_row(PAPER_ACCOUNT, "TotalCashBalance", "USD", "2.00"),
        ]
    });
    assert!(err(r.adapter.cash().await).contains("no USD cash row"));
    for bad in ["", "n/a", "1,000.00"] {
        r.gw.with(|s| s.ledger = vec![ledger_row(PAPER_ACCOUNT, "CashBalance", "USD", bad)]);
        assert!(
            err(r.adapter.cash().await).contains("unreadable USD cash"),
            "{bad:?}"
        );
    }
    r.gw.with(|s| {
        s.ledger = vec![
            ledger_row(PAPER_ACCOUNT, "CashBalance", "USD", "10"),
            ledger_row(PAPER_ACCOUNT, "CashBalance", "CAD", "ten"),
        ]
    });
    assert!(err(r.adapter.cash().await).contains("unreadable CAD cash"));
    r.gw.with(|s| s.lists_fail = Some(GatewayError("down".into())));
    assert!(err(r.adapter.cash().await).contains("down"));
}
