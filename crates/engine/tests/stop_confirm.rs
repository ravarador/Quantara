//! ORD-5 on a Paper account, against the stand-in IBKR of [`standin`]: IBKR must report a position's stop working
//! within 10 seconds of the entry's first fill. When it doesn't, the desk asks IBKR what it holds before it sends
//! anything else, and acts on the answer: a stop IBKR holds is left alone, one it doesn't have is placed again (or,
//! with the bid at or below it, the position exits), and with no readable answer the stop is cancelled and its
//! replacement waits for IBKR to say it ended. Never two live sells for the same shares. Nothing here can reach
//! IBKR.

mod standin;

use domain::Signal;
use engine::desk::{Note, StopCheck};
use ibapi::orders::OrderStatusKind as K;
use standin::dec;
use standin::desk::{World, d, enter};

/// The stop checks the desk noted, as (action, waited at least 10 s).
fn checks(w: &World) -> Vec<StopCheck> {
    w.notes
        .iter()
        .filter_map(|n| match n {
            Note::StopUnconfirmed {
                action, waited_ms, ..
            } => {
                assert!(*waited_ms >= 10_000, "{waited_ms}");
                Some(*action)
            }
            _ => None,
        })
        .collect()
}

/// IBKR's orders, by id.
fn ids(w: &World) -> Vec<i32> {
    w.ibkr.with(|b| b.orders.keys().copied().collect())
}

/// Enters at 100 with a stop at 99 and a target at 102, IBKR doing `setup` to its stops first, and fills it.
async fn entered(setup: impl FnOnce(&mut standin::Book)) -> (World, i32, f64) {
    let mut w = World::new(vec![(0, enter("99", Some("102")))]).await;
    w.ibkr.with(setup);
    w.minute("100").await;
    let entry = ids(&w)[0];
    let qty = w.at_ibkr(entry).3;
    w.fill(entry, qty, None).await;
    assert_eq!(w.held(), dec(qty));
    (w, entry, qty)
}

#[tokio::test]
async fn a_stop_ibkr_confirms_at_once_is_never_looked_at_again() {
    let (mut w, _, _) = entered(|_| {}).await;
    w.quote(d("99.99"), d("100.01"), 30).await;
    w.watch_stops().await;
    assert_eq!(checks(&w), []);
    assert_eq!(ids(&w).len(), 3);
    w.finish(0);
}

#[tokio::test]
async fn a_stop_ibkr_holds_but_never_reported_is_left_alone() {
    let (mut w, _, _) = entered(|b| b.quiet_stops = 1).await;
    // 9 seconds on, there is still time.
    w.quote(d("99.99"), d("100.01"), 9).await;
    w.watch_stops().await;
    assert_eq!(checks(&w), []);
    w.quote(d("99.99"), d("100.01"), 1).await;
    w.watch_stops().await;
    assert_eq!(checks(&w), [StopCheck::AlreadyProtected]);
    // Nothing more went to IBKR, and the stop isn't looked at again.
    assert_eq!(ids(&w).len(), 3);
    assert!(w.ibkr.with(|b| b.cancel_calls.is_empty()));
    w.quote(d("99.99"), d("100.01"), 30).await;
    w.watch_stops().await;
    assert_eq!(checks(&w).len(), 1);
    w.finish(0);
}

#[tokio::test]
async fn a_stop_ibkr_never_got_is_placed_again_once_and_the_new_one_is_watched_too() {
    let (mut w, _, qty) = entered(|b| b.lost_stops = 2).await;
    assert_eq!(ids(&w).len(), 2, "IBKR has the entry and the take-profit");
    w.quote(d("99.99"), d("100.01"), 10).await;
    w.watch_stops().await;
    assert_eq!(checks(&w), [StopCheck::NewStop]);
    // The new stop was lost too: 10 seconds from when it went, one more.
    assert_eq!(ids(&w).len(), 2);
    w.quote(d("99.99"), d("100.01"), 9).await;
    w.watch_stops().await;
    assert_eq!(checks(&w).len(), 1);
    w.quote(d("99.99"), d("100.01"), 1).await;
    w.watch_stops().await;
    assert_eq!(checks(&w), [StopCheck::NewStop, StopCheck::NewStop]);
    let all = ids(&w);
    assert_eq!(all.len(), 3);
    let stop = all[2];
    assert_eq!(
        w.at_ibkr(stop),
        ("STP".into(), None, Some(99.0), qty, K::PreSubmitted)
    );
    assert_eq!(w.desk.held()[&standin::desk::aapl()].stop, d("99"));
    // This one IBKR confirmed: nothing more.
    w.quote(d("99.99"), d("100.01"), 30).await;
    w.watch_stops().await;
    assert_eq!(checks(&w).len(), 2);
    w.finish(0);
}

#[tokio::test]
async fn with_the_bid_at_the_stop_a_lost_stop_becomes_an_exit_at_the_take_profit() {
    let (mut w, _, qty) = entered(|b| b.lost_stops = 1).await;
    let target = ids(&w)[1];
    w.quote(d("98.99"), d("99.01"), 10).await;
    w.watch_stops().await;
    assert_eq!(checks(&w), [StopCheck::Exit]);
    // No new stop: the take-profit is moved down to sell at the bid.
    assert_eq!(ids(&w).len(), 2);
    let (kind, limit, _, size, _) = w.at_ibkr(target);
    assert_eq!((kind.as_str(), size), ("LMT", qty));
    assert!(limit.unwrap() < 99.0, "{limit:?}");
    assert!(
        w.notes
            .iter()
            .any(|n| matches!(n, Note::ExitStarted { reason, .. } if *reason == execution::ledger::ExitReason::Stop)),
        "{:?}",
        w.notes
    );
    w.finish(0);
}

#[tokio::test]
async fn with_no_readable_answer_the_stop_is_cancelled_and_replaced_only_once_ibkr_says_it_ended() {
    let (mut w, _, qty) = entered(|b| {
        b.quiet_stops = 1;
        b.lists_fail = true;
    })
    .await;
    let stop = ids(&w)[2];
    w.quote(d("99.99"), d("100.01"), 10).await;
    w.watch_stops().await;
    assert_eq!(checks(&w), [StopCheck::CancelThenWait]);
    assert_eq!(w.ibkr.with(|b| b.cancel_calls.clone()), [stop]);
    // IBKR said the old one is cancelled, so one new stop went: never two working at once.
    let all = ids(&w);
    assert_eq!(all.len(), 4);
    assert_eq!(w.at_ibkr(stop).4, K::Cancelled);
    assert_eq!(
        w.at_ibkr(all[3]),
        ("STP".into(), None, Some(99.0), qty, K::PreSubmitted)
    );
    w.ibkr.with(|b| b.lists_fail = false);
    w.finish(0);
}

#[tokio::test]
async fn a_new_stop_that_could_sell_the_shares_twice_is_not_sent() {
    let (mut w, _, qty) = entered(|b| b.lost_stops = 1).await;
    // A sell of yours for the same stock is working at IBKR.
    w.ibkr.with(|b| b.by_hand(900, "AAPL", qty, 150.0));
    w.quote(d("99.99"), d("100.01"), 10).await;
    w.watch_stops().await;
    assert_eq!(checks(&w), [StopCheck::NewStopRefused]);
    assert_eq!(ids(&w).len(), 3, "the entry, the take-profit and yours");
    w.ibkr.with(|b| b.end(900));
    w.sync().await;
    w.finish(0);
}

#[tokio::test]
async fn a_stop_ibkr_cancelled_on_its_own_is_still_waited_for() {
    let (mut w, _, _) = entered(|b| b.quiet_stops = 1).await;
    let stop = ids(&w)[2];
    w.ibkr.with(|b| b.end(stop));
    w.sync().await;
    w.quote(d("99.99"), d("100.01"), 10).await;
    w.watch_stops().await;
    // IBKR doesn't have it working: one new stop.
    assert_eq!(checks(&w), [StopCheck::NewStop]);
    assert_eq!(ids(&w).len(), 4);
    w.finish(0);
}

#[tokio::test]
async fn a_stop_the_desk_cancelled_itself_is_not_waited_for() {
    // An exit whose take-profit won't move cancels both children and sells: the quiet stop goes with them.
    let mut w = World::new(vec![
        (0, enter("99", Some("102"))),
        (2, Signal::Exit { reason: "done" }),
    ])
    .await;
    w.ibkr.with(|b| b.quiet_stops = 1);
    w.minute("100").await;
    let [entry, _, stop] = w.bracket();
    let qty = w.at_ibkr(entry).3;
    w.fill(entry, qty, None).await;
    w.minute("100").await;
    w.ibkr
        .with(|b| b.place_fails = Some((b.place_calls + 1, false)));
    w.minute("100.50").await;
    w.quote(d("100.49"), d("100.51"), 1).await;
    assert_eq!(w.at_ibkr(stop).4, K::Cancelled);
    w.watch_stops().await;
    assert_eq!(checks(&w), []);
    w.finish(1);
}
