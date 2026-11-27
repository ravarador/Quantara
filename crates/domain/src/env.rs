//! The three environments (Doc 2, ENV-1 to ENV-3). Each has a marker type, and the markers are sealed: no crate
//! outside this one can add an environment, so code generic over `E: EnvKind` only ever sees these three.

use std::fmt;

/// An environment as a value, for logs, the database's `Env` columns and the API.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Env {
    Virtual,
    Paper,
    Live,
}

impl Env {
    /// The text the database stores, as its `CK_*_Env` constraints spell it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Env::Virtual => "VIRTUAL",
            Env::Paper => "PAPER",
            Env::Live => "LIVE",
        }
    }

    /// The environment for the database's text. Anything else, in any other case, is `None`.
    pub fn from_db(text: &str) -> Option<Env> {
        match text {
            "VIRTUAL" => Some(Env::Virtual),
            "PAPER" => Some(Env::Paper),
            "LIVE" => Some(Env::Live),
            _ => None,
        }
    }

    /// Whether orders go to IBKR (Paper and Live) rather than to the simulator (Virtual).
    pub const fn uses_broker(self) -> bool {
        !matches!(self, Env::Virtual)
    }
}

impl fmt::Display for Env {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

mod sealed {
    pub trait Sealed {}
}

/// Implemented by the three marker types only. The markers are plain values, so types generic over one can
/// derive `Clone`, `Debug` and `PartialEq`.
pub trait EnvKind:
    sealed::Sealed + Copy + fmt::Debug + Eq + std::hash::Hash + Send + Sync + 'static
{
    const ENV: Env;
}

/// The environments whose orders go to IBKR. An adapter for the broker is generic over this, so it can't be
/// built for Virtual.
pub trait BrokerEnv: EnvKind {}

/// Fake money on real prices, filled by the simulator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Virtual;
/// IBKR's paper account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Paper;
/// Real money.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Live;

impl sealed::Sealed for Virtual {}
impl sealed::Sealed for Paper {}
impl sealed::Sealed for Live {}
impl EnvKind for Virtual {
    const ENV: Env = Env::Virtual;
}
impl EnvKind for Paper {
    const ENV: Env = Env::Paper;
}
impl EnvKind for Live {
    const ENV: Env = Env::Live;
}
impl BrokerEnv for Paper {}
impl BrokerEnv for Live {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_database_text_round_trips_and_nothing_else_is_an_environment() {
        for env in [Env::Virtual, Env::Paper, Env::Live] {
            assert_eq!(Env::from_db(env.as_str()), Some(env));
            assert_eq!(env.to_string(), env.as_str());
        }
        for other in ["", "virtual", "Paper", "LIVE ", "STAGING"] {
            assert_eq!(Env::from_db(other), None, "{other:?}");
        }
    }

    #[test]
    fn each_marker_names_its_own_environment() {
        assert_eq!(Virtual::ENV, Env::Virtual);
        assert_eq!(Paper::ENV, Env::Paper);
        assert_eq!(Live::ENV, Env::Live);
    }

    #[test]
    fn only_paper_and_live_use_the_broker() {
        assert!(!Env::Virtual.uses_broker());
        assert!(Env::Paper.uses_broker());
        assert!(Env::Live.uses_broker());
        fn broker<E: BrokerEnv>() -> Env {
            E::ENV
        }
        assert_eq!(
            [broker::<Paper>(), broker::<Live>()],
            [Env::Paper, Env::Live]
        );
    }
}
