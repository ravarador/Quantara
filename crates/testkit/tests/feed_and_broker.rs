//! The scripted feed and broker do what they were scripted to, and keep a record of what they were asked.
use chrono::{TimeZone, Utc};
use domain::{
    AccountId, IntentId, OrderIntent, OrderSpec, OrderType, Paper, Purpose, RiskDecisionId, Symbol,
    TimeInForce,
};
use ports::{AdapterError, ExecutionAdapter, MarketDataFeed, SubmitAck};
use std::time::Duration;
use testkit::{DaySpec, FeedCall, Reply, ScriptedBroker, ScriptedFeed, SymbolSpec};

fn day() -> testkit::BuiltDay {
    DaySpec {
        open: Utc.with_ymd_and_hms(2026, 11, 25, 14, 30, 0).unwrap(),
        close: Utc.with_ymd_and_hms(2026, 11, 25, 14, 40, 0).unwrap(),
        bar_seconds: 60,
        seed: 11,
        symbols: vec![
            SymbolSpec::new("AAPL", 19_000),
            SymbolSpec::new("MSFT", 41_000),
        ],
    }
    .build()
}

#[tokio::test]
async fn each_subscription_gets_its_stocks_events_in_order_then_ends() {
    let day = day();
    let feed = ScriptedFeed::from_day(&day);
    let aapl = Symbol::new("AAPL").unwrap();
    let mut rx = feed.subscribe(&aapl).await.unwrap();
    let mut got = Vec::new();
    while let Some(e) = rx.recv().await {
        got.push(e);
    }
    let want: Vec<_> = day
        .events
        .iter()
        .filter(|e| *e.symbol() == aapl)
        .cloned()
        .collect();
    assert_eq!(got.len(), 20);
    assert_eq!(got, want);
    feed.unsubscribe(&aapl).await;
    assert_eq!(
        feed.calls(),
        [
            FeedCall::Subscribe(aapl.clone()),
            FeedCall::Unsubscribe(aapl)
        ]
    );
}

#[tokio::test]
async fn a_stock_with_nothing_scripted_is_refused() {
    let feed = ScriptedFeed::from_day(&day());
    let err = feed
        .subscribe(&Symbol::new("NVDA").unwrap())
        .await
        .unwrap_err();
    assert_eq!(err.0, "no prices scripted for NVDA");
}

fn intent(n: u128) -> OrderIntent<Paper> {
    OrderIntent {
        id: IntentId::from_u128(n),
        account: AccountId::from_u128(7),
        bot: None,
        symbol: Symbol::new("AAPL").unwrap(),
        spec: OrderSpec::new(
            Purpose::Entry,
            "10".parse().unwrap(),
            OrderType::Limit {
                limit: "190".parse().unwrap(),
            },
            TimeInForce::Day,
        )
        .unwrap(),
        risk_decision: RiskDecisionId::from_u128(n + 100),
    }
}

#[tokio::test]
async fn the_broker_answers_as_scripted_and_keeps_what_it_was_sent() {
    let b = ScriptedBroker::<Paper>::new("DU0000000");
    b.reply(Reply::Ack)
        .reply(Reply::Reject {
            code: 201,
            message: "Order rejected - reason: margin".into(),
        })
        .reply(Reply::Unavailable("not connected".into()));
    assert_eq!(
        b.submit(&intent(1)).await,
        Ok(SubmitAck {
            env: domain::Env::Paper,
            intent: IntentId::from_u128(1)
        })
    );
    assert_eq!(
        b.submit(&intent(2)).await,
        Err(AdapterError::Rejected {
            code: 201,
            message: "Order rejected - reason: margin".into()
        })
    );
    assert_eq!(
        b.submit(&intent(3)).await,
        Err(AdapterError::Unavailable("not connected".into()))
    );
    assert_eq!(b.sent(), [intent(1), intent(2), intent(3)]);
    assert_eq!(b.account_code(), "DU0000000");
}

#[tokio::test]
async fn a_hanging_broker_never_answers_but_has_the_order() {
    let b = ScriptedBroker::<Paper>::new("DU0000000");
    b.reply(Reply::Hang);
    let waited = tokio::time::timeout(Duration::from_millis(100), b.submit(&intent(1))).await;
    assert!(waited.is_err(), "it answered: {waited:?}");
    assert_eq!(b.sent(), [intent(1)]);
}

#[tokio::test]
#[should_panic(expected = "no reply scripted for intent 00000000-0000-0000-0000-000000000005")]
async fn running_out_of_replies_is_a_mistake_in_the_test() {
    let _ = ScriptedBroker::<Paper>::new("DU0000000")
        .submit(&intent(5))
        .await;
}

#[tokio::test]
async fn at_a_restart_the_broker_reports_what_it_accepted_and_filled() {
    use ports::{BrokerOrder, BrokerStatus, Execution};
    let b = ScriptedBroker::<Paper>::new("DU0000000");
    b.reply(Reply::Ack)
        .reply(Reply::Reject {
            code: 201,
            message: "no".into(),
        })
        .reply(Reply::Ack);
    for n in 1..=3 {
        let _ = b.submit(&intent(n)).await;
    }
    b.cancel(IntentId::from_u128(3)).await.unwrap();
    b.cancel(IntentId::from_u128(8)).await.unwrap();
    assert_eq!(
        b.cancels(),
        [IntentId::from_u128(3), IntentId::from_u128(8)]
    );
    // The refused order isn't at the broker.
    assert_eq!(
        b.orders().await.unwrap(),
        [
            BrokerOrder {
                intent: IntentId::from_u128(1),
                status: BrokerStatus::Working
            },
            BrokerOrder {
                intent: IntentId::from_u128(3),
                status: BrokerStatus::Cancelled
            },
        ]
    );
    assert_eq!(b.executions().await.unwrap(), []);
    let e = Execution {
        exec_id: "0001f4e8.6512a3b1.01.01".into(),
        intent: IntentId::from_u128(1),
        qty: "10".parse().unwrap(),
        price: "190".parse().unwrap(),
    };
    b.executed(e.clone());
    assert_eq!(b.executions().await.unwrap(), [e]);
}
