//! Outside data over HTTP that isn't the broker's (Doc 14, 14.3: only `ai`, `fx` and `notify` speak HTTP).
//!
//! * [`alphavantage`]: Alpha Vantage's EARNINGS_CALENDAR, once a trading day at 8:00 ET (Doc 8, 8.11).

pub mod alphavantage;
