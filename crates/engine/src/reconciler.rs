//! The reconciliation of a Paper or Live account with IBKR (Doc 8, 8.8; PORT-2; Stage 5, B62): when a check is
//! due, and what one check concludes from IBKR's snapshot and cash figure.
//!
//! * **When** ([`Timetable`]): at startup, after every reconnect (the adapter counts those in
//!   `Health::reconcile_requests`), when the database is back, at the close, and every 5 minutes. Nothing is due
//!   while the link to IBKR is down or the database can't be written, because a check could neither read IBKR nor
//!   save what it found.
//! * **What** ([`Reconciler::judge`]): Stage 4's rules in [`crate::reconcile`] give a verdict for every saved
//!   intent. A verdict that can be acted on becomes an [`Action`] for the account's desk (record a fill, mark an
//!   order never sent, re-create a missing stop). One that can't becomes a [`Difference`], which suspends the
//!   account's entries and alerts you ([`Round::status`], [`Round::unexpected`]).
//! * **Positions** differ only once a second look, [`SECOND_LOOK_MS`] later, shows the same figures and no fill
//!   for that stock came in between: one snapshot is several requests, and a fill between IBKR's replies can make
//!   it disagree with itself.
//! * **Cash** differs only when it is over USD 25 in two checks in a row with no fill or conversion between them
//!   ([`crate::cash`]). Each round also says what entries may spend: the lower of the ledger and IBKR (CAP-4).
//!
//! Everything here is pure: the caller reads IBKR ([`look`]) and hands the result in, so every check can be
//! replayed.
//!
//! Choices of mine, where the blueprint is silent: the second look comes 5 seconds after the first ("a few
//! seconds"); a missing or oversized stop is first an action with an alert, and a difference only if the next
//! check finds it again; IBKR holding shares of a stock the bot holds none of raises "Unexpected" instead of a
//! reconciliation difference (Doc 5 lists both triggers and not which position difference is which).

use crate::bot::Trigger;
use crate::cash::{BrokerCash, CashBlock, cash_difference, usd_for_entries};
use crate::reconcile::{
    self, Intent, Ledger, Report, Saved, Snapshot, Verdict, confirmed_mismatches,
};
use broker_ibkr::adapter::IbkrAdapter;
use broker_ibkr::env::IbkrEnv;
use broker_ibkr::gateway::Gateway;
use chrono::NaiveDate;
use ops::Millis;
use ops::health::Status;
use rust_decimal::Decimal;
use std::collections::{BTreeSet, HashSet};

/// A check at least this often during the day (PORT-2).
pub const PERIOD_MS: Millis = 300_000;
/// During trading, an intent saved less than this long before a check may still be on its way to IBKR (8.8).
pub const GRACE_MS: i64 = 60_000;
/// How long after a snapshot that shows a position difference the second one is taken.
pub const SECOND_LOOK_MS: Millis = 5_000;
/// A cash difference under this, in USD, is not one (8.8).
pub const CASH_TOLERANCE_USD: Decimal = Decimal::from_parts(25, 0, 0, false, 0);
/// IBKR's cash figure counts for this long (8.8: nothing is spent on a figure older than 10 minutes).
pub const CASH_MAX_AGE_MS: i64 = 600_000;

/// Why a check runs. The database keeps it with the run (`trd.ReconciliationRun.TriggerType`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    Startup,
    Reconnect,
    Periodic,
    Close,
    DatabaseBack,
    Manual,
}

impl Why {
    pub fn db_name(self) -> &'static str {
        match self {
            Why::Startup => "STARTUP",
            Why::Reconnect => "RECONNECT",
            Why::Periodic => "PERIODIC",
            Why::Close => "EOD",
            Why::DatabaseBack => "RESUME",
            Why::Manual => "MANUAL",
        }
    }
}

/// What the timetable looks at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Facts {
    /// The adapter's link to IBKR is up and its connection check passed.
    pub link_up: bool,
    /// The adapter's count of events that made the order state uncertain.
    pub reconcile_requests: u64,
    /// The database takes writes.
    pub database_ok: bool,
    /// The latest session whose close has passed, if any.
    pub closed_session: Option<NaiveDate>,
}

/// When the next check is due. Times are milliseconds on the monotonic clock.
#[derive(Debug, Clone, Default)]
pub struct Timetable {
    last: Option<Millis>,
    requests_seen: u64,
    database_was_down: bool,
    closed: Option<NaiveDate>,
    asked: bool,
    again: Option<(Millis, Why)>,
    /// After a check that couldn't read IBKR: nothing is due before this.
    wait_until: Option<Millis>,
}

impl Timetable {
    pub fn new() -> Timetable {
        Timetable::default()
    }

    /// You asked for a check from the reconciliation screen.
    pub fn ask(&mut self) {
        self.asked = true;
    }

    /// The check that is due now, if one is. Call it on every tick: it also notes a database outage, so the
    /// check after it is the one "after the database recovers" even if the outage ends between two ticks.
    pub fn due(&mut self, now: Millis, f: &Facts) -> Option<Why> {
        if !f.database_ok {
            self.database_was_down = true;
        }
        if !f.link_up || !f.database_ok {
            return None;
        }
        if self.wait_until.is_some_and(|t| now < t) {
            return None;
        }
        let Some(last) = self.last else {
            return Some(Why::Startup);
        };
        if self.database_was_down {
            Some(Why::DatabaseBack)
        } else if f.reconcile_requests > self.requests_seen {
            Some(Why::Reconnect)
        } else if f.closed_session.is_some() && f.closed_session != self.closed {
            Some(Why::Close)
        } else if self.asked {
            Some(Why::Manual)
        } else if let Some((at, why)) = self.again
            && now >= at
        {
            Some(why)
        } else if now.saturating_sub(last) >= PERIOD_MS {
            Some(Why::Periodic)
        } else {
            None
        }
    }

    /// A check finished and could read IBKR. `f` is what [`due`](Self::due) was given before the check began, so
    /// a reconnect during the check is still seen afterwards.
    pub fn done(&mut self, now: Millis, f: &Facts, round: &Round) {
        self.last = Some(now);
        self.requests_seen = self.requests_seen.max(f.reconcile_requests);
        self.database_was_down = false;
        if f.closed_session.is_some() {
            self.closed = f.closed_session;
        }
        self.asked = false;
        self.again = round
            .look_again
            .then_some((now + SECOND_LOOK_MS, round.why));
    }

    /// A check couldn't read IBKR: nothing is marked done, so whatever made it due still does, and it is tried
    /// again after [`SECOND_LOOK_MS`], not on every tick.
    pub fn failed(&mut self, now: Millis) {
        self.wait_until = Some(now + SECOND_LOOK_MS);
    }
}

/// The kinds of difference the database keeps (`trd.ReconciliationDiff.Kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Position,
    Cash,
    OpenOrder,
    Execution,
    Protection,
}

impl Kind {
    pub fn db_name(self) -> &'static str {
        match self {
            Kind::Position => "POSITION",
            Kind::Cash => "CASH",
            Kind::OpenOrder => "OPEN_ORDER",
            Kind::Execution => "EXECUTION",
            Kind::Protection => "PROTECTION",
        }
    }
}

/// Something the books and IBKR disagree on that the platform can't settle itself. It suspends the account's
/// entries until you resolve it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Difference {
    pub kind: Kind,
    pub symbol: Option<String>,
    pub expected: String,
    pub actual: String,
    /// IBKR holds shares of a stock the bot holds none of: Doc 5's "Unexpected position".
    pub unexpected: bool,
}

/// What the account's desk does after a check. None of these needs you.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// A fill IBKR has and the ledger doesn't: record it, once.
    RecordFill { exec_id: String },
    /// IBKR corrected an execution: the new one replaces the old one in the ledger (8.7).
    ReplaceFill { old: String, new: String },
    /// Saved, never confirmed, and IBKR has no such order: mark it never sent. It is not sent again.
    MarkNeverSent { intent: String },
    /// Saved and never confirmed, but IBKR has it working: it did arrive.
    Confirm { intent: String },
    /// IBKR says the order is finished: filled, cancelled, part filled then cancelled, or rejected.
    Settle { intent: String, verdict: Verdict },
    /// Marked never sent, yet IBKR has it now, an entry that bought nothing: cancel it.
    CancelLate { intent: String },
    /// Marked never sent, yet IBKR has it now, and it protects or holds a fill: keep and track it.
    Adopt { intent: String },
    /// The bot's shares of this stock have no working stop for all of them: re-create it (Doc 5).
    PlaceStop { symbol: String },
    /// The working stops are for more shares than the bot holds: cut them to its shares, or cancel them.
    CutStop { symbol: String },
    /// An open order without one of our references, placed by hand: that stock's entries are suspended.
    BlockStock { symbol: String, order_id: i32 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Ok,
    Mismatch,
    /// IBKR couldn't be read, so nothing is known.
    Failed(String),
}

impl Outcome {
    pub fn db_name(&self) -> &'static str {
        match self {
            Outcome::Ok => "OK",
            Outcome::Mismatch => "MISMATCH",
            Outcome::Failed(_) => "FAILED",
        }
    }
}

/// IBKR's USD beside the ledger's (CAP-4), and what entries may spend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CashView {
    pub ledger_usd: Decimal,
    pub reserved_usd: Decimal,
    pub ibkr: Option<BrokerCash>,
    /// The lower of the two less what is reserved, or why nothing may be spent (Doc 7, R20).
    pub for_entries: Result<Decimal, CashBlock>,
}

/// One check's result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Round {
    pub why: Why,
    pub outcome: Outcome,
    pub report: Option<Report>,
    pub differences: Vec<Difference>,
    pub actions: Vec<Action>,
    /// What you are told, one line each.
    pub alerts: Vec<String>,
    /// A position difference was seen once: look again in [`SECOND_LOOK_MS`].
    pub look_again: bool,
    pub cash: CashView,
}

impl Round {
    /// What the check reports to the health board as `Reconciled`. A difference is Down, which raises the
    /// reconciliation trigger for this account only and keeps it until you resolve it. A check that couldn't
    /// read IBKR reports nothing: the last report goes stale, and the account's state counts as unknown.
    pub fn status(&self) -> Option<Status> {
        match &self.outcome {
            Outcome::Failed(_) => None,
            _ => {
                let lines: Vec<String> = self
                    .differences
                    .iter()
                    .filter(|d| !d.unexpected)
                    .map(Difference::line)
                    .collect();
                Some(if lines.is_empty() {
                    Status::Healthy
                } else {
                    Status::Down(lines.join("; "))
                })
            }
        }
    }

    /// The trigger to raise for a position the bot didn't open (Doc 5: mark it as yours, or close it).
    pub fn unexpected(&self) -> Option<Trigger> {
        self.differences
            .iter()
            .any(|d| d.unexpected)
            .then_some(Trigger::Unexpected)
    }
}

impl Difference {
    pub fn line(&self) -> String {
        let what = match self.kind {
            Kind::Position => "position",
            Kind::Cash => "cash",
            Kind::OpenOrder => "order",
            Kind::Execution => "fill",
            Kind::Protection => "stop",
        };
        match &self.symbol {
            Some(s) => format!(
                "{what} {s}: expected {}, IBKR has {}",
                self.expected, self.actual
            ),
            None => format!(
                "{what}: expected {}, IBKR has {}",
                self.expected, self.actual
            ),
        }
    }
}

/// What the platform's own books say when a check runs.
#[derive(Debug, Clone)]
pub struct Books<'a> {
    pub intents: &'a [Intent],
    pub ledger: &'a Ledger,
    pub ledger_usd: Decimal,
    pub reserved_usd: Decimal,
    /// Stocks with a fill applied since the previous check.
    pub filled_since: &'a HashSet<String>,
    /// A fill or a currency conversion moved cash since the previous check.
    pub cash_moved_since: bool,
}

/// What IBKR said just now.
#[derive(Debug, Clone)]
pub struct Seen {
    pub snapshot: Result<Snapshot, String>,
    pub cash: Option<BrokerCash>,
}

/// Reads IBKR for one check: the snapshot (open orders first, 8.8), then the cash figure.
pub async fn look<E: IbkrEnv, G: Gateway>(adapter: &IbkrAdapter<E, G>) -> Seen {
    let snapshot = adapter.snapshot().await.map_err(|e| e.to_string());
    let cash = adapter.cash().await.ok().map(|c| BrokerCash {
        usd: c.usd,
        cad: c.cad,
        at_ms: c.at_ms,
    });
    Seen { snapshot, cash }
}

/// What carries over from one check to the next.
#[derive(Debug, Clone, Default)]
pub struct Reconciler {
    /// A report with a position difference, waiting for its second look.
    first: Option<Report>,
    /// (ledger, IBKR) USD at the last check that had a fresh figure.
    last_cash: Option<(Decimal, Decimal)>,
    /// Stops the last check asked the desk to re-create or cut.
    asked_for: BTreeSet<(bool, String)>,
}

impl Reconciler {
    pub fn new() -> Reconciler {
        Reconciler::default()
    }

    /// Judges one look at IBKR. `trading` says the session is open, so an order may be in flight; `now_ms` is
    /// the wall clock, for the age of IBKR's cash figure.
    pub fn judge(
        &mut self,
        why: Why,
        trading: bool,
        books: &Books,
        seen: &Seen,
        now_ms: i64,
    ) -> Round {
        let for_entries = usd_for_entries(
            books.ledger_usd,
            books.reserved_usd,
            seen.cash,
            now_ms,
            CASH_MAX_AGE_MS,
        );
        let mut round = Round {
            why,
            outcome: Outcome::Ok,
            report: None,
            differences: Vec::new(),
            actions: Vec::new(),
            alerts: Vec::new(),
            look_again: false,
            cash: CashView {
                ledger_usd: books.ledger_usd,
                reserved_usd: books.reserved_usd,
                ibkr: seen.cash,
                for_entries,
            },
        };
        let snap = match &seen.snapshot {
            Ok(s) => s,
            Err(e) => {
                round.outcome = Outcome::Failed(e.clone());
                round
                    .alerts
                    .push(format!("The reconciliation couldn't read IBKR: {e}"));
                return round;
            }
        };
        // Nothing is in flight at startup; at any other time during the session an order may be.
        let report = if trading && why != Why::Startup {
            reconcile::reconcile_periodic(books.intents, books.ledger, snap, GRACE_MS)
        } else {
            reconcile::reconcile(books.intents, books.ledger, snap)
        };
        self.orders(books, &report, &mut round);
        self.fills(&report, &mut round);
        self.positions(books, &report, &mut round);
        self.stops(books, &report, &mut round);
        for id in &report.unknown_orders {
            let symbol = snap
                .open
                .iter()
                .find(|o| o.order_id == *id)
                .map(|o| o.symbol.clone())
                .unwrap_or_default();
            round.alerts.push(format!(
                "IBKR has an open order for {symbol} (order id {id}) that the bot didn't place. Entries for \
                 {symbol} are suspended."
            ));
            round.actions.push(Action::BlockStock {
                symbol,
                order_id: *id,
            });
        }
        self.cash(books, seen, &round.cash.for_entries.clone(), &mut round);
        if !round.differences.is_empty() {
            round.outcome = Outcome::Mismatch;
            for d in &round.differences {
                round.alerts.push(format!(
                    "Reconciliation difference, entries suspended for this account: {}",
                    d.line()
                ));
            }
        }
        round.report = Some(report);
        round
    }

    fn orders(&mut self, books: &Books, report: &Report, round: &mut Round) {
        let open_order = |symbol: &str, expected: &str, actual: &str| Difference {
            kind: Kind::OpenOrder,
            symbol: Some(symbol.to_string()),
            expected: expected.to_string(),
            actual: actual.to_string(),
            unexpected: false,
        };
        for (id, verdict) in &report.verdicts {
            let Some(i) = books.intents.iter().find(|i| &i.intent_id == id) else {
                continue;
            };
            let intent = id.clone();
            match verdict {
                Verdict::Working => {
                    if i.state == Saved::Unconfirmed {
                        round.actions.push(Action::Confirm { intent });
                    }
                }
                Verdict::Filled { .. }
                | Verdict::PartFilledThenCancelled { .. }
                | Verdict::Cancelled
                | Verdict::Rejected => {
                    // A stop that is cancelled is no news by itself: IBKR cancels it whenever its take-profit
                    // fills. Shares left without one are found by the stop rule below, which alerts.
                    round.actions.push(Action::Settle {
                        intent,
                        verdict: verdict.clone(),
                    });
                }
                Verdict::NeverSent => {
                    if i.state == Saved::Unconfirmed {
                        round.actions.push(Action::MarkNeverSent { intent });
                    }
                }
                Verdict::InFlight => {}
                Verdict::Missing => round.differences.push(open_order(
                    &i.symbol,
                    &format!("order {id} working"),
                    "no such order",
                )),
                Verdict::Unknown => round.differences.push(open_order(
                    &i.symbol,
                    &format!("order {id} in a status the platform can read"),
                    "a status it can't read, counted as live",
                )),
                Verdict::LateCancel => {
                    round.actions.push(Action::CancelLate { intent });
                    round.differences.push(open_order(
                        &i.symbol,
                        &format!("order {id} never sent"),
                        "it working now; it is being cancelled",
                    ));
                }
                Verdict::LateAdopt => {
                    round.actions.push(Action::Adopt { intent });
                    round.differences.push(open_order(
                        &i.symbol,
                        &format!("order {id} never sent"),
                        "it now, with a fill or protecting one; it is kept",
                    ));
                }
            }
        }
    }

    fn fills(&mut self, report: &Report, round: &mut Round) {
        for (old, new) in &report.corrections {
            round.actions.push(Action::ReplaceFill {
                old: old.clone(),
                new: new.clone(),
            });
        }
        for exec_id in &report.new_executions {
            round.actions.push(Action::RecordFill {
                exec_id: exec_id.clone(),
            });
        }
    }

    fn positions(&mut self, books: &Books, report: &Report, round: &mut Round) {
        if report.position_mismatches.is_empty() {
            self.first = None;
            return;
        }
        let Some(first) = self.first.take() else {
            self.first = Some(report.clone());
            round.look_again = true;
            return;
        };
        let confirmed = confirmed_mismatches(&first, report, books.filled_since);
        for (symbol, ours, theirs) in &confirmed {
            let yours = books.ledger.yours.get(symbol).copied().unwrap_or_default();
            // The bot holds none of it and IBKR holds more than you marked as yours: a position nobody
            // here opened.
            let unexpected = *ours == yours && *theirs > *ours;
            round.differences.push(Difference {
                kind: Kind::Position,
                symbol: Some(symbol.clone()),
                expected: format!("{ours} shares"),
                actual: format!("{theirs} shares"),
                unexpected,
            });
        }
        if report
            .position_mismatches
            .iter()
            .any(|m| !confirmed.contains(m))
        {
            // New, changed, or with a fill in between: this report is the first look at those.
            self.first = Some(report.clone());
            round.look_again = true;
        }
    }

    fn stops(&mut self, books: &Books, report: &Report, round: &mut Round) {
        // Shares IBKR holds that the books give the bot none of are not the bot's to protect: a stop there
        // would sell a position nobody here opened. The position rule reports those.
        let not_the_bots = |s: &String| {
            report.position_mismatches.iter().any(|(sym, ours, _)| {
                sym == s
                    && *ours - books.ledger.yours.get(s).copied().unwrap_or_default()
                        <= Decimal::ZERO
            })
        };
        let mut asked = BTreeSet::new();
        for (missing, symbols) in [
            (true, &report.missing_stops),
            (false, &report.oversized_stops),
        ] {
            for s in symbols {
                if missing && not_the_bots(s) {
                    continue;
                }
                let key = (missing, s.clone());
                if self.asked_for.contains(&key) {
                    round.differences.push(Difference {
                        kind: Kind::Protection,
                        symbol: Some(s.clone()),
                        expected: "working stops for exactly the bot's shares".into(),
                        actual: if missing {
                            "fewer, still, after a new stop was asked for".into()
                        } else {
                            "more, still, after a cut was asked for".into()
                        },
                        unexpected: false,
                    });
                } else if missing {
                    round.alerts.push(format!(
                        "{s} has shares without a working stop at IBKR. The stop is being re-created."
                    ));
                    round.actions.push(Action::PlaceStop { symbol: s.clone() });
                } else {
                    round.alerts.push(format!(
                        "{s} has working stops for more shares than the bot holds. They are being cut."
                    ));
                    round.actions.push(Action::CutStop { symbol: s.clone() });
                }
                asked.insert(key);
            }
        }
        self.asked_for = asked;
    }

    fn cash(
        &mut self,
        books: &Books,
        seen: &Seen,
        for_entries: &Result<Decimal, CashBlock>,
        round: &mut Round,
    ) {
        // Only a figure fresh enough to spend on is compared.
        let (Some(c), Ok(_)) = (seen.cash, for_entries) else {
            self.last_cash = None;
            return;
        };
        let now = (books.ledger_usd, c.usd);
        if let Some(before) = self.last_cash
            && let Some(gap) =
                cash_difference(before, now, books.cash_moved_since, CASH_TOLERANCE_USD)
        {
            round.differences.push(Difference {
                kind: Kind::Cash,
                symbol: None,
                expected: format!("USD {}", books.ledger_usd),
                actual: format!("USD {} (the ledger is USD {gap} above it)", c.usd),
                unexpected: false,
            });
        }
        self.last_cash = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitor::Monitor;
    use crate::reconcile::{BrokerExecution, BrokerOrder, Side};
    use ops::health::{Check, Env};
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

    fn order(id: i32, r: &str, side: Side, kind: &str, status: reconcile::Status) -> BrokerOrder {
        BrokerOrder {
            order_id: id,
            order_ref: r.into(),
            symbol: "AAPL".into(),
            side,
            order_type: kind.into(),
            status,
            total_quantity: d("10"),
            filled: d("0"),
            parent_id: None,
        }
    }

    fn exec(id: &str, r: &str, shares: &str) -> BrokerExecution {
        BrokerExecution {
            exec_id: id.into(),
            order_ref: r.into(),
            symbol: "AAPL".into(),
            side: Side::Buy,
            shares: d(shares),
        }
    }

    const NOW: i64 = 1_000_000;

    fn cash(usd: &str) -> Option<BrokerCash> {
        Some(BrokerCash {
            usd: d(usd),
            cad: None,
            at_ms: NOW,
        })
    }

    struct Case {
        intents: Vec<Intent>,
        ledger: Ledger,
        ledger_usd: Decimal,
        filled: HashSet<String>,
        cash_moved: bool,
    }

    impl Case {
        fn new() -> Case {
            Case {
                intents: vec![],
                ledger: Ledger::default(),
                ledger_usd: d("1000"),
                filled: HashSet::new(),
                cash_moved: false,
            }
        }
        fn judge(
            &self,
            r: &mut Reconciler,
            why: Why,
            snap: Snapshot,
            c: Option<BrokerCash>,
        ) -> Round {
            let books = Books {
                intents: &self.intents,
                ledger: &self.ledger,
                ledger_usd: self.ledger_usd,
                reserved_usd: d("0"),
                filled_since: &self.filled,
                cash_moved_since: self.cash_moved,
            };
            let seen = Seen {
                snapshot: Ok(snap),
                cash: c,
            };
            r.judge(why, true, &books, &seen, NOW)
        }
    }

    fn facts() -> Facts {
        Facts {
            link_up: true,
            reconcile_requests: 0,
            database_ok: true,
            closed_session: None,
        }
    }

    fn ok_round(why: Why) -> Round {
        Case::new().judge(
            &mut Reconciler::new(),
            why,
            Snapshot::default(),
            cash("1000"),
        )
    }

    // ---- When ----

    #[test]
    fn the_first_check_is_at_startup_and_then_every_five_minutes() {
        let mut t = Timetable::new();
        let f = facts();
        assert_eq!(t.due(0, &f), Some(Why::Startup));
        // Until it has run, it stays due.
        assert_eq!(t.due(1_000, &f), Some(Why::Startup));
        t.done(1_000, &f, &ok_round(Why::Startup));
        assert_eq!(t.due(1_000 + PERIOD_MS - 1, &f), None);
        assert_eq!(t.due(1_000 + PERIOD_MS, &f), Some(Why::Periodic));
        t.done(1_000 + PERIOD_MS, &f, &ok_round(Why::Periodic));
        assert_eq!(t.due(1_000 + PERIOD_MS + 1, &f), None);
        assert_eq!(PERIOD_MS, 5 * 60 * 1_000);
    }

    #[test]
    fn nothing_is_due_while_ibkr_or_the_database_cant_be_reached() {
        let mut t = Timetable::new();
        let mut f = facts();
        f.link_up = false;
        assert_eq!(t.due(0, &f), None);
        f.link_up = true;
        f.database_ok = false;
        assert_eq!(t.due(0, &f), None);
        f.database_ok = true;
        assert_eq!(t.due(0, &f), Some(Why::Startup));
    }

    #[test]
    fn a_reconnect_makes_a_check_due_at_once_and_one_during_the_check_is_not_lost() {
        let mut t = Timetable::new();
        let mut f = facts();
        t.done(0, &f, &ok_round(Why::Startup));
        f.reconcile_requests = 1;
        assert_eq!(t.due(10, &f), Some(Why::Reconnect));
        // The link dropped again while the check ran: the facts the check began with are the ones marked done.
        let began = f;
        f.reconcile_requests = 2;
        t.done(20, &began, &ok_round(Why::Reconnect));
        assert_eq!(t.due(30, &f), Some(Why::Reconnect));
        t.done(40, &f, &ok_round(Why::Reconnect));
        assert_eq!(t.due(50, &f), None);
    }

    #[test]
    fn a_database_outage_makes_a_check_due_when_it_ends_even_between_two_ticks() {
        let mut t = Timetable::new();
        let mut f = facts();
        t.done(0, &f, &ok_round(Why::Startup));
        f.database_ok = false;
        assert_eq!(t.due(10, &f), None);
        f.database_ok = true;
        assert_eq!(t.due(20, &f), Some(Why::DatabaseBack));
        t.done(20, &f, &ok_round(Why::DatabaseBack));
        assert_eq!(t.due(30, &f), None);
    }

    #[test]
    fn the_close_gets_one_check_per_session() {
        let mut t = Timetable::new();
        let mut f = facts();
        t.done(0, &f, &ok_round(Why::Startup));
        f.closed_session = NaiveDate::from_ymd_opt(2026, 12, 1);
        assert_eq!(t.due(10, &f), Some(Why::Close));
        t.done(10, &f, &ok_round(Why::Close));
        assert_eq!(t.due(20, &f), None);
        f.closed_session = NaiveDate::from_ymd_opt(2026, 12, 2);
        assert_eq!(t.due(30, &f), Some(Why::Close));
    }

    #[test]
    fn a_check_you_ask_for_runs_once() {
        let mut t = Timetable::new();
        let f = facts();
        t.done(0, &f, &ok_round(Why::Startup));
        t.ask();
        assert_eq!(t.due(10, &f), Some(Why::Manual));
        t.done(10, &f, &ok_round(Why::Manual));
        assert_eq!(t.due(20, &f), None);
    }

    #[test]
    fn a_position_difference_seen_once_brings_the_second_look_after_five_seconds() {
        let mut t = Timetable::new();
        let f = facts();
        t.done(0, &f, &ok_round(Why::Startup));
        let mut again = ok_round(Why::Periodic);
        again.look_again = true;
        t.done(1_000, &f, &again);
        assert_eq!(t.due(1_000 + SECOND_LOOK_MS - 1, &f), None);
        assert_eq!(t.due(1_000 + SECOND_LOOK_MS, &f), Some(Why::Periodic));
        t.done(6_000, &f, &ok_round(Why::Periodic));
        assert_eq!(t.due(6_000 + SECOND_LOOK_MS, &f), None);
    }

    #[test]
    fn a_check_that_couldnt_read_ibkr_is_tried_again_and_stays_what_it_was() {
        let mut t = Timetable::new();
        let mut f = facts();
        // At startup: still the startup check, after the short wait and not on every tick.
        t.failed(0);
        assert_eq!(t.due(SECOND_LOOK_MS - 1, &f), None);
        assert_eq!(t.due(SECOND_LOOK_MS, &f), Some(Why::Startup));
        t.done(SECOND_LOOK_MS, &f, &ok_round(Why::Startup));
        // Later: after a reconnect whose check fails, the reconnect stays asked for.
        f.reconcile_requests = 1;
        assert_eq!(t.due(10_000, &f), Some(Why::Reconnect));
        t.failed(10_000);
        assert_eq!(t.due(10_001, &f), None);
        assert_eq!(t.due(10_000 + SECOND_LOOK_MS, &f), Some(Why::Reconnect));
        // A periodic one that fails comes back after the short wait, not after 5 more minutes.
        t.done(20_000, &f, &ok_round(Why::Reconnect));
        let at = 20_000 + PERIOD_MS;
        assert_eq!(t.due(at, &f), Some(Why::Periodic));
        t.failed(at);
        assert_eq!(t.due(at + 1, &f), None);
        assert_eq!(t.due(at + SECOND_LOOK_MS, &f), Some(Why::Periodic));
        // Once a check succeeds, the wait is over.
        t.done(at + SECOND_LOOK_MS, &f, &ok_round(Why::Periodic));
        t.ask();
        assert_eq!(t.due(at + SECOND_LOOK_MS + 1, &f), Some(Why::Manual));
    }

    // ---- What ----

    #[test]
    fn books_that_agree_with_ibkr_are_ok_and_healthy() {
        let r = ok_round(Why::Periodic);
        assert_eq!(r.outcome, Outcome::Ok);
        assert!(r.differences.is_empty() && r.actions.is_empty() && r.alerts.is_empty());
        assert_eq!(r.status(), Some(Status::Healthy));
        assert_eq!(r.unexpected(), None);
        assert_eq!(r.cash.for_entries, Ok(d("1000")));
    }

    #[test]
    fn an_unreadable_ibkr_is_failed_and_reports_nothing_to_the_health_board() {
        let c = Case::new();
        let books = Books {
            intents: &c.intents,
            ledger: &c.ledger,
            ledger_usd: c.ledger_usd,
            reserved_usd: d("0"),
            filled_since: &c.filled,
            cash_moved_since: false,
        };
        let seen = Seen {
            snapshot: Err("no end marker".into()),
            cash: None,
        };
        let r = Reconciler::new().judge(Why::Periodic, true, &books, &seen, NOW);
        assert_eq!(r.outcome, Outcome::Failed("no end marker".into()));
        assert_eq!(r.outcome.db_name(), "FAILED");
        // Not Healthy, and not a difference either: the last report goes stale instead.
        assert_eq!(r.status(), None);
        assert_eq!(r.alerts.len(), 1);
        assert_eq!(r.cash.for_entries, Err(CashBlock::Unknown));
    }

    #[test]
    fn what_the_platform_can_settle_itself_is_an_action_and_never_a_difference() {
        let mut c = Case::new();
        c.intents = vec![
            intent("confirm", Saved::Unconfirmed),
            intent("gone", Saved::Unconfirmed),
            intent("filled", Saved::Working),
            intent("cancelled", Saved::Working),
        ];
        // Startup: nothing is in flight, so the unconfirmed one IBKR never got is marked never sent.
        let mut filled = order(2, "filled", Side::Buy, "LMT", reconcile::Status::Filled);
        filled.filled = d("10");
        filled.total_quantity = d("0");
        let snap = Snapshot {
            open: vec![order(
                1,
                "confirm",
                Side::Buy,
                "LMT",
                reconcile::Status::Working,
            )],
            completed: vec![
                filled,
                order(
                    3,
                    "cancelled",
                    Side::Buy,
                    "LMT",
                    reconcile::Status::Cancelled,
                ),
            ],
            executions: vec![exec("0001.01", "filled", "10")],
            positions: [("AAPL".to_string(), d("10"))].into(),
            started_ms: NOW,
        };
        // The filled entry's shares have no stop: asked for, with an alert, but no difference yet.
        let r = c.judge(&mut Reconciler::new(), Why::Startup, snap, cash("1000"));
        assert_eq!(
            r.actions,
            vec![
                Action::Confirm {
                    intent: "confirm".into()
                },
                Action::MarkNeverSent {
                    intent: "gone".into()
                },
                Action::Settle {
                    intent: "filled".into(),
                    verdict: Verdict::Filled { filled: d("10") }
                },
                Action::Settle {
                    intent: "cancelled".into(),
                    verdict: Verdict::Cancelled
                },
                Action::RecordFill {
                    exec_id: "0001.01".into()
                },
                Action::PlaceStop {
                    symbol: "AAPL".into()
                },
            ]
        );
        assert!(r.differences.is_empty(), "{:?}", r.differences);
        assert_eq!(r.outcome, Outcome::Ok);
        assert_eq!(r.status(), Some(Status::Healthy));
    }

    #[test]
    fn during_trading_a_fresh_intent_is_left_for_the_next_check_but_not_at_startup() {
        let mut c = Case::new();
        let mut i = intent("fresh", Saved::Unconfirmed);
        i.saved_ms = NOW - GRACE_MS + 1;
        c.intents = vec![i];
        let snap = || Snapshot {
            started_ms: NOW,
            ..Snapshot::default()
        };
        let r = c.judge(&mut Reconciler::new(), Why::Periodic, snap(), cash("1000"));
        assert!(r.actions.is_empty(), "{:?}", r.actions);
        let r = c.judge(&mut Reconciler::new(), Why::Startup, snap(), cash("1000"));
        assert_eq!(
            r.actions,
            vec![Action::MarkNeverSent {
                intent: "fresh".into()
            }]
        );
        // Outside the session nothing is in flight either.
        let books = Books {
            intents: &c.intents,
            ledger: &c.ledger,
            ledger_usd: c.ledger_usd,
            reserved_usd: d("0"),
            filled_since: &c.filled,
            cash_moved_since: false,
        };
        let seen = Seen {
            snapshot: Ok(snap()),
            cash: cash("1000"),
        };
        let r = Reconciler::new().judge(Why::Periodic, false, &books, &seen, NOW);
        assert_eq!(
            r.actions,
            vec![Action::MarkNeverSent {
                intent: "fresh".into()
            }]
        );
    }

    #[test]
    fn a_working_order_ibkr_doesnt_know_is_a_difference_that_suspends_the_account() {
        let mut c = Case::new();
        c.intents = vec![intent("lost", Saved::Working)];
        let r = c.judge(
            &mut Reconciler::new(),
            Why::Periodic,
            Snapshot::default(),
            cash("1000"),
        );
        assert_eq!(r.outcome, Outcome::Mismatch);
        assert_eq!(r.outcome.db_name(), "MISMATCH");
        assert_eq!(r.differences.len(), 1);
        assert_eq!(r.differences[0].kind, Kind::OpenOrder);
        assert_eq!(r.differences[0].symbol.as_deref(), Some("AAPL"));
        assert!(matches!(r.status(), Some(Status::Down(why)) if why.contains("AAPL")));
        assert!(r.alerts.iter().any(|a| a.contains("entries suspended")));
    }

    #[test]
    fn an_unreadable_status_and_a_late_order_are_differences_with_their_actions() {
        let mut c = Case::new();
        c.intents = vec![
            intent("odd", Saved::Working),
            intent("late", Saved::NeverSent),
        ];
        let snap = Snapshot {
            open: vec![
                order(1, "odd", Side::Buy, "LMT", reconcile::Status::Unknown),
                order(2, "late", Side::Buy, "LMT", reconcile::Status::Working),
            ],
            ..Snapshot::default()
        };
        let r = c.judge(&mut Reconciler::new(), Why::Periodic, snap, cash("1000"));
        assert_eq!(
            r.actions,
            vec![Action::CancelLate {
                intent: "late".into()
            }]
        );
        assert_eq!(r.differences.len(), 2);
        assert!(r.differences.iter().all(|d| d.kind == Kind::OpenOrder));
        assert_eq!(r.outcome, Outcome::Mismatch);
    }

    #[test]
    fn an_order_placed_by_hand_blocks_its_stock_and_alerts_without_suspending_the_account() {
        let c = Case::new();
        let mut manual = order(77, "", Side::Buy, "LMT", reconcile::Status::Working);
        manual.symbol = "MSFT".into();
        let snap = Snapshot {
            open: vec![manual],
            ..Snapshot::default()
        };
        let r = c.judge(&mut Reconciler::new(), Why::Periodic, snap, cash("1000"));
        assert_eq!(
            r.actions,
            vec![Action::BlockStock {
                symbol: "MSFT".into(),
                order_id: 77
            }]
        );
        assert!(r.alerts[0].contains("MSFT") && r.alerts[0].contains("77"));
        assert_eq!(r.outcome, Outcome::Ok);
        assert_eq!(r.status(), Some(Status::Healthy));
    }

    fn held(shares: &str) -> Snapshot {
        Snapshot {
            positions: [("AAPL".to_string(), d(shares))].into(),
            open: vec![{
                let mut s = order(5, "stop", Side::Sell, "STP", reconcile::Status::Working);
                s.total_quantity = d(shares);
                s
            }],
            ..Snapshot::default()
        }
    }

    fn holding(shares: &str) -> Case {
        let mut c = Case::new();
        c.ledger.positions.insert("AAPL".into(), d(shares));
        let mut stop = intent("stop", Saved::Working);
        stop.side = Side::Sell;
        stop.protective_stop = true;
        c.intents = vec![stop];
        c
    }

    #[test]
    fn a_position_difference_counts_only_when_a_second_look_shows_the_same() {
        let c = holding("10");
        let mut r = Reconciler::new();
        let first = c.judge(&mut r, Why::Periodic, held("8"), cash("1000"));
        assert!(first.look_again);
        assert_eq!(first.outcome, Outcome::Ok);
        assert!(first.actions.is_empty(), "{:?}", first.actions);
        let second = c.judge(&mut r, Why::Periodic, held("8"), cash("1000"));
        assert!(!second.look_again);
        assert_eq!(second.outcome, Outcome::Mismatch);
        let pos: Vec<_> = second
            .differences
            .iter()
            .filter(|d| d.kind == Kind::Position)
            .collect();
        assert_eq!(pos.len(), 1);
        assert_eq!(pos[0].expected, "10 shares");
        assert_eq!(pos[0].actual, "8 shares");
        assert!(!pos[0].unexpected);
        assert!(matches!(second.status(), Some(Status::Down(_))));
    }

    #[test]
    fn a_position_difference_that_is_gone_or_changed_at_the_second_look_is_not_one() {
        let c = holding("10");
        let mut r = Reconciler::new();
        assert!(
            c.judge(&mut r, Why::Periodic, held("8"), cash("1000"))
                .look_again
        );
        let second = c.judge(&mut r, Why::Periodic, held("10"), cash("1000"));
        assert_eq!(second.outcome, Outcome::Ok);
        assert!(!second.look_again);
        // Different figures the second time: that look is the first of a new pair.
        assert!(
            c.judge(&mut r, Why::Periodic, held("8"), cash("1000"))
                .look_again
        );
        let changed = c.judge(&mut r, Why::Periodic, held("7"), cash("1000"));
        assert!(!changed.differences.iter().any(|d| d.kind == Kind::Position));
        assert!(changed.look_again);
        let third = c.judge(&mut r, Why::Periodic, held("7"), cash("1000"));
        assert!(third.differences.iter().any(|d| d.kind == Kind::Position));
    }

    #[test]
    fn a_fill_for_that_stock_between_the_two_looks_starts_over() {
        let mut c = holding("10");
        let mut r = Reconciler::new();
        assert!(
            c.judge(&mut r, Why::Periodic, held("8"), cash("1000"))
                .look_again
        );
        c.filled.insert("AAPL".into());
        let second = c.judge(&mut r, Why::Periodic, held("8"), cash("1000"));
        assert!(!second.differences.iter().any(|d| d.kind == Kind::Position));
        assert!(second.look_again);
    }

    #[test]
    fn shares_ibkr_holds_that_nobody_here_opened_raise_unexpected_not_a_reconciliation_difference()
    {
        let c = Case::new();
        let snap = || Snapshot {
            positions: [("TSLA".to_string(), d("5"))].into(),
            ..Snapshot::default()
        };
        let mut r = Reconciler::new();
        let first = c.judge(&mut r, Why::Periodic, snap(), cash("1000"));
        assert_eq!(first.unexpected(), None);
        let second = c.judge(&mut r, Why::Periodic, snap(), cash("1000"));
        assert_eq!(second.unexpected(), Some(Trigger::Unexpected));
        // The bot never places a stop on shares it didn't open.
        assert!(first.actions.is_empty() && second.actions.is_empty());
        assert_eq!(second.outcome, Outcome::Mismatch);
        // It is its own trigger, so the health board is not told "Down" for it.
        assert_eq!(second.status(), Some(Status::Healthy));
        // Once you mark the shares as yours, there is nothing to report.
        let mut c = Case::new();
        c.ledger.yours.insert("TSLA".into(), d("5"));
        let third = c.judge(&mut r, Why::Periodic, snap(), cash("1000"));
        assert_eq!(third.outcome, Outcome::Ok);
        assert_eq!(third.unexpected(), None);
    }

    #[test]
    fn a_missing_stop_is_recreated_first_and_a_difference_only_if_it_is_still_missing() {
        let c = holding("10");
        let bare = || Snapshot {
            positions: [("AAPL".to_string(), d("10"))].into(),
            ..Snapshot::default()
        };
        let mut r = Reconciler::new();
        // The stop intent is Working here and IBKR has no such order: that alone is a difference. Use a
        // ledger without the intent to look at the stop rule on its own.
        let mut c2 = Case::new();
        c2.ledger.positions = c.ledger.positions.clone();
        let first = c2.judge(&mut r, Why::Periodic, bare(), cash("1000"));
        assert_eq!(
            first.actions,
            vec![Action::PlaceStop {
                symbol: "AAPL".into()
            }]
        );
        assert!(first.alerts[0].contains("without a working stop"));
        assert_eq!(first.outcome, Outcome::Ok);
        let second = c2.judge(&mut r, Why::Periodic, bare(), cash("1000"));
        assert!(second.actions.is_empty());
        assert_eq!(second.differences.len(), 1);
        assert_eq!(second.differences[0].kind, Kind::Protection);
        assert_eq!(second.outcome, Outcome::Mismatch);
        // Protected again: the next miss starts with a new stop, not a difference.
        let ok = c.judge(&mut r, Why::Periodic, held("10"), cash("1000"));
        assert_eq!(ok.outcome, Outcome::Ok);
        let again = c2.judge(&mut r, Why::Periodic, bare(), cash("1000"));
        assert_eq!(
            again.actions,
            vec![Action::PlaceStop {
                symbol: "AAPL".into()
            }]
        );
    }

    #[test]
    fn a_cancelled_stop_is_settled_and_replaced_with_an_alert() {
        let c = holding("10");
        let snap = Snapshot {
            positions: [("AAPL".to_string(), d("10"))].into(),
            completed: vec![order(
                5,
                "stop",
                Side::Sell,
                "STP",
                reconcile::Status::Cancelled,
            )],
            ..Snapshot::default()
        };
        let r = c.judge(&mut Reconciler::new(), Why::Periodic, snap, cash("1000"));
        assert!(
            r.alerts
                .iter()
                .any(|a| a.contains("AAPL has shares without a working stop"))
        );
        assert_eq!(
            r.actions,
            vec![
                Action::Settle {
                    intent: "stop".into(),
                    verdict: Verdict::Cancelled
                },
                Action::PlaceStop {
                    symbol: "AAPL".into()
                },
            ]
        );
    }

    #[test]
    fn a_corrected_fill_replaces_the_one_it_corrects() {
        let mut c = holding("10");
        c.ledger
            .executions
            .insert("0001.01".into(), ("AAPL".into(), d("10")));
        let mut snap = held("9");
        snap.open[0].total_quantity = d("9");
        snap.executions = vec![exec("0001.02", "entry", "9")];
        let r = c.judge(&mut Reconciler::new(), Why::Periodic, snap, cash("1000"));
        assert_eq!(
            r.actions,
            vec![Action::ReplaceFill {
                old: "0001.01".into(),
                new: "0001.02".into()
            }]
        );
        assert_eq!(r.outcome, Outcome::Ok);
    }

    // ---- Cash ----

    #[test]
    fn entries_may_spend_the_lower_of_the_ledger_and_ibkr_and_nothing_on_an_old_figure() {
        let c = Case::new();
        let r = c.judge(
            &mut Reconciler::new(),
            Why::Periodic,
            Snapshot::default(),
            cash("990"),
        );
        assert_eq!(r.cash.for_entries, Ok(d("990")));
        assert_eq!(r.cash.ledger_usd, d("1000"));
        assert_eq!(r.cash.ibkr.map(|b| b.usd), Some(d("990")));
        let old = Some(BrokerCash {
            usd: d("990"),
            cad: None,
            at_ms: NOW - CASH_MAX_AGE_MS - 1,
        });
        let r = c.judge(
            &mut Reconciler::new(),
            Why::Periodic,
            Snapshot::default(),
            old,
        );
        assert_eq!(
            r.cash.for_entries,
            Err(CashBlock::Stale {
                age_ms: CASH_MAX_AGE_MS + 1
            })
        );
        let r = c.judge(
            &mut Reconciler::new(),
            Why::Periodic,
            Snapshot::default(),
            None,
        );
        assert_eq!(r.cash.for_entries, Err(CashBlock::Unknown));
        // No figure is no difference: it blocks spending, which is enough.
        assert_eq!(r.outcome, Outcome::Ok);
    }

    #[test]
    fn a_cash_difference_counts_at_the_second_check_in_a_row_over_25_dollars() {
        let c = Case::new();
        let mut r = Reconciler::new();
        let first = c.judge(&mut r, Why::Periodic, Snapshot::default(), cash("974.99"));
        assert_eq!(first.outcome, Outcome::Ok);
        let second = c.judge(&mut r, Why::Periodic, Snapshot::default(), cash("974.99"));
        assert_eq!(second.outcome, Outcome::Mismatch);
        assert_eq!(second.differences.len(), 1);
        assert_eq!(second.differences[0].kind, Kind::Cash);
        assert_eq!(second.differences[0].symbol, None);
        assert!(second.differences[0].actual.contains("25.01"));
        assert!(matches!(second.status(), Some(Status::Down(w)) if w.starts_with("cash")));
        // Exactly USD 25 apart is within the tolerance, in either direction.
        for usd in ["975", "1025"] {
            let mut r = Reconciler::new();
            c.judge(&mut r, Why::Periodic, Snapshot::default(), cash(usd));
            let second = c.judge(&mut r, Why::Periodic, Snapshot::default(), cash(usd));
            assert_eq!(second.outcome, Outcome::Ok, "{usd}");
        }
    }

    #[test]
    fn a_fill_between_the_checks_or_a_check_without_a_figure_restarts_the_cash_count() {
        let mut c = Case::new();
        let mut r = Reconciler::new();
        c.judge(&mut r, Why::Periodic, Snapshot::default(), cash("900"));
        c.cash_moved = true;
        let second = c.judge(&mut r, Why::Periodic, Snapshot::default(), cash("900"));
        assert_eq!(second.outcome, Outcome::Ok);
        c.cash_moved = false;
        // No figure in between: the next one is a first check again.
        c.judge(&mut r, Why::Periodic, Snapshot::default(), None);
        let after = c.judge(&mut r, Why::Periodic, Snapshot::default(), cash("900"));
        assert_eq!(after.outcome, Outcome::Ok);
        let then = c.judge(&mut r, Why::Periodic, Snapshot::default(), cash("900"));
        assert_eq!(then.outcome, Outcome::Mismatch);
    }

    // ---- What a difference does ----

    #[test]
    fn a_difference_raises_the_reconciliation_trigger_for_that_account_only() {
        let mut c = Case::new();
        c.intents = vec![intent("lost", Saved::Working)];
        let r = c.judge(
            &mut Reconciler::new(),
            Why::Periodic,
            Snapshot::default(),
            cash("1000"),
        );
        let mut m = Monitor::new();
        m.report(Check::Reconciled(Env::Paper), r.status().unwrap(), 1_000);
        m.report(Check::Reconciled(Env::Live), Status::Healthy, 1_000);
        let has = |m: &mut Monitor, e| {
            m.triggers(e, 1_000)
                .iter()
                .any(|r| r.trigger == Trigger::ReconMismatch)
        };
        assert!(has(&mut m, Env::Paper));
        assert!(!has(&mut m, Env::Live));
        assert!(!has(&mut m, Env::Virtual));
    }

    #[test]
    fn the_blueprints_numbers() {
        assert_eq!(GRACE_MS, 60_000);
        assert_eq!(CASH_TOLERANCE_USD, d("25"));
        assert_eq!(CASH_MAX_AGE_MS, 10 * 60 * 1_000);
        assert_eq!(SECOND_LOOK_MS, 5_000);
    }

    #[test]
    fn the_names_the_database_keeps() {
        let whys = [
            Why::Startup,
            Why::Reconnect,
            Why::Periodic,
            Why::Close,
            Why::DatabaseBack,
            Why::Manual,
        ];
        assert_eq!(
            whys.map(Why::db_name),
            [
                "STARTUP",
                "RECONNECT",
                "PERIODIC",
                "EOD",
                "RESUME",
                "MANUAL"
            ]
        );
        let kinds = [
            Kind::Position,
            Kind::Cash,
            Kind::OpenOrder,
            Kind::Execution,
            Kind::Protection,
        ];
        assert_eq!(
            kinds.map(Kind::db_name),
            ["POSITION", "CASH", "OPEN_ORDER", "EXECUTION", "PROTECTION"]
        );
    }
}
