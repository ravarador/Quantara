//! The cash plan's conversion order at the adapter, against the scripted Gateway (Paper desk, part 6; Doc 8,
//! 8.10): the tick, the order IBKR receives, that a reference is sent once, the order's status, fills and
//! commissions from the stream and from IBKR's lists, the re-price and the cancel, and that currency rows stay
//! out of the stock reconciliation. Nothing here can reach IBKR.

mod support;

use broker_ibkr::adapter::{IbkrAdapter, NO_SUCH_ORDER, Options, REFUSED_BEFORE_SENDING};
use broker_ibkr::fx::{FxCommission, FxFill, FxOrder};
use broker_ibkr::gateway::{GatewayError, Update};
use domain::Paper;
use ibapi::contracts::{Contract, SecurityType};
use ibapi::orders::{
    Action, CommissionReport, ExecutionData, ExecutionSide, OrderData, OrderStatusKind as K,
    TimeInForce as IbTif,
};
use ports::{AdapterError, BrokerEvent, BrokerStatus, ExecutionAdapter};
use rust_decimal::Decimal;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use support::*;
use tokio::sync::mpsc;

type Paperish = IbkrAdapter<Paper, Arc<ScriptedGateway>>;

const REF: &str = "FX:2026-12-03";

fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}

fn tick() -> Decimal {
    d("0.00005")
}

struct Run {
    adapter: Arc<Paperish>,
    gw: Arc<ScriptedGateway>,
    saved: Arc<Mutex<Vec<i32>>>,
    updates: mpsc::Sender<Update>,
    events: mpsc::Receiver<BrokerEvent>,
}

async fn start(gw: ScriptedGateway) -> Run {
    let gw = Arc::new(gw);
    let saved: Arc<Mutex<Vec<i32>>> = Arc::default();
    let log = saved.clone();
    let mut o = Options::new(
        PAPER_ACCOUNT,
        None,
        Box::new(move |_, id| {
            log.lock().unwrap().push(id);
            Ok(())
        }),
    );
    o.clock_ms = Box::new(|| 1_000_000);
    let (utx, urx) = mpsc::channel(64);
    let (etx, erx) = mpsc::channel(64);
    let (adapter, _pump) = Paperish::start(gw.clone(), o, urx, etx).await.unwrap();
    Run {
        adapter,
        gw,
        saved,
        updates: utx,
        events: erx,
    }
}

impl Run {
    async fn push(&self, u: Update) {
        self.updates.send(u).await.unwrap();
    }

    /// Lets the pump take everything pushed so far (as the adapter's own tests do): two -6 codes, each of which
    /// also reads IBKR's lists again.
    async fn settle(&self) {
        let mut h = self.adapter.health();
        let before = h.borrow().reconcile_requests;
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

    fn told(&mut self) -> Vec<BrokerEvent> {
        std::iter::from_fn(|| self.events.try_recv().ok()).collect()
    }

    fn fx(&self) -> FxOrder {
        self.adapter.fx_order(REF).expect("the conversion is known")
    }

    async fn send(&self) {
        self.adapter
            .submit_fx(REF, d("25000"), d("1.40125"), tick())
            .await
            .unwrap();
    }
}

fn usd_cad() -> Contract {
    Contract::forex("USD", "CAD").build()
}

/// A conversion order as IBKR lists it.
fn fx_data(order_id: i32, account: &str, order_ref: &str, status: K, total: f64) -> OrderData {
    let mut o = order_data(
        order_id,
        account,
        order_ref,
        "USD",
        Action::Buy,
        "LMT",
        status,
        total,
        0.0,
    );
    o.contract = usd_cad();
    o.order.limit_price = Some(1.40125);
    o.order.tif = IbTif::Day;
    o
}

fn fx_exec(exec_id: &str, account: &str, order_ref: &str, usd: f64, rate: f64) -> ExecutionData {
    let mut e = exec_data(
        exec_id,
        account,
        order_ref,
        "USD",
        ExecutionSide::Bought,
        usd,
        rate,
    );
    e.contract = usd_cad();
    e
}

fn report(exec_id: &str, amount: f64, currency: &str) -> CommissionReport {
    CommissionReport {
        currency: currency.to_string(),
        ..commission(exec_id, amount, None)
    }
}

fn fill(exec_id: &str, usd: &str, rate: &str, commission: Option<(&str, &str)>) -> FxFill {
    FxFill {
        exec_id: exec_id.into(),
        usd: d(usd),
        rate: d(rate),
        commission: commission.map(|(a, c)| FxCommission {
            amount: d(a),
            currency: c.into(),
        }),
    }
}

fn refused<T: std::fmt::Debug>(r: Result<T, AdapterError>, says: &str) {
    match r {
        Err(AdapterError::Rejected { code, message }) => {
            assert_eq!(code, REFUSED_BEFORE_SENDING, "{message}");
            assert!(message.contains(says), "{message}");
        }
        other => panic!("expected a refusal saying {says:?}, got {other:?}"),
    }
}

// ---- The tick -------------------------------------------------------------------------------------------------

#[tokio::test]
async fn the_tick_comes_from_ibkrs_contract_details() {
    let r = start(ScriptedGateway::paper()).await;
    assert_eq!(r.adapter.fx_tick().await.unwrap(), d("0.00005"));
    r.gw.with(|s| s.fx_tick = Some(Ok(0.0001)));
    assert_eq!(r.adapter.fx_tick().await.unwrap(), d("0.0001"));
}

#[tokio::test]
async fn a_tick_that_cant_be_used_is_an_error_not_a_guess() {
    let r = start(ScriptedGateway::paper()).await;
    for bad in [0.0, -0.00005, f64::NAN, f64::INFINITY] {
        r.gw.with(|s| s.fx_tick = Some(Ok(bad)));
        assert!(
            matches!(r.adapter.fx_tick().await, Err(AdapterError::Unavailable(_))),
            "{bad}"
        );
    }
    r.gw.with(|s| s.fx_tick = Some(Err(GatewayError("no answer".into()))));
    match r.adapter.fx_tick().await {
        Err(AdapterError::Unavailable(m)) => assert!(m.contains("no answer"), "{m}"),
        other => panic!("{other:?}"),
    }
}

/// Puts a conversion in one of IBKR's lists.
type Listing = Box<dyn Fn(&mut Script)>;

// ---- Sending --------------------------------------------------------------------------------------------------

#[tokio::test]
async fn the_conversion_is_one_day_buy_limit_on_usd_cad() {
    let gw = ScriptedGateway::paper();
    gw.with(|s| s.hello.as_mut().unwrap().next_order_id = 40);
    let mut r = start(gw).await;
    r.send().await;
    let placed = r.gw.placed();
    assert_eq!(placed.len(), 1);
    let (id, c, o) = &placed[0];
    assert_eq!(*id, 40);
    assert_eq!(o.order_id, 40);
    assert_eq!(c.security_type, SecurityType::ForexPair);
    assert_eq!(
        (
            c.symbol.0.as_str(),
            c.currency.0.as_str(),
            c.exchange.0.as_str()
        ),
        ("USD", "CAD", "IDEALPRO")
    );
    assert_eq!(o.action, Action::Buy);
    assert_eq!(o.order_type, "LMT");
    assert_eq!(o.tif, IbTif::Day);
    assert_eq!(o.total_quantity, 25_000.0);
    assert_eq!(o.limit_price, Some(1.40125));
    assert_eq!(o.aux_price, None);
    assert_eq!(o.order_ref, REF);
    assert_eq!(o.account, PAPER_ACCOUNT);
    assert_eq!(o.parent_id, 0);
    assert!(o.transmit);
    // The next order gets the next id.
    assert_eq!(r.adapter.next_order_id(), 41);
    // It is not an intent's order: the save hook, which names an intent, is not used for it.
    assert!(r.saved.lock().unwrap().is_empty());
    assert_eq!(
        r.fx(),
        FxOrder {
            reference: REF.into(),
            order_id: Some(40),
            status: BrokerStatus::Working,
            usd: Some(d("25000")),
            limit: Some(d("1.40125")),
            fills: vec![],
            rejected: None,
            cancel_asked: false,
        }
    );
    assert!(r.told().is_empty());
}

#[tokio::test]
async fn a_reference_is_sent_once() {
    let r = start(ScriptedGateway::paper()).await;
    r.send().await;
    refused(
        r.adapter
            .submit_fx(REF, d("25000"), d("1.40125"), tick())
            .await,
        "was sent before",
    );
    assert_eq!(r.gw.placed().len(), 1);
    // Another day's is another order.
    r.adapter
        .submit_fx("FX:2026-12-04", d("30000"), d("1.4013"), tick())
        .await
        .unwrap();
    assert_eq!(r.gw.placed().len(), 2);
    assert_eq!(r.gw.placed()[1].0, 2);
}

#[tokio::test]
async fn a_reference_ibkr_already_lists_is_not_sent_again_after_a_restart() {
    // Open, completed, or known only by a fill: each is enough.
    let listings: Vec<Listing> = vec![
        Box::new(|s| {
            s.open
                .push(fx_data(7, PAPER_ACCOUNT, REF, K::Submitted, 25_000.0))
        }),
        Box::new(|s| {
            let mut o = fx_data(-1, PAPER_ACCOUNT, REF, K::Cancelled, 25_000.0);
            o.order.order_id = 0;
            s.completed.push(o);
        }),
        Box::new(|s| {
            s.executions
                .push(fx_exec("x.01", PAPER_ACCOUNT, REF, 25_000.0, 1.4012))
        }),
    ];
    for list in listings {
        let gw = ScriptedGateway::paper();
        gw.with(|s| list(s));
        let r = start(gw).await;
        refused(
            r.adapter
                .submit_fx(REF, d("25000"), d("1.40125"), tick())
                .await,
            "was sent before",
        );
        assert!(r.gw.placed().is_empty());
    }
}

#[tokio::test]
async fn another_accounts_conversion_is_not_ours() {
    let gw = ScriptedGateway::paper();
    gw.with(|s| {
        s.open
            .push(fx_data(7, "DU9999999", REF, K::Submitted, 25_000.0));
        s.executions
            .push(fx_exec("x.01", "DU9999999", REF, 25_000.0, 1.4012));
    });
    let r = start(gw).await;
    assert_eq!(r.adapter.fx_order(REF), None);
    r.push(Update::Fill(fx_exec(
        "x.02",
        "DU9999999",
        REF,
        100.0,
        1.4012,
    )))
    .await;
    r.settle().await;
    assert_eq!(r.adapter.fx_order(REF), None);
    r.send().await;
    assert_eq!(r.gw.placed().len(), 1);
}

#[tokio::test]
async fn a_conversion_ibkr_could_not_take_never_leaves() {
    let r = start(ScriptedGateway::paper()).await;
    let a = &r.adapter;
    refused(
        a.submit_fx(
            "0197a1b2-0000-7000-8000-000000000001",
            d("25000"),
            d("1.40125"),
            tick(),
        )
        .await,
        "not a conversion's reference",
    );
    refused(
        a.submit_fx("FX:", d("25000"), d("1.40125"), tick()).await,
        "not a conversion",
    );
    refused(
        a.submit_fx(REF, d("25000"), d("1.40126"), tick()).await,
        "NotOnTick",
    );
    refused(
        a.submit_fx(REF, d("25000.5"), d("1.40125"), tick()).await,
        "Quantity",
    );
    refused(
        a.submit_fx(REF, d("0"), d("1.40125"), tick()).await,
        "Quantity",
    );
    refused(
        a.submit_fx(REF, d("25000"), d("0"), tick()).await,
        "NotPositive",
    );
    refused(
        a.submit_fx(REF, d("25000"), d("1.40125"), d("0")).await,
        "NotOnTick",
    );
    assert!(r.gw.placed().is_empty());
    assert_eq!(a.fx_order(REF), None, "a refusal uses no reference up");
    assert_eq!(a.next_order_id(), 1, "and no order id");
    r.send().await;
    assert_eq!(r.gw.placed().len(), 1);
}

#[tokio::test]
async fn nothing_goes_to_another_login_or_while_entries_are_suspended() {
    let gw = ScriptedGateway::paper();
    gw.with(|s| s.other_login_after = Some(0));
    let r = start_other(gw).await;
    assert!(matches!(
        r.adapter
            .submit_fx(REF, d("25000"), d("1.40125"), tick())
            .await,
        Err(AdapterError::Unavailable(_))
    ));
    assert!(r.gw.placed().is_empty());
    assert_eq!(r.adapter.fx_order(REF), None);

    // A settings difference suspends entries (8.3), and a conversion with them.
    let gw = ScriptedGateway::paper();
    gw.with(|s| s.config = Some(Ok(good_config(4002, 99))));
    let r = start(gw).await;
    match r
        .adapter
        .submit_fx(REF, d("25000"), d("1.40125"), tick())
        .await
    {
        Err(AdapterError::Unavailable(m)) => assert!(m.contains("entries suspended"), "{m}"),
        other => panic!("{other:?}"),
    }
    assert!(r.gw.placed().is_empty());
}

/// Starts on the right login; the Gateway reports another one from the first check after that.
async fn start_other(gw: ScriptedGateway) -> Run {
    let other = gw.s.lock().unwrap().other_login_after.take();
    let r = start(gw).await;
    r.gw.with(|s| s.other_login_after = other);
    r
}

#[tokio::test]
async fn a_send_that_fails_is_cancelled_and_its_reference_is_used_up() {
    let r = start(ScriptedGateway::paper()).await;
    r.gw.with(|s| s.place_fails = Some(GatewayError("the socket closed".into())));
    assert!(matches!(
        r.adapter
            .submit_fx(REF, d("25000"), d("1.40125"), tick())
            .await,
        Err(AdapterError::Unavailable(_))
    ));
    // It may have left all the same.
    assert_eq!(r.gw.cancels(), vec![1]);
    let o = r.fx();
    assert!(o.cancel_asked);
    assert!(o.rejected.as_deref().unwrap().contains("the socket closed"));
    assert_eq!(o.status, BrokerStatus::Working, "until IBKR's lists say");
    refused(
        r.adapter
            .submit_fx(REF, d("25000"), d("1.40125"), tick())
            .await,
        "was sent before",
    );
    // IBKR lists it nowhere: it never arrived, so it has ended.
    r.adapter.fx_refresh().await.unwrap();
    assert_eq!(r.fx().status, BrokerStatus::Cancelled);
    assert!(r.fx().ended());
}

// ---- What IBKR says of it -------------------------------------------------------------------------------------

#[tokio::test]
async fn status_fills_and_commissions_are_kept_and_the_actor_hears_none() {
    let mut r = start(ScriptedGateway::paper()).await;
    r.send().await;
    r.push(Update::Status(status(1, K::Submitted))).await;
    // The commission of the first fill comes before it (8.7), the second one's after.
    r.push(Update::Commission(report("a.01", 1.25, "CAD")))
        .await;
    r.push(Update::Fill(fx_exec(
        "a.01",
        PAPER_ACCOUNT,
        REF,
        10_000.0,
        1.4012,
    )))
    .await;
    // The same fill again counts once.
    r.push(Update::Fill(fx_exec(
        "a.01",
        PAPER_ACCOUNT,
        REF,
        10_000.0,
        1.4012,
    )))
    .await;
    r.settle().await;
    let o = r.fx();
    assert_eq!(o.status, BrokerStatus::Working);
    assert_eq!(
        o.fills,
        vec![fill("a.01", "10000", "1.4012", Some(("1.25", "CAD")))]
    );
    assert!(!o.ended());

    r.push(Update::Fill(fx_exec(
        "b.01",
        PAPER_ACCOUNT,
        REF,
        15_000.0,
        1.40125,
    )))
    .await;
    r.push(Update::Status(status(1, K::Filled))).await;
    r.gw.with(|s| s.open.clear());
    r.settle().await;
    let o = r.fx();
    assert_eq!(o.status, BrokerStatus::Filled);
    assert!(o.ended());
    assert!(!o.commissions_in());
    assert_eq!(o.filled_usd(), d("25000"));
    assert_eq!(o.paid_cad(), d("14012") + d("21018.75"));

    r.push(Update::Commission(report("b.01", 1.5, "CAD"))).await;
    r.settle().await;
    let o = r.fx();
    assert!(o.commissions_in());
    assert_eq!(
        o.fills[1],
        fill("b.01", "15000", "1.40125", Some(("1.5", "CAD")))
    );
    // None of it is the account actor's business.
    assert!(r.told().is_empty());
    // Nor a fill or an order of the desk's.
    assert!(r.adapter.executions().await.unwrap().is_empty());
    assert!(r.adapter.orders().await.unwrap().is_empty());
    assert!(r.adapter.commissions().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_corrected_fill_takes_the_place_of_the_one_it_corrects() {
    let r = start(ScriptedGateway::paper()).await;
    r.send().await;
    r.push(Update::Fill(fx_exec(
        "a.01",
        PAPER_ACCOUNT,
        REF,
        10_000.0,
        1.4012,
    )))
    .await;
    r.push(Update::Commission(report("a.01", 2.0, "USD"))).await;
    r.push(Update::Fill(fx_exec(
        "a.02",
        PAPER_ACCOUNT,
        REF,
        10_000.0,
        1.4011,
    )))
    .await;
    // The first one again, late: the correction stays.
    r.push(Update::Fill(fx_exec(
        "a.01",
        PAPER_ACCOUNT,
        REF,
        10_000.0,
        1.4012,
    )))
    .await;
    r.settle().await;
    assert_eq!(r.fx().fills, vec![fill("a.02", "10000", "1.4011", None)]);
    r.push(Update::Commission(report("a.02", 2.0, "USD"))).await;
    r.settle().await;
    assert_eq!(
        r.fx().fills,
        vec![fill("a.02", "10000", "1.4011", Some(("2", "USD")))]
    );
    assert_eq!(r.fx().filled_usd(), d("10000"));
}

#[tokio::test]
async fn a_restart_finds_the_conversion_in_ibkrs_lists() {
    let gw = ScriptedGateway::paper();
    gw.with(|s| {
        s.open
            .push(fx_data(7, PAPER_ACCOUNT, REF, K::Submitted, 25_000.0));
        s.executions
            .push(fx_exec("a.01", PAPER_ACCOUNT, REF, 10_000.0, 1.4012));
        s.commissions.push(report("a.01", 2.0, "USD"));
        // A stock's fill and a conversion you placed yourself are not it.
        s.executions.push(exec_data(
            "s.01",
            PAPER_ACCOUNT,
            "",
            "AAPL",
            ExecutionSide::Bought,
            5.0,
            187.0,
        ));
        s.executions
            .push(fx_exec("h.01", PAPER_ACCOUNT, "", 500.0, 1.4));
    });
    let r = start(gw).await;
    assert_eq!(
        r.fx(),
        FxOrder {
            reference: REF.into(),
            order_id: Some(7),
            status: BrokerStatus::Working,
            usd: Some(d("25000")),
            limit: Some(d("1.40125")),
            fills: vec![fill("a.01", "10000", "1.4012", Some(("2", "USD")))],
            rejected: None,
            cancel_asked: false,
        }
    );
    assert!(r.adapter.next_order_id() > 7);
    // It can still be changed and cancelled: the lists gave the order back as it stands.
    r.adapter
        .reprice_fx(REF, d("1.4013"), tick())
        .await
        .unwrap();
    let (id, c, o) = r.gw.placed().pop().unwrap();
    assert_eq!(id, 7);
    assert_eq!(c.security_type, SecurityType::ForexPair);
    assert_eq!(o.limit_price, Some(1.4013));
    assert_eq!(o.total_quantity, 25_000.0);
    assert_eq!(o.order_ref, REF);
    r.adapter.cancel_fx(REF).await.unwrap();
    assert_eq!(r.gw.cancels(), vec![7]);
}

#[tokio::test]
async fn a_restart_finds_a_conversion_that_ended_while_nobody_listened() {
    let gw = ScriptedGateway::paper();
    gw.with(|s| {
        // As ibapi lists a completed order: no id, and the unfilled part as its total (8.8).
        let mut o = fx_data(-1, PAPER_ACCOUNT, REF, K::Filled, 0.0);
        o.order.order_id = 0;
        s.completed.push(o);
        s.executions
            .push(fx_exec("a.01", PAPER_ACCOUNT, REF, 25_000.0, 1.4012));
        s.commissions.push(report("a.01", 2.0, "USD"));
    });
    let r = start(gw).await;
    let o = r.fx();
    assert_eq!(o.status, BrokerStatus::Filled);
    assert_eq!(o.order_id, None);
    assert_eq!(o.usd, None, "a completed order doesn't say its size");
    assert_eq!(o.filled_usd(), d("25000"));
    assert!(o.commissions_in());
    // Nothing to change or cancel.
    refused(
        r.adapter.reprice_fx(REF, d("1.4013"), tick()).await,
        "is over",
    );
    match r.adapter.cancel_fx(REF).await {
        Err(AdapterError::Rejected { code, .. }) => assert_eq!(code, NO_SUCH_ORDER),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn reading_the_lists_brings_what_the_stream_missed() {
    let r = start(ScriptedGateway::paper()).await;
    r.send().await;
    // It filled while the stream wasn't heard; a commission report is missing still.
    r.gw.with(|s| {
        let mut done = s.open.remove(0);
        done.order_state.status = K::Filled;
        done.order_id = -1;
        done.order.order_id = 0;
        done.order.total_quantity = 0.0;
        s.completed.push(done);
        s.executions
            .push(fx_exec("a.01", PAPER_ACCOUNT, REF, 25_000.0, 1.4012));
    });
    r.adapter.fx_refresh().await.unwrap();
    let o = r.fx();
    assert_eq!(o.status, BrokerStatus::Filled);
    assert_eq!(o.order_id, Some(1), "the id it was sent with stays");
    assert_eq!(o.usd, Some(d("25000")), "and so does its size");
    assert_eq!(o.fills, vec![fill("a.01", "25000", "1.4012", None)]);
    r.gw.with(|s| s.commissions.push(report("a.01", 2.8, "CAD")));
    r.adapter.fx_refresh().await.unwrap();
    assert_eq!(
        r.fx().fills,
        vec![fill("a.01", "25000", "1.4012", Some(("2.8", "CAD")))]
    );
    // Lists that can't be read change nothing and say so.
    r.gw.with(|s| s.lists_fail = Some(GatewayError("not connected".into())));
    assert!(r.adapter.fx_refresh().await.is_err());
    assert_eq!(r.fx().status, BrokerStatus::Filled);
}

// ---- The re-price and the cancel ------------------------------------------------------------------------------

#[tokio::test]
async fn a_reprice_sends_the_same_order_with_another_limit() {
    let r = start(ScriptedGateway::paper()).await;
    r.send().await;
    r.adapter
        .reprice_fx(REF, d("1.4015"), tick())
        .await
        .unwrap();
    let placed = r.gw.placed();
    assert_eq!(placed.len(), 2);
    let (first, again) = (&placed[0], &placed[1]);
    assert_eq!(
        again.0, first.0,
        "the same order id: a change, not a second order"
    );
    assert_eq!(again.1, first.1);
    let mut same = again.2.clone();
    assert_eq!(same.limit_price, Some(1.4015));
    same.limit_price = first.2.limit_price;
    assert_eq!(same, first.2, "nothing but the limit differs");
    assert_eq!(r.fx().limit, Some(d("1.4015")));
    assert_eq!(r.adapter.next_order_id(), 2, "a change uses no order id");

    refused(
        r.adapter.reprice_fx(REF, d("1.40151"), tick()).await,
        "NotOnTick",
    );
    refused(
        r.adapter.reprice_fx(REF, d("1.4015"), d("0")).await,
        "NotOnTick",
    );
    match r
        .adapter
        .reprice_fx("FX:2026-12-04", d("1.4015"), tick())
        .await
    {
        Err(AdapterError::Rejected { code, .. }) => assert_eq!(code, NO_SUCH_ORDER),
        other => panic!("{other:?}"),
    }
    assert_eq!(r.gw.placed().len(), 2);
    assert_eq!(r.fx().limit, Some(d("1.4015")));
}

#[tokio::test]
async fn a_conversion_that_is_over_or_being_cancelled_is_not_repriced() {
    let r = start(ScriptedGateway::paper()).await;
    r.send().await;
    r.adapter.cancel_fx(REF).await.unwrap();
    assert_eq!(r.gw.cancels(), vec![1]);
    assert!(r.fx().cancel_asked);
    assert_eq!(r.fx().status, BrokerStatus::Working, "until IBKR says so");
    refused(
        r.adapter.reprice_fx(REF, d("1.4015"), tick()).await,
        "is over",
    );
    r.push(Update::Status(status(1, K::Cancelled))).await;
    r.gw.with(|s| s.open.clear());
    r.settle().await;
    assert_eq!(r.fx().status, BrokerStatus::Cancelled);
    refused(
        r.adapter.reprice_fx(REF, d("1.4015"), tick()).await,
        "is over",
    );
    assert_eq!(r.gw.placed().len(), 1);
}

#[tokio::test]
async fn a_cancel_whose_answer_was_lost_shows_in_the_lists() {
    let r = start(ScriptedGateway::paper()).await;
    r.send().await;
    // Still listed open: a cancel asked for is not a cancel done.
    r.adapter.cancel_fx(REF).await.unwrap();
    r.adapter.fx_refresh().await.unwrap();
    assert_eq!(r.fx().status, BrokerStatus::Working);
    // Gone from the open list, and IBKR hasn't listed it as completed yet.
    r.gw.with(|s| s.open.clear());
    r.adapter.fx_refresh().await.unwrap();
    assert_eq!(r.fx().status, BrokerStatus::Cancelled);
}

#[tokio::test]
async fn an_order_not_asked_to_end_is_not_ended_by_a_list_it_is_missing_from() {
    let r = start(ScriptedGateway::paper()).await;
    r.send().await;
    // IBKR's lists can lag an order just sent.
    r.gw.with(|s| s.open.clear());
    r.adapter.fx_refresh().await.unwrap();
    assert_eq!(r.fx().status, BrokerStatus::Working);
}

#[tokio::test]
async fn a_cancel_or_a_reprice_goes_nowhere_while_the_link_is_down() {
    let r = start(ScriptedGateway::paper()).await;
    r.send().await;
    r.push(Update::Code {
        code: 1100,
        text: "Connectivity between IB and TWS has been lost".into(),
        order_id: None,
    })
    .await;
    r.settle().await;
    assert!(matches!(
        r.adapter.cancel_fx(REF).await,
        Err(AdapterError::Unavailable(_))
    ));
    assert!(matches!(
        r.adapter.reprice_fx(REF, d("1.4015"), tick()).await,
        Err(AdapterError::Unavailable(_))
    ));
    assert!(r.gw.cancels().is_empty());
    assert_eq!(r.gw.placed().len(), 1);
    assert!(!r.fx().cancel_asked);
}

// ---- A rejection ----------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_rejected_conversion_ends_once_ibkr_no_longer_lists_it() {
    let mut r = start(ScriptedGateway::paper()).await;
    r.send().await;
    // IBKR rejects it and lists it no more.
    r.gw.with(|s| s.open.clear());
    r.push(Update::Code {
        code: 201,
        text: "Order rejected - reason: insufficient funds".into(),
        order_id: Some(1),
    })
    .await;
    r.settle().await;
    let o = r.fx();
    assert_eq!(o.status, BrokerStatus::Cancelled);
    assert_eq!(
        o.rejected.as_deref(),
        Some("201: Order rejected - reason: insufficient funds")
    );
    assert!(r.told().is_empty());
}

#[tokio::test]
async fn a_refused_change_leaves_the_conversion_working() {
    let r = start(ScriptedGateway::paper()).await;
    r.send().await;
    // The same code answers a change IBKR refused; the order is still listed.
    r.push(Update::Code {
        code: 201,
        text: "Order rejected - reason: price too far".into(),
        order_id: Some(1),
    })
    .await;
    r.settle().await;
    let o = r.fx();
    assert_eq!(o.status, BrokerStatus::Working);
    assert!(o.rejected.is_some());
}

// ---- The stock reconciliation ---------------------------------------------------------------------------------

#[tokio::test]
async fn currency_rows_stay_out_of_the_snapshot() {
    let gw = ScriptedGateway::paper();
    gw.with(|s| {
        // The cash plan's conversion and one placed by hand, open and completed, with their fills, and the
        // currency position IBKR shows for them.
        s.open
            .push(fx_data(7, PAPER_ACCOUNT, REF, K::Submitted, 25_000.0));
        s.open
            .push(fx_data(8, PAPER_ACCOUNT, "", K::Submitted, 500.0));
        let mut done = fx_data(-1, PAPER_ACCOUNT, "", K::Filled, 0.0);
        done.order.order_id = 0;
        s.completed.push(done);
        s.executions
            .push(fx_exec("a.01", PAPER_ACCOUNT, REF, 10_000.0, 1.4012));
        s.executions
            .push(fx_exec("h.01", PAPER_ACCOUNT, "", 500.0, 1.4));
        let mut p = position(PAPER_ACCOUNT, "USD", 10_500.0);
        p.contract = usd_cad();
        s.positions.push(p);
        // A stock order by hand, a stock fill and a stock position are still there.
        s.open.push(order_data(
            9,
            PAPER_ACCOUNT,
            "",
            "MSFT",
            Action::Buy,
            "LMT",
            K::Submitted,
            3.0,
            0.0,
        ));
        s.executions.push(exec_data(
            "s.01",
            PAPER_ACCOUNT,
            "",
            "AAPL",
            ExecutionSide::Bought,
            5.0,
            187.0,
        ));
        s.positions.push(position(PAPER_ACCOUNT, "AAPL", 5.0));
    });
    let r = start(gw).await;
    let snap = r.adapter.snapshot().await.unwrap();
    assert_eq!(
        snap.open.iter().map(|o| o.order_id).collect::<Vec<_>>(),
        vec![9]
    );
    assert!(snap.completed.is_empty());
    assert_eq!(
        snap.executions
            .iter()
            .map(|e| e.exec_id.as_str())
            .collect::<Vec<_>>(),
        vec!["s.01"]
    );
    assert_eq!(snap.positions.len(), 1);
    assert_eq!(snap.positions["AAPL"], d("5"));
}
