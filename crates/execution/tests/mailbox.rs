//! A running account actor (Doc 2): exits and halts overtake queued entries, a full entry inbox refuses rather than
//! waits, a fill reported twice is applied once, and a panic suspends only its own account.
use domain::{
    AccountId, EnvKind, IntentId, OrderIntent, OrderSpec, OrderType, Paper, Purpose,
    RiskDecisionId, Symbol, TimeInForce,
};
use execution::{
    AccountActor, BROKER_INBOX, ENTRY_INBOX, IntentState, MemOutbox, Outbox, OutboxError,
    PRIORITY_INBOX, PlaceError, Saved, Status,
};
use ports::{BrokerEvent, BrokerStatus, Execution};
use rust_decimal::Decimal;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use testkit::{Reply, ScriptedBroker};
use tokio::sync::mpsc;

/// A wait that fails the test instead of hanging it.
async fn within<T>(f: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), f)
        .await
        .expect("timed out after 10 s")
}

fn order<E: EnvKind>(account: AccountId<E>, n: u128, purpose: Purpose) -> OrderIntent<E> {
    let order_type = match purpose {
        Purpose::Stop => OrderType::Stop {
            stop: Decimal::new(18500, 2),
        },
        _ => OrderType::Limit {
            limit: Decimal::new(19025, 2),
        },
    };
    let tif = match purpose {
        Purpose::Entry => TimeInForce::Day,
        _ => TimeInForce::Gtc,
    };
    OrderIntent {
        id: IntentId::from_u128(n),
        account,
        bot: None,
        symbol: Symbol::new("AAPL").unwrap(),
        spec: OrderSpec::new(purpose, Decimal::from(10), order_type, tif).unwrap(),
        risk_decision: RiskDecisionId::from_u128(n + 1000),
    }
}

fn fill(exec_id: &str, intent: u128, qty: i64) -> BrokerEvent {
    BrokerEvent::Fill(Execution {
        exec_id: exec_id.to_string(),
        intent: IntentId::from_u128(intent),
        qty: Decimal::from(qty),
        price: Decimal::new(19020, 2),
    })
}

fn aapl() -> Symbol {
    Symbol::new("AAPL").unwrap()
}

#[tokio::test]
async fn a_halt_overtakes_entries_already_queued() {
    let acct = AccountId::<Paper>::from_u128(1);
    let broker = Arc::new(ScriptedBroker::<Paper>::new("DU0000001"));
    for _ in 0..6 {
        broker.reply(Reply::Ack);
    }
    let (_events, rx) = mpsc::channel(8);
    let handle = AccountActor::new(acct, Arc::clone(&broker))
        .spawn(rx)
        .unwrap();

    // Five entries wait in the inbox; the actor hasn't run yet on this one-thread runtime.
    let queued: Vec<_> = (1..=5)
        .map(|n| handle.queue_entry(order(acct, n, Purpose::Entry)).unwrap())
        .collect();
    assert_eq!(handle.halt().await, Ok(vec![]));
    for p in queued {
        assert_eq!(p.reply().await, Err(PlaceError::Halted));
    }
    assert!(broker.sent().is_empty(), "{:?}", broker.sent());
    assert_eq!(handle.view().status, Status::Halted);

    // Exits and stops still go while entries are halted.
    handle.send(order(acct, 6, Purpose::Exit)).await.unwrap();
    handle.send(order(acct, 7, Purpose::Stop)).await.unwrap();
    assert_eq!(
        handle.send(order(acct, 8, Purpose::Entry)).await,
        Err(PlaceError::Halted)
    );
    handle.resume().await.unwrap();
    assert_eq!(handle.view().status, Status::Running);
    handle.send(order(acct, 9, Purpose::Entry)).await.unwrap();
    let ids: Vec<u128> = broker.sent().iter().map(|i| i.id.as_u128()).collect();
    assert_eq!(ids, vec![6, 7, 9]);
}

#[tokio::test]
async fn an_exit_overtakes_entries_already_queued() {
    let acct = AccountId::<Paper>::from_u128(1);
    let broker = Arc::new(ScriptedBroker::<Paper>::new("DU0000001"));
    for _ in 0..4 {
        broker.reply(Reply::Ack);
    }
    let (_events, rx) = mpsc::channel(8);
    let handle = AccountActor::new(acct, Arc::clone(&broker))
        .spawn(rx)
        .unwrap();
    let queued: Vec<_> = (1..=3)
        .map(|n| handle.queue_entry(order(acct, n, Purpose::Entry)).unwrap())
        .collect();
    handle.send(order(acct, 4, Purpose::Flatten)).await.unwrap();
    for p in queued {
        p.reply().await.unwrap();
    }
    let ids: Vec<u128> = broker.sent().iter().map(|i| i.id.as_u128()).collect();
    assert_eq!(ids, vec![4, 1, 2, 3]);
}

#[tokio::test]
async fn a_halt_cancels_the_entries_still_working_and_leaves_exits_alone() {
    let acct = AccountId::<Paper>::from_u128(1);
    let broker = Arc::new(ScriptedBroker::<Paper>::new("DU0000001"));
    for _ in 0..4 {
        broker.reply(Reply::Ack);
    }
    let (events, rx) = mpsc::channel(8);
    let outbox = MemOutbox::new();
    let handle = AccountActor::new(acct, Arc::clone(&broker))
        .with_outbox(outbox.clone())
        .spawn(rx)
        .unwrap();
    for n in [3, 1, 2] {
        handle.send(order(acct, n, Purpose::Entry)).await.unwrap();
    }
    handle.send(order(acct, 4, Purpose::Stop)).await.unwrap();
    // Entry 2 has filled: nothing is left to cancel.
    events.send(fill("E-1", 2, 10)).await.unwrap();
    let v = handle.settle().await.unwrap();
    assert_eq!(v.positions[&aapl()], Decimal::from(10));
    assert_eq!(
        outbox.state(IntentId::from_u128(2)),
        Some(IntentState::Filled)
    );
    // A late cancel confirmation for it doesn't undo the fill.
    events
        .send(BrokerEvent::Status {
            intent: IntentId::from_u128(2),
            status: BrokerStatus::Cancelled,
        })
        .await
        .unwrap();
    handle.settle().await.unwrap();
    assert_eq!(
        outbox.state(IntentId::from_u128(2)),
        Some(IntentState::Filled)
    );

    let asked = handle.halt().await.unwrap();
    assert_eq!(asked, vec![IntentId::from_u128(1), IntentId::from_u128(3)]);
    assert_eq!(broker.cancels(), asked);

    // The broker confirms; the outbox follows.
    for n in [1, 3] {
        events
            .send(BrokerEvent::Status {
                intent: IntentId::from_u128(n),
                status: BrokerStatus::Cancelled,
            })
            .await
            .unwrap();
    }
    assert_eq!(handle.settle().await.unwrap().status, Status::Halted);
    for n in [1, 3] {
        assert_eq!(
            outbox.state(IntentId::from_u128(n)),
            Some(IntentState::Cancelled)
        );
    }
    assert_eq!(
        outbox.state(IntentId::from_u128(4)),
        Some(IntentState::Sent)
    );
}

#[tokio::test]
async fn a_full_entry_inbox_refuses_entries_but_not_exits() {
    let acct = AccountId::<Paper>::from_u128(1);
    let broker = Arc::new(ScriptedBroker::<Paper>::new("DU0000001"));
    for _ in 0..=ENTRY_INBOX {
        broker.reply(Reply::Ack);
    }
    let (_events, rx) = mpsc::channel(8);
    let handle = AccountActor::new(acct, Arc::clone(&broker))
        .spawn(rx)
        .unwrap();
    let mut queued = Vec::new();
    for n in 0..ENTRY_INBOX as u128 {
        queued.push(handle.queue_entry(order(acct, n, Purpose::Entry)).unwrap());
    }
    assert_eq!(
        handle
            .queue_entry(order(acct, 9999, Purpose::Entry))
            .unwrap_err(),
        PlaceError::Busy
    );
    // The exit doesn't wait behind the full entry inbox: it goes first.
    handle
        .send(order(acct, 10_000, Purpose::Exit))
        .await
        .unwrap();
    assert_eq!(broker.sent()[0].id, IntentId::from_u128(10_000));
    for p in queued {
        p.reply().await.unwrap();
    }
    assert_eq!(broker.sent().len(), ENTRY_INBOX + 1);
}

#[tokio::test]
async fn a_fill_reported_twice_is_applied_once() {
    let acct = AccountId::<Paper>::from_u128(1);
    let broker = Arc::new(ScriptedBroker::<Paper>::new("DU0000001"));
    broker.reply(Reply::Ack).reply(Reply::Ack);
    let (events, rx) = mpsc::channel(8);
    let outbox = MemOutbox::new();
    let handle = AccountActor::new(acct, Arc::clone(&broker))
        .with_outbox(outbox.clone())
        .spawn(rx)
        .unwrap();
    handle.send(order(acct, 1, Purpose::Entry)).await.unwrap();
    for e in ["E-1", "E-1"] {
        events.send(fill(e, 1, 5)).await.unwrap();
    }
    let v = handle.settle().await.unwrap();
    assert_eq!(v.positions[&aapl()], Decimal::from(5));
    // Half filled is still working.
    assert_eq!(
        outbox.state(IntentId::from_u128(1)),
        Some(IntentState::Sent)
    );
    for e in ["E-2", "E-1"] {
        events.send(fill(e, 1, 5)).await.unwrap();
    }
    let v = handle.settle().await.unwrap();
    assert_eq!(v.positions[&aapl()], Decimal::from(10));
    assert_eq!(handle.view(), v);
    // The exit sells; a repeat of its fill changes nothing either.
    handle.send(order(acct, 2, Purpose::Exit)).await.unwrap();
    for e in ["E-3", "E-3"] {
        events.send(fill(e, 2, 10)).await.unwrap();
    }
    assert_eq!(
        handle.settle().await.unwrap().positions[&aapl()],
        Decimal::ZERO
    );
    let ids: Vec<String> = outbox.executions().into_iter().map(|e| e.exec_id).collect();
    assert_eq!(ids, vec!["E-1", "E-2", "E-3"]);
    assert_eq!(
        outbox.state(IntentId::from_u128(1)),
        Some(IntentState::Filled)
    );
    assert_eq!(
        outbox.state(IntentId::from_u128(2)),
        Some(IntentState::Filled)
    );
}

#[tokio::test]
async fn a_panic_suspends_only_its_own_account() {
    // Account A's broker has no reply scripted, so its first order panics inside A's actor.
    let a = AccountId::<Paper>::from_u128(1);
    let broker_a = Arc::new(ScriptedBroker::<Paper>::new("DU0000001"));
    let (_events_a, rx_a) = mpsc::channel(8);
    let mut handle_a = AccountActor::new(a, Arc::clone(&broker_a))
        .spawn(rx_a)
        .unwrap();

    let b = AccountId::<Paper>::from_u128(2);
    let broker_b = Arc::new(ScriptedBroker::<Paper>::new("DU0000002"));
    broker_b.reply(Reply::Ack).reply(Reply::Ack);
    let (_events_b, rx_b) = mpsc::channel(8);
    let handle_b = AccountActor::new(b, Arc::clone(&broker_b))
        .spawn(rx_b)
        .unwrap();

    assert_eq!(
        handle_a.send(order(a, 1, Purpose::Entry)).await,
        Err(PlaceError::Suspended)
    );
    let v = within(handle_a.wait_for(|v| matches!(v.status, Status::Suspended(_)))).await;
    let Status::Suspended(why) = v.status.clone() else {
        panic!("not suspended: {:?}", v.status)
    };
    assert!(why.contains("no reply scripted"), "{why}");
    // Nothing more goes to A, by either inbox.
    assert_eq!(
        handle_a.send(order(a, 2, Purpose::Exit)).await,
        Err(PlaceError::Suspended)
    );
    assert_eq!(
        handle_a
            .queue_entry(order(a, 3, Purpose::Entry))
            .unwrap_err(),
        PlaceError::Suspended
    );
    assert_eq!(handle_a.halt().await, Err(PlaceError::Suspended));
    assert_eq!(broker_a.sent().len(), 1);

    // B carries on.
    handle_b.send(order(b, 4, Purpose::Entry)).await.unwrap();
    handle_b.send(order(b, 5, Purpose::Exit)).await.unwrap();
    assert_eq!(handle_b.view().status, Status::Running);
    assert_eq!(broker_b.sent().len(), 2);
}

#[tokio::test]
async fn an_actor_stops_when_its_handles_and_events_are_gone() {
    let acct = AccountId::<Paper>::from_u128(1);
    let (events, rx) = mpsc::channel(8);
    let handle = AccountActor::new(acct, ScriptedBroker::<Paper>::new("DU0000001"))
        .spawn(rx)
        .unwrap();
    let mut view = handle.watch();
    drop(events);
    // A handle keeps it running after the adapter's events end: the first settle may come before the actor sees
    // them end, the later ones come after.
    for _ in 0..3 {
        assert_eq!(handle.settle().await.unwrap().status, Status::Running);
    }
    drop(handle);
    let v = within(view.wait_for(|v| v.status == Status::Stopped))
        .await
        .unwrap();
    assert_eq!(v.status, Status::Stopped);
}

#[cfg(not(feature = "fault-injection"))]
#[tokio::test]
async fn the_normal_build_starts_live_accounts() {
    assert!(!execution::fault::fault_injection_build());
    let acct = AccountId::<domain::Live>::from_u128(3);
    let broker = ScriptedBroker::<domain::Live>::new("U0000003");
    broker.reply(Reply::Ack);
    let (_events, rx) = mpsc::channel(8);
    let handle = AccountActor::new(acct, broker).spawn(rx).unwrap();
    handle.send(order(acct, 1, Purpose::Entry)).await.unwrap();
    assert_eq!(handle.account(), acct);
}

#[tokio::test]
async fn settle_applies_every_event_already_waiting_before_it_answers() {
    let acct = AccountId::<Paper>::from_u128(1);
    let broker = Arc::new(ScriptedBroker::<Paper>::new("DU0000001"));
    broker.reply(Reply::Ack);
    let (events, rx) = mpsc::channel(64);
    let handle = AccountActor::new(acct, Arc::clone(&broker))
        .spawn(rx)
        .unwrap();
    handle.send(order(acct, 1, Purpose::Entry)).await.unwrap();
    for n in 0..10 {
        events.send(fill(&format!("E-{n}"), 1, 1)).await.unwrap();
    }
    // The settle overtakes the fills in the inbox, as every priority message does, and applies them first.
    let v = handle.settle().await.unwrap();
    assert_eq!(v.positions[&aapl()], Decimal::from(10));
    assert_eq!(v.status, Status::Running);
}

#[test]
fn the_inboxes_are_the_sizes_doc_2_gives() {
    assert_eq!(
        (ENTRY_INBOX, PRIORITY_INBOX, BROKER_INBOX),
        (256, 256, 4096)
    );
}

#[tokio::test]
async fn a_fill_for_an_order_this_account_never_saved_is_counted_not_applied() {
    let acct = AccountId::<Paper>::from_u128(1);
    let mut actor = AccountActor::new(acct, ScriptedBroker::<Paper>::new("DU0000001"));
    actor.on_event(fill("E-9", 99, 10)).await;
    actor.on_event(fill("E-9", 99, 10)).await;
    assert_eq!(actor.unknown_fills(), 1);
    assert!(actor.positions().is_empty());
}

/// An outbox that saves and then can't commit anything more, like SQL Server going away mid-order.
#[derive(Clone)]
struct Failing(MemOutbox<Paper>);

impl Outbox<Paper> for Failing {
    async fn save(&mut self, intent: &OrderIntent<Paper>) -> Result<(), OutboxError> {
        if intent.id == IntentId::from_u128(13) {
            return Err(OutboxError("the database is gone".into()));
        }
        self.0.save(intent).await
    }

    async fn set_state(&mut self, _: IntentId, _: IntentState) -> Result<(), OutboxError> {
        Err(OutboxError("the database is gone".into()))
    }

    async fn record_execution(&mut self, _: &Execution) -> Result<bool, OutboxError> {
        Err(OutboxError("the database is gone".into()))
    }

    async fn load(&mut self) -> Result<Saved<Paper>, OutboxError> {
        self.0.load().await
    }
}

#[tokio::test]
async fn an_outbox_that_cant_commit_halts_entries_and_holds_back_fills() {
    let acct = AccountId::<Paper>::from_u128(1);
    let broker = ScriptedBroker::<Paper>::new("DU0000001");
    broker.reply(Reply::Ack).reply(Reply::Ack);
    let mut actor = AccountActor::new(acct, broker).with_outbox(Failing(MemOutbox::new()));
    // Saved, then sent: the order is at the broker, so the answer is still yes; but entries halt.
    actor.place(&order(acct, 1, Purpose::Entry)).await.unwrap();
    assert!(actor.halted());
    assert_eq!(
        actor.place(&order(acct, 2, Purpose::Entry)).await,
        Err(PlaceError::Halted)
    );
    // A fill that can't be committed isn't applied; the broker reports it again at the next restart.
    actor.on_event(fill("E-1", 1, 10)).await;
    assert!(actor.positions().is_empty());
    // A save that fails sends nothing.
    actor.resume();
    let err = actor
        .place(&order(acct, 13, Purpose::Exit))
        .await
        .unwrap_err();
    assert_eq!(
        err,
        PlaceError::Outbox(OutboxError("the database is gone".into()))
    );
    assert!(err.to_string().contains("nothing was sent"), "{err}");
    assert_eq!(actor.adapter().sent().len(), 1);
}
