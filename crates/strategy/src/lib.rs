//! The v1 strategies and the indicators they share (Doc 5, 5.7). Each is a pure function of closed bars, the
//! indicators and its parameters: no I/O, no clock and no randomness, so the same inputs always give the same
//! signals. The AI picks a strategy and parameters per stock, only inside the strategy's envelope.
//!
//! Prices are rounded to the cent: stops and targets down, a break-even stop up.

mod common;
pub mod indicators;
mod strategies;

pub use strategies::breakout_swing::{BreakoutSwing, BreakoutSwingParams, BreakoutSwingState};
pub use strategies::no_trade::{NoTrade, NoTradeParams};
pub use strategies::orb::{Orb, OrbParams, OrbState};
pub use strategies::trend_pullback::{TrendPullback, TrendPullbackParams, TrendPullbackState};
pub use strategies::vwap_reclaim::{VwapReclaim, VwapReclaimParams, VwapReclaimState};

use domain::{Horizon, ParamRange, Strategy};
use sha2::{Digest, Sha256};

/// What `ref.Strategy` records about one strategy version (Doc 3).
#[derive(Debug, Clone, PartialEq)]
pub struct Info {
    pub code: &'static str,
    pub version: u32,
    pub horizon: Horizon,
    pub description: &'static str,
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
        envelope: S::envelope(),
        default_params: serde_json::to_value(S::default_params()).expect("parameters serialize"),
        code_hash: hash(source),
    }
}

/// The reason each strategy gives with an entry, and its code: what a saved trade's `EntryReason` says of it.
pub const ENTRY_REASONS: [(&str, &str); 4] = [
    ("ORB_BREAKOUT", Orb::CODE),
    ("VWAP_RECLAIM", VwapReclaim::CODE),
    ("TREND_PULLBACK", TrendPullback::CODE),
    ("BREAKOUT", BreakoutSwing::CODE),
];

/// Every strategy, in the order the dashboard lists them.
pub fn catalogue() -> Vec<Info> {
    vec![
        info::<Orb>(include_str!("strategies/orb.rs")),
        info::<VwapReclaim>(include_str!("strategies/vwap_reclaim.rs")),
        info::<TrendPullback>(include_str!("strategies/trend_pullback.rs")),
        info::<BreakoutSwing>(include_str!("strategies/breakout_swing.rs")),
        info::<NoTrade>(include_str!("strategies/no_trade.rs")),
    ]
}
