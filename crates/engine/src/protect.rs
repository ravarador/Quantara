//! What the account actor does when IBKR hasn't confirmed a position's stop within 10 seconds
//! of its first fill (ORD-5), and the check that keeps the platform from ever having two live
//! sells for the same shares.
//!
//! Doc 5 placed a standalone stop and Doc 10 sold at market, and either one, sent while the
//! bracket's own stop was in fact working but not yet reported, could sell the shares twice. In
//! a margin account the second sale opens a short. So the first step is always to ask IBKR what
//! it holds, and a new sell goes only when IBKR says the old stop is finished.

use crate::reconcile::{BrokerOrder, Side, Status};
use rust_decimal::Decimal;
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopAction {
    /// IBKR reports the stop as working; only its report was late. A stop IBKR holds until
    /// the price triggers it shows as PreSubmitted, which counts as working.
    AlreadyProtected,
    /// The stop has filled: the position is closed and there is nothing to protect.
    NothingToProtect,
    /// IBKR says the stop is cancelled or rejected, or has no such order: place one new stop.
    /// Outside regular hours IBKR holds it until the open.
    PlaceNewStop,
    /// As for `PlaceNewStop`, but the bid is already at or below the stop during regular
    /// hours, so a new stop would trigger at once: exit through the exit ladder (Doc 5, 5.5).
    ExitNow,
    /// IBKR's answer can't be read, or there was none: cancel the stop and place nothing until
    /// IBKR reports it finished. You are told to check the position in the IBKR app.
    CancelThenWait,
}

/// What the account actor knows when the 10 seconds are up.
#[derive(Debug, Clone)]
pub struct StopFacts<'a> {
    /// Whether IBKR's open and completed orders could be fetched just now.
    pub snapshot_ok: bool,
    /// The stop as IBKR reports it, found by its `orderRef`; `None` when IBKR has no such order.
    pub stop: Option<&'a BrokerOrder>,
    pub stop_price: Decimal,
    pub bid: Decimal,
    pub regular_hours: bool,
}

pub fn after_unconfirmed_stop(f: &StopFacts) -> StopAction {
    if !f.snapshot_ok {
        return StopAction::CancelThenWait;
    }
    match f.stop.map(|o| o.status) {
        Some(Status::Working) => StopAction::AlreadyProtected,
        Some(Status::Filled) => StopAction::NothingToProtect,
        Some(Status::Unknown) => StopAction::CancelThenWait,
        Some(Status::Cancelled | Status::Inactive) | None => {
            if f.regular_hours && f.bid <= f.stop_price {
                StopAction::ExitNow
            } else {
                StopAction::PlaceNewStop
            }
        }
    }
}

/// Shares of one stock that orders IBKR may still fill could sell: every sell that is working
/// or in a status the adapter can't read. A bracket's take-profit and stop can't both fill,
/// so each bracket counts once, at the larger of its two.
pub fn sell_shares_still_live(orders: &[BrokerOrder], symbol: &str) -> Decimal {
    let mut brackets: HashMap<i32, Decimal> = HashMap::new();
    let mut alone = Decimal::ZERO;
    for o in orders.iter().filter(|o| {
        o.symbol == symbol
            && o.side == Side::Sell
            && matches!(o.status, Status::Working | Status::Unknown)
    }) {
        let left = o.total_quantity - o.filled;
        match o.parent_id {
            Some(p) => {
                let e = brackets.entry(p).or_default();
                *e = (*e).max(left);
            }
            None => alone += left,
        }
    }
    alone + brackets.values().copied().sum::<Decimal>()
}

/// A new sell may go only if it, with every sell IBKR may still fill, stays within the shares
/// the bot holds. Anything more would sell your shares or, in a margin account, sell short.
pub fn may_sell(
    bot_shares: Decimal,
    open_orders: &[BrokerOrder],
    symbol: &str,
    new_shares: Decimal,
) -> bool {
    new_shares > Decimal::ZERO
        && sell_shares_still_live(open_orders, symbol) + new_shares <= bot_shares
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reconcile::{List, status_of};
    use broker_ibkr::snapshot::OrderStatusKind;
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn sell(
        id: i32,
        kind: &str,
        status: Status,
        total: &str,
        filled: &str,
        parent: Option<i32>,
    ) -> BrokerOrder {
        BrokerOrder {
            order_id: id,
            order_ref: format!("i{id}"),
            symbol: "AAPL".into(),
            side: Side::Sell,
            order_type: kind.into(),
            status,
            total_quantity: d(total),
            filled: d(filled),
            parent_id: parent,
        }
    }

    fn facts<'a>(stop: Option<&'a BrokerOrder>, bid: &str, regular_hours: bool) -> StopFacts<'a> {
        StopFacts {
            snapshot_ok: true,
            stop,
            stop_price: d("95.00"),
            bid: d(bid),
            regular_hours,
        }
    }

    #[test]
    fn a_stop_ibkr_holds_until_triggered_counts_as_protection() {
        let held = sell(
            12,
            "STP",
            status_of(&OrderStatusKind::PreSubmitted, List::Open),
            "10",
            "0",
            Some(10),
        );
        assert_eq!(
            after_unconfirmed_stop(&facts(Some(&held), "99.00", true)),
            StopAction::AlreadyProtected
        );
    }

    #[test]
    fn what_happens_when_a_stop_is_not_confirmed() {
        let filled = sell(12, "STP", Status::Filled, "0", "10", Some(10));
        let cancelled = sell(12, "STP", Status::Cancelled, "10", "0", Some(10));
        let rejected = sell(12, "STP", Status::Inactive, "10", "0", Some(10));
        let unreadable = sell(12, "STP", Status::Unknown, "10", "0", Some(10));
        use StopAction::*;
        assert_eq!(
            after_unconfirmed_stop(&facts(Some(&filled), "94.00", true)),
            NothingToProtect
        );
        assert_eq!(
            after_unconfirmed_stop(&facts(Some(&unreadable), "99.00", true)),
            CancelThenWait
        );
        for gone in [Some(&cancelled), Some(&rejected), None] {
            assert_eq!(
                after_unconfirmed_stop(&facts(gone, "95.01", true)),
                PlaceNewStop
            );
            // At or below the stop in regular hours a new stop would trigger at once.
            assert_eq!(after_unconfirmed_stop(&facts(gone, "95.00", true)), ExitNow);
            assert_eq!(after_unconfirmed_stop(&facts(gone, "94.00", true)), ExitNow);
            // Outside regular hours IBKR holds a new stop until the open.
            assert_eq!(
                after_unconfirmed_stop(&facts(gone, "94.00", false)),
                PlaceNewStop
            );
        }
        // No answer from IBKR: never guess, whatever the last known state was.
        let no_answer = StopFacts {
            snapshot_ok: false,
            ..facts(Some(&cancelled), "99.00", true)
        };
        assert_eq!(after_unconfirmed_stop(&no_answer), CancelThenWait);
    }

    #[test]
    fn a_brackets_take_profit_and_stop_count_once() {
        let orders = [
            sell(11, "LMT", Status::Working, "10", "0", Some(10)),
            sell(12, "STP", Status::Working, "10", "0", Some(10)),
        ];
        assert_eq!(sell_shares_still_live(&orders, "AAPL"), d("10"));
        assert_eq!(sell_shares_still_live(&orders, "MSFT"), d("0"));
        // A standalone stop is a separate sell.
        let more = [
            orders[0].clone(),
            orders[1].clone(),
            sell(20, "STP", Status::Working, "5", "0", None),
        ];
        assert_eq!(sell_shares_still_live(&more, "AAPL"), d("15"));
        // Only unfilled shares count, and finished orders not at all.
        let part = [
            sell(12, "STP", Status::Working, "10", "4", Some(10)),
            sell(13, "STP", Status::Cancelled, "10", "0", None),
            sell(14, "STP", Status::Filled, "0", "10", None),
        ];
        assert_eq!(sell_shares_still_live(&part, "AAPL"), d("6"));
    }

    #[test]
    fn a_new_stop_never_goes_next_to_one_that_may_still_fill() {
        for maybe_live in [Status::Working, Status::Unknown] {
            let old = [sell(12, "STP", maybe_live, "10", "0", Some(10))];
            assert!(!may_sell(d("10"), &old, "AAPL", d("10")), "{maybe_live:?}");
        }
        for finished in [Status::Cancelled, Status::Inactive, Status::Filled] {
            let old = [sell(12, "STP", finished, "10", "0", Some(10))];
            assert!(may_sell(d("10"), &old, "AAPL", d("10")), "{finished:?}");
        }
        // Exactly the bot's shares may be covered, never one more, and never nothing.
        assert!(may_sell(d("10"), &[], "AAPL", d("10")));
        assert!(!may_sell(d("10"), &[], "AAPL", d("11")));
        assert!(!may_sell(d("10"), &[], "AAPL", d("0")));
    }
}
