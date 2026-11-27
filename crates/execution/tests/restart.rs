//! A restart against the scripted broker (Stage 5, B26): the actor stops dead at each of the three crash points,
//! its outbox and the broker survive it, as SQL Server and IBKR would, and a new actor recovers from them without
//! sending an entry twice or applying a fill twice. `crash.rs` does the same with a real `abort()` in a child process.
use domain::{
    AccountId, IntentId, OrderIntent, OrderSpec, OrderType, Paper, Purpose, RiskDecisionId, Symbol,
    TimeInForce,
};
use execution::fault::{FaultPoint, Faults};
use execution::{AccountActor, IntentState, MemOutbox, PlaceError, Recovery, Status};
use ports::{BrokerEvent, Execution};
use rust_decimal::Decimal;
use std::sync::Arc;
use std::time::Duration;
use testkit::{Reply, ScriptedBroker};
use tokio::sync::mpsc;

const ACCOUNT: AccountId<Paper> = AccountId::from_u128(1);

fn entry(n: u128) -> OrderIntent<Paper> {
    OrderIntent {
        id: IntentId::from_u128(n),
        account: ACCOUNT,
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

fn exec() -> Execution {
    Execution {
        exec_id: "0001f4e8.6512a3b1.01.01".into(),
        intent: IntentId::from_u128(1),
        qty: Decimal::from(10),
        price: Decimal::new(19020, 2),
    }
}

/// Stops the actor dead at one point. In a spawned actor a panic ends its task there, losing everything it held
/// in memory.
struct DieAt(FaultPoint);

impl Faults for DieAt {
    fn at(&self, point: FaultPoint) {
        if point == self.0 {
            panic!("died at {}", point.name());
        }
    }
}

struct World {
    broker: Arc<ScriptedBroker<Paper>>,
    outbox: MemOutbox<Paper>,
}

/// Runs entry 1 through a spawned actor that dies at `point`, and returns what outlived it.
async fn die_at(point: FaultPoint) -> World {
    let broker = Arc::new(ScriptedBroker::<Paper>::new("DU0000001"));
    broker.reply(Reply::Ack);
    let outbox = MemOutbox::new();
    let (events, rx) = mpsc::channel(8);
    let mut handle = AccountActor::new(ACCOUNT, Arc::clone(&broker))
        .with_outbox(outbox.clone())
        .with_faults(DieAt(point))
        .spawn(rx)
        .unwrap();
    let placed = handle.send(entry(1)).await;
    if placed.is_ok() {
        // The broker fills it and reports the fill.
        broker.executed(exec());
        events.send(BrokerEvent::Fill(exec())).await.unwrap();
    }
    let v = tokio::time::timeout(
        Duration::from_secs(10),
        handle.wait_for(|v| matches!(v.status, Status::Suspended(_))),
    )
    .await
    .expect("the actor didn't die");
    assert_eq!(
        v.status,
        Status::Suspended(format!("died at {}", point.name()))
    );
    World { broker, outbox }
}

impl World {
    fn restart(&self) -> AccountActor<Paper, Arc<ScriptedBroker<Paper>>> {
        AccountActor::new(ACCOUNT, Arc::clone(&self.broker)).with_outbox(self.outbox.clone())
    }

    /// Sending entry 1 again is refused by the outbox before the broker sees it.
    async fn cant_resend(&self, actor: &mut AccountActor<Paper, Arc<ScriptedBroker<Paper>>>) {
        let before = self.broker.sent().len();
        assert!(matches!(
            actor.place(&entry(1)).await,
            Err(PlaceError::Outbox(_))
        ));
        assert_eq!(self.broker.sent().len(), before);
    }
}

fn aapl() -> Symbol {
    Symbol::new("AAPL").unwrap()
}

#[tokio::test]
async fn dying_after_the_outbox_commit_never_sends_the_entry() {
    let w = die_at(FaultPoint::AfterOutboxCommit).await;
    assert!(w.broker.sent().is_empty());
    let mut actor = w.restart();
    assert_eq!(
        actor.recover().await.unwrap(),
        Recovery {
            never_sent: vec![IntentId::from_u128(1)],
            ..Recovery::default()
        }
    );
    assert_eq!(
        w.outbox.state(IntentId::from_u128(1)),
        Some(IntentState::NeverSent)
    );
    w.cant_resend(&mut actor).await;
    assert!(w.broker.sent().is_empty());
}

#[tokio::test]
async fn dying_after_the_hand_off_adopts_the_order() {
    let w = die_at(FaultPoint::AfterHandOff).await;
    assert_eq!(w.broker.sent().len(), 1);
    assert_eq!(
        w.outbox.state(IntentId::from_u128(1)),
        Some(IntentState::Saved)
    );
    let mut actor = w.restart();
    assert_eq!(
        actor.recover().await.unwrap(),
        Recovery {
            adopted: vec![IntentId::from_u128(1)],
            ..Recovery::default()
        }
    );
    assert_eq!(
        w.outbox.state(IntentId::from_u128(1)),
        Some(IntentState::Sent)
    );
    w.cant_resend(&mut actor).await;
    // The fill arrives after the restart and is applied once.
    actor.on_event(BrokerEvent::Fill(exec())).await;
    actor.on_event(BrokerEvent::Fill(exec())).await;
    assert_eq!(actor.positions()[&aapl()], Decimal::from(10));
    assert_eq!(w.outbox.executions(), vec![exec()]);
}

#[tokio::test]
async fn dying_after_the_first_fill_applies_it_once() {
    let w = die_at(FaultPoint::AfterFirstFill).await;
    assert_eq!(w.broker.sent().len(), 1);
    assert_eq!(w.outbox.executions(), vec![exec()]);
    let mut actor = w.restart();
    assert_eq!(
        actor.recover().await.unwrap(),
        Recovery {
            fills_already_applied: 1,
            ..Recovery::default()
        }
    );
    assert_eq!(actor.positions()[&aapl()], Decimal::from(10));
    assert_eq!(
        w.outbox.state(IntentId::from_u128(1)),
        Some(IntentState::Filled)
    );
    w.cant_resend(&mut actor).await;
    actor.on_event(BrokerEvent::Fill(exec())).await;
    assert_eq!(actor.positions()[&aapl()], Decimal::from(10));
    assert_eq!(w.outbox.executions(), vec![exec()]);
}

#[tokio::test]
async fn a_fill_made_while_the_process_was_down_is_applied_at_the_restart() {
    // The actor died after the hand-off; the broker filled the order before the restart.
    let w = die_at(FaultPoint::AfterHandOff).await;
    w.broker.executed(exec());
    let mut actor = w.restart();
    assert_eq!(
        actor.recover().await.unwrap(),
        Recovery {
            adopted: vec![IntentId::from_u128(1)],
            fills_applied: 1,
            ..Recovery::default()
        }
    );
    assert_eq!(actor.positions()[&aapl()], Decimal::from(10));
    assert_eq!(
        w.outbox.state(IntentId::from_u128(1)),
        Some(IntentState::Filled)
    );
    // The broker reports it again as an event: nothing changes.
    actor.on_event(BrokerEvent::Fill(exec())).await;
    assert_eq!(actor.positions()[&aapl()], Decimal::from(10));
}

#[tokio::test]
async fn an_order_cancelled_while_the_process_was_down_is_adopted_as_cancelled() {
    let w = die_at(FaultPoint::AfterHandOff).await;
    use ports::ExecutionAdapter;
    w.broker.cancel(IntentId::from_u128(1)).await.unwrap();
    let mut actor = w.restart();
    assert_eq!(
        actor.recover().await.unwrap().adopted,
        vec![IntentId::from_u128(1)]
    );
    assert_eq!(
        w.outbox.state(IntentId::from_u128(1)),
        Some(IntentState::Cancelled)
    );
    // A sent order the broker has since cancelled is marked cancelled too.
    let broker = Arc::clone(&w.broker);
    broker.reply(Reply::Ack);
    actor.place(&entry(2)).await.unwrap();
    broker.cancel(IntentId::from_u128(2)).await.unwrap();
    let mut again = w.restart();
    again.recover().await.unwrap();
    assert_eq!(
        w.outbox.state(IntentId::from_u128(2)),
        Some(IntentState::Cancelled)
    );
}
