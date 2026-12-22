//! The only crate that talks to SQL Server (Doc 14, 14.3): connections, the guarded pool, the migration runner and the
//! repositories. Everything else asks this crate, so switching driver stays here (Doc 3, 3.15): the fallback,
//! `tiberius-ng` 0.13.2, takes the same code with `use tiberius_ng as tiberius;` in the modules and one line in
//! Cargo.toml.

pub mod accounts;
pub mod activity;
pub mod ai;
pub mod alerts;
pub mod backups;
pub mod balances;
pub mod book;
pub mod broker_order;
pub mod cash_plan;
pub mod conn;
pub mod earnings;
pub mod halts;
pub mod journal;
pub mod limits;
pub mod md;
pub mod migrate;
pub mod promotion;
pub mod recon;
pub mod scanner;
pub mod shadow;
pub mod simulator;
pub mod stocks;
pub mod strategies;
pub mod tables;
pub mod views;

pub use conn::{Client, GuardedManager, Login, Pool, Pooled, Settings, connect, pool};

/// Every way a call into the database can fail. Messages never hold a password.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("SQL Server: {0}")]
    Db(#[from] tiberius::error::Error),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("SQL Server didn't answer within {0} seconds")]
    Timeout(u64),
    #[error("{0}")]
    Unsupported(&'static str),
    #[error("a pooled connection came back with {0} open transaction(s), so it was discarded")]
    OpenTransaction(i32),
    #[error("{0}")]
    Migration(String),
    #[error("{0}")]
    Refused(String),
    #[error("the result had no row or column where one was expected: {0}")]
    Shape(&'static str),
}

impl StoreError {
    /// SQL Server's error number, such as 229 for a refused permission or 51010 for a limit raised too soon.
    pub fn code(&self) -> Option<u32> {
        match self {
            StoreError::Db(e) => e.code(),
            _ => None,
        }
    }

    /// SQL Server's own message, without "SQL Server:" in front, for an error the server raised.
    pub fn server_message(&self) -> Option<&str> {
        match self {
            StoreError::Db(tiberius::error::Error::Server(t)) => Some(t.message()),
            _ => None,
        }
    }
}

impl From<bb8::RunError<StoreError>> for StoreError {
    fn from(e: bb8::RunError<StoreError>) -> Self {
        match e {
            bb8::RunError::User(e) => e,
            bb8::RunError::TimedOut => StoreError::Timeout(conn::CHECKOUT_TIMEOUT.as_secs()),
        }
    }
}
