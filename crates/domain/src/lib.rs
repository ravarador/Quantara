//! Shared types for the other crates (Doc 14, 14.2): the environments and their sealed markers, ids, money,
//! orders, prices and bars, signals, and the `Strategy` and `Clock` traits.
//!
//! Pure: no I/O, no reading of the system clock and no Tokio, so the pure crates (calendar, risk, strategy, sim,
//! gates) can use it (Doc 14, 14.3). Every amount and price is a `Decimal`, never a float.
pub mod clock;
pub mod env;
pub mod ids;
pub mod market;
pub mod money;
pub mod order;
pub mod strategy;

pub use clock::Clock;
pub use env::{BrokerEnv, Env, EnvKind, Live, Paper, Virtual};
pub use ids::{AccountId, BotId, IdError, IntentId, RiskDecisionId};
pub use market::{Bar, GapReason, MarketEvent, PriceLabel, Quote, Symbol, SymbolError};
pub use money::{Currency, CurrencyMismatch, Money};
pub use order::{OrderError, OrderIntent, OrderSpec, OrderType, Purpose, Side, TimeInForce};
pub use strategy::{
    Backdrop, Features, Horizon, ParamError, ParamRange, PositionView, Signal, Strategy,
};
