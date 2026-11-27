//! The actor sends each order through its own environment's adapter, and refuses another account's order before
//! the adapter sees it.
use domain::{
    AccountId, Env, EnvKind, IntentId, Live, OrderIntent, OrderSpec, OrderType, Paper, Purpose,
    RiskDecisionId, Symbol, TimeInForce, Virtual,
};
use execution::{AccountActor, PlaceError, SimAdapter};
use ports::{AdapterError, SubmitAck};
use rust_decimal::Decimal;
use testkit::{Reply, ScriptedBroker};

fn intent<E: EnvKind>(account: AccountId<E>, n: u128) -> OrderIntent<E> {
    OrderIntent {
        id: IntentId::from_u128(n),
        account,
        bot: None,
        symbol: Symbol::new("AAPL").unwrap(),
        spec: OrderSpec::new(
            Purpose::Entry,
            Decimal::from(10),
            OrderType::Limit {
                limit: Decimal::new(19025, 2),
            },
            TimeInForce::Day,
        )
        .unwrap(),
        risk_decision: RiskDecisionId::from_u128(n + 1000),
    }
}

#[tokio::test]
async fn a_virtual_account_sends_to_the_simulator() {
    let acct = AccountId::<Virtual>::from_u128(1);
    let mut actor = AccountActor::new(acct, SimAdapter::new());
    let order = intent(acct, 7);
    let ack = actor.place(&order).await.unwrap();
    assert_eq!(
        ack,
        SubmitAck {
            env: Env::Virtual,
            intent: IntentId::from_u128(7)
        }
    );
    assert_eq!(actor.env(), Env::Virtual);
    assert_eq!(actor.account(), acct);
    assert_eq!(actor.adapter().sent(), vec![order]);
}

#[tokio::test]
async fn paper_and_live_accounts_send_to_their_broker_adapter() {
    let paper = AccountId::<Paper>::from_u128(2);
    let broker = ScriptedBroker::<Paper>::new("DU0000000");
    broker.reply(Reply::Ack);
    let mut actor = AccountActor::new(paper, broker);
    let ack = actor.place(&intent(paper, 8)).await.unwrap();
    assert_eq!((ack.env, actor.env()), (Env::Paper, Env::Paper));
    assert_eq!(actor.adapter().sent().len(), 1);

    let live = AccountId::<Live>::from_u128(3);
    let broker = ScriptedBroker::<Live>::new("U0000000");
    broker.reply(Reply::Ack);
    let mut actor = AccountActor::new(live, broker);
    let ack = actor.place(&intent(live, 9)).await.unwrap();
    assert_eq!((ack.env, actor.env()), (Env::Live, Env::Live));
}

#[tokio::test]
async fn another_account_of_the_same_environment_is_refused_before_the_adapter() {
    let mine = AccountId::<Paper>::from_u128(2);
    let other = AccountId::<Paper>::from_u128(3);
    // No reply is scripted: if the order reached the broker, the broker would panic.
    let mut actor = AccountActor::new(mine, ScriptedBroker::<Paper>::new("DU0000000"));
    let err = actor.place(&intent(other, 10)).await.unwrap_err();
    assert_eq!(
        err,
        PlaceError::WrongAccount {
            actor: mine,
            intent: other
        }
    );
    assert!(actor.adapter().sent().is_empty());
    assert!(err.to_string().contains("PAPER account"), "{err}");

    let mut sim = AccountActor::new(AccountId::<Virtual>::from_u128(1), SimAdapter::new());
    let err = sim
        .place(&intent(AccountId::<Virtual>::from_u128(4), 11))
        .await
        .unwrap_err();
    assert!(matches!(err, PlaceError::WrongAccount { .. }));
    assert!(sim.adapter().sent().is_empty());
}

#[tokio::test]
async fn the_brokers_refusals_come_back_unchanged() {
    let acct = AccountId::<Paper>::from_u128(2);
    let broker = ScriptedBroker::<Paper>::new("DU0000000");
    broker
        .reply(Reply::Reject {
            code: 201,
            message: "Order rejected".into(),
        })
        .reply(Reply::Unavailable("not connected".into()));
    let mut actor = AccountActor::new(acct, broker);
    assert_eq!(
        actor.place(&intent(acct, 12)).await,
        Err(PlaceError::Adapter(AdapterError::Rejected {
            code: 201,
            message: "Order rejected".into()
        }))
    );
    assert_eq!(
        actor.place(&intent(acct, 13)).await,
        Err(PlaceError::Adapter(AdapterError::Unavailable(
            "not connected".into()
        )))
    );
    assert_eq!(actor.adapter().sent().len(), 2);
}
