//! Reliability and security pieces of the service (Doc 10), testable without Windows or IBKR.
//!
//! * [`arming`]: Live's arming, in memory only, so every start is disarmed (ENV-5).
//! * [`audit`]: the audit log's hash chain, the same bytes as the database's (V001), and its check.
//! * [`health`]: the fail-closed health board behind NFR-2. Entries need every required check fresh and up;
//!   sending any order needs the database first, because every intent is saved before it is sent.
//! * [`watchdog`]: catches a supervisor loop that hangs while the process still runs.
//! * [`backoff`]: reconnect delays with jitter, reset only after a connection stays up.
//! * [`alerts`]: when an alert goes to the dashboard and when it also goes to Telegram.
//! * [`halts`]: the halts in force, by scope, and who may halt and resume.
//! * [`secrets`]: the secrets file (SEC-3): one DPAPI blob per secret, values that never print.
//! * [`selftest`]: the DPAPI self-test the service runs at every start (Stage 5, S5.6).
//! * [`passwords`]: Argon2id hashes of your dashboard password and PIN, and the rules for them and the username.
//! * [`config`]: reading and checking `tradingd.toml`.
//! * [`disk`]: the Disk check's free space and its thresholds.
//!
//! `unsafe` is denied here, as everywhere, except for the Windows calls: DPAPI's two, and the free-space one in
//! [`disk`].

pub mod alerts;
pub mod arming;
pub mod audit;
pub mod backoff;
pub mod config;
pub mod disk;
pub mod files;
pub mod halts;
pub mod health;
pub mod passwords;
pub mod secrets;
pub mod selftest;
#[cfg(test)]
mod testing;
pub mod watchdog;

/// Milliseconds on a monotonic clock (`std::time::Instant` in production), so a change to the wall clock can
/// neither extend a health report nor fake a heartbeat.
pub type Millis = u64;
