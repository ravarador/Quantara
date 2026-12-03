//! The dashboard's API (Doc 4): one HTTP service on 127.0.0.1:8740 with JSON under `/api/v1`, one WebSocket, and the
//! built dashboard for every other path. It answers only on this PC, needs your sign-in for everything but
//! `/api/v1/health`, and your PIN for anything that raises risk (Doc 4, 4.3).
//!
//! Environment-scoped routes live under `/api/v1/env/{env}/`, and each asks the backend for that environment only,
//! so a Paper route can't read a Live row; an id from another environment is refused as `ENV_MISMATCH` (ENV-2).

pub mod alerts;
pub mod arming;
pub mod auth;
pub mod backend;
pub mod backtests;
pub mod backups;
pub mod calibration;
pub mod cash_plan;
pub mod halts;
pub mod heartbeat;
pub mod holds;
pub mod limits;
pub mod problem;
pub mod promotions;
pub mod recon;
pub mod review;
pub mod routes;
pub mod scanner;
pub mod server;
pub mod simulator;
pub mod sql;
pub mod status;
pub mod stocks;
pub mod telegram;
pub mod types;
pub mod ws;

pub use backend::{Backend, MemoryBackend};
pub use server::{Api, Config, router, watch_resets};
pub use status::Monitor;
