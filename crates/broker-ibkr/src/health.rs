//! The adapter's view of its Gateway, kept up to date from the message codes (Doc 8, 8.9) and the checks at
//! every connect (8.3). Pure: [`Health::apply`] takes one code's response and says what the adapter must do.
//!
//! Entries may go only while the link is up, the settings check found nothing, and no order bug was seen
//! (a duplicate id, an off-tick price: a mistake of ours that stops the account's entries until someone looks).
//! Exits, stops and cancels need only the link: a suspended account still protects and leaves what it holds.

use crate::codes::Response;
use crate::connect::Refusal;
use crate::settings::Problem;
use domain::IntentId;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Health {
    /// The adapter is connected to Gateway and Gateway to IBKR's servers.
    pub link_up: bool,
    /// The market data farm is connected: quotes are fresh.
    pub data_farm_up: bool,
    /// The historical data farm is connected: backfills may go.
    pub history_farm_up: bool,
    /// What the last settings check found (8.3).
    pub settings: Vec<Problem>,
    /// Message codes that mean we sent something malformed (103, 105, 110, 404).
    pub order_bugs: Vec<i32>,
    /// How many times something has made the order state uncertain since the start: each one asks for a
    /// reconciliation (8.8).
    pub reconcile_requests: u64,
    /// Set when the hello check after a reconnect failed: a different login, or an older Gateway. Nothing goes
    /// until a later check passes.
    pub refused: Option<Refusal>,
    /// What IBKR said about our own orders that it rejected or called malformed, oldest first (8.9: "Record the
    /// rejection, alert"). The last [`REJECTIONS_KEPT`] are kept.
    pub rejections: Vec<Rejection>,
}

/// How many rejections [`Health`] keeps.
pub const REJECTIONS_KEPT: usize = 50;

/// One message code about one of our orders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejection {
    pub intent: IntentId,
    pub order_id: i32,
    pub code: i32,
    pub text: String,
}

/// What the adapter does after a code, beyond updating [`Health`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Then {
    Nothing,
    /// Match every intent against IBKR's snapshots again (8.8).
    Reconcile,
    /// The connection was reset or reopened: read the hello and the settings again, then reconcile (8.3: the
    /// settings are checked at every connect).
    Recheck,
    /// Find out what happened to one order: fetch the snapshots and reconcile.
    ReconcileOrder,
}

impl Health {
    /// A fresh connection that has passed its hello check, with what its settings check found.
    pub fn connected(settings: Vec<Problem>) -> Self {
        Health {
            link_up: true,
            data_farm_up: true,
            history_farm_up: true,
            settings,
            order_bugs: Vec::new(),
            reconcile_requests: 0,
            refused: None,
            rejections: Vec::new(),
        }
    }

    pub fn entries_allowed(&self) -> bool {
        self.why_no_entries().is_none()
    }

    pub fn exits_allowed(&self) -> bool {
        self.why_no_exits().is_none()
    }

    /// Why nothing at all can go, or `None` when exits, stops and cancels can.
    pub fn why_no_exits(&self) -> Option<String> {
        if let Some(r) = &self.refused {
            Some(format!("the connection check failed: {r}"))
        } else if !self.link_up {
            Some("IB Gateway is not connected to IBKR".into())
        } else {
            None
        }
    }

    /// Why entries can't go, in words, or `None` when they can.
    pub fn why_no_entries(&self) -> Option<String> {
        if let Some(why) = self.why_no_exits() {
            Some(why)
        } else if !self.settings.is_empty() {
            Some(format!(
                "IB Gateway's settings need changing: {:?}",
                self.settings
            ))
        } else if !self.order_bugs.is_empty() {
            Some(format!(
                "IBKR refused a malformed order (codes {:?}); entries stay stopped until it is looked at",
                self.order_bugs
            ))
        } else {
            None
        }
    }

    /// Records what IBKR said about one of our orders.
    pub fn reject(&mut self, r: Rejection) {
        if self.rejections.len() >= REJECTIONS_KEPT {
            self.rejections.remove(0);
        }
        self.rejections.push(r);
    }

    /// Applies one code's response (from [`crate::codes::classify`]).
    pub fn apply(&mut self, code: i32, r: Response) -> Then {
        use Response::*;
        match r {
            LinkDown => {
                self.link_up = false;
                Then::Nothing
            }
            ResubscribeAll | LinkRestored => {
                self.link_up = true;
                self.reconcile_requests += 1;
                Then::Reconcile
            }
            Reconnect => {
                self.link_up = true;
                self.reconcile_requests += 1;
                Then::Recheck
            }
            ResyncAll => {
                self.reconcile_requests += 1;
                Then::Reconcile
            }
            ReconcileOrder => {
                self.reconcile_requests += 1;
                Then::ReconcileOrder
            }
            OrderBug => {
                if !self.order_bugs.contains(&code) {
                    self.order_bugs.push(code);
                }
                Then::Nothing
            }
            ConnectRetry => {
                self.link_up = false;
                Then::Nothing
            }
            DataFarmDown => {
                self.data_farm_up = false;
                Then::Nothing
            }
            DataFarmUp => {
                self.data_farm_up = true;
                Then::Nothing
            }
            HistoryFarmDown => {
                self.history_farm_up = false;
                Then::Nothing
            }
            HistoryFarmUp => {
                self.history_farm_up = true;
                Then::Nothing
            }
            // Logged and alerted by the caller; nothing about the link or the orders changes.
            Ignore | Warning | SlowDown | HistoryBackoff | HistoryError | DataUnavailable
            | LineBudgetExceeded | UnknownContract | OrderRejected | ClientIdInUse | Unknown => {
                Then::Nothing
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codes::classify;

    fn after(codes: &[i32]) -> (Health, Vec<Then>) {
        let mut h = Health::connected(vec![]);
        let thens = codes.iter().map(|&c| h.apply(c, classify(c, ""))).collect();
        (h, thens)
    }

    #[test]
    fn a_fresh_connection_with_good_settings_allows_entries() {
        let h = Health::connected(vec![]);
        assert!(h.entries_allowed() && h.exits_allowed());
        assert_eq!(h.why_no_entries(), None);
    }

    #[test]
    fn a_settings_difference_stops_entries_but_not_exits() {
        let h = Health::connected(vec![Problem::ReadOnlyApi]);
        assert!(!h.entries_allowed());
        assert!(h.exits_allowed());
        assert!(h.why_no_entries().unwrap().contains("ReadOnlyApi"));
    }

    #[test]
    fn a_lost_link_stops_everything_until_it_is_back() {
        let (h, thens) = after(&[1100]);
        assert!(!h.entries_allowed() && !h.exits_allowed());
        assert_eq!(thens, [Then::Nothing]);
        for back in [1101, 1102] {
            let (h, thens) = after(&[1100, back]);
            assert!(h.entries_allowed(), "{back}");
            assert_eq!(thens[1], Then::Reconcile, "{back}");
            assert_eq!(h.reconcile_requests, 1);
        }
        let (h, _) = after(&[2110]);
        assert!(!h.link_up);
        let (h, _) = after(&[504]);
        assert!(!h.link_up);
    }

    #[test]
    fn a_reset_socket_rechecks_the_settings() {
        for code in [1300, -8] {
            let (h, thens) = after(&[1100, code]);
            assert_eq!(thens[1], Then::Recheck, "{code}");
            assert!(h.link_up);
        }
    }

    #[test]
    fn a_stream_that_fell_behind_asks_for_a_reconciliation() {
        let (h, thens) = after(&[-6, -7]);
        assert_eq!(thens, [Then::Reconcile, Then::Reconcile]);
        assert_eq!(h.reconcile_requests, 2);
        assert!(h.entries_allowed());
    }

    #[test]
    fn an_order_bug_stops_entries_and_is_named_once() {
        let (h, thens) = after(&[103, 110, 103]);
        assert_eq!(thens, [Then::Nothing; 3]);
        assert_eq!(h.order_bugs, [103, 110]);
        assert!(!h.entries_allowed());
        assert!(h.exits_allowed());
        for code in [105, 404] {
            assert!(!after(&[code]).0.entries_allowed(), "{code}");
        }
    }

    #[test]
    fn a_cancelled_order_is_looked_up() {
        for code in [202, 135, 161, 10147, 10148] {
            assert_eq!(after(&[code]).1, [Then::ReconcileOrder], "{code}");
        }
    }

    #[test]
    fn a_failed_recheck_stops_everything() {
        let mut h = Health::connected(vec![]);
        h.refused = Some(Refusal::OldGateway {
            have: 200,
            need: 219,
        });
        assert!(!h.entries_allowed() && !h.exits_allowed());
        assert!(h.why_no_exits().unwrap().contains("server version 200"));
    }

    #[test]
    fn only_the_latest_rejections_are_kept() {
        let mut h = Health::connected(vec![]);
        for n in 0..=REJECTIONS_KEPT {
            h.reject(Rejection {
                intent: IntentId::from_u128(1),
                order_id: n as i32,
                code: 201,
                text: String::new(),
            });
        }
        assert_eq!(h.rejections.len(), REJECTIONS_KEPT);
        assert_eq!(h.rejections[0].order_id, 1);
        assert_eq!(
            h.rejections.last().unwrap().order_id,
            REJECTIONS_KEPT as i32
        );
        // Entries and exits don't depend on it: the order bug codes stop entries on their own.
        assert!(h.entries_allowed() && h.exits_allowed());
    }

    #[test]
    fn farms_come_and_go_without_touching_the_link() {
        let (h, _) = after(&[2103, 2105]);
        assert!(!h.data_farm_up && !h.history_farm_up && h.link_up && h.entries_allowed());
        let (h, _) = after(&[2103, 2105, 2104, 2106]);
        assert!(h.data_farm_up && h.history_farm_up);
    }

    #[test]
    fn warnings_and_rejections_change_nothing() {
        let (h, thens) = after(&[2109, 2107, 201, 100, 162, 354, 200, 326, 777]);
        assert_eq!(h, Health::connected(vec![]));
        assert!(thens.iter().all(|t| *t == Then::Nothing));
    }
}
