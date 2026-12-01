//! The IBKR adapter (Doc 8; Stage 5, B50): the only crate that talks to IB Gateway, through ibapi 5.8.0. It
//! converts everything at its edge, so the rest of the platform sees our types, decimal prices and our enums,
//! never ibapi's types or `f64` (8.1).
//!
//! The adapter itself, on one Gateway connection:
//!
//! - [`env`] says which Gateway, port and client ids each broker environment uses, for Paper and Live only;
//! - [`connect`] checks each connection before anything is sent: server version, account, settings;
//! - [`gateway`] is the seam to Gateway, and [`live_gateway`] its implementation on `ibapi::Client`;
//! - [`health`] follows the link and the settings from the message codes;
//! - [`adapter`] is [`ports::ExecutionAdapter`] for Paper and Live, with the order ids, the status map, the fills
//!   and the snapshots for matching after a restart.
//!
//! The decisions, moved from the spike, are pure (no I/O, no clock reads), so the same inputs always give the
//! same outputs and every decision can be replayed:
//!
//! - [`ticks`] parses IBKR's RT Volume and RT Trade Volume trade ticks;
//! - [`bars`] builds 5-second and 1-minute bars from those trades;
//! - [`pacing`] keeps historical-data requests, real-time bars included, inside IBKR's limits;
//! - [`orders`] builds the entry bracket, stop changes and the FX order on ibapi 5.8.0 types;
//! - [`codes`] decides what the adapter does with each IBKR message code;
//! - [`reconcile`] matches saved intents with what IBKR reports after a restart and while trading;
//! - [`protect`] decides what happens when a stop isn't confirmed, and never lets two sells cover the same shares;
//! - [`cash`] keeps Paper and Live entries inside the USD that both the ledger and IBKR report;
//! - [`settings`] checks IB Gateway's own settings at connect;
//! - [`scan`] runs IBKR's market scanner and reads daily bars for the 8:30 scanner list (B52).

pub mod adapter;
pub mod bars;
pub mod cash;
pub mod codes;
pub mod connect;
pub mod env;
pub mod feed;
pub mod gateway;
pub mod health;
pub mod live_gateway;
pub mod orders;
pub mod pacing;
pub mod paper;
pub mod protect;
pub mod reconcile;
pub mod scan;
pub mod settings;
pub mod stream;
pub mod ticks;
