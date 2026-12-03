//! Test helpers (Doc 13, 13.5), never shipped: only dev-dependencies may use this crate (Doc 14, 14.3).
//!
//! - [`TestClock`]: the time is whatever the test sets.
//! - [`ScriptedFeed`]: a price feed that plays back the events it was given.
//! - [`ScriptedBroker`]: a stand-in for the IBKR adapter, for Paper and Live only, that answers each order as
//!   scripted, including not at all.
//! - [`days`]: synthetic market days, built from a seed, the same every time.
pub mod broker;
pub mod clock;
pub mod days;
pub mod feed;

pub use broker::{Change, Reply, ScriptedBroker};
pub use clock::TestClock;
pub use days::{BuiltDay, DaySpec, SymbolSpec};
pub use feed::{FeedCall, ScriptedFeed};
