//! A bot's states and what suspends its entries (Doc 5, 5.2 and 5.3).
//!
//! Only Running takes new entries. Every state from Validating to Suspended manages open positions: the strategy can
//! still exit or tighten a stop, and the hold-or-exit decision runs. A trigger suspends a Running or Paused bot; when
//! the last trigger clears by itself the bot returns to the state it had, and when you resolve a trigger that needs
//! you it comes back Paused, so you choose when entries restart. Arming Live is the exception and returns the bot to
//! where it was.

use std::collections::BTreeSet;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum State {
    Created,
    Validating,
    Starting,
    Running,
    Paused,
    Suspended,
    Stopped,
    Error,
}

impl State {
    pub const ALL: [State; 8] = [
        State::Created,
        State::Validating,
        State::Starting,
        State::Running,
        State::Paused,
        State::Suspended,
        State::Stopped,
        State::Error,
    ];

    pub const fn db_name(self) -> &'static str {
        match self {
            State::Created => "CREATED",
            State::Validating => "VALIDATING",
            State::Starting => "STARTING",
            State::Running => "RUNNING",
            State::Paused => "PAUSED",
            State::Suspended => "SUSPENDED",
            State::Stopped => "STOPPED",
            State::Error => "ERROR",
        }
    }

    pub const fn takes_entries(self) -> bool {
        matches!(self, State::Running)
    }

    /// The strategy can still exit or tighten a stop, and the hold-or-exit decision runs. Stopped and Error leave
    /// positions unmanaged: their stops and targets stay at the broker or in the simulator, and nothing else runs.
    pub const fn manages_positions(self) -> bool {
        matches!(
            self,
            State::Validating | State::Starting | State::Running | State::Paused | State::Suspended
        )
    }
}

/// The RISK-3 triggers that suspend the whole bot (Doc 5, 5.3). The ones for a single stock are kept per stock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Trigger {
    /// The Gateway disconnected or restarted: clears once reconnected, resubscribed and reconciled.
    Gateway,
    /// The weekly login is due: clears once you have logged in and reconciliation is clean.
    Reauth,
    /// The whole feed is stale: clears when it is back and the gaps are filled.
    FeedStale,
    /// Database writes failing or slow: clears after 60 seconds of good writes and a clean reconciliation.
    Database,
    /// Clock skew over 2 seconds: clears after 5 minutes under 1 second.
    ClockSkew,
    /// Sleep, resume or a jump in time: clears after a clean full reconciliation.
    TimeJump,
    /// Disk under 5% free: clears over 10%.
    Disk,
    /// The account's reconciliation or its actor has no fresh report, so its state is unknown (NFR-2): clears
    /// once both report again. A report that says something is wrong raises its own trigger, which needs you.
    Unchecked,
    /// The daily loss limit: clears on the next trading day, never the same day.
    DailyLoss,
    /// Max drawdown: you review, then resume with your PIN.
    Drawdown,
    /// A reconciliation difference: you resolve it on the reconciliation screen.
    ReconMismatch,
    /// An order or fill the bot didn't place: you mark it as yours or close it.
    Unexpected,
    /// A stop not confirmed within 10 seconds (ORD-5): you check the stop, then resume.
    StopUnconfirmed,
    /// The account actor failed: you resume after a clean reconciliation.
    ActorFault,
    /// Live is disarmed after a restart or at 5:00 PM: you arm Live.
    LiveDisarmed,
    /// Your halt, from the dashboard or Telegram: you resume with your PIN.
    Halt,
}

impl Trigger {
    pub const ALL: [Trigger; 16] = [
        Trigger::Gateway,
        Trigger::Reauth,
        Trigger::FeedStale,
        Trigger::Database,
        Trigger::ClockSkew,
        Trigger::TimeJump,
        Trigger::Disk,
        Trigger::Unchecked,
        Trigger::DailyLoss,
        Trigger::Drawdown,
        Trigger::ReconMismatch,
        Trigger::Unexpected,
        Trigger::StopUnconfirmed,
        Trigger::ActorFault,
        Trigger::LiveDisarmed,
        Trigger::Halt,
    ];

    pub const fn code(self) -> &'static str {
        match self {
            Trigger::Gateway => "GATEWAY",
            Trigger::Reauth => "REAUTH",
            Trigger::FeedStale => "FEED_STALE",
            Trigger::Database => "DATABASE",
            Trigger::ClockSkew => "CLOCK_SKEW",
            Trigger::TimeJump => "TIME_JUMP",
            Trigger::Disk => "DISK",
            Trigger::Unchecked => "UNCHECKED",
            Trigger::DailyLoss => "DAILY_LOSS",
            Trigger::Drawdown => "DRAWDOWN",
            Trigger::ReconMismatch => "RECON_MISMATCH",
            Trigger::Unexpected => "UNEXPECTED_ORDER",
            Trigger::StopUnconfirmed => "STOP_UNCONFIRMED",
            Trigger::ActorFault => "ACTOR_FAULT",
            Trigger::LiveDisarmed => "LIVE_DISARMED",
            Trigger::Halt => "HALT",
        }
    }

    /// Clears by itself when its condition is met; the others need you (the "Never" rows of 5.3).
    pub const fn clears_by_itself(self) -> bool {
        matches!(
            self,
            Trigger::Gateway
                | Trigger::Reauth
                | Trigger::FeedStale
                | Trigger::Database
                | Trigger::ClockSkew
                | Trigger::TimeJump
                | Trigger::Disk
                | Trigger::Unchecked
                | Trigger::DailyLoss
        )
    }

    /// The triggers whose button is the dashboard's hold panel: the ones that need you and have no screen of their
    /// own. A reconciliation's are cleared on its screen, a halt on the halt bar, and a disarmed Live by arming it.
    pub const fn cleared_on_dashboard(self) -> bool {
        matches!(
            self,
            Trigger::Drawdown | Trigger::StopUnconfirmed | Trigger::ActorFault
        )
    }

    /// The trigger a code names, as [`Trigger::code`] writes it.
    pub fn from_code(code: &str) -> Option<Trigger> {
        Trigger::ALL.into_iter().find(|t| t.code() == code)
    }
}

/// What you or the engine can ask of a bot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Command {
    /// You start it (Created or Stopped).
    Start,
    /// Its checks passed (Validating).
    ChecksPassed,
    /// One of its checks failed (Validating).
    ChecksFailed,
    /// The account is reconciled and Ready and data is fresh (Starting).
    Ready,
    Pause,
    Resume,
    Stop,
    /// Something went wrong inside the bot.
    Fault,
    /// You retry after fixing the cause (Error).
    Retry,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transition {
    pub from: State,
    pub to: State,
    pub why: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    pub state: State,
    pub command: Command,
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "a {} bot can't {:?}", self.state.db_name(), self.command)
    }
}

impl std::error::Error for Refused {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bot {
    state: State,
    /// Where Starting leads, and where a suspended bot returns: Running or Paused.
    target: State,
    triggers: BTreeSet<Trigger>,
    /// A trigger that needed you was resolved during this suspension, so the bot comes back Paused.
    back_paused: bool,
}

impl Default for Bot {
    fn default() -> Self {
        Bot::new()
    }
}

impl Bot {
    pub fn new() -> Bot {
        Bot {
            state: State::Created,
            target: State::Running,
            triggers: BTreeSet::new(),
            back_paused: false,
        }
    }

    /// After a restart a bot returns to its previous state through Validating and Starting (5.2). A bot that was
    /// suspended goes back to what it was before, and its triggers are worked out again from fresh checks.
    pub fn restored(previous: State, was_paused: bool) -> Bot {
        let mut b = Bot::new();
        match previous {
            State::Created | State::Stopped | State::Error => b.state = previous,
            State::Paused => {
                b.state = State::Validating;
                b.target = State::Paused;
            }
            State::Suspended if was_paused => {
                b.state = State::Validating;
                b.target = State::Paused;
            }
            _ => b.state = State::Validating,
        }
        b
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn triggers(&self) -> &BTreeSet<Trigger> {
        &self.triggers
    }

    pub fn takes_entries(&self) -> bool {
        self.state.takes_entries() && self.triggers.is_empty()
    }

    pub fn manages_positions(&self) -> bool {
        self.state.manages_positions()
    }

    fn go(&mut self, to: State, why: impl Into<String>) -> Option<Transition> {
        if self.state == to {
            return None;
        }
        let t = Transition {
            from: self.state,
            to,
            why: why.into(),
        };
        self.state = to;
        Some(t)
    }

    /// Running, or Suspended when a trigger is active, for a bot about to take entries.
    fn active(&mut self, target: State, why: &str) -> Option<Transition> {
        self.target = target;
        if self.triggers.is_empty() {
            self.go(target, why)
        } else {
            self.back_paused = false;
            self.go(
                State::Suspended,
                format!("{why}, but suspended by {}", self.trigger_list()),
            )
        }
    }

    fn trigger_list(&self) -> String {
        self.triggers
            .iter()
            .map(|t| t.code())
            .collect::<Vec<_>>()
            .join(", ")
    }

    pub fn apply(&mut self, c: Command) -> Result<Option<Transition>, Refused> {
        use Command as C;
        use State as S;
        let refused = Err(Refused {
            state: self.state,
            command: c,
        });
        let t = match (self.state, c) {
            (S::Created | S::Stopped, C::Start) => {
                self.target = S::Running;
                self.go(S::Validating, "started")
            }
            (S::Error, C::Retry) => {
                self.target = S::Running;
                self.go(S::Validating, "retried")
            }
            (S::Validating, C::ChecksPassed) => self.go(S::Starting, "checks passed"),
            (S::Validating, C::ChecksFailed) => self.go(S::Error, "a check failed"),
            (S::Starting, C::Ready) => {
                let target = self.target;
                self.active(target, "ready")
            }
            (S::Running, C::Pause) => {
                self.target = S::Paused;
                self.go(S::Paused, "paused")
            }
            // You can always lower risk: a suspended bot will come back Paused.
            (S::Suspended | S::Starting | S::Validating, C::Pause) => {
                self.target = S::Paused;
                None
            }
            (S::Paused, C::Resume) => self.active(S::Running, "resumed"),
            (S::Validating | S::Starting | S::Running | S::Paused | S::Suspended, C::Stop) => {
                self.target = S::Running;
                self.go(S::Stopped, "stopped")
            }
            (S::Validating | S::Starting | S::Running | S::Paused | S::Suspended, C::Fault) => {
                self.target = S::Running;
                self.go(S::Error, "fault")
            }
            _ => return refused,
        };
        Ok(t)
    }

    /// A trigger fires. A Running or Paused bot is suspended; in any other state the trigger is kept, so a bot that
    /// becomes ready while it is active starts suspended.
    pub fn raise(&mut self, t: Trigger) -> Option<Transition> {
        if !self.triggers.insert(t) {
            return None;
        }
        match self.state {
            State::Running | State::Paused => {
                self.target = self.state;
                self.back_paused = false;
                self.go(State::Suspended, format!("suspended by {}", t.code()))
            }
            _ => None,
        }
    }

    /// A trigger that clears by itself has cleared. One that needs you can't be cleared this way: see
    /// [`Bot::resolve`].
    pub fn clear(&mut self, t: Trigger) -> Option<Transition> {
        if !t.clears_by_itself() || !self.triggers.remove(&t) {
            return None;
        }
        self.after_clear(t)
    }

    /// You resolved a trigger that needs you: the bot comes back Paused, except after arming Live, which returns
    /// it to where it was. Resolving one that clears by itself is refused, so it can't be skipped.
    pub fn resolve(&mut self, t: Trigger) -> Option<Transition> {
        if t.clears_by_itself() || !self.triggers.remove(&t) {
            return None;
        }
        if t != Trigger::LiveDisarmed {
            self.back_paused = true;
        }
        self.after_clear(t)
    }

    fn after_clear(&mut self, t: Trigger) -> Option<Transition> {
        if self.state != State::Suspended || !self.triggers.is_empty() {
            return None;
        }
        let to = if self.back_paused {
            State::Paused
        } else {
            self.target
        };
        self.back_paused = false;
        self.target = to;
        self.go(to, format!("{} cleared", t.code()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn each_code_names_its_trigger_and_the_panel_owns_three_that_need_you() {
        for t in Trigger::ALL {
            assert_eq!(Trigger::from_code(t.code()), Some(t));
            if t.cleared_on_dashboard() {
                assert!(!t.clears_by_itself(), "{t:?}");
            }
        }
        assert_eq!(Trigger::from_code("drawdown"), None);
        let owned: Vec<_> = Trigger::ALL
            .into_iter()
            .filter(|t| t.cleared_on_dashboard())
            .collect();
        assert_eq!(
            owned,
            [
                Trigger::Drawdown,
                Trigger::StopUnconfirmed,
                Trigger::ActorFault
            ]
        );
    }

    fn running() -> Bot {
        let mut b = Bot::new();
        for c in [Command::Start, Command::ChecksPassed, Command::Ready] {
            b.apply(c).unwrap();
        }
        assert_eq!(b.state(), State::Running);
        b
    }

    #[test]
    fn a_paused_bot_is_suspended_by_a_trigger_and_comes_back_paused() {
        let mut b = running();
        b.apply(Command::Pause).unwrap();
        assert_eq!(b.state(), State::Paused);
        b.raise(Trigger::FeedStale);
        assert_eq!(b.state(), State::Suspended);
        assert!(!b.takes_entries());
        b.clear(Trigger::FeedStale);
        assert_eq!(b.state(), State::Paused, "not Running: you had paused it");
    }

    #[test]
    fn the_happy_path_and_what_each_state_allows() {
        let mut b = Bot::new();
        assert!(!b.takes_entries() && !b.manages_positions());
        b.apply(Command::Start).unwrap();
        assert_eq!(b.state(), State::Validating);
        assert!(b.manages_positions() && !b.takes_entries());
        b.apply(Command::ChecksPassed).unwrap();
        assert_eq!(b.state(), State::Starting);
        let t = b.apply(Command::Ready).unwrap().unwrap();
        assert_eq!((t.from, t.to), (State::Starting, State::Running));
        assert!(b.takes_entries());
        for s in State::ALL {
            assert_eq!(s.takes_entries(), s == State::Running, "{s:?}");
        }
        assert!(!State::Stopped.manages_positions() && !State::Error.manages_positions());
    }

    #[test]
    fn a_failed_check_is_an_error_until_you_retry() {
        let mut b = Bot::new();
        b.apply(Command::Start).unwrap();
        b.apply(Command::ChecksFailed).unwrap();
        assert_eq!(b.state(), State::Error);
        assert!(b.apply(Command::Start).is_err());
        b.apply(Command::Retry).unwrap();
        assert_eq!(b.state(), State::Validating);
    }

    #[test]
    fn a_self_clearing_trigger_returns_the_bot_to_the_state_it_had() {
        let mut b = running();
        let t = b.raise(Trigger::Database).unwrap();
        assert_eq!((t.from, t.to), (State::Running, State::Suspended));
        assert!(!b.takes_entries() && b.manages_positions());
        assert!(b.raise(Trigger::Database).is_none(), "raised once");
        b.raise(Trigger::ClockSkew);
        assert!(b.clear(Trigger::Database).is_none(), "still skewed");
        let t = b.clear(Trigger::ClockSkew).unwrap();
        assert_eq!((t.from, t.to), (State::Suspended, State::Running));

        b.apply(Command::Pause).unwrap();
        b.raise(Trigger::Disk);
        b.clear(Trigger::Disk);
        assert_eq!(b.state(), State::Paused, "a paused bot comes back paused");
    }

    #[test]
    fn a_trigger_that_needs_you_brings_the_bot_back_paused() {
        let mut b = running();
        b.raise(Trigger::Halt);
        assert!(
            b.clear(Trigger::Halt).is_none(),
            "a halt never clears by itself"
        );
        assert_eq!(b.state(), State::Suspended);
        let t = b.resolve(Trigger::Halt).unwrap();
        assert_eq!(t.to, State::Paused);
        b.apply(Command::Resume).unwrap();
        assert!(b.takes_entries());

        // Both kinds at once: the one that needed you still decides.
        b.raise(Trigger::DailyLoss);
        b.raise(Trigger::ReconMismatch);
        assert!(b.resolve(Trigger::DailyLoss).is_none(), "can't be skipped");
        b.resolve(Trigger::ReconMismatch);
        assert_eq!(b.state(), State::Suspended);
        b.clear(Trigger::DailyLoss);
        assert_eq!(b.state(), State::Paused);
    }

    #[test]
    fn arming_live_returns_the_bot_to_where_it_was() {
        let mut b = running();
        b.raise(Trigger::LiveDisarmed);
        assert_eq!(b.resolve(Trigger::LiveDisarmed).unwrap().to, State::Running);
    }

    #[test]
    fn a_restart_comes_back_through_validating_and_starting() {
        for (before, paused, after) in [
            (State::Running, false, State::Running),
            (State::Paused, false, State::Paused),
            (State::Suspended, false, State::Running),
            (State::Suspended, true, State::Paused),
        ] {
            let mut b = Bot::restored(before, paused);
            assert_eq!(b.state(), State::Validating);
            b.apply(Command::ChecksPassed).unwrap();
            b.apply(Command::Ready).unwrap();
            assert_eq!(b.state(), after, "{before:?}");
        }
        for s in [State::Created, State::Stopped, State::Error] {
            assert_eq!(Bot::restored(s, false).state(), s);
        }
        // Live comes back disarmed, so the Live bot is suspended until you arm it.
        let mut b = Bot::restored(State::Running, false);
        b.raise(Trigger::LiveDisarmed);
        b.apply(Command::ChecksPassed).unwrap();
        assert_eq!(
            b.apply(Command::Ready).unwrap().unwrap().to,
            State::Suspended
        );
        assert_eq!(b.resolve(Trigger::LiveDisarmed).unwrap().to, State::Running);
    }

    #[test]
    fn stop_and_fault_leave_positions_unmanaged() {
        let mut b = running();
        b.raise(Trigger::FeedStale);
        b.apply(Command::Stop).unwrap();
        assert_eq!(b.state(), State::Stopped);
        assert!(!b.manages_positions());
        assert!(
            b.clear(Trigger::FeedStale).is_none(),
            "a stopped bot stays stopped"
        );
        b.apply(Command::Start).unwrap();
        b.apply(Command::ChecksPassed).unwrap();
        b.apply(Command::Ready).unwrap();
        b.apply(Command::Fault).unwrap();
        assert_eq!(b.state(), State::Error);
        assert!(b.apply(Command::Resume).is_err());
    }

    fn command() -> impl Strategy<Value = Command> {
        prop::sample::select(vec![
            Command::Start,
            Command::ChecksPassed,
            Command::ChecksFailed,
            Command::Ready,
            Command::Pause,
            Command::Resume,
            Command::Stop,
            Command::Fault,
            Command::Retry,
        ])
    }

    #[derive(Debug, Clone)]
    enum Step {
        Do(Command),
        Raise(Trigger),
        Clear(Trigger),
        Resolve(Trigger),
    }

    fn step() -> impl Strategy<Value = Step> {
        let trig = prop::sample::select(Trigger::ALL.to_vec());
        prop_oneof![
            4 => command().prop_map(Step::Do),
            2 => trig.clone().prop_map(Step::Raise),
            2 => trig.clone().prop_map(Step::Clear),
            1 => trig.prop_map(Step::Resolve),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 2000, ..ProptestConfig::default() })]

        /// Whatever happens, entries need Running with no trigger, Suspended always has a trigger behind it, and a
        /// bot never leaves Suspended while a trigger is active.
        #[test]
        fn entries_need_running_and_no_trigger(steps in prop::collection::vec(step(), 1..60)) {
            let mut b = Bot::new();
            for s in steps {
                let before = b.state();
                let had = b.triggers().clone();
                let t = match s.clone() {
                    Step::Do(c) => b.apply(c).ok().flatten(),
                    Step::Raise(t) => b.raise(t),
                    Step::Clear(t) => b.clear(t),
                    Step::Resolve(t) => b.resolve(t),
                };
                prop_assert!(!b.takes_entries() || (b.state() == State::Running && b.triggers().is_empty()));
                prop_assert!(b.state() != State::Running || b.triggers().is_empty(), "running with {:?}", b.triggers());
                prop_assert!(b.state() != State::Suspended || !b.triggers().is_empty());
                if before == State::Suspended && !had.is_empty() && b.state() != State::Suspended {
                    // Left Suspended: either every trigger cleared, or you stopped it, or it failed.
                    prop_assert!(b.triggers().is_empty() || matches!(b.state(), State::Stopped | State::Error), "{s:?}");
                }
                if let Some(t) = t {
                    prop_assert_eq!(t.from, before);
                    prop_assert_eq!(t.to, b.state());
                    prop_assert_ne!(t.from, t.to);
                }
            }
        }
    }
}
