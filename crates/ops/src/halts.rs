//! Halts (RISK-4; Doc 4, 4.3; Doc 10, 10.5): you stop new entries in one environment or in all of them, from the
//! dashboard or with /halt on Telegram, and resume with your PIN from the dashboard.
//!
//! A halt never needs the PIN, works while PIN actions are locked, and only ever lowers risk: no new entries, working
//! entries cancelled, protective stops and targets left in place. Each halt or resume is one row in
//! `ops.TradingHalt`; the latest row per scope (`ops.vTradingHalt`) is the state, so a halt survives a restart.
//!
//! An environment is halted when its own scope is, or when `ALL` is: halting everything is the emergency stop, and
//! resuming `ALL` leaves an environment halted on its own still halted.

use crate::audit::Actor;
use crate::health::Env;
use chrono::{DateTime, Utc};
use std::collections::BTreeMap;

/// The scopes of `CK_Halt_Scope`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Scope {
    All,
    Env(Env),
}

impl Scope {
    pub const EVERY: [Scope; 4] = [
        Scope::All,
        Scope::Env(Env::Virtual),
        Scope::Env(Env::Paper),
        Scope::Env(Env::Live),
    ];

    pub const fn db_name(self) -> &'static str {
        match self {
            Scope::All => "ALL",
            Scope::Env(Env::Virtual) => "VIRTUAL",
            Scope::Env(Env::Paper) => "PAPER",
            Scope::Env(Env::Live) => "LIVE",
        }
    }

    pub fn from_db(text: &str) -> Option<Scope> {
        Scope::EVERY.into_iter().find(|s| s.db_name() == text)
    }

    /// As a message says it: "every environment", "Paper".
    pub const fn words(self) -> &'static str {
        match self {
            Scope::All => "every environment",
            Scope::Env(Env::Virtual) => "Virtual",
            Scope::Env(Env::Paper) => "Paper",
            Scope::Env(Env::Live) => "Live",
        }
    }
}

/// Who may halt and resume: `CK_Halt_Actor`, and `CK_Halt_TelegramHaltsOnly` for what Telegram may do.
pub fn may(actor: Actor, action: Action) -> bool {
    match actor {
        Actor::User | Actor::System => true,
        Actor::Telegram => action == Action::Halt,
        Actor::Ai => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Halt,
    Resume,
}

impl Action {
    pub const fn db_name(self) -> &'static str {
        match self {
            Action::Halt => "HALT",
            Action::Resume => "RESUME",
        }
    }

    pub fn from_db(text: &str) -> Option<Action> {
        [Action::Halt, Action::Resume]
            .into_iter()
            .find(|a| a.db_name() == text)
    }
}

/// One halt in force.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Halt {
    pub actor: Actor,
    /// Why, in your words or the service's: "/halt from Telegram".
    pub reason: String,
    pub since_utc: DateTime<Utc>,
}

/// The halts in force, by scope.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HaltSet {
    halts: BTreeMap<Scope, Halt>,
}

impl HaltSet {
    pub fn new() -> HaltSet {
        HaltSet::default()
    }

    /// The scope's own halt, if any.
    pub fn get(&self, scope: Scope) -> Option<&Halt> {
        self.halts.get(&scope)
    }

    /// Applies one row: a halt sets the scope's halt, a resume clears it. Halting a scope already halted keeps the
    /// first halt, so the time it shows is when entries stopped.
    pub fn apply(&mut self, scope: Scope, action: Action, halt: Halt) {
        match action {
            Action::Halt => {
                self.halts.entry(scope).or_insert(halt);
            }
            Action::Resume => {
                self.halts.remove(&scope);
            }
        }
    }

    /// Whether new entries are halted in `env`: by its own scope or by `ALL`.
    pub fn halted(&self, env: Env) -> bool {
        self.why(env).is_some()
    }

    /// What halts `env`: `ALL` first, as the wider halt, then its own.
    pub fn why(&self, env: Env) -> Option<(Scope, &Halt)> {
        [Scope::All, Scope::Env(env)]
            .into_iter()
            .find_map(|s| self.halts.get(&s).map(|h| (s, h)))
    }

    /// Every halt in force, in scope order.
    pub fn iter(&self) -> impl Iterator<Item = (Scope, &Halt)> {
        self.halts.iter().map(|(s, h)| (*s, h))
    }

    pub fn is_empty(&self) -> bool {
        self.halts.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(min: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 1, 15, min, 0).unwrap()
    }

    fn halt(actor: Actor, min: u32) -> Halt {
        Halt {
            actor,
            reason: "test".into(),
            since_utc: at(min),
        }
    }

    #[test]
    fn halting_everything_halts_each_environment_and_one_environment_only_itself() {
        let mut s = HaltSet::new();
        assert!(Env::ALL.iter().all(|e| !s.halted(*e)));
        s.apply(Scope::Env(Env::Paper), Action::Halt, halt(Actor::User, 1));
        assert!(s.halted(Env::Paper));
        assert!(!s.halted(Env::Virtual) && !s.halted(Env::Live));
        s.apply(Scope::All, Action::Halt, halt(Actor::Telegram, 2));
        assert!(Env::ALL.iter().all(|e| s.halted(*e)));
        // The wider halt is the one shown.
        let (scope, h) = s.why(Env::Paper).unwrap();
        assert_eq!((scope, h.actor), (Scope::All, Actor::Telegram));
    }

    #[test]
    fn resuming_everything_leaves_an_environment_halted_on_its_own() {
        let mut s = HaltSet::new();
        s.apply(Scope::Env(Env::Live), Action::Halt, halt(Actor::User, 1));
        s.apply(Scope::All, Action::Halt, halt(Actor::Telegram, 2));
        s.apply(Scope::All, Action::Resume, halt(Actor::User, 3));
        assert!(s.halted(Env::Live), "Live was halted on its own");
        assert!(!s.halted(Env::Virtual) && !s.halted(Env::Paper));
        s.apply(Scope::Env(Env::Live), Action::Resume, halt(Actor::User, 4));
        assert!(s.is_empty());
    }

    #[test]
    fn a_second_halt_keeps_the_time_entries_first_stopped() {
        let mut s = HaltSet::new();
        s.apply(Scope::All, Action::Halt, halt(Actor::Telegram, 1));
        s.apply(Scope::All, Action::Halt, halt(Actor::User, 9));
        let h = s.get(Scope::All).unwrap();
        assert_eq!((h.actor, h.since_utc), (Actor::Telegram, at(1)));
    }

    #[test]
    fn telegram_may_halt_but_never_resume_and_the_ai_may_do_neither() {
        assert!(may(Actor::Telegram, Action::Halt));
        assert!(!may(Actor::Telegram, Action::Resume));
        assert!(!may(Actor::Ai, Action::Halt) && !may(Actor::Ai, Action::Resume));
        assert!(may(Actor::User, Action::Resume) && may(Actor::System, Action::Halt));
    }

    #[test]
    fn the_names_are_the_database_s() {
        for s in Scope::EVERY {
            assert_eq!(Scope::from_db(s.db_name()), Some(s));
        }
        assert_eq!(Scope::from_db("EVERYTHING"), None);
        assert_eq!(Action::from_db("HALT"), Some(Action::Halt));
        assert_eq!(Action::from_db("PAUSE"), None);
    }
}
