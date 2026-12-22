//! The market data hub (Doc 2; Doc 8, 8.4 and 8.5; Stage 5, B51): one feed of prices for every environment.
//!
//! * [`hub`] decides, purely: the line budget, which instruments are stale or blocked, when the whole feed is out,
//!   what is stored and which gaps are backfilled;
//! * [`run`] runs it on a [`ports::MarketDataFeed`] (IBKR's, on client id 12 of the paper Gateway, in production)
//!   and a [`ports::HistorySource`] for the backfill, and sends the engines their quotes, 1-minute bars, stale marks
//!   and the MarketData check;
//! * [`sink`] keeps bars and gaps in SQL Server through `store`;
//! * [`scanner`] makes the 8:30 list of suggestions for your approval (UNI-4), and [`earnings`] fetches the earnings
//!   calendar at 8:00 (Doc 8, 8.11), both B52;
//! * [`strength`] ranks the most traded US stocks before that, for the strategy that buys only strong ones.
//!
//! The hub never places an order: it depends on no adapter (Doc 14, 14.3).

pub mod earnings;
pub mod hub;
pub mod run;
pub mod scanner;
pub mod sink;
pub mod strength;

pub use hub::{Hub, HubEvent, Settings, TooManyLines};
pub use run::{Batch, Clock, Command, Counts, Followed, GapRow, Handle, Sink, SinkError, start};
pub use sink::{StoreScan, StoreSink};
