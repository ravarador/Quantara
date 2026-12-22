//! The Virtual-mode simulator (Doc 9).
//!
//! - `engine`: live Virtual fills from IBKR's quotes and trade prints, one `Sim` per stock.
//! - `bars`: the rules for filling from 1-minute bars, used to replay a restart and for backtests.
//! - `calibration`: the report that sets a shadow simulator's predictions next to IBKR's fills (9.10).
//! - `costs`: IBKR Canada's two price plans, the regulatory fees on top of either, and the CAD to USD cost.
//! - `model`: the settings you tune, as one model with the version its fills are written down under (9.10).
//!
//! Everything here is pure and deterministic: the same inputs always give the same fills.

pub mod bars;
pub mod calibration;
pub mod costs;
pub mod engine;
pub mod model;
