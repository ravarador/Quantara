//! The strategies and the indicators they share (Doc 5, 5.7). Each is a pure function of closed bars, the
//! indicators and its parameters: no I/O, no clock and no randomness, so the same inputs always give the same
//! signals. The AI picks a strategy and parameters per stock, only inside the strategy's envelope.
//!
//! Prices are rounded to the cent: stops and targets down, a break-even stop up.

mod common;
pub mod indicators;
mod strategies;
/// Here and not in `strategies/mod.rs`, which every version's hash covers: version 1's code stays as it was.
#[path = "strategies/trend_pullback_v2.rs"]
mod trend_pullback_v2;

pub use strategies::breakout_swing::{BreakoutSwing, BreakoutSwingParams, BreakoutSwingState};
pub use strategies::no_trade::{NoTrade, NoTradeParams};
pub use strategies::orb::{Orb, OrbParams, OrbState};
pub use strategies::trend_pullback::{TrendPullback, TrendPullbackParams, TrendPullbackState};
pub use strategies::vwap_reclaim::{VwapReclaim, VwapReclaimParams, VwapReclaimState};
pub use trend_pullback_v2::{TrendPullbackV2, TrendPullbackV2Params, TrendPullbackV2State};

use domain::{Backdrop, Env, Horizon, ParamRange, Strategy};
use sha2::{Digest, Sha256};

/// What `ref.Strategy` records about one strategy version (Doc 3).
#[derive(Debug, Clone, PartialEq)]
pub struct Info {
    pub code: &'static str,
    pub version: u32,
    pub horizon: Horizon,
    pub description: &'static str,
    /// Its own stop and last day do all its selling ([`Strategy::OWN_EXITS`]).
    pub own_exits: bool,
    /// It enters only when it knows the day's backdrop ([`Strategy::may_enter`]). A backtest doesn't: no past day's
    /// wide search was kept.
    pub needs_backdrop: bool,
    pub envelope: Vec<ParamRange>,
    pub default_params: serde_json::Value,
    /// SHA-256 of the strategy's source together with the shared code it runs, with line endings made LF. A
    /// change to any of it needs a new version; a test pins each hash so the change can't go unnoticed.
    pub code_hash: [u8; 32],
}

impl Info {
    /// `ref.Strategy.Horizon`.
    pub fn horizon_db(&self) -> &'static str {
        match self.horizon {
            Horizon::Intraday => "INTRADAY",
            Horizon::MultiDay => "MULTIDAY",
        }
    }

    /// `ref.Strategy.EnvelopeJson`.
    pub fn envelope_json(&self) -> String {
        serde_json::to_string(&self.envelope).expect("an envelope serializes")
    }
}

const SHARED: [&str; 3] = [
    include_str!("common.rs"),
    include_str!("indicators.rs"),
    include_str!("strategies/mod.rs"),
];

fn hash(own: &str) -> [u8; 32] {
    let mut h = Sha256::new();
    for part in std::iter::once(own).chain(SHARED) {
        h.update(part.replace("\r\n", "\n").as_bytes());
        h.update([0u8]);
    }
    h.finalize().into()
}

fn info<S: Strategy>(source: &str) -> Info {
    Info {
        code: S::CODE,
        version: S::VERSION,
        horizon: S::HORIZON,
        description: S::DESCRIPTION,
        own_exits: S::OWN_EXITS,
        needs_backdrop: S::may_enter(&S::default_params(), &Backdrop::default()).is_err(),
        envelope: S::envelope(),
        default_params: serde_json::to_value(S::default_params()).expect("parameters serialize"),
        code_hash: hash(source),
    }
}

/// The reason each strategy version gives with an entry, its code and its version: what a saved trade's
/// `EntryReason` says of it.
pub const ENTRY_REASONS: [(&str, &str, u32); 5] = [
    ("ORB_BREAKOUT", Orb::CODE, Orb::VERSION),
    ("VWAP_RECLAIM", VwapReclaim::CODE, VwapReclaim::VERSION),
    (
        "TREND_PULLBACK",
        TrendPullback::CODE,
        TrendPullback::VERSION,
    ),
    (
        "STRONG_PULLBACK",
        TrendPullbackV2::CODE,
        TrendPullbackV2::VERSION,
    ),
    ("BREAKOUT", BreakoutSwing::CODE, BreakoutSwing::VERSION),
];

/// Every strategy version this build can run, in the order the dashboard lists them. One that is no longer offered
/// stays: its past trades name it, a position it opened is still its to close, and a backtest can still run it.
pub fn catalogue() -> Vec<Info> {
    vec![
        info::<Orb>(include_str!("strategies/orb.rs")),
        info::<VwapReclaim>(include_str!("strategies/vwap_reclaim.rs")),
        info::<TrendPullback>(include_str!("strategies/trend_pullback.rs")),
        info::<TrendPullbackV2>(include_str!("strategies/trend_pullback_v2.rs")),
        info::<BreakoutSwing>(include_str!("strategies/breakout_swing.rs")),
        info::<NoTrade>(include_str!("strategies/no_trade.rs")),
    ]
}

/// The versions the AI may choose from in `env`. Virtual tries what is new. Paper and Live, which rehearse for real
/// money and trade it, keep the list they had until Virtual's own results have earned a new version its place.
pub fn offered(env: Env) -> Vec<Info> {
    let virtual_only = [(TrendPullbackV2::CODE, TrendPullbackV2::VERSION)];
    // Neither covered its fees in the history test.
    let not_in_virtual = [
        (TrendPullback::CODE, TrendPullback::VERSION),
        (BreakoutSwing::CODE, BreakoutSwing::VERSION),
    ];
    let hidden: &[(&str, u32)] = match env {
        Env::Virtual => &not_in_virtual,
        Env::Paper | Env::Live => &virtual_only,
    };
    catalogue()
        .into_iter()
        .filter(|i| !hidden.contains(&(i.code, i.version)))
        .collect()
}

/// One version, or None when this build has no such one.
pub fn find(code: &str, version: u32) -> Option<Info> {
    catalogue()
        .into_iter()
        .find(|i| i.code == code && i.version == version)
}
