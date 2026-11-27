use domain::{AccountId, Env, EnvKind, OrderIntent};
use ports::{AdapterError, ExecutionAdapter, SubmitAck};
use std::fmt;

/// Why an order wasn't sent, or wasn't accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaceError<E: EnvKind> {
    /// The order is for another account of the same environment. It never reaches the adapter.
    WrongAccount {
        actor: AccountId<E>,
        intent: AccountId<E>,
    },
    /// The adapter refused it, or couldn't be reached.
    Adapter(AdapterError),
}

impl<E: EnvKind> fmt::Display for PlaceError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlaceError::WrongAccount { actor, intent } => write!(
                f,
                "the order is for {} account {intent}, but this actor sends for {actor}",
                E::ENV
            ),
            PlaceError::Adapter(e) => write!(f, "{e}"),
        }
    }
}

impl<E: EnvKind> std::error::Error for PlaceError<E> {}

/// The single sender of orders for one account. The bound `A: ExecutionAdapter<E>` is what keeps environments
/// apart: an actor can only be built with an adapter for its own environment.
#[derive(Debug)]
pub struct AccountActor<E: EnvKind, A: ExecutionAdapter<E>> {
    account: AccountId<E>,
    adapter: A,
}

impl<E: EnvKind, A: ExecutionAdapter<E>> AccountActor<E, A> {
    pub fn new(account: AccountId<E>, adapter: A) -> Self {
        AccountActor { account, adapter }
    }

    pub fn account(&self) -> AccountId<E> {
        self.account
    }

    pub fn env(&self) -> Env {
        E::ENV
    }

    pub fn adapter(&self) -> &A {
        &self.adapter
    }

    /// Sends one order. An order for another environment doesn't compile; an order for another account of the same
    /// environment is refused here.
    pub async fn place(&self, intent: &OrderIntent<E>) -> Result<SubmitAck, PlaceError<E>> {
        if intent.account != self.account {
            return Err(PlaceError::WrongAccount {
                actor: self.account,
                intent: intent.account,
            });
        }
        self.adapter
            .submit(intent)
            .await
            .map_err(PlaceError::Adapter)
    }
}
