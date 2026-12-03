//! The Virtual-mode simulator (Doc 9).
//!
//! - `engine`: live Virtual fills from IBKR's quotes and trade prints, one `Sim` per stock.
//! - `bars`: the rules for filling from 1-minute bars, used to replay a restart and for backtests.
//! - `calibration`: the report that sets a shadow simulator's predictions next to IBKR's fills (9.10).
//! - `costs`: IBKR Canada's Fixed commission, the regulatory fees on top of it, and the CAD to USD cost.
//!
//! Everything here is pure and deterministic: the same inputs always give the same fills.

pub mod bars;
pub mod calibration;
pub mod costs;
pub mod engine;
