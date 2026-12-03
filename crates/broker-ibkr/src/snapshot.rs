//! IBKR's orders, executions and positions as the reconciliation reads them (Doc 8, 8.8), and the map from
//! ibapi's order statuses to ours. The rules that judge a snapshot are the engine's (`engine::reconcile`, B62);
//! what is here is the adapter's edge: it is the only place that reads ibapi's status type.

pub use ibapi::orders::OrderStatusKind;
use rust_decimal::Decimal;
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Buy,
    Sell,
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

/// The part of an execution id before its final period: a correction keeps it.
pub fn exec_base(id: &str) -> &str {
    id.rsplit_once('.').map_or(id, |(base, _)| base)
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn exec_base_drops_only_the_last_segment() {
        assert_eq!(exec_base("0001f4e8.57427bc1.01.01"), "0001f4e8.57427bc1.01");
        assert_eq!(
            exec_base("0001f4e8.57427bc1.01.01.02"),
            "0001f4e8.57427bc1.01.01"
        );
        assert_eq!(exec_base("nodots"), "nodots");
    }
}
