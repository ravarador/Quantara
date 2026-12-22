//! The desk on a Paper account, through the IBKR adapter, against the stand-in IBKR of [`standin`] (Doc 5, 5.5;
//! Doc 8, 8.6 and 8.7). The desk is the one Virtual uses; what a broker changes is tested here: the entry goes as
//! a bracket, a stop is raised and a child made smaller in place, an exit moves the take-profit down to the bid,
//! IBKR cancels the other child itself, and each fill's commission is booked when IBKR reports it.
//!
//! Every test ends with [`World::finish`]: the stand-in saw nothing IBKR wouldn't accept, the ledger recomputes
//! from its rows, and the ledger, the account actor and the stand-in hold the same shares. Nothing here can reach
//! IBKR.

mod standin;

use chrono::TimeDelta;
use domain::Paper;
use domain::{IntentId, Purpose, Signal};
use engine::desk::{Block, Booked, Note, OrderEventKind};
use engine::reconciler::{Action, Outcome, Why};
use engine::venue::Journal;
use execution::ledger::ExitReason;
use ibapi::orders::OrderStatusKind as K;
use rust_decimal::Decimal;
use standin::desk::{World, aapl, at, d, enter};
use standin::{Ibkr, dec};
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

#[tokio::test]
async fn the_entry_goes_to_ibkr_as_a_bracket_and_its_commission_is_booked_when_it_comes() {
    let mut w = World::new(vec![(0, enter("99", Some("102")))]).await;
    w.minute("100").await;
    let [entry, target, stop] = w.bracket();
    assert_eq!(w.ibkr.with(|b| b.orders.len()), 3);
    let qty = w.at_ibkr(entry).3;
    assert!(qty >= 10.0, "sized by the limits: {qty}");
    // The entry pays at most the ask plus 5 basis points: 100.01 + 0.05.
    assert_eq!(
        w.at_ibkr(entry),
        ("LMT".into(), Some(100.06), None, qty, K::Submitted)
    );
    assert_eq!(
        w.at_ibkr(target),
        ("LMT".into(), Some(102.0), None, qty, K::Submitted)
    );
    assert_eq!(
        w.at_ibkr(stop),
        ("STP".into(), None, Some(99.0), qty, K::PreSubmitted)
    );
    // The stop was sent last, and it is the one that transmits the bracket.
    let arrived: Vec<i32> = w.ibkr.with(|b| b.arrived.iter().map(|a| a.0).collect());
    assert_eq!(arrived, [entry, target, stop]);
    // Each order's history: the desk asked, then IBKR said it has it.
    for id in [entry, target, stop] {
        assert_eq!(
            w.events(w.intent(id)),
            [
                OrderEventKind::SubmitRequested,
                OrderEventKind::Acknowledged
            ]
        );
    }
    assert!(
        matches!(&w.notes[..], [Note::Entered { qty: q, limit, .. }] if *q == dec(qty) && *limit == d("100.06")),
        "{:?}",
        w.notes
    );
    let reserved = w.desk.ledger().reserved_usd();
    assert!(reserved >= dec(qty) * d("100.06"), "{reserved}");

    w.fill(entry, qty, None).await;
    assert_eq!(w.held(), dec(qty));
    assert!(w.desk.ledger().reserved_usd().is_zero());
    assert_eq!(
        w.events(w.intent(entry)),
        [
            OrderEventKind::SubmitRequested,
            OrderEventKind::Acknowledged,
            OrderEventKind::Filled
        ]
    );
    assert!(
        w.notes.iter().any(
            |n| matches!(n, Note::Protected { qty: q, stop, target: Some(t), .. } if *q == dec(qty) && *stop == d("99") && *t == d("102"))
        ),
        "{:?}",
        w.notes
    );
    // Nothing more was sent: IBKR holds the two children since the bracket went.
    assert_eq!(w.ibkr.with(|b| b.arrived.len()), 3);
    let held = &w.desk.held()[&aapl()];
    assert_eq!(
        (held.stop, held.target, held.ai_decision),
        (d("99"), Some(d("102")), Some(7))
    );
    // IBKR's dollar of commission came after the fill and is in the cost of the shares.
    let p = w.desk.ledger().position(&aapl()).unwrap();
    assert_eq!(p.avg_cost * p.qty, dec(qty) * d("100.06") + Decimal::ONE);
    assert_eq!(w.desk.ledger().trades()[0].fees_usd, Decimal::ONE);
    w.finish(0);
}

#[tokio::test]
async fn an_entry_that_fills_in_part_has_its_children_made_smaller_in_place() {
    let mut w = World::new(vec![(0, enter("99", Some("102")))]).await;
    w.minute("100").await;
    let [entry, target, stop] = w.bracket();
    let qty = w.at_ibkr(entry).3;
    w.fill(entry, 40.0, None).await;
    assert_eq!(w.held(), d("40"));
    // While the entry works, the children stay as they went.
    assert_eq!((w.at_ibkr(target).3, w.at_ibkr(stop).3), (qty, qty));
    // 60 seconds on, the rest of the entry is cancelled, and the children are made 40 shares.
    w.quote(d("99.99"), d("100.01"), 61).await;
    assert_eq!(w.at_ibkr(entry).4, K::Cancelled);
    assert_eq!((w.at_ibkr(target).3, w.at_ibkr(stop).3), (40.0, 40.0));
    assert_eq!(
        (w.at_ibkr(target).4, w.at_ibkr(stop).4),
        (K::Submitted, K::PreSubmitted)
    );
    assert_eq!(
        w.ibkr.with(|b| b.orders.len()),
        3,
        "no order was placed again"
    );
    assert_eq!(w.ibkr.with(|b| b.cancel_calls.clone()), [entry]);
    assert!(w.desk.ledger().reserved_usd().is_zero());
    assert!(
        w.notes
            .iter()
            .any(|n| matches!(n, Note::Protected { qty, .. } if *qty == d("40"))),
        "{:?}",
        w.notes
    );
    // The stop then sells the 40 and IBKR cancels the take-profit.
    w.fill(stop, 40.0, None).await;
    assert_eq!(w.held(), Decimal::ZERO);
    assert_eq!(w.at_ibkr(target).4, K::Cancelled);
    w.finish(0);
}

#[tokio::test]
async fn an_entry_that_never_fills_takes_its_children_with_it() {
    let mut w = World::new(vec![(0, enter("99", Some("102")))]).await;
    w.minute("100").await;
    let [entry, target, stop] = w.bracket();
    w.quote(d("99.99"), d("100.01"), 61).await;
    for id in [entry, target, stop] {
        assert_eq!(w.at_ibkr(id).4, K::Cancelled);
    }
    // The desk asked for the entry's cancel only: IBKR cancels a bracket's children with their parent.
    assert_eq!(w.ibkr.with(|b| b.cancel_calls.clone()), [entry]);
    assert_eq!(
        w.events(w.intent(stop)),
        [
            OrderEventKind::SubmitRequested,
            OrderEventKind::Acknowledged,
            OrderEventKind::Cancelled
        ]
    );
    assert!(w.desk.ledger().reserved_usd().is_zero());
    assert!(w.desk.held().is_empty());
    w.finish(0);
}

#[tokio::test]
async fn a_child_that_fills_leaves_the_other_for_ibkr_to_cancel() {
    for by_stop in [false, true] {
        let (mut w, qty) = World::entered(Some("102"), vec![]).await;
        let [entry, target, stop] = w.bracket();
        let (filled, other) = if by_stop {
            (stop, target)
        } else {
            (target, stop)
        };
        w.fill(filled, w.at_ibkr(filled).3, None).await;
        assert_eq!(w.held(), Decimal::ZERO);
        assert_eq!(w.at_ibkr(other).4, K::Cancelled);
        assert!(
            w.ibkr.with(|b| b.cancel_calls.is_empty()),
            "the desk asked for no cancel"
        );
        let reason = if by_stop {
            ExitReason::Stop
        } else {
            ExitReason::Target
        };
        assert!(
            w.notes
                .iter()
                .any(|n| matches!(n, Note::Closed { reason: r, .. } if *r == reason)),
            "{:?}",
            w.notes
        );
        assert!(w.desk.held().is_empty());
        let trade = &w.desk.ledger().trades()[0];
        let closed = trade.closed.as_ref().expect("the trade closed");
        // Bought at 100.06, sold at the child's price, less a dollar each way.
        let sold = if by_stop { d("99") } else { d("102") };
        assert_eq!(closed.net_usd, qty * (sold - d("100.06")) - Decimal::TWO);
        // Ten seconds on there is nothing left over to cancel.
        w.quote(d("99.99"), d("100.01"), 11).await;
        assert!(w.ibkr.with(|b| b.cancel_calls.is_empty()));
        let _ = entry;
        w.finish(0);
    }
}

#[tokio::test]
async fn a_child_ibkr_fails_to_cancel_is_cancelled_by_the_desk_ten_seconds_on() {
    let (mut w, _) = World::entered(Some("102"), vec![]).await;
    let [_, target, stop] = w.bracket();
    w.ibkr.with(|b| b.keeps_siblings = true);
    w.fill(target, w.at_ibkr(target).3, None).await;
    assert_eq!(w.held(), Decimal::ZERO);
    assert_eq!(w.at_ibkr(stop).4, K::PreSubmitted, "IBKR left it working");
    w.quote(d("101.99"), d("102.01"), 9).await;
    assert!(w.ibkr.with(|b| b.cancel_calls.is_empty()), "not yet");
    w.quote(d("101.99"), d("102.01"), 1).await;
    assert_eq!(w.ibkr.with(|b| b.cancel_calls.clone()), [stop]);
    assert_eq!(w.at_ibkr(stop).4, K::Cancelled);
    // Once, not on every quote after.
    w.quote(d("101.99"), d("102.01"), 20).await;
    assert_eq!(w.ibkr.with(|b| b.cancel_calls.len()), 1);
    w.finish(0);
}

#[tokio::test]
async fn a_stop_is_raised_in_place_and_never_lowered() {
    let up = Signal::MoveStop {
        stop: d("99.507"),
        reason: "trail",
    };
    let down = Signal::MoveStop {
        stop: d("99.20"),
        reason: "trail",
    };
    let (mut w, qty) = World::entered(Some("102"), vec![(2, up), (3, down)]).await;
    let [_, _, stop] = w.bracket();
    w.minute("100").await;
    w.minute("100.50").await;
    // The same order at IBKR, at the new price rounded down to the cent, for the same shares.
    assert_eq!(
        w.at_ibkr(stop),
        (
            "STP".into(),
            None,
            Some(99.5),
            w.at_ibkr(stop).3,
            K::PreSubmitted
        )
    );
    assert_eq!(dec(w.at_ibkr(stop).3), qty);
    assert_eq!(w.ibkr.with(|b| b.orders.len()), 3, "no new order");
    assert!(
        w.ibkr.with(|b| b.cancel_calls.is_empty()),
        "never cancelled"
    );
    assert!(
        w.notes.iter().any(
            |n| matches!(n, Note::StopMoved { from, to, .. } if *from == d("99") && *to == d("99.50"))
        ),
        "{:?}",
        w.notes
    );
    assert_eq!(w.desk.held()[&aapl()].stop, d("99.50"));
    let changes = w.ibkr.with(|b| b.arrived.len());
    w.minute("100.50").await;
    assert_eq!(w.at_ibkr(stop).2, Some(99.5), "a lower stop is not sent");
    assert_eq!(w.ibkr.with(|b| b.arrived.len()), changes);
    // The desk itself knows where the stop stands and refuses; it doesn't leave that to IBKR.
    assert!(
        w.notes.iter().any(
            |n| matches!(n, Note::Ignored { why, .. } if why.starts_with("a stop moved down or not at all, 99.50 to 99.20"))
        ),
        "{:?}",
        w.notes
    );
    assert_eq!(w.desk.held()[&aapl()].stop, d("99.50"));
    w.finish(0);
}

#[tokio::test]
async fn an_exit_moves_the_take_profit_down_to_the_bid_and_the_stop_keeps_working() {
    let (mut w, qty) =
        World::entered(Some("102"), vec![(2, Signal::Exit { reason: "done" })]).await;
    let [_, target, stop] = w.bracket();
    w.minute("100").await;
    // The exit starts on the quote after the bar: bid 100.49, less 5 basis points and down to the cent, is 100.43.
    w.minute("100.50").await;
    assert_eq!(w.at_ibkr(target).1, Some(100.43));
    assert_eq!(
        w.at_ibkr(stop).4,
        K::PreSubmitted,
        "the stop still protects"
    );
    assert_eq!(w.ibkr.with(|b| b.orders.len()), 3, "no order of its own");
    assert!(w.ibkr.with(|b| b.cancel_calls.is_empty()));
    // Not before 15 seconds, then at the new bid; the fourth try is 1% under the bid.
    w.quote(d("100.30"), d("100.32"), 14).await;
    assert_eq!(w.at_ibkr(target).1, Some(100.43));
    w.quote(d("100.30"), d("100.32"), 1).await;
    assert_eq!(w.at_ibkr(target).1, Some(100.24));
    w.quote(d("100.20"), d("100.22"), 15).await;
    assert_eq!(w.at_ibkr(target).1, Some(100.14));
    w.quote(d("100.00"), d("100.02"), 15).await;
    assert_eq!(w.at_ibkr(target).1, Some(99.0));
    assert_eq!(w.at_ibkr(target).3, w.at_ibkr(stop).3);
    // It sells at 100: the position closes for the exit's reason, and IBKR cancels the stop.
    w.fill(target, w.at_ibkr(target).3, Some(100.0)).await;
    assert_eq!(w.held(), Decimal::ZERO);
    assert_eq!(w.at_ibkr(stop).4, K::Cancelled);
    assert!(w.ibkr.with(|b| b.cancel_calls.is_empty()));
    assert!(
        w.notes.iter().any(|n| matches!(
            n,
            Note::Closed {
                reason: ExitReason::Signal,
                ..
            }
        )),
        "{:?}",
        w.notes
    );
    let trade = &w.desk.ledger().trades()[0];
    let closed = trade.closed.as_ref().unwrap();
    assert_eq!(closed.reason, ExitReason::Signal);
    assert_eq!(
        closed.net_usd,
        qty * (d("100") - d("100.06")) - Decimal::TWO
    );
    assert!(!w.desk.exiting(&aapl()), "the exit is over");
    // Nothing more happens on later quotes.
    let arrived = w.ibkr.with(|b| b.arrived.len());
    w.quote(d("100.00"), d("100.02"), 30).await;
    assert_eq!(w.ibkr.with(|b| b.arrived.len()), arrived);
    w.finish(0);
}

#[tokio::test]
async fn an_exit_whose_take_profit_wont_move_cancels_both_children_and_sells() {
    let (mut w, qty) =
        World::entered(Some("102"), vec![(2, Signal::Exit { reason: "done" })]).await;
    let [_, target, stop] = w.bracket();
    w.minute("100").await;
    // The request to move the take-profit is lost on the way.
    w.ibkr
        .with(|b| b.place_fails = Some((b.place_calls + 1, false)));
    w.minute("100.50").await;
    assert_eq!(w.at_ibkr(target).1, Some(102.0), "it never moved");
    // The desk falls back: both children are cancelled, and once they are gone a sell of its own goes.
    w.quote(d("100.49"), d("100.51"), 1).await;
    assert_eq!(
        (w.at_ibkr(target).4, w.at_ibkr(stop).4),
        (K::Cancelled, K::Cancelled)
    );
    let ids: Vec<i32> = w.ibkr.with(|b| b.orders.keys().copied().collect());
    assert_eq!(ids.len(), 4, "one sell order: {ids:?}");
    let sell = ids[3];
    assert_eq!(
        w.at_ibkr(sell),
        (
            "LMT".into(),
            Some(100.43),
            None,
            w.at_ibkr(sell).3,
            K::Submitted
        )
    );
    assert_eq!(dec(w.at_ibkr(sell).3), qty);
    w.fill(sell, w.at_ibkr(sell).3, None).await;
    assert_eq!(w.held(), Decimal::ZERO);
    assert!(
        w.notes.iter().any(|n| matches!(
            n,
            Note::Closed {
                reason: ExitReason::Signal,
                ..
            }
        )),
        "{:?}",
        w.notes
    );
    assert!(w.desk.held().is_empty());
    assert!(!w.desk.exiting(&aapl()), "the exit is over");
    w.finish(1);
}

#[tokio::test]
async fn a_commission_that_isnt_in_usd_is_reported_and_not_booked() {
    let mut w = World::new(vec![(0, enter("99", Some("102")))]).await;
    w.ibkr.with(|b| b.commission_currency = Some("CAD".into()));
    w.minute("100").await;
    let [entry, _, _] = w.bracket();
    let qty = w.at_ibkr(entry).3;
    w.fill(entry, qty, None).await;
    assert_eq!(w.held(), dec(qty), "the fill itself is booked");
    assert_eq!(w.desk.ledger().trades()[0].fees_usd, Decimal::ZERO);
    let faults: Vec<&Note> = w
        .notes
        .iter()
        .filter(|n| matches!(n, Note::Fault(m) if m.contains("is in CAD, not USD")))
        .collect();
    assert_eq!(faults.len(), 1, "{:?}", w.notes);
    w.desk.ledger().check().unwrap();
}

/// The stand-in charges a dollar a fill, as IBKR's Fixed plan does for a small one. For ten shares that is well over
/// what Tiered can cost, for the whole order it isn't.
#[tokio::test]
async fn a_commission_over_the_price_plan_is_noted_once_and_the_session_counts_on_fixed() {
    use sim::costs::Plan;
    let mut w = World::new(vec![(0, enter("99", Some("102")))]).await;
    assert_eq!(w.desk.plan(), Plan::Tiered);
    w.minute("100").await;
    let [entry, _, _] = w.bracket();
    let over = |w: &World| -> Vec<(Decimal, Decimal, Decimal)> {
        w.notes
            .iter()
            .filter_map(|n| match n {
                Note::Overcharged {
                    qty,
                    charged,
                    at_most,
                    ..
                } => Some((*qty, *charged, at_most.round_dp(2))),
                _ => None,
            })
            .collect()
    };
    let whole = w.at_ibkr(entry).3;
    w.fill(entry, whole - 20.0, None).await;
    assert_eq!(over(&w), [], "a dollar for {} is Tiered's", whole - 20.0);
    w.fill(entry, 10.0, None).await;
    assert_eq!(over(&w), [(d("10"), d("1"), d("0.38"))]);
    assert_eq!(w.desk.plan(), Plan::Fixed);
    w.fill(entry, 10.0, None).await;
    assert_eq!(over(&w).len(), 1, "said once");
    // The next session counts on the plan in Settings again.
    let next = standin::desk::session().succ_opt().unwrap();
    w.desk.open(at(1440), next).await;
    assert_eq!(w.desk.plan(), Plan::Tiered);
    w.finish(0);
}

#[tokio::test]
async fn a_strategy_with_no_target_gets_a_take_profit_far_above() {
    let (mut w, qty) = World::entered(None, vec![]).await;
    let [_, target, stop] = w.bracket();
    // 20 times the entry's risk above the entry: 100.06 + 20 x 1.06.
    assert_eq!(
        w.at_ibkr(target),
        (
            "LMT".into(),
            Some(121.26),
            None,
            w.at_ibkr(stop).3,
            K::Submitted
        )
    );
    assert_eq!(dec(w.at_ibkr(stop).3), qty);
    // The strategy named none, and the position's record says so.
    assert_eq!(w.desk.held()[&aapl()].target, None);
    w.finish(0);
}

#[tokio::test]
async fn a_take_profit_that_sells_part_has_the_stop_made_smaller_and_keeps_its_own_size() {
    let (mut w, qty) = World::entered(Some("102"), vec![]).await;
    let [_, target, stop] = w.bracket();
    let whole = w.at_ibkr(target).3;
    w.fill(target, 30.0, None).await;
    assert_eq!(w.held(), qty - d("30"));
    assert_eq!(
        w.at_ibkr(stop).3,
        whole - 30.0,
        "the stop covers what is left"
    );
    assert_eq!(
        w.at_ibkr(target).3,
        whole,
        "the take-profit's own size stays"
    );
    assert_eq!(w.ibkr.with(|b| b.orders.len()), 3);
    assert!(w.ibkr.with(|b| b.cancel_calls.is_empty()));
    // The rest sells at the target and the position is closed.
    w.fill(target, whole - 30.0, None).await;
    assert_eq!(w.held(), Decimal::ZERO);
    assert_eq!(w.at_ibkr(stop).4, K::Cancelled);
    w.finish(0);
}

#[tokio::test]
async fn a_bracket_ibkr_doesnt_take_leaves_no_entry_and_no_money_held() {
    let mut w = World::new(vec![(0, enter("99", Some("102")))]).await;
    // The first leg never arrives.
    w.ibkr
        .with(|b| b.place_fails = Some((b.place_calls + 1, false)));
    w.minute("100").await;
    assert!(w.ibkr.with(|b| b.orders.values().all(|o| !o.live())));
    assert!(w.desk.ledger().reserved_usd().is_zero());
    assert!(w.desk.held().is_empty());
    assert!(
        w.notes
            .iter()
            .any(|n| matches!(n, Note::Ignored { why, .. } if why.starts_with("ENTRY refused"))),
        "{:?}",
        w.notes
    );
    assert!(!w.notes.iter().any(|n| matches!(n, Note::Entered { .. })));
    // All three intents were booked, and each ends refused.
    let refused: Vec<IntentId> = w
        .desk
        .booked()
        .iter()
        .filter_map(|b| match b {
            Booked::Event(e) if e.kind == OrderEventKind::Rejected => Some(e.intent),
            _ => None,
        })
        .collect();
    assert_eq!(refused.len(), 3);
    let purposes: Vec<Purpose> = w
        .desk
        .booked()
        .iter()
        .filter_map(|b| match b {
            Booked::Intent(i) => Some(i.intent.spec.purpose()),
            _ => None,
        })
        .collect();
    assert_eq!(purposes, [Purpose::Entry, Purpose::Target, Purpose::Stop]);
    w.finish(0);
}

#[tokio::test]
async fn the_shadow_simulator_follows_each_order_and_keeps_what_ibkr_did_beside_its_own_fill() {
    let exit = Signal::Exit { reason: "done" };
    let (mut w, qty) = World::entered(Some("102"), vec![(2, exit)]).await;
    let [entry, target, stop] = w.bracket();
    let (entry_i, target_i, stop_i) = (w.intent(entry), w.intent(target), w.intent(stop));
    // The entry has ended at IBKR, and its row is due 5 seconds of market time later, not before.
    w.quote(d("99.99"), d("100.01"), 4).await;
    assert!(w.desk.venue_mut().take_shadow().is_empty(), "not yet");
    w.quote(d("99.99"), d("100.01"), 2).await;
    let rows = w.desk.venue_mut().take_shadow();
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    assert_eq!((row.intent, &row.symbol), (entry_i, &aapl()));
    let actual = row.actual.expect("IBKR filled it");
    assert_eq!((actual.qty, actual.avg_price), (qty, d("100.06")));
    // The simulator had the same order and the same quotes: a buy limit over the ask fills there too.
    let predicted = row.predicted.expect("the simulator filled it");
    assert_eq!(predicted.qty, qty);
    assert!(predicted.avg_price <= d("100.06"), "{predicted:?}");
    assert!(
        w.desk.venue_mut().take_shadow().is_empty(),
        "handed back once"
    );

    // The exit moves the take-profit, in the shadow as at IBKR, and IBKR fills it at 100.
    w.minute("100").await;
    w.minute("100.50").await;
    // A second on the simulator has the new price too, and a quote to sell into.
    w.quote(d("100.49"), d("100.51"), 1).await;
    w.fill(target, w.at_ibkr(target).3, Some(100.0)).await;
    assert_eq!(w.held(), Decimal::ZERO);
    let rows = w.desk.venue_mut().take_all_shadow();
    let by_intent: BTreeMap<IntentId, _> = rows.iter().map(|r| (r.intent, r)).collect();
    assert_eq!(by_intent.len(), 2, "the take-profit and the stop: {rows:?}");
    let sold = by_intent[&target_i].actual.expect("IBKR sold it");
    assert_eq!((sold.qty, sold.avg_price), (qty, d("100")));
    // The simulator's take-profit moved to 100.43 with IBKR's and sold there, at the bid or better.
    let predicted = by_intent[&target_i]
        .predicted
        .expect("the moved order fills in the simulator");
    assert!(predicted.avg_price >= d("100.43"), "{predicted:?}");
    // The stop was cancelled at IBKR with nothing sold.
    assert_eq!(by_intent[&stop_i].actual, None);
    w.finish(0);
}

// ---- The reconciliation's side of the desk (Doc 8, 8.8) ---------------------------------------------------------

#[tokio::test]
async fn a_quiet_check_asks_nothing_of_the_desk() {
    let (mut w, _) = World::entered(Some("102"), vec![]).await;
    let (round, failed) = w.check(Why::Periodic).await;
    assert_eq!(round.outcome, Outcome::Ok, "{:?}", round.differences);
    assert_eq!(round.actions, vec![]);
    assert_eq!(failed, Vec::<String>::new());
    // The desk's open orders are the two children, both confirmed, each tied to its entry.
    let [entry, target, stop] = w.bracket();
    let open = w.desk.open_intents();
    let entry_id = w.intent(entry).to_string();
    let mut ids: Vec<String> = open.iter().map(|i| i.intent_id.clone()).collect();
    ids.sort();
    let mut want = vec![w.intent(target).to_string(), w.intent(stop).to_string()];
    want.sort();
    assert_eq!(ids, want);
    for i in &open {
        assert_eq!(i.state, engine::reconcile::Saved::Working);
        assert_eq!(i.parent.as_deref(), Some(entry_id.as_str()));
        assert_eq!(i.protective_stop, i.intent_id == w.intent(stop).to_string());
    }
    w.finish(0);
}

#[tokio::test]
async fn a_fill_the_desk_never_heard_of_is_booked_by_the_next_check_with_its_commission() {
    let mut w = World::new(vec![(0, enter("99", Some("102")))]).await;
    w.minute("100").await;
    let [entry, target, stop] = w.bracket();
    let qty = w.at_ibkr(entry).3;
    // The entry fills while the link is down for a moment: the fill, its commission and the status are lost.
    w.unheard(|ibkr| ibkr.fill(entry, qty))
        .expect("IBKR fills it");
    w.sync().await;
    assert_eq!(w.held(), Decimal::ZERO, "the desk heard nothing");
    let (round, failed) = w.check(Why::Reconnect).await;
    assert_eq!(failed, Vec::<String>::new());
    assert!(
        round
            .actions
            .iter()
            .any(|a| matches!(a, Action::RecordFill { .. })),
        "{:?}",
        round.actions
    );
    assert_eq!(w.held(), dec(qty));
    assert!(w.desk.ledger().reserved_usd().is_zero());
    assert_eq!(w.desk.ledger().trades()[0].fees_usd, Decimal::ONE);
    assert!(
        w.notes
            .iter()
            .any(|n| matches!(n, Note::Protected { qty: q, .. } if *q == dec(qty))),
        "{:?}",
        w.notes
    );
    assert_eq!(
        w.events(w.intent(entry)).last(),
        Some(&OrderEventKind::Filled)
    );
    // The children are as they went: nothing was placed again.
    assert_eq!(w.ibkr.with(|b| b.orders.len()), 3);
    assert_eq!((w.at_ibkr(target).3, w.at_ibkr(stop).3), (qty, qty));
    // The check after it finds nothing left to do.
    let (round, failed) = w.check(Why::Periodic).await;
    assert_eq!((round.actions, failed), (vec![], vec![]));
    assert_eq!(round.outcome, Outcome::Ok, "{:?}", round.differences);
    w.finish(0);
}

#[tokio::test]
async fn a_stop_ibkr_lost_is_placed_again_by_the_check() {
    let (mut w, qty) = World::entered(Some("102"), vec![]).await;
    let [_, _, stop] = w.bracket();
    w.unheard(|ibkr| ibkr.with(|b| b.end(stop)));
    w.sync().await;
    let (round, failed) = w.check(Why::Periodic).await;
    assert_eq!(failed, Vec::<String>::new());
    assert!(
        round.actions.contains(&Action::PlaceStop {
            symbol: "AAPL".into()
        }),
        "{:?}",
        round.actions
    );
    let ids: Vec<i32> = w.ibkr.with(|b| b.orders.keys().copied().collect());
    assert_eq!(ids.len(), 4, "a new stop: {ids:?}");
    assert_eq!(
        w.at_ibkr(ids[3]),
        (
            "STP".into(),
            None,
            Some(99.0),
            w.at_ibkr(ids[3]).3,
            K::PreSubmitted
        )
    );
    assert_eq!(dec(w.at_ibkr(ids[3]).3), qty);
    assert!(
        w.notes
            .iter()
            .any(|n| matches!(n, Note::StopPlacedAgain { stop, .. } if *stop == d("99"))),
        "{:?}",
        w.notes
    );
    // The new stop is the desk's own order: when it sells, the desk cancels the take-profit itself.
    w.fill(ids[3], w.at_ibkr(ids[3]).3, None).await;
    assert_eq!(w.held(), Decimal::ZERO);
    let [_, target, _] = w.bracket();
    assert_eq!(w.at_ibkr(target).4, K::Cancelled);
    // With the position sold, and the take-profit's cancel heard, a check finds the books and IBKR agree.
    w.sync().await;
    let (round, failed) = w.check(Why::Periodic).await;
    assert_eq!((round.actions, failed), (vec![], vec![]));
    assert_eq!(round.outcome, Outcome::Ok, "{:?}", round.differences);
    w.finish(0);
}

#[tokio::test]
async fn a_bracket_ibkr_never_received_is_marked_never_sent_and_frees_its_money() {
    let mut w = World::new(vec![(0, enter("99", Some("102")))]).await;
    // The bracket leaves, the adapter hears no confirmation, and IBKR turns out never to have had it.
    w.ibkr.with(|b| b.hearing = false);
    w.minute("100").await;
    assert!(!w.desk.ledger().reserved_usd().is_zero());
    w.ibkr.with(|b| {
        b.orders.clear();
        b.hearing = true;
    });
    let (round, failed) = w.check(Why::Startup).await;
    assert_eq!(failed, Vec::<String>::new());
    let never: Vec<&Action> = round
        .actions
        .iter()
        .filter(|a| matches!(a, Action::MarkNeverSent { .. }))
        .collect();
    assert_eq!(never.len(), 3, "{:?}", round.actions);
    assert!(w.desk.ledger().reserved_usd().is_zero());
    assert!(w.desk.held().is_empty());
    // Each order's history ends refused, and the desk keeps the three known in case they turn up.
    let open = w.desk.open_intents();
    assert_eq!(open.len(), 3);
    for i in &open {
        assert_eq!(i.state, engine::reconcile::Saved::NeverSent);
        let id = IntentId::parse(&i.intent_id).unwrap();
        assert_eq!(w.events(id).last(), Some(&OrderEventKind::Rejected));
    }
    // Marked once: the next check has nothing to do.
    let (round, _) = w.check(Why::Periodic).await;
    assert_eq!(round.actions, vec![]);
    w.finish(0);
}

#[tokio::test]
async fn an_order_placed_by_hand_blocks_that_stocks_entries() {
    let mut w = World::new(vec![(1, enter("99", Some("102")))]).await;
    w.minute("100").await;
    assert!(w.ibkr.with(|b| b.orders.is_empty()));
    // Someone places a sell for AAPL in TWS, with no reference of ours.
    w.ibkr.with(|b| b.by_hand(900, "AAPL", 5.0, 150.0));
    let (round, failed) = w.check(Why::Periodic).await;
    assert_eq!(failed, Vec::<String>::new());
    assert!(
        round
            .actions
            .iter()
            .any(|a| matches!(a, Action::BlockStock { symbol, order_id: 900 } if symbol == "AAPL")),
        "{:?}",
        round.actions
    );
    assert!(w.desk.blocks(&aapl()).contains(&Block::ForeignOrder));
    // The strategy's entry at the next bar is refused.
    w.minute("100").await;
    assert_eq!(
        w.ibkr.with(|b| b.orders.len()),
        1,
        "only the order placed by hand"
    );
    assert!(
        w.notes.iter().any(|n| matches!(n, Note::Rejected { .. })),
        "{:?}",
        w.notes
    );
    assert!(!w.notes.iter().any(|n| matches!(n, Note::Entered { .. })));
    w.desk.ledger().check().unwrap();
}

#[tokio::test]
async fn a_runs_order_references_at_ibkr_are_never_those_of_another_run() {
    let mut w = World::new(vec![(0, enter("99", Some("102")))]).await;
    w.minute("100").await;
    let refs: Vec<String> = w.ibkr.with(|b| {
        b.orders
            .values()
            .map(|o| o.order.order_ref.clone())
            .collect()
    });
    assert_eq!(refs.len(), 3);
    // Each is the run's start in milliseconds, then a count: a version 7 GUID.
    let start = at(-600).timestamp_millis() as u128;
    for (n, r) in refs.iter().enumerate() {
        let id = IntentId::parse(r).unwrap().as_u128();
        assert_eq!(id >> 80, start, "{r}");
        assert_eq!((id >> 76) & 0xF, 7, "{r}");
        assert_eq!((id >> 62) & 0x3, 2, "{r}");
        assert_eq!(id & 0xFFFF_FFFF, n as u128 + 1, "{r}");
    }
    // A run that starts a millisecond later shares none of them.
    let later = engine::desk::run_ids(at(-600) + TimeDelta::milliseconds(1));
    assert!(later > engine::desk::run_ids(at(-600)) + (1 << 62));
}

/// A journal that notes what it was given and how many orders IBKR held at that moment, or refuses.
struct Notes {
    ibkr: Arc<Ibkr>,
    seen: Arc<Mutex<Vec<(String, usize)>>>,
    refuse: bool,
}

impl Journal<Paper> for Notes {
    fn commit<'a>(
        &'a mut self,
        rows: &'a [Booked<Paper>],
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>> {
        Box::pin(async move {
            if self.refuse {
                return Err("the database is away".to_string());
            }
            let at_ibkr = self.ibkr.with(|b| b.orders.len());
            let mut seen = self.seen.lock().unwrap();
            for r in rows {
                let what = match r {
                    Booked::Risk(r) => {
                        format!("risk {}", if r.is_entry { "entry" } else { "exit" })
                    }
                    Booked::Intent(i) => format!(
                        "intent {} {}",
                        i.intent.spec.purpose().as_str(),
                        if i.parent.is_some() { "child" } else { "alone" }
                    ),
                    Booked::Event(e) => format!("event {}", e.kind.db_name()),
                };
                seen.push((what, at_ibkr));
            }
            Ok(())
        })
    }
}

#[tokio::test]
async fn every_order_is_written_down_with_its_risk_decision_before_ibkr_sees_it() {
    let ibkr = Ibkr::new();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let notes = Notes {
        ibkr: ibkr.clone(),
        seen: seen.clone(),
        refuse: false,
    };
    let mut w = World::on(
        ibkr,
        vec![
            (0, enter("99", Some("102"))),
            (3, Signal::Exit { reason: "scripted" }),
        ],
        |v| v.with_journal(notes),
    )
    .await;
    w.minute("100").await;
    assert_eq!(w.ibkr.with(|b| b.orders.len()), 3);
    // The whole bracket in one go, while IBKR held nothing: each order with its risk decision, the children
    // naming their entry.
    let first: Vec<(String, usize)> = seen.lock().unwrap().clone();
    let rows = |what: &str| first.iter().filter(|(w, _)| w == what).count();
    assert!(first.iter().all(|(_, at_ibkr)| *at_ibkr == 0), "{first:?}");
    assert_eq!(rows("risk entry"), 1, "{first:?}");
    assert_eq!(rows("risk exit"), 2, "{first:?}");
    assert_eq!(rows("intent ENTRY alone"), 1, "{first:?}");
    assert_eq!(rows("intent TARGET child"), 1, "{first:?}");
    assert_eq!(rows("intent STOP child"), 1, "{first:?}");
    // Nothing is written down twice: a later order brings only what was booked since. IBKR loses the stop, and
    // the check has the desk place it again, as a single order.
    let [entry, _, stop] = w.bracket();
    let qty = w.at_ibkr(entry).3;
    w.fill(entry, qty, None).await;
    w.unheard(|ibkr| ibkr.with(|b| b.end(stop)));
    w.sync().await;
    let before = seen.lock().unwrap().len();
    w.check(Why::Periodic).await;
    assert_eq!(w.ibkr.with(|b| b.orders.len()), 4);
    let later: Vec<(String, usize)> = seen.lock().unwrap()[before..].to_vec();
    let orders: Vec<&(String, usize)> = later
        .iter()
        .filter(|(w, _)| w.starts_with("intent") || w.starts_with("risk"))
        .collect();
    // The new stop and its decision, while IBKR held the three of the bracket and not yet the new one.
    assert_eq!(
        orders,
        [
            &("risk exit".to_string(), 3),
            &("intent STOP alone".to_string(), 3)
        ],
        "{later:?}"
    );
}

#[tokio::test]
async fn an_order_that_cant_be_written_down_is_not_sent() {
    let ibkr = Ibkr::new();
    let notes = Notes {
        ibkr: ibkr.clone(),
        seen: Arc::new(Mutex::new(Vec::new())),
        refuse: true,
    };
    let mut w = World::on(ibkr, vec![(0, enter("99", Some("102")))], |v| {
        v.with_journal(notes)
    })
    .await;
    w.minute("100").await;
    assert!(w.ibkr.with(|b| b.orders.is_empty()), "nothing reached IBKR");
    assert_eq!(w.ibkr.with(|b| b.place_calls), 0);
    assert!(w.desk.ledger().reserved_usd().is_zero());
    assert!(w.desk.open_intents().is_empty());
    // Each of the three has its history: asked for, then refused with the reason.
    let refused: Vec<String> = w
        .desk
        .booked()
        .iter()
        .filter_map(|b| match b {
            Booked::Event(e) if e.kind == OrderEventKind::Rejected => e.message.clone(),
            _ => None,
        })
        .collect();
    assert_eq!(refused.len(), 3, "{refused:?}");
    assert!(
        refused
            .iter()
            .all(|m| m.contains("couldn't be saved first") && m.contains("the database is away")),
        "{refused:?}"
    );
    assert!(!w.notes.iter().any(|n| matches!(n, Note::Entered { .. })));
    w.finish(0);
}

#[tokio::test]
async fn an_entry_spends_no_more_than_the_cash_the_last_check_allowed() {
    let mut w = World::new(vec![
        (0, enter("99", Some("102"))),
        (1, enter("99", Some("102"))),
    ])
    .await;
    // The last check found no cash to spend: IBKR's figure was missing or too old.
    w.desk.set_entry_cash(Some(Decimal::ZERO));
    w.minute("100").await;
    assert!(w.ibkr.with(|b| b.orders.is_empty()));
    assert!(!w.notes.iter().any(|n| matches!(n, Note::Entered { .. })));
    // The next one found 2,000 dollars: the entry is cut to what that buys, not what the books alone allow.
    w.desk.set_entry_cash(Some(d("2000")));
    w.minute("100").await;
    let [entry, _, _] = w.bracket();
    let qty = w.at_ibkr(entry).3;
    assert!(qty > 0.0 && qty * 100.0 <= 2000.0, "{qty}");
    w.desk.ledger().check().unwrap();
}

#[tokio::test]
async fn stops_larger_than_the_shares_held_are_cut_in_place() {
    let mut w = World::new(vec![(0, enter("99", Some("102")))]).await;
    w.minute("100").await;
    let [entry, target, stop] = w.bracket();
    w.fill(entry, 40.0, None).await;
    let whole = w.at_ibkr(stop).3;
    assert!(whole > 40.0);
    let cx = w.cx();
    let cut = Action::CutStop {
        symbol: "AAPL".into(),
    };
    w.desk.apply(&cut, &[], &cx).await.unwrap();
    w.sync().await;
    assert_eq!((w.at_ibkr(target).3, w.at_ibkr(stop).3), (40.0, 40.0));
    assert_eq!(w.ibkr.with(|b| b.orders.len()), 3);
    w.finish(0);
}

#[tokio::test]
async fn what_the_desk_cant_do_for_a_check_comes_back_as_a_line_for_you() {
    let (mut w, _) = World::entered(Some("102"), vec![]).await;
    let cx = w.cx();
    let actions = [
        Action::ReplaceFill {
            old: "0000e0d5.00000001.01.01".into(),
            new: "0000e0d5.00000001.01.02".into(),
        },
        Action::RecordFill {
            exec_id: "nobody.knows.01.01".into(),
        },
        Action::Confirm {
            intent: "not an id".into(),
        },
    ];
    let failed = w.desk.apply_all(&actions, &[], &[], &cx).await;
    assert_eq!(failed.len(), 3, "{failed:?}");
    assert!(
        failed[0].contains("IBKR no longer lists the fill nobody.knows.01.01"),
        "{failed:?}"
    );
    assert!(
        failed[1].contains("a correction isn't booked yet"),
        "{failed:?}"
    );
    assert!(
        failed[2].contains("not one of the desk's order ids"),
        "{failed:?}"
    );
    w.sync().await;
    w.finish(0);
}

#[tokio::test]
async fn a_restart_takes_the_position_and_its_two_orders_back_and_places_none() {
    let (w, _) = World::entered(Some("102"), vec![]).await;
    let [_, target, stop] = w.bracket();
    let (t, s) = (w.intent(target), w.intent(stop));
    let calls = w.ibkr.with(|b| b.place_calls);
    let books = w.books();
    assert_eq!(books.open.len(), 2, "{:?}", books.open);
    let mut w = w.restarted(vec![], books).await;
    // IBKR still has the take-profit and the stop: nothing is sent again.
    assert_eq!(w.ibkr.with(|b| b.place_calls), calls);
    assert_eq!(w.ibkr.with(|b| b.orders.len()), 3);
    let open: Vec<(String, bool)> = w
        .desk
        .open_intents()
        .iter()
        .map(|i| (i.intent_id.clone(), i.protective_stop))
        .collect();
    let mut want = vec![(t.to_string(), false), (s.to_string(), true)];
    want.sort();
    assert_eq!(open, want);
    let held = w.desk.held();
    assert_eq!(
        (held[&aapl()].stop, held[&aapl()].target),
        (d("99"), Some(d("102")))
    );
    // The first check with IBKR finds everything as the books have it.
    let (round, failed) = w.check(Why::Startup).await;
    assert_eq!(round.outcome, Outcome::Ok, "{round:?}");
    assert_eq!(round.actions, vec![]);
    assert_eq!(failed, Vec::<String>::new());
    // The take-profit sells: the new run books it as the old one would have, and IBKR cancels the stop.
    w.fill(target, 1e9, None).await;
    w.sync().await;
    assert_eq!(w.held(), Decimal::ZERO);
    let trade = w.desk.ledger().trades().last().unwrap().clone();
    assert_eq!(trade.closed.unwrap().reason, ExitReason::Target);
    assert_eq!(w.at_ibkr(stop).4, K::Cancelled);
    assert!(w.desk.open_intents().is_empty());
    assert_eq!(w.ibkr.with(|b| b.place_calls), calls);
    // The stop was the bracket's own child still: IBKR cancelled it, and the desk asked for no cancel.
    assert!(w.ibkr.with(|b| b.cancel_calls.is_empty()));
    // The venue was told the shares, so none of them is a baseline it never saw.
    assert!(w.desk.baseline().is_empty());
    w.finish(0);
}

#[tokio::test]
async fn a_stop_that_sold_while_the_service_was_down_is_booked_by_the_first_check() {
    let (w, qty) = World::entered(Some("102"), vec![]).await;
    let [_, target, stop] = w.bracket();
    let books = w.books();
    // The service is down: IBKR sells the stop, cancels the take-profit, and no one hears.
    w.ibkr.with(|b| b.hearing = false);
    w.ibkr
        .fill_at(stop, 1e9, Some(98.9))
        .expect("the stop sells");
    let mut w = w.restarted(vec![], books).await;
    w.ibkr.with(|b| b.hearing = true);
    w.sync().await;
    assert_eq!(w.held(), qty, "the books still hold the shares");
    let (round, failed) = w.check(Why::Startup).await;
    assert_eq!(failed, Vec::<String>::new(), "{round:?}");
    assert!(
        round
            .actions
            .iter()
            .any(|a| matches!(a, Action::RecordFill { .. })),
        "{:?}",
        round.actions
    );
    assert_eq!(w.held(), Decimal::ZERO);
    let closed = w.desk.ledger().trades().last().unwrap().closed.clone();
    assert_eq!(closed.unwrap().reason, ExitReason::Stop);
    assert_eq!(w.at_ibkr(target).4, K::Cancelled);
    assert!(
        w.desk.open_intents().is_empty(),
        "{:?}",
        w.desk.open_intents()
    );
    // Nothing more to do at the next check.
    let (round, _) = w.check(Why::Periodic).await;
    assert_eq!(round.actions, vec![]);
    assert_eq!(round.outcome, Outcome::Ok, "{round:?}");
    w.finish(0);
}

#[tokio::test]
async fn an_entry_working_at_a_restart_fills_into_the_position_it_was_sent_for() {
    let mut w = World::new(vec![(0, enter("99", Some("102")))]).await;
    w.minute("100").await;
    let [entry, target, stop] = w.bracket();
    let qty = w.at_ibkr(entry).3;
    let books = w.books();
    assert_eq!(books.open.len(), 3);
    assert!(
        books.kept["pending"].as_object().unwrap().len() == 1,
        "{}",
        books.kept
    );
    let mut w = w.restarted(vec![], books).await;
    w.fill(entry, qty, None).await;
    assert_eq!(w.held(), dec(qty));
    // The position has the stop and target the entry was sent with, and its two orders are the bracket's own.
    let held = w.desk.held();
    assert_eq!(
        (
            held[&aapl()].stop,
            held[&aapl()].target,
            held[&aapl()].strategy
        ),
        (d("99"), Some(d("102")), "ORB")
    );
    assert_eq!(
        w.ibkr.with(|b| b.orders.len()),
        3,
        "no order was placed again"
    );
    assert_eq!(w.at_ibkr(stop).3, qty);
    assert_eq!(w.at_ibkr(target).3, qty);
    let trade = w.desk.ledger().trades().last().unwrap().clone();
    assert_eq!(trade.context.strategy.as_deref(), Some("ORB"));
    let (round, failed) = w.check(Why::Startup).await;
    assert_eq!(
        (round.actions.clone(), failed),
        (vec![], Vec::<String>::new()),
        "{round:?}"
    );
    w.finish(0);
}

#[tokio::test]
async fn a_position_whose_stop_the_books_dont_hold_gets_one_at_the_restart() {
    let (w, qty) = World::entered(Some("102"), vec![]).await;
    let [_, _, stop] = w.bracket();
    let s = w.intent(stop);
    let mut books = w.books();
    // IBKR and the books both lost the stop: cancelled, and the cancel was saved.
    w.ibkr.with(|b| b.end(stop));
    books.open.retain(|o| o.intent.id != s);
    let mut w = w.restarted(vec![], books).await;
    w.sync().await;
    let ids: Vec<i32> = w.ibkr.with(|b| b.orders.keys().copied().collect());
    assert_eq!(ids.len(), 4, "a new stop");
    let (kind, _, at, size, _) = w.at_ibkr(ids[3]);
    assert_eq!((kind.as_str(), at, dec(size)), ("STP", Some(99.0), qty));
    w.finish(0);
}
