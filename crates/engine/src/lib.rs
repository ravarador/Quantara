//! The engine (Doc 5; Doc 10): one Virtual account's trading day, offline, on the simulator, and Live's way to the
//! broker behind its arming ([`live`]).

pub mod backtest;
pub mod bot;
pub mod cash;
pub mod cashplan;
pub mod claude;
pub mod desk;
pub mod driver;
pub mod engine;
pub mod entry;
pub mod live;
pub mod monitor;
pub mod picks;
pub mod prompt;
pub mod protect;
pub mod reconcile;
pub mod reconciler;
pub mod regime;
pub mod runner;
pub mod schedule;
pub mod shadow;
pub mod snapshot;
pub mod supervisor;
pub mod universe;
pub mod venue;
