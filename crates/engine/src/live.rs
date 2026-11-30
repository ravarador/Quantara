//! Live's way to the broker (ENV-5; Doc 1, criterion 9): every Live order passes here, between the risk check and
//! the Live account's actor, and an entry goes only while Live is armed.
//!
//! * **Entries need arming.** [`LiveDesk::enter`] reads the arming the moment it checks, puts it into the risk check
//!   as `live_armed` (rule R02 refuses an entry while it is false), and reads it once more just before handing the
//!   entry to the actor, so an arming that ends in between (you disarmed, 5:00 PM came) still stops it. The caller
//!   can't say Live is armed: whatever its context says is replaced by the arming itself.
//! * **Exits never do.** [`LiveDesk::exit`] sends stops, targets, exits and flattens whether Live is armed or not,
//!   so a disarmed Live still protects and leaves what it holds.
//! * **A restart is disarmed.** The arming comes from the service's [`ops::arming::Arming`], which starts disarmed
//!   at every start and is never read back from anywhere.
//!
//! Until the IBKR adapter (Stage 5, B50) the actor's adapter is a stand-in, `testkit::ScriptedBroker<Live>`, so no
//! real order can be sent; the types allow nothing but a Live adapter here (ENV-1 to ENV-3).

use chrono::{DateTime, Utc};
use domain::{Env, Live, OrderIntent, Purpose};
use execution::{AccountActor, MemOutbox, Outbox, PlaceError};
use ops::arming::Arming;
use ports::{ExecutionAdapter, SubmitAck};
use tokio::sync::watch;

/// The risk check's inputs for one Live entry, as the caller knows them.
pub struct EntryCheck<'a> {
    pub entry: &'a risk::Entry,
    pub account: &'a risk::Account,
    pub stock: &'a risk::Stock,
    pub session: Option<&'a risk::Session>,
    pub limits: &'a risk::Limits,
    pub settings: &'a risk::Settings,
}

/// Why a Live order didn't go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// The risk check refused it; `R02_LIVE_ARMED` while Live isn't armed.
    Risk(&'static str),
    /// The risk check approved fewer shares than the intent asks for: the caller sizes again.
    Resized,
    /// [`LiveDesk::enter`] takes entries only, and [`LiveDesk::exit`] everything else.
    WrongPurpose(Purpose),
    /// Live was disarmed while the risk check ran (from another thread): the risk check passed, the entry still stops.
    DisarmedMeanwhile,
    /// The actor refused or the broker did.
    Place(PlaceError<Live>),
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refused::Risk(rule) => write!(f, "the risk check refused it: {rule}"),
            Refused::Resized => write!(f, "the risk check approved fewer shares"),
            Refused::DisarmedMeanwhile => write!(f, "Live was disarmed while the risk check ran"),
            Refused::WrongPurpose(p) => {
                write!(f, "an order of purpose {} can't go this way", p.as_str())
            }
            Refused::Place(e) => write!(f, "{e}"),
        }
    }
}

/// The rule that refuses an entry while Live isn't armed.
pub const NOT_ARMED: &str = "R02_LIVE_ARMED";

/// The Live account's actor, behind the arming.
pub struct LiveDesk<A: ExecutionAdapter<Live>, O: Outbox<Live> = MemOutbox<Live>> {
    actor: AccountActor<Live, A, O>,
    arming: watch::Receiver<Arming>,
}

impl<A: ExecutionAdapter<Live>, O: Outbox<Live>> LiveDesk<A, O> {
    /// `arming` is the service's arming line ([`ops::arming`]), the one the dashboard arms and disarms.
    pub fn new(actor: AccountActor<Live, A, O>, arming: watch::Receiver<Arming>) -> Self {
        LiveDesk { actor, arming }
    }

    pub fn actor(&self) -> &AccountActor<Live, A, O> {
        &self.actor
    }

    /// Whether an entry could go at `now`, as far as arming goes.
    pub fn armed(&self, now: DateTime<Utc>) -> bool {
        self.arming.borrow().is_armed(now)
    }

    /// One entry: the risk check with Live's arming as it is at `now`, then the actor, only while still armed.
    pub async fn enter(
        &mut self,
        intent: &OrderIntent<Live>,
        check: &EntryCheck<'_>,
        now: DateTime<Utc>,
    ) -> Result<SubmitAck, Refused> {
        let purpose = intent.spec.purpose();
        if purpose != Purpose::Entry {
            return Err(Refused::WrongPurpose(purpose));
        }
        let mut account = check.account.clone();
        account.env = Env::Live;
        account.live_armed = self.armed(now);
        let mut entry = check.entry.clone();
        entry.env = Env::Live;
        entry.qty = intent.spec.qty();
        let decision = risk::evaluate_entry(&risk::EntryCtx {
            entry: &entry,
            account: &account,
            stock: check.stock,
            session: check.session,
            limits: check.limits,
            settings: check.settings,
            now,
        });
        match decision {
            risk::Decision::Reject { rule, .. } => return Err(Refused::Risk(rule)),
            risk::Decision::Approve { qty, .. } if qty < intent.spec.qty() => {
                return Err(Refused::Resized);
            }
            risk::Decision::Approve { .. } => {}
        }
        // Fail closed: a disarm that landed while the check ran (another thread) stops the entry too.
        if !self.armed(now) {
            return Err(Refused::DisarmedMeanwhile);
        }
        self.actor.place(intent).await.map_err(Refused::Place)
    }

    /// A stop, target, exit or flatten: the exit check, which never asks about arming, then the actor.
    pub async fn exit(
        &mut self,
        intent: &OrderIntent<Live>,
        exit: &risk::Exit,
        account: &risk::Account,
    ) -> Result<SubmitAck, Refused> {
        let purpose = intent.spec.purpose();
        if purpose == Purpose::Entry {
            return Err(Refused::WrongPurpose(purpose));
        }
        let mut exit = exit.clone();
        exit.env = Env::Live;
        exit.qty = intent.spec.qty();
        let mut account = account.clone();
        account.env = Env::Live;
        if let risk::Decision::Reject { rule, .. } = risk::evaluate_exit(&risk::ExitCtx {
            exit: &exit,
            account: &account,
        }) {
            return Err(Refused::Risk(rule));
        }
        self.actor.place(intent).await.map_err(Refused::Place)
    }
}
