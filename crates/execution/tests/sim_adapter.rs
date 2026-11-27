//! A Virtual account trading against the simulator (Doc 9) through its actor: fills come back as broker events,
//! and the simulator's adapter never makes the actor wait for room in its own inbox.
use domain::{
    AccountId, IntentId, OrderIntent, OrderSpec, OrderType, Purpose, RiskDecisionId, Symbol,
    TimeInForce, Virtual,
};
use execution::{AccountActor, BROKER_INBOX, IntentState, MemOutbox, PlaceError, SimAdapter};
use ports::{AdapterError, BrokerEvent, BrokerStatus, ExecutionAdapter};
use rust_decimal::Decimal;
use sim::engine::{Input, Params, Quote};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

/// A wait that fails the test instead of hanging it.
async fn within<T>(f: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), f)
        .await
        .expect("timed out after 10 s")
}

const ACCT: AccountId<Virtual> = AccountId::from_u128(1);

fn aapl() -> Symbol {
    Symbol::new("AAPL").unwrap()
}

fn intent(n: u128, purpose: Purpose, order_type: OrderType) -> OrderIntent<Virtual> {
    let tif = match purpose {
        Purpose::Entry => TimeInForce::Day,
        _ => TimeInForce::Gtc,
    };
    OrderIntent {
        id: IntentId::from_u128(n),
        account: ACCT,
        bot: None,
        symbol: aapl(),
        spec: OrderSpec::new(purpose, Decimal::from(10), order_type, tif).unwrap(),
        risk_decision: RiskDecisionId::from_u128(n + 1000),
    }
}

fn limit(cents: i64) -> OrderType {
    OrderType::Limit {
        limit: Decimal::new(cents, 2),
    }
}

fn quote(t: i64, bid: i64, ask: i64) -> Input {
    Input::Quote {
        t,
        q: Quote {
            bid: Decimal::new(bid, 2),
            ask: Decimal::new(ask, 2),
            bid_size: Decimal::from(500),
            ask_size: Decimal::from(500),
        },
    }
}

struct Market {
    sim: Arc<SimAdapter>,
    outbox: MemOutbox<Virtual>,
    handle: execution::Handle<Virtual>,
}

impl Market {
    /// A spawned Virtual actor on the simulator, in session, with AAPL quoted 190.00 x 190.10.
    async fn open() -> Market {
        let (tx, rx) = mpsc::channel(BROKER_INBOX);
        let sim = Arc::new(SimAdapter::with_events(tx));
        let outbox = MemOutbox::new();
        let handle = AccountActor::new(ACCT, Arc::clone(&sim))
            .with_outbox(outbox.clone())
            .spawn(rx)
            .unwrap();
        sim.market(&aapl(), Input::Open { t: 0 }).await.unwrap();
        sim.market(&aapl(), quote(10, 19000, 19010)).await.unwrap();
        Market {
            sim,
            outbox,
            handle,
        }
    }

    async fn at(&self, input: Input) {
        self.sim.market(&aapl(), input).await.unwrap();
    }

    async fn held(&self) -> Decimal {
        let v = self.handle.settle().await.unwrap();
        v.positions.get(&aapl()).copied().unwrap_or_default()
    }

    fn state(&self, n: u128) -> Option<IntentState> {
        self.outbox.state(IntentId::from_u128(n))
    }
}

#[tokio::test]
async fn a_marketable_entry_fills_once_it_arrives() {
    let m = Market::open().await;
    m.handle
        .send(intent(1, Purpose::Entry, limit(19025)))
        .await
        .unwrap();
    // The order takes 300 ms to arrive (Doc 9, 9.2): nothing yet at 300 ms.
    m.at(Input::Clock { t: 300 }).await;
    assert_eq!(m.held().await, Decimal::ZERO);
    assert_eq!(m.state(1), Some(IntentState::Sent));
    m.at(Input::Clock { t: 310 }).await;
    assert_eq!(m.held().await, Decimal::from(10));
    assert_eq!(m.state(1), Some(IntentState::Filled));
    let execs = m.sim.executions().await.unwrap();
    assert_eq!(execs.len(), 1);
    assert_eq!(execs[0].exec_id, "SIM-0000000001");
    assert_eq!(execs[0].price, Decimal::new(19010, 2));
    assert_eq!(m.outbox.executions(), execs);
    let orders = m.sim.orders().await.unwrap();
    assert_eq!(orders[0].status, BrokerStatus::Filled);
}

#[tokio::test]
async fn a_market_order_takes_the_other_side() {
    let m = Market::open().await;
    m.handle
        .send(intent(1, Purpose::Entry, OrderType::Market))
        .await
        .unwrap();
    m.at(Input::Clock { t: 400 }).await;
    assert_eq!(m.held().await, Decimal::from(10));
    m.handle
        .send(intent(2, Purpose::Exit, OrderType::Market))
        .await
        .unwrap();
    m.at(quote(500, 19050, 19060)).await;
    m.at(Input::Clock { t: 900 }).await;
    assert_eq!(m.held().await, Decimal::ZERO);
    let prices: Vec<Decimal> = m
        .sim
        .executions()
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.price)
        .collect();
    assert_eq!(prices, vec![Decimal::new(19010, 2), Decimal::new(19050, 2)]);
}

#[tokio::test]
async fn a_stop_triggers_on_a_print_and_sells_at_the_bid() {
    let m = Market::open().await;
    m.handle
        .send(intent(1, Purpose::Entry, limit(19025)))
        .await
        .unwrap();
    m.at(Input::Clock { t: 400 }).await;
    m.handle
        .send(intent(
            2,
            Purpose::Stop,
            OrderType::Stop {
                stop: Decimal::new(18900, 2),
            },
        ))
        .await
        .unwrap();
    m.at(Input::Clock { t: 800 }).await;
    assert_eq!(m.held().await, Decimal::from(10));
    m.at(quote(900, 18880, 18890)).await;
    m.at(Input::Trade {
        t: 1000,
        price: Decimal::new(18890, 2),
        size: Decimal::from(100),
        total: Decimal::from(100),
    })
    .await;
    // The stop's market order takes 250 ms.
    m.at(Input::Clock { t: 1249 }).await;
    assert_eq!(m.held().await, Decimal::from(10));
    m.at(Input::Clock { t: 1250 }).await;
    assert_eq!(m.held().await, Decimal::ZERO);
    assert_eq!(m.state(2), Some(IntentState::Filled));
    let last = m.sim.executions().await.unwrap().pop().unwrap();
    assert_eq!(last.price, Decimal::new(18880, 2));
}

#[tokio::test]
async fn a_day_entry_expires_at_the_close() {
    let m = Market::open().await;
    m.handle
        .send(intent(1, Purpose::Entry, limit(18900)))
        .await
        .unwrap();
    m.at(Input::Clock { t: 400 }).await;
    assert_eq!(m.held().await, Decimal::ZERO);
    m.at(Input::Close { t: 1000 }).await;
    m.held().await;
    assert_eq!(m.state(1), Some(IntentState::Cancelled));
}

#[tokio::test]
async fn a_halt_cancels_a_resting_entry_at_the_simulator() {
    let m = Market::open().await;
    m.handle
        .send(intent(1, Purpose::Entry, limit(18900)))
        .await
        .unwrap();
    m.at(Input::Clock { t: 400 }).await;
    assert_eq!(m.handle.halt().await, Ok(vec![IntentId::from_u128(1)]));
    // The cancel takes as long as an order to arrive.
    m.at(Input::Clock { t: 699 }).await;
    m.held().await;
    assert_eq!(m.state(1), Some(IntentState::Sent));
    m.at(Input::Clock { t: 700 }).await;
    m.held().await;
    assert_eq!(m.state(1), Some(IntentState::Cancelled));
    // A price through the old limit fills nothing.
    m.at(quote(800, 18800, 18850)).await;
    assert_eq!(m.held().await, Decimal::ZERO);
}

#[tokio::test]
async fn orders_the_simulator_cant_take_are_refused() {
    let m = Market::open().await;
    let r = m
        .handle
        .send(intent(
            1,
            Purpose::Exit,
            OrderType::StopLimit {
                stop: Decimal::new(18900, 2),
                limit: Decimal::new(18850, 2),
            },
        ))
        .await;
    assert!(
        matches!(r, Err(PlaceError::Adapter(AdapterError::Rejected { .. }))),
        "{r:?}"
    );
    assert_eq!(m.state(1), Some(IntentState::Rejected));
    // Fractional shares: the simulator's own check.
    let mut odd = intent(2, Purpose::Entry, limit(19025));
    odd.spec = OrderSpec::new(
        Purpose::Entry,
        Decimal::new(105, 1),
        limit(19025),
        TimeInForce::Day,
    )
    .unwrap();
    let r = m.handle.send(odd).await;
    assert!(
        matches!(&r, Err(PlaceError::Adapter(AdapterError::Rejected { message, .. })) if message.contains("whole shares")),
        "{r:?}"
    );
    assert!(m.sim.sent().is_empty());
    // The same intent twice is refused by the simulator too, not only by the outbox.
    let one = intent(3, Purpose::Entry, limit(18900));
    m.sim.submit(&one).await.unwrap();
    assert!(m.sim.submit(&one).await.is_err());
}

#[tokio::test]
async fn market_data_must_come_in_order_and_orders_dont_come_that_way() {
    let m = Market::open().await;
    let late = m.sim.market(&aapl(), quote(5, 19000, 19010)).await;
    assert!(
        matches!(late, Err(AdapterError::Unavailable(_))),
        "{late:?}"
    );
    let cancel = m
        .sim
        .market(
            &aapl(),
            Input::Cancel {
                t: 20,
                id: sim::engine::OrderId(1),
            },
        )
        .await;
    assert!(
        matches!(cancel, Err(AdapterError::Unavailable(_))),
        "{cancel:?}"
    );
}

#[tokio::test]
async fn a_stock_first_seen_after_the_open_is_in_session() {
    let m = Market::open().await;
    let msft = Symbol::new("MSFT").unwrap();
    m.sim.market(&msft, quote(20, 40000, 40010)).await.unwrap();
    let mut buy = intent(1, Purpose::Entry, limit(40020));
    buy.symbol = msft.clone();
    m.handle.send(buy).await.unwrap();
    m.at(Input::Clock { t: 400 }).await;
    let v = m.handle.settle().await.unwrap();
    assert_eq!(v.positions.get(&msft), Some(&Decimal::from(10)));
}

#[tokio::test]
async fn a_full_inbox_never_makes_the_actor_wait_and_nothing_is_reordered() {
    // An inbox of one, nobody reading it, and orders that arrive at once: each submit's step reports the
    // previous order's fill.
    let (tx, mut rx) = mpsc::channel(1);
    let params = Params {
        arrival_ms: 0,
        ..Params::default()
    };
    let sim = Arc::new(SimAdapter::with_params(params, Some(tx)));
    let mut actor = AccountActor::new(ACCT, Arc::clone(&sim));
    sim.market(&aapl(), Input::Open { t: 0 }).await.unwrap();
    sim.market(&aapl(), quote(10, 19000, 19010)).await.unwrap();
    for n in 1..=3 {
        actor
            .place(&intent(n, Purpose::Entry, limit(19025)))
            .await
            .unwrap();
    }
    // The hub's next step waits for room; the actor drains the inbox meanwhile.
    let hub = {
        let sim = Arc::clone(&sim);
        tokio::spawn(async move { sim.market(&aapl(), Input::Clock { t: 20 }).await })
    };
    let mut seen = Vec::new();
    while seen.len() < 3 {
        let e = within(rx.recv()).await.unwrap();
        if let BrokerEvent::Fill(f) = &e {
            seen.push(f.intent.as_u128());
        }
        actor.on_event(e).await;
    }
    within(hub).await.unwrap().unwrap();
    assert_eq!(seen, vec![1, 2, 3]);
    assert_eq!(actor.positions()[&aapl()], Decimal::from(30));
}

#[tokio::test]
async fn a_refusal_for_an_earlier_cancel_doesnt_refuse_a_new_order() {
    // Everything takes effect at once, so a new order's step also carries the earlier requests that fall due.
    let params = Params {
        arrival_ms: 0,
        ..Params::default()
    };
    let sim = SimAdapter::with_params(params, None);
    sim.market(&aapl(), Input::Open { t: 0 }).await.unwrap();
    sim.market(&aapl(), quote(10, 19000, 19010)).await.unwrap();
    let resting = intent(1, Purpose::Entry, limit(18900));
    sim.submit(&resting).await.unwrap();
    sim.cancel(resting.id).await.unwrap();
    sim.market(&aapl(), Input::Clock { t: 10 }).await.unwrap();
    // Cancelling it again is refused by the simulator when it falls due, which is during the next submit.
    sim.cancel(resting.id).await.unwrap();
    sim.submit(&intent(2, Purpose::Entry, limit(19025)))
        .await
        .unwrap();
    let ids: Vec<u128> = sim.sent().iter().map(|i| i.id.as_u128()).collect();
    assert_eq!(ids, vec![1, 2]);
}
