//! Where an account's orders go (Doc 2; Doc 14, 14.2).
//!
//! An [`AccountActor`] for environment `E` holds an adapter that implements `ExecutionAdapter<E>`. The simulator's
//! adapter, [`SimAdapter`], implements it for `Virtual` only, and the IBKR adapter (Stage 5, B50) for Paper and Live
//! only, so a Virtual account can't send to IBKR and a Paper or Live account can't send to the simulator: those
//! programs don't compile (ENV-1 to ENV-3; the tests in `tests/ui`). Sending one account's order through another
//! account of the same environment is caught at run time instead, before the adapter sees it.
//!
//! The actor is the only writer of its account's orders and positions. Every intent is committed to the
//! [`Outbox`] before the adapter sees it and every execution before positions change, so a restart never sends an
//! entry twice or applies a fill twice ([`AccountActor::recover`]). Running, it reads exits, stops and halts from a
//! priority inbox ahead of entries, and a panic suspends only its own account ([`AccountActor::spawn`]). The crash
//! points of the kill drills are in [`fault`].
//!
//! The account's money, its cash ledger, positions, reservations, conversions and trade journal, is in [`ledger`].

mod actor;
pub mod fault;
pub mod ledger;
mod outbox;
mod sim;

pub use actor::{
    AccountActor, AccountView, BROKER_INBOX, ENTRY_INBOX, Handle, PRIORITY_INBOX, Pending,
    PlaceError, RecoverError, Recovery, SpawnError, Status,
};
pub use outbox::{IntentState, MemOutbox, Outbox, OutboxError, Saved};
pub use sim::SimAdapter;
