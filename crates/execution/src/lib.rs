//! Where an account's orders go (Doc 2; Doc 14, 14.2).
//!
//! An [`AccountActor`] for environment `E` holds an adapter that implements `ExecutionAdapter<E>`. The simulator's
//! adapter, [`SimAdapter`], implements it for `Virtual` only, and the IBKR adapter (Stage 5, B50) for Paper and Live
//! only, so a Virtual account can't send to IBKR and a Paper or Live account can't send to the simulator: those
//! programs don't compile (ENV-1 to ENV-3; the tests in `tests/ui`). Sending one account's order through another
//! account of the same environment is caught at run time instead, before the adapter sees it.
//!
//! Here the actor is the type-level shape. Its mailbox, the outbox and restart handling come in Stage 5's B26.

mod actor;
mod sim;

pub use actor::{AccountActor, PlaceError};
pub use sim::SimAdapter;
