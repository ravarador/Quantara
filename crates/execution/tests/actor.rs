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

fn leg<E: EnvKind>(account: AccountId<E>, n: u128, purpose: Purpose) -> OrderIntent<E> {
    let (order_type, tif) = match purpose {
        Purpose::Entry => (
            OrderType::Limit {
                limit: Decimal::new(19025, 2),
            },
            TimeInForce::Day,
        ),
        Purpose::Stop => (
            OrderType::Stop {
                stop: Decimal::new(18800, 2),
            },
            TimeInForce::Gtc,
        ),
        _ => (
            OrderType::Limit {
                limit: Decimal::new(19500, 2),
            },
            TimeInForce::Gtc,
        ),
    };
    OrderIntent {
        spec: OrderSpec::new(purpose, Decimal::from(10), order_type, tif).unwrap(),
        ..intent(account, n)
    }
}

#[tokio::test]
async fn a_bracket_goes_as_one_and_its_fills_move_the_position() {
    use ports::{BrokerEvent, Execution};
    let acct = AccountId::<Paper>::from_u128(2);
    let broker = ScriptedBroker::<Paper>::new("DU0000000");
    broker.reply(Reply::Ack);
    let mut actor = AccountActor::new(acct, broker);
    let (e, t, s) = (
        leg(acct, 20, Purpose::Entry),
        leg(acct, 21, Purpose::Target),
        leg(acct, 22, Purpose::Stop),
    );
    let acks = actor.place_bracket(&e, &t, &s).await.unwrap();
    assert_eq!(acks.map(|a| a.intent), [e.id, t.id, s.id]);
    assert_eq!(
        actor.adapter().sent(),
        vec![e.clone(), t.clone(), s.clone()]
    );
    for id in [e.id, t.id, s.id] {
        assert_eq!(actor.state(id), Some(execution::IntentState::Sent));
    }
    // The entry buys and the stop sells: the actor knows both legs, so neither fill is unknown to it.
    let fill = |exec: &str, intent, qty: i64| {
        BrokerEvent::Fill(Execution {
            exec_id: exec.into(),
            intent,
            qty: Decimal::from(qty),
            price: Decimal::from(190),
        })
    };
    actor.on_event(fill("x1", e.id, 10)).await;
    assert_eq!(actor.positions()[&e.symbol], Decimal::from(10));
    actor.on_event(fill("x2", s.id, 10)).await;
    assert_eq!(actor.positions()[&e.symbol], Decimal::ZERO);
    assert_eq!(actor.unknown_fills(), 0);
}

#[tokio::test]
async fn a_bracket_is_an_entry_to_the_halt_and_to_the_account_check() {
    let acct = AccountId::<Paper>::from_u128(2);
    let other = AccountId::<Paper>::from_u128(3);
    // No reply is scripted: a bracket that reached the broker would panic.
    let mut actor = AccountActor::new(acct, ScriptedBroker::<Paper>::new("DU0000000"));
    let (e, t, s) = (
        leg(acct, 20, Purpose::Entry),
        leg(acct, 21, Purpose::Target),
        leg(acct, 22, Purpose::Stop),
    );
    // One leg for another account refuses all three.
    let err = actor
        .place_bracket(&e, &t, &leg(other, 22, Purpose::Stop))
        .await
        .unwrap_err();
    assert_eq!(
        err,
        PlaceError::WrongAccount {
            actor: acct,
            intent: other
        }
    );
    actor.halt().await;
    assert_eq!(
        actor.place_bracket(&e, &t, &s).await,
        Err(PlaceError::Halted)
    );
    assert!(actor.adapter().sent().is_empty());
    assert_eq!(actor.state(e.id), None, "nothing was saved");
}

#[tokio::test]
async fn a_refused_bracket_is_refused_whole_and_never_recovered_as_sent() {
    let acct = AccountId::<Paper>::from_u128(2);
    let broker = ScriptedBroker::<Paper>::new("DU0000000");
    broker.reply(Reply::Unavailable("not connected".into()));
    let mut actor = AccountActor::new(acct, broker);
    let (e, t, s) = (
        leg(acct, 20, Purpose::Entry),
        leg(acct, 21, Purpose::Target),
        leg(acct, 22, Purpose::Stop),
    );
    assert_eq!(
        actor.place_bracket(&e, &t, &s).await,
        Err(PlaceError::Adapter(AdapterError::Unavailable(
            "not connected".into()
        )))
    );
    for id in [e.id, t.id, s.id] {
        assert_eq!(actor.state(id), Some(execution::IntentState::Rejected));
    }
}
