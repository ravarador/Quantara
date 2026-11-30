//! Connections and the connection pool (Doc 3, 3.15).
//!
//! The pool is bb8 with our own manager rather than `bb8-tiberius`, which hands back a connection that is still
//! inside an open transaction: the next task's work then joins it and is never committed (the dbspike found this).
//! [`GuardedManager`] checks `@@TRANCOUNT` at every checkout and discards such a connection, so SQL Server rolls
//! the abandoned work back.

use crate::StoreError;
use std::fmt;
use std::time::Duration;
use tiberius::{AuthMethod, EncryptionLevel};
use tokio::net::TcpStream;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

pub type Client = tiberius::Client<Compat<TcpStream>>;
pub type Pool = bb8::Pool<GuardedManager>;

/// A connection taken from a [`Pool`]; it goes back when dropped.
pub type Pooled<'a> = bb8::PooledConnection<'a, GuardedManager>;

/// How long a new connection may take, from the TCP connect to the end of the login.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a task waits for a pooled connection.
pub const CHECKOUT_TIMEOUT: Duration = Duration::from_secs(10);

/// Where to connect and as whom. Built from `tradingd.toml`'s `[database]` by the programs.
#[derive(Clone, Debug)]
pub struct Settings {
    pub host: String,
    pub port: u16,
    pub database: String,
    pub login: Login,
    /// Shown in SQL Server's session list, such as `tradingd` or `tradingctl`.
    pub application_name: String,
}

#[derive(Clone)]
pub enum Login {
    /// The Windows identity of the process: `NT SERVICE\tradingd` for the service, your own for tradingctl.
    /// No password is stored anywhere (Doc 10, 10.3).
    Windows,
    /// A SQL Server login. Only tests use it, against a test server; tradingd.toml has no way to ask for it.
    Sql { user: String, password: String },
}

impl fmt::Debug for Login {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Login::Windows => f.write_str("Windows"),
            Login::Sql { user, .. } => write!(f, "Sql {{ user: {user:?}, password: *** }}"),
        }
    }
}

impl Settings {
    fn config(&self) -> Result<tiberius::Config, StoreError> {
        let mut c = tiberius::Config::new();
        c.host(&self.host);
        c.port(self.port);
        c.database(&self.database);
        c.application_name(&self.application_name);
        // Encrypted, trusting the server's own certificate: SQL Server listens on 127.0.0.1 only (Doc 11, 11.5),
        // and its self-signed certificate is what `sqlcmd -C` trusts in Doc 11's commands.
        c.encryption(EncryptionLevel::Required);
        c.trust_cert();
        match &self.login {
            Login::Sql { user, password } => {
                c.authentication(AuthMethod::sql_server(user, password))
            }
            #[cfg(windows)]
            Login::Windows => c.authentication(AuthMethod::Integrated),
            #[cfg(not(windows))]
            Login::Windows => {
                return Err(StoreError::Unsupported(
                    "a Windows login to SQL Server works only on Windows",
                ));
            }
        }
        Ok(c)
    }

    /// For logs: where, never how.
    pub fn describe(&self) -> String {
        format!("{}:{}/{}", self.host, self.port, self.database)
    }
}

/// One connection, outside the pool: for tradingctl and the migration runner.
pub async fn connect(settings: &Settings) -> Result<Client, StoreError> {
    let config = settings.config()?;
    let open = async {
        let tcp = TcpStream::connect(config.get_addr()).await?;
        tcp.set_nodelay(true)?;
        Ok::<_, StoreError>(Client::connect(config, tcp.compat_write()).await?)
    };
    tokio::time::timeout(CONNECT_TIMEOUT, open)
        .await
        .map_err(|_| StoreError::Timeout(CONNECT_TIMEOUT.as_secs()))?
}

/// Refuses to hand out a connection that still has a transaction open; bb8 then discards it, the socket closes, and
/// SQL Server rolls the abandoned work back.
pub struct GuardedManager {
    settings: Settings,
}

impl GuardedManager {
    pub fn new(settings: Settings) -> Self {
        Self { settings }
    }
}

impl bb8::ManageConnection for GuardedManager {
    type Connection = Client;
    type Error = StoreError;

    async fn connect(&self) -> Result<Client, StoreError> {
        connect(&self.settings).await
    }

    async fn is_valid(&self, conn: &mut Client) -> Result<(), StoreError> {
        let row = conn
            .simple_query("SELECT @@TRANCOUNT")
            .await?
            .into_row()
            .await?;
        let open: i32 = row
            .and_then(|r| r.get(0))
            .ok_or(StoreError::Shape("@@TRANCOUNT"))?;
        if open == 0 {
            Ok(())
        } else {
            Err(StoreError::OpenTransaction(open))
        }
    }

    fn has_broken(&self, _conn: &mut Client) -> bool {
        false
    }
}

/// The pool, checking every connection at checkout. It opens connections when they are first needed, so it can be
/// built while SQL Server is still starting.
pub fn pool(settings: Settings, max_size: u32) -> Pool {
    bb8::Pool::builder()
        .max_size(max_size)
        .test_on_check_out(true)
        .connection_timeout(CHECKOUT_TIMEOUT)
        .build_unchecked(GuardedManager::new(settings))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_password_never_prints() {
        let s = Settings {
            host: "127.0.0.1".into(),
            port: 1433,
            database: "Trading".into(),
            login: Login::Sql {
                user: "sa".into(),
                password: "Hunter2-very-secret".into(),
            },
            application_name: "test".into(),
        };
        let shown = format!("{s:?} {}", s.describe());
        assert!(!shown.contains("Hunter2"), "{shown}");
        assert!(
            shown.contains("password: ***") && shown.contains("127.0.0.1:1433/Trading"),
            "{shown}"
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn a_windows_login_is_refused_off_windows() {
        let s = Settings {
            host: "127.0.0.1".into(),
            port: 1433,
            database: "Trading".into(),
            login: Login::Windows,
            application_name: "test".into(),
        };
        assert!(matches!(s.config(), Err(StoreError::Unsupported(_))));
    }
}
