//! Matching saved intents with what IBKR reports, after a restart, a reconnect, or during the
//! 5-minute check while trading.
//!
//! ibapi 5.8.0 notes that TWS does not replay order events, so the adapter rebuilds state from
//! snapshots: open orders, completed orders, the day's executions and positions. Everything
//! here is pure; the adapter fetches the snapshots and applies the report.
//!
//! Two IBKR behaviours shape it:
//! - a completed order's `totalQuantity` is the quantity left unfilled, so the size ordered is
//!   total plus filled (ibapi 5.8.0 rustdoc, observed on a paper Gateway);
//! - a corrected execution arrives as a new execution whose id differs only after the final
//!   period (IBKR's "ExecID behavior" page).
//!
//! The Stage 4 review added five rules:
//! - every ibapi order status maps to exactly one of ours, and a status ibapi doesn't know counts
//!   as live ([`status_of`]);
//! - an order may still be on its way to IBKR during a periodic check, so a young unconfirmed
//!   intent is not judged then ([`reconcile_periodic`]);
//! - an order marked never sent that turns up later is cancelled only if it is an entry with no
//!   fills; anything that protects a fill is kept ([`Verdict::LateAdopt`]);
//! - a position difference suspends the account only once a second snapshot confirms it
//!   ([`confirmed_mismatches`]), and shares you marked as yours are part of what IBKR should hold;
//! - a bracket's stop whose entry may still fill counts as cover for the bot's shares but never as
//!   excess, and only a live stop counts at all.

use ibapi::orders::OrderStatusKind;
use rust_decimal::Decimal;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Buy,
    Sell,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Saved {
    /// Saved in the outbox; IBKR never confirmed it.
    Unconfirmed,
    /// IBKR confirmed it and it was working at the last report.
    Working,
    /// An earlier run found no such order at IBKR and marked it never sent.
    NeverSent,
}

#[derive(Debug, Clone)]
pub struct Intent {
    pub intent_id: String,
    pub symbol: String,
    pub side: Side,
    pub qty: Decimal,
    pub state: Saved,
    pub protective_stop: bool,
    /// For a bracket's take-profit and stop: the intent id of the entry they belong to.
    pub parent: Option<String>,
    /// When the intent was saved, in milliseconds.
    pub saved_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// IBKR may still fill it.
    Working,
    Filled,
    Cancelled,
    Inactive,
    /// A status the adapter can't interpret. It counts as live: it may still fill.
    Unknown,
}

/// Which of IBKR's lists an order came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum List {
    Open,
    Completed,
}

/// Our status for each of ibapi's. The match is exhaustive and ibapi's enum is not marked
/// `non_exhaustive`, so a status added in a later ibapi fails to compile here instead of being
/// guessed.
pub fn status_of(kind: &OrderStatusKind, list: List) -> Status {
    use OrderStatusKind as K;
    match kind {
        // PreSubmitted is how IBKR shows a stop it holds until the price triggers it, so a
        // working stop often looks like this.
        K::PreSubmitted | K::PendingSubmit | K::Submitted => Status::Working,
        // "Cancellation is not guaranteed at this point" (ibapi): live until IBKR says Cancelled.
        K::PendingCancel => Status::Working,
        // ibapi counts ApiCancelled as terminal but calls it a transitional state. In the open
        // list it stays live until IBKR confirms; in the completed list it is finished.
        K::ApiCancelled => match list {
            List::Open => Status::Working,
            List::Completed => Status::Cancelled,
        },
        K::Filled => Status::Filled,
        K::Cancelled => Status::Cancelled,
        K::Inactive => Status::Inactive,
        K::ApiPending | K::Unknown(_) => Status::Unknown,
    }
}

#[derive(Debug, Clone)]
pub struct BrokerOrder {
    pub order_id: i32,
    pub order_ref: String,
    pub symbol: String,
    pub side: Side,
    pub order_type: String,
    pub status: Status,
    /// For a completed order: what IBKR sends as totalQuantity, which is the unfilled part.
    pub total_quantity: Decimal,
    pub filled: Decimal,
    /// IBKR's parentId: set on a bracket's take-profit and stop.
    pub parent_id: Option<i32>,
}

#[derive(Debug, Clone)]
pub struct BrokerExecution {
    pub exec_id: String,
    pub order_ref: String,
    pub symbol: String,
    pub side: Side,
    pub shares: Decimal,
}

#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub open: Vec<BrokerOrder>,
    pub completed: Vec<BrokerOrder>,
    pub executions: Vec<BrokerExecution>,
    pub positions: HashMap<String, Decimal>,
    /// When the first of the snapshot's requests was sent, in milliseconds. Open orders are
    /// requested before completed ones, so an order that finishes in between is still seen.
    pub started_ms: i64,
}

/// What the ledger already holds.
#[derive(Debug, Clone, Default)]
pub struct Ledger {
    /// Recorded executions: id to (symbol, signed shares).
    pub executions: HashMap<String, (String, Decimal)>,
    pub positions: HashMap<String, Decimal>,
    /// Shares you hold yourself in this account and marked as yours on the reconciliation
    /// screen. IBKR reports one combined position, so they are part of what it should hold, and
    /// the bot's stops must never cover them.
    pub yours: HashMap<String, Decimal>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Working,
    Filled {
        filled: Decimal,
    },
    /// Cancelled after a partial fill; `ordered` is total plus filled.
    PartFilledThenCancelled {
        filled: Decimal,
        ordered: Decimal,
    },
    Cancelled,
    Rejected,
    /// IBKR never received it: mark it never sent and do not resend it.
    NeverSent,
    /// We had it working but IBKR does not know it: suspend the account and alert.
    Missing,
    /// IBKR reports a status the adapter can't interpret: treat it as live, alert, and suspend
    /// entries for the account.
    Unknown,
    /// Saved within the grace period of a periodic check: it may still be on its way to IBKR,
    /// so it is judged at the next check.
    InFlight,
    /// Marked never sent earlier, but IBKR has it now, for example because Gateway resubmitted
    /// it. An entry with no fills: cancel it, and IBKR cancels its take-profit and stop with it.
    LateCancel,
    /// Marked never sent earlier, but IBKR has it now, and it is a take-profit or stop, or an
    /// entry with fills. It is kept and tracked, because cancelling it could leave a filled
    /// position without its stop. Entries are suspended for the account and you are alerted.
    LateAdopt,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    pub verdicts: Vec<(String, Verdict)>,
    /// Executions to record, in IBKR's order.
    pub new_executions: Vec<String>,
    /// (replaced id, new id).
    pub corrections: Vec<(String, String)>,
    pub duplicates: usize,
    /// Open orders with no matching intent: a manual order or another program.
    pub unknown_orders: Vec<i32>,
    /// (symbol, ours after this report including your shares, IBKR's).
    pub position_mismatches: Vec<(String, Decimal, Decimal)>,
    /// Symbols where the bot's shares at IBKR have no working protective stop for all of them.
    pub missing_stops: Vec<String>,
    /// Symbols whose working stops are for more shares than the bot holds at IBKR: after a
    /// manual close or a partial exit. A stop like that would sell your shares, or sell short,
    /// when it triggers, so it is cut to the bot's shares, or cancelled if there are none.
    pub oversized_stops: Vec<String>,
}

/// The part of an execution id before its final period: a correction keeps it.
pub fn exec_base(id: &str) -> &str {
    id.rsplit_once('.').map_or(id, |(base, _)| base)
}

fn signed(side: Side, shares: Decimal) -> Decimal {
    match side {
        Side::Buy => shares,
        Side::Sell => -shares,
    }
}

#[derive(Debug, Clone, Copy)]
enum Mode {
    Recovery,
    Periodic { grace_ms: i64 },
}

/// After a restart or a reconnect, when nothing is in flight: every intent is judged.
pub fn reconcile(intents: &[Intent], ledger: &Ledger, snap: &Snapshot) -> Report {
    run(intents, ledger, snap, Mode::Recovery)
}

/// The 5-minute check while trading. An unconfirmed intent saved less than `grace_ms` before the
/// snapshot started may still be on its way to IBKR, so it is left for the next check.
pub fn reconcile_periodic(
    intents: &[Intent],
    ledger: &Ledger,
    snap: &Snapshot,
    grace_ms: i64,
) -> Report {
    run(intents, ledger, snap, Mode::Periodic { grace_ms })
}

/// A position difference suspends the account only when the next snapshot, taken a few seconds
/// later, shows the same figures and no fill for that stock arrived in between. One snapshot is
/// several requests, and a fill between IBKR's replies can make it disagree with itself.
pub fn confirmed_mismatches(
    first: &Report,
    second: &Report,
    filled_between: &HashSet<String>,
) -> Vec<(String, Decimal, Decimal)> {
    second
        .position_mismatches
        .iter()
        .filter(|m| first.position_mismatches.contains(m) && !filled_between.contains(&m.0))
        .cloned()
        .collect()
}

fn run(intents: &[Intent], ledger: &Ledger, snap: &Snapshot, mode: Mode) -> Report {
    let mut r = Report::default();

    let mut by_ref: HashMap<&str, &BrokerOrder> = HashMap::new();
    for o in snap.completed.iter().chain(&snap.open) {
        // Open orders win over completed ones with the same reference.
        if !o.order_ref.is_empty() {
            by_ref.insert(o.order_ref.as_str(), o);
        }
    }
    let has_fills = |id: &str| {
        by_ref.get(id).is_some_and(|o| o.filled > Decimal::ZERO)
            || snap.executions.iter().any(|e| e.order_ref == id)
    };

    for i in intents {
        let v = match (by_ref.get(i.intent_id.as_str()), i.state) {
            (Some(o), Saved::NeverSent) => {
                let entry_unfilled = i.parent.is_none() && !has_fills(&i.intent_id);
                if entry_unfilled && o.status == Status::Working {
                    Verdict::LateCancel
                } else {
                    Verdict::LateAdopt
                }
            }
            (Some(o), _) => match o.status {
                Status::Working => Verdict::Working,
                Status::Filled => Verdict::Filled { filled: o.filled },
                Status::Cancelled if o.filled > Decimal::ZERO => Verdict::PartFilledThenCancelled {
                    filled: o.filled,
                    ordered: o.total_quantity + o.filled,
                },
                Status::Cancelled => Verdict::Cancelled,
                Status::Inactive => Verdict::Rejected,
                Status::Unknown => Verdict::Unknown,
            },
            (None, Saved::Unconfirmed) => match mode {
                Mode::Periodic { grace_ms } if snap.started_ms - i.saved_ms < grace_ms => {
                    Verdict::InFlight
                }
                _ => Verdict::NeverSent,
            },
            (None, Saved::NeverSent) => Verdict::NeverSent,
            (None, Saved::Working) => Verdict::Missing,
        };
        r.verdicts.push((i.intent_id.clone(), v));
    }

    let ours: HashSet<&str> = intents.iter().map(|i| i.intent_id.as_str()).collect();
    r.unknown_orders = snap
        .open
        .iter()
        .filter(|o| !ours.contains(o.order_ref.as_str()))
        .map(|o| o.order_id)
        .collect();

    let mut positions = ledger.positions.clone();
    let mut seen: HashSet<&str> = ledger.executions.keys().map(String::as_str).collect();
    let mut by_base: HashMap<&str, &str> = ledger
        .executions
        .keys()
        .map(|k| (exec_base(k), k.as_str()))
        .collect();
    let mut recorded: HashMap<&str, (&str, Decimal)> = ledger
        .executions
        .iter()
        .map(|(k, (s, q))| (k.as_str(), (s.as_str(), *q)))
        .collect();

    for e in &snap.executions {
        if seen.contains(e.exec_id.as_str()) {
            r.duplicates += 1;
            continue;
        }
        let qty = signed(e.side, e.shares);
        let base = exec_base(&e.exec_id);
        if let Some(old) = by_base.get(base).copied() {
            // A correction replaces the fill it corrects.
            if let Some((sym, old_qty)) = recorded.get(old).copied() {
                *positions.entry(sym.to_string()).or_default() -= old_qty;
            }
            r.corrections.push((old.to_string(), e.exec_id.clone()));
        } else {
            r.new_executions.push(e.exec_id.clone());
        }
        *positions.entry(e.symbol.clone()).or_default() += qty;
        seen.insert(e.exec_id.as_str());
        by_base.insert(base, e.exec_id.as_str());
        recorded.insert(e.exec_id.as_str(), (e.symbol.as_str(), qty));
    }

    // Only a live stop protects anything; one IBKR can't describe may still sell, so it counts.
    let live = |o: &BrokerOrder| matches!(o.status, Status::Working | Status::Unknown);
    let is_stop = |o: &&BrokerOrder| o.side == Side::Sell && o.order_type == "STP" && live(o);
    // IBKR lists a bracket's stop for the bracket's full size as soon as the entry is sent. It
    // can't sell before the entry fills, and Doc 5 resizes it when the entry finishes, so while
    // its entry may still fill it counts as cover, never as excess.
    let entry_live: HashSet<i32> = snap
        .open
        .iter()
        .filter(|o| live(o))
        .map(|o| o.order_id)
        .collect();
    let mut symbols: Vec<&String> = positions
        .keys()
        .chain(snap.positions.keys())
        .chain(ledger.yours.keys())
        .chain(snap.open.iter().filter(is_stop).map(|o| &o.symbol))
        .collect();
    symbols.sort();
    symbols.dedup();
    for s in symbols {
        let yours = ledger.yours.get(s).copied().unwrap_or_default();
        let expected = positions.get(s).copied().unwrap_or_default() + yours;
        let theirs = snap.positions.get(s).copied().unwrap_or_default();
        if expected != theirs {
            r.position_mismatches.push((s.clone(), expected, theirs));
        }
        // Each bracket has one stop, so the bot's working stops should add up to exactly the
        // bot's shares at IBKR: IBKR's position less the shares you marked as yours.
        let bots = theirs - yours;
        let (mut firm, mut waiting) = (Decimal::ZERO, Decimal::ZERO);
        for o in snap.open.iter().filter(is_stop).filter(|o| &o.symbol == s) {
            let unfilled = o.total_quantity - o.filled;
            if o.parent_id.is_some_and(|p| entry_live.contains(&p)) {
                waiting += unfilled;
            } else {
                firm += unfilled;
            }
        }
        if firm + waiting < bots {
            r.missing_stops.push(s.clone());
        } else if firm > bots {
            // A stop for shares the bot no longer holds would sell yours, or sell short.
            r.oversized_stops.push(s.clone());
        }
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn intent(id: &str, state: Saved) -> Intent {
        Intent {
            intent_id: id.into(),
            symbol: "AAPL".into(),
            side: Side::Buy,
            qty: d("10"),
            state,
            protective_stop: false,
            parent: None,
            saved_ms: 0,
        }
    }

    fn order(
        id: i32,
        r: &str,
        side: Side,
        kind: &str,
        status: Status,
        total: &str,
        filled: &str,
    ) -> BrokerOrder {
        BrokerOrder {
            order_id: id,
            order_ref: r.into(),
            symbol: "AAPL".into(),
            side,
            order_type: kind.into(),
            status,
            total_quantity: d(total),
            filled: d(filled),
            parent_id: None,
        }
    }

    fn exec(id: &str, r: &str, side: Side, shares: &str) -> BrokerExecution {
        BrokerExecution {
            exec_id: id.into(),
            order_ref: r.into(),
            symbol: "AAPL".into(),
            side,
            shares: d(shares),
        }
    }

    fn verdict(r: &Report, id: &str) -> Verdict {
        r.verdicts.iter().find(|(i, _)| i == id).unwrap().1.clone()
    }

    #[test]
    fn an_unconfirmed_entry_is_never_resent() {
        let r = reconcile(
            &[intent("e1", Saved::Unconfirmed)],
            &Ledger::default(),
            &Snapshot::default(),
        );
        assert_eq!(verdict(&r, "e1"), Verdict::NeverSent);
    }

    #[test]
    fn an_open_order_wins_over_a_completed_one_with_the_same_ref() {
        // Whichever list IBKR fills first, a live order must not be taken for a finished one.
        let live = order(11, "s1", Side::Sell, "STP", Status::Working, "10", "0");
        let done = order(11, "s1", Side::Sell, "STP", Status::Cancelled, "10", "0");
        let snap = Snapshot {
            open: vec![live],
            completed: vec![done],
            ..Snapshot::default()
        };
        let r = reconcile(&[intent("s1", Saved::Working)], &Ledger::default(), &snap);
        assert_eq!(verdict(&r, "s1"), Verdict::Working);
    }

    #[test]
    fn a_working_order_ibkr_does_not_know_is_missing() {
        let r = reconcile(
            &[intent("e1", Saved::Working)],
            &Ledger::default(),
            &Snapshot::default(),
        );
        assert_eq!(verdict(&r, "e1"), Verdict::Missing);
    }

    #[test]
    fn a_fill_while_down_is_recorded_and_protected() {
        let snap = Snapshot {
            open: vec![order(
                12,
                "s1",
                Side::Sell,
                "STP",
                Status::Working,
                "10",
                "0",
            )],
            completed: vec![order(10, "e1", Side::Buy, "LMT", Status::Filled, "0", "10")],
            executions: vec![exec("0001f4e8.57427bc1.01.01", "e1", Side::Buy, "10")],
            positions: HashMap::from([("AAPL".to_string(), d("10"))]),
            ..Snapshot::default()
        };
        let intents = [intent("e1", Saved::Working), intent("s1", Saved::Working)];
        let r = reconcile(&intents, &Ledger::default(), &snap);
        assert_eq!(verdict(&r, "e1"), Verdict::Filled { filled: d("10") });
        assert_eq!(verdict(&r, "s1"), Verdict::Working);
        assert_eq!(
            r.new_executions,
            vec!["0001f4e8.57427bc1.01.01".to_string()]
        );
        assert!(r.position_mismatches.is_empty());
        assert!(r.missing_stops.is_empty());
        assert!(r.unknown_orders.is_empty());
    }

    #[test]
    fn a_completed_order_reports_the_unfilled_part_as_its_total() {
        let snap = Snapshot {
            completed: vec![order(
                10,
                "e1",
                Side::Buy,
                "LMT",
                Status::Cancelled,
                "400",
                "600",
            )],
            ..Snapshot::default()
        };
        let r = reconcile(&[intent("e1", Saved::Working)], &Ledger::default(), &snap);
        assert_eq!(
            verdict(&r, "e1"),
            Verdict::PartFilledThenCancelled {
                filled: d("600"),
                ordered: d("1000")
            }
        );
    }

    #[test]
    fn a_correction_replaces_the_fill_and_a_repeat_is_ignored() {
        let ledger = Ledger {
            executions: HashMap::from([(
                "0001f4e8.57427bc1.01.01".to_string(),
                ("AAPL".to_string(), d("100")),
            )]),
            positions: HashMap::from([("AAPL".to_string(), d("100"))]),
            ..Ledger::default()
        };
        let snap = Snapshot {
            open: vec![order(
                12,
                "s1",
                Side::Sell,
                "STP",
                Status::Working,
                "100",
                "0",
            )],
            executions: vec![
                exec("0001f4e8.57427bc1.01.01", "e1", Side::Buy, "100"),
                exec("0001f4e8.57427bc1.01.02", "e1", Side::Buy, "100"),
            ],
            positions: HashMap::from([("AAPL".to_string(), d("100"))]),
            ..Snapshot::default()
        };
        let r = reconcile(&[intent("s1", Saved::Working)], &ledger, &snap);
        assert_eq!(r.duplicates, 1);
        assert_eq!(
            r.corrections,
            vec![(
                "0001f4e8.57427bc1.01.01".to_string(),
                "0001f4e8.57427bc1.01.02".to_string()
            )]
        );
        assert!(r.new_executions.is_empty());
        assert!(
            r.position_mismatches.is_empty(),
            "{:?}",
            r.position_mismatches
        );
    }

    #[test]
    fn manual_orders_mismatches_and_unprotected_positions_are_reported() {
        let snap = Snapshot {
            open: vec![
                order(500, "", Side::Buy, "LMT", Status::Working, "5", "0"),
                order(12, "s1", Side::Sell, "STP", Status::Working, "6", "0"),
            ],
            positions: HashMap::from([("AAPL".to_string(), d("10"))]),
            ..Snapshot::default()
        };
        let ledger = Ledger {
            positions: HashMap::from([("AAPL".to_string(), d("6"))]),
            ..Ledger::default()
        };
        let r = reconcile(&[intent("s1", Saved::Working)], &ledger, &snap);
        assert_eq!(r.unknown_orders, vec![500]);
        assert_eq!(
            r.position_mismatches,
            vec![("AAPL".to_string(), d("6"), d("10"))]
        );
        assert_eq!(r.missing_stops, vec!["AAPL".to_string()]);
    }

    #[test]
    fn a_stop_left_after_a_manual_close_is_reported() {
        // You sold the shares on your phone; the bracket's GTC stop is still working.
        let snap = Snapshot {
            open: vec![order(
                12,
                "s1",
                Side::Sell,
                "STP",
                Status::Working,
                "10",
                "0",
            )],
            ..Snapshot::default()
        };
        let ledger = Ledger {
            positions: HashMap::from([("AAPL".to_string(), d("10"))]),
            ..Ledger::default()
        };
        let r = reconcile(&[intent("s1", Saved::Working)], &ledger, &snap);
        assert_eq!(r.oversized_stops, vec!["AAPL".to_string()]);
        assert_eq!(
            r.position_mismatches,
            vec![("AAPL".to_string(), d("10"), d("0"))]
        );
        assert!(r.missing_stops.is_empty());

        // Both sides agree the position is gone, but its stop was never cancelled.
        let r = reconcile(&[intent("s1", Saved::Working)], &Ledger::default(), &snap);
        assert_eq!(r.oversized_stops, vec!["AAPL".to_string()]);
        assert!(r.position_mismatches.is_empty());
    }

    #[test]
    fn a_stop_counts_only_its_unfilled_shares() {
        let snap = Snapshot {
            open: vec![order(
                12,
                "s1",
                Side::Sell,
                "STP",
                Status::Working,
                "10",
                "4",
            )],
            positions: HashMap::from([("AAPL".to_string(), d("6"))]),
            ..Snapshot::default()
        };
        let ledger = Ledger {
            positions: HashMap::from([("AAPL".to_string(), d("6"))]),
            ..Ledger::default()
        };
        let r = reconcile(&[intent("s1", Saved::Working)], &ledger, &snap);
        assert!(r.missing_stops.is_empty() && r.oversized_stops.is_empty());
        assert!(r.position_mismatches.is_empty());
    }

    #[test]
    fn exec_base_drops_only_the_last_segment() {
        assert_eq!(exec_base("0001f4e8.57427bc1.01.01"), "0001f4e8.57427bc1.01");
        assert_eq!(
            exec_base("0001f4e8.57427bc1.01.01.02"),
            "0001f4e8.57427bc1.01.01"
        );
        assert_eq!(exec_base("nodots"), "nodots");
    }

    // ---- Stage 4 review: statuses, in-flight orders, late orders, confirmations, your shares

    fn leg(id: &str, state: Saved, parent: Option<&str>, saved_ms: i64) -> Intent {
        Intent {
            parent: parent.map(str::to_string),
            saved_ms,
            ..intent(id, state)
        }
    }

    fn child(id: i32, r: &str, kind: &str, status: Status, parent_id: i32) -> BrokerOrder {
        BrokerOrder {
            parent_id: Some(parent_id),
            ..order(id, r, Side::Sell, kind, status, "10", "0")
        }
    }

    #[test]
    fn every_ibapi_status_maps_to_one_of_ours() {
        use OrderStatusKind as K;
        let cases = [
            (K::ApiPending, Status::Unknown, Status::Unknown),
            (K::PendingSubmit, Status::Working, Status::Working),
            (K::PendingCancel, Status::Working, Status::Working),
            (K::PreSubmitted, Status::Working, Status::Working),
            (K::Submitted, Status::Working, Status::Working),
            (K::ApiCancelled, Status::Working, Status::Cancelled),
            (K::Cancelled, Status::Cancelled, Status::Cancelled),
            (K::Filled, Status::Filled, Status::Filled),
            (K::Inactive, Status::Inactive, Status::Inactive),
            (
                K::Unknown("WarnState".into()),
                Status::Unknown,
                Status::Unknown,
            ),
        ];
        for (kind, open, completed) in cases {
            assert_eq!(
                status_of(&kind, List::Open),
                open,
                "{kind:?} in the open list"
            );
            assert_eq!(
                status_of(&kind, List::Completed),
                completed,
                "{kind:?} in the completed list"
            );
        }
    }

    #[test]
    fn a_status_the_adapter_cannot_read_is_reported_not_guessed() {
        let weird = status_of(&OrderStatusKind::Unknown("WarnState".into()), List::Open);
        let snap = Snapshot {
            open: vec![order(12, "s1", Side::Sell, "STP", weird, "10", "0")],
            ..Snapshot::default()
        };
        let r = reconcile(&[intent("s1", Saved::Working)], &Ledger::default(), &snap);
        assert_eq!(verdict(&r, "s1"), Verdict::Unknown);
    }

    #[test]
    fn an_order_still_on_its_way_is_not_judged_in_a_periodic_check() {
        let snap = Snapshot {
            started_ms: 100_000,
            ..Snapshot::default()
        };
        let young = [leg("e1", Saved::Unconfirmed, None, 100_000 - 59_999)];
        let old = [leg("e1", Saved::Unconfirmed, None, 100_000 - 60_000)];
        let r = reconcile_periodic(&young, &Ledger::default(), &snap, 60_000);
        assert_eq!(verdict(&r, "e1"), Verdict::InFlight);
        let r = reconcile_periodic(&old, &Ledger::default(), &snap, 60_000);
        assert_eq!(verdict(&r, "e1"), Verdict::NeverSent);
        // After a restart nothing is in flight, so even a young intent is judged.
        let r = reconcile(&young, &Ledger::default(), &snap);
        assert_eq!(verdict(&r, "e1"), Verdict::NeverSent);
    }

    #[test]
    fn a_late_entry_with_no_fills_is_cancelled_and_its_children_are_left_to_ibkr() {
        let snap = Snapshot {
            open: vec![
                order(10, "e1", Side::Buy, "LMT", Status::Working, "10", "0"),
                child(11, "t1", "LMT", Status::Working, 10),
                child(12, "s1", "STP", Status::Working, 10),
            ],
            ..Snapshot::default()
        };
        let intents = [
            leg("e1", Saved::NeverSent, None, 0),
            leg("t1", Saved::NeverSent, Some("e1"), 0),
            leg("s1", Saved::NeverSent, Some("e1"), 0),
        ];
        let r = reconcile(&intents, &Ledger::default(), &snap);
        assert_eq!(verdict(&r, "e1"), Verdict::LateCancel);
        // Never cancelled directly: if the entry fills before the cancel lands, they protect it.
        assert_eq!(verdict(&r, "t1"), Verdict::LateAdopt);
        assert_eq!(verdict(&r, "s1"), Verdict::LateAdopt);
    }

    #[test]
    fn a_late_entry_that_filled_is_kept_with_its_stop() {
        let snap = Snapshot {
            open: vec![
                child(11, "t1", "LMT", Status::Working, 10),
                child(12, "s1", "STP", Status::Working, 10),
            ],
            completed: vec![order(10, "e1", Side::Buy, "LMT", Status::Filled, "0", "10")],
            executions: vec![exec("0001f4e8.57427bc1.01.01", "e1", Side::Buy, "10")],
            positions: HashMap::from([("AAPL".to_string(), d("10"))]),
            ..Snapshot::default()
        };
        let intents = [
            leg("e1", Saved::NeverSent, None, 0),
            leg("t1", Saved::NeverSent, Some("e1"), 0),
            leg("s1", Saved::NeverSent, Some("e1"), 0),
        ];
        let r = reconcile(&intents, &Ledger::default(), &snap);
        assert_eq!(verdict(&r, "e1"), Verdict::LateAdopt);
        assert_eq!(verdict(&r, "s1"), Verdict::LateAdopt);
        assert_eq!(r.new_executions.len(), 1);
        assert!(r.position_mismatches.is_empty() && r.missing_stops.is_empty());
    }

    #[test]
    fn a_late_entry_seen_only_through_its_execution_is_kept() {
        // The order is working with a partial fill IBKR hasn't counted yet; the execution shows it.
        let snap = Snapshot {
            open: vec![order(
                10,
                "e1",
                Side::Buy,
                "LMT",
                Status::Working,
                "10",
                "0",
            )],
            executions: vec![exec("0001f4e8.57427bc1.01.01", "e1", Side::Buy, "3")],
            ..Snapshot::default()
        };
        let r = reconcile(
            &[leg("e1", Saved::NeverSent, None, 0)],
            &Ledger::default(),
            &snap,
        );
        assert_eq!(verdict(&r, "e1"), Verdict::LateAdopt);
    }

    #[test]
    fn a_never_sent_order_that_is_still_absent_stays_never_sent() {
        let r = reconcile(
            &[leg("e1", Saved::NeverSent, None, 0)],
            &Ledger::default(),
            &Snapshot::default(),
        );
        assert_eq!(verdict(&r, "e1"), Verdict::NeverSent);
    }

    #[test]
    fn a_difference_counts_only_when_the_next_snapshot_agrees_and_nothing_filled() {
        let mismatch = |ours: &str, theirs: &str| Report {
            position_mismatches: vec![("AAPL".to_string(), d(ours), d(theirs))],
            ..Report::default()
        };
        let none = HashSet::new();
        let aapl = HashSet::from(["AAPL".to_string()]);
        assert_eq!(
            confirmed_mismatches(&mismatch("6", "10"), &mismatch("6", "10"), &none).len(),
            1
        );
        // A fill between the snapshots: look again rather than suspend.
        assert!(confirmed_mismatches(&mismatch("6", "10"), &mismatch("6", "10"), &aapl).is_empty());
        // Gone at the second look, or different figures: not confirmed.
        assert!(confirmed_mismatches(&mismatch("6", "10"), &Report::default(), &none).is_empty());
        assert!(
            confirmed_mismatches(&mismatch("6", "10"), &mismatch("10", "10"), &none).is_empty()
        );
        assert!(confirmed_mismatches(&Report::default(), &mismatch("6", "10"), &none).is_empty());
    }

    #[test]
    fn your_own_shares_are_expected_at_ibkr_and_never_covered_by_the_bots_stops() {
        let ledger = Ledger {
            positions: HashMap::from([("AAPL".to_string(), d("10"))]),
            yours: HashMap::from([("AAPL".to_string(), d("5"))]),
            ..Ledger::default()
        };
        let with_stop = |shares: &str| Snapshot {
            open: vec![order(
                12,
                "s1",
                Side::Sell,
                "STP",
                Status::Working,
                shares,
                "0",
            )],
            positions: HashMap::from([("AAPL".to_string(), d("15"))]),
            ..Snapshot::default()
        };
        let intents = [intent("s1", Saved::Working)];
        let r = reconcile(&intents, &ledger, &with_stop("10"));
        assert!(
            r.position_mismatches.is_empty(),
            "{:?}",
            r.position_mismatches
        );
        assert!(r.missing_stops.is_empty() && r.oversized_stops.is_empty());
        // A stop for 15 would sell your 5 shares too.
        let r = reconcile(&intents, &ledger, &with_stop("15"));
        assert_eq!(r.oversized_stops, vec!["AAPL".to_string()]);
        // A stop for 5 leaves 5 of the bot's shares unprotected.
        let r = reconcile(&intents, &ledger, &with_stop("5"));
        assert_eq!(r.missing_stops, vec!["AAPL".to_string()]);
        // Without your shares on record, IBKR's 15 is a difference.
        let r = reconcile(
            &intents,
            &Ledger {
                yours: HashMap::new(),
                ..ledger.clone()
            },
            &with_stop("10"),
        );
        assert_eq!(
            r.position_mismatches,
            vec![("AAPL".to_string(), d("10"), d("15"))]
        );
    }

    #[test]
    fn a_bracket_stop_waiting_for_its_entry_is_cover_not_excess() {
        // IBKR lists a bracket's stop for the bracket's full size as soon as the entry is sent.
        let stop = || child(12, "s1", "STP", Status::Working, 10);
        let check = |open: Vec<BrokerOrder>, completed: Vec<BrokerOrder>, held: &str| {
            let snap = Snapshot {
                open,
                completed,
                positions: HashMap::from([("AAPL".to_string(), d(held))]),
                ..Snapshot::default()
            };
            let ledger = Ledger {
                positions: HashMap::from([("AAPL".to_string(), d(held))]),
                ..Ledger::default()
            };
            let r = reconcile(&[intent("s1", Saved::Working)], &ledger, &snap);
            (r.missing_stops.is_empty(), r.oversized_stops.is_empty())
        };
        let entry =
            |status: Status, filled: &str| order(10, "e1", Side::Buy, "LMT", status, "10", filled);
        // The entry is working with nothing filled, or part filled: the stop is neither.
        assert_eq!(
            check(vec![entry(Status::Working, "0"), stop()], vec![], "0"),
            (true, true)
        );
        assert_eq!(
            check(vec![entry(Status::Working, "4"), stop()], vec![], "4"),
            (true, true)
        );
        // An entry in a status the adapter can't read may still fill, so it counts as working.
        assert_eq!(
            check(vec![entry(Status::Unknown, "0"), stop()], vec![], "0"),
            (true, true)
        );
        // The entry finished with 4 shares and the stop still sells 10: now it is excess.
        let done = entry(Status::Cancelled, "4");
        assert_eq!(check(vec![stop()], vec![done], "4"), (true, false));
        // A stop IBKR lists as cancelled protects nothing.
        let dead = order(13, "s1", Side::Sell, "STP", Status::Cancelled, "10", "0");
        assert_eq!(check(vec![dead], vec![], "10"), (false, true));
    }
}
