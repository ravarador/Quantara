//! Helpers for tradingctl's tests: a database of their own on the test server, a config file that points at it, and
//! random test passwords and PINs that live only in the test's memory. See crates/store/tests/sqlserver.rs for how to
//! point the tests at a server.

// Each test file uses a part of this.
#![allow(dead_code)]

use ops::secrets::Secret;
use std::path::{Path, PathBuf};
use store::{Login, Settings};

pub fn admin_login() -> Login {
    match std::env::var("TRADING_TEST_SQL_LOGIN").as_deref() {
        Ok("windows") => Login::Windows,
        Ok(user) => Login::Sql {
            user: user.to_string(),
            password: std::env::var("TRADING_TEST_SQL_PASSWORD")
                .expect("set TRADING_TEST_SQL_PASSWORD"),
        },
        Err(_) => panic!("set TRADING_TEST_SQL_LOGIN to run the SQL Server tests"),
    }
}

/// The test server: TRADING_TEST_SQL_HOST and TRADING_TEST_SQL_PORT, by default 127.0.0.1 and 1433.
pub fn test_server() -> (String, u16) {
    let host = std::env::var("TRADING_TEST_SQL_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let port = match std::env::var("TRADING_TEST_SQL_PORT") {
        Ok(p) => p
            .parse()
            .unwrap_or_else(|_| panic!("TRADING_TEST_SQL_PORT must be a port number, not {p:?}")),
        Err(_) => 1433,
    };
    (host, port)
}

pub fn settings(database: &str) -> Settings {
    let (host, port) = test_server();
    Settings {
        host,
        port,
        database: database.into(),
        login: admin_login(),
        application_name: "tradingctl-tests".into(),
    }
}

pub fn repo_db() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../db")
}

/// The shipped example config, pointed at `database` and at folders under `dir`.
pub fn config(dir: &Path, database: &str) -> PathBuf {
    let example = include_str!("../../../../config/tradingd.example.toml");
    let d = dir.display();
    let (host, port) = test_server();
    let server = "host = \"127.0.0.1\"\nport = 1433\n";
    assert!(
        example.contains(server),
        "the example's [database] has moved"
    );
    let t = example
        .replace(server, &format!("host = \"{host}\"\nport = {port}\n"))
        .replace(
            "database = \"Trading\"",
            &format!("database = \"{database}\""),
        )
        .replace(r"data = 'C:\ProgramData\Trading'", &format!("data = '{d}'"))
        .replace(
            r"logs = 'C:\ProgramData\Trading\logs'",
            &format!("logs = '{d}/logs'"),
        )
        .replace(
            r"secrets = 'C:\ProgramData\Trading\secrets.dpapi'",
            &format!("secrets = '{d}/secrets.dpapi'"),
        );
    let p = dir.join("tradingd.toml");
    std::fs::write(&p, t).unwrap();
    p
}

/// A fresh database with the production options and V001 applied. It is dropped when the `TestDb` is, also after a
/// failed assertion, so a failing test leaves nothing behind on the server.
pub struct TestDb {
    pub name: String,
}

impl TestDb {
    pub async fn create(tag: &str) -> TestDb {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .subsec_nanos();
        let name = format!("TradingCtlTest_{tag}_{}_{nanos}", std::process::id());
        let mut m = store::connect(&settings("master"))
            .await
            .expect("connect to master");
        m.simple_query(format!(
            "CREATE DATABASE [{name}] COLLATE Latin1_General_100_CI_AS_SC;
             ALTER DATABASE [{name}] SET RECOVERY FULL;
             ALTER DATABASE [{name}] SET READ_COMMITTED_SNAPSHOT ON WITH ROLLBACK IMMEDIATE;
             ALTER DATABASE [{name}] SET ALLOW_SNAPSHOT_ISOLATION ON;"
        ))
        .await
        .unwrap()
        .into_results()
        .await
        .unwrap();
        let db = TestDb { name };
        let r = store::migrate::run(&mut db.admin().await, &repo_db())
            .await
            .unwrap();
        assert_eq!(r.applied.len(), 2, "V001 and V002 applied");
        db
    }

    pub async fn admin(&self) -> store::Client {
        store::connect(&settings(&self.name))
            .await
            .expect("connect as the admin")
    }
}

impl Drop for TestDb {
    fn drop(&mut self) {
        let name = std::mem::take(&mut self.name);
        // On a thread of its own, with its own runtime: Drop can't wait on the test's, which may be unwinding.
        let dropped = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            rt.block_on(async {
                let mut m = store::connect(&settings("master")).await?;
                m.simple_query(format!(
                    "ALTER DATABASE [{name}] SET SINGLE_USER WITH ROLLBACK IMMEDIATE; DROP DATABASE [{name}];"
                ))
                .await?
                .into_results()
                .await?;
                Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
            })
        })
        .join();
        match dropped {
            Ok(Ok(())) => {}
            Ok(Err(e)) => eprintln!("couldn't drop a test database: {e}"),
            Err(_) => eprintln!("couldn't drop a test database: its thread panicked"),
        }
    }
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    ops::selftest::fill_random(&mut b).unwrap();
    b
}

/// A random 26-character password, which only this test knows.
pub fn random_password() -> String {
    std::iter::once("Tc".to_string())
        .chain(random_bytes::<12>().iter().map(|b| format!("{b:02x}")))
        .collect()
}

/// A random PIN of `digits` digits that passes the PIN rules. Twelve digits make a valid password too.
pub fn random_pin(digits: usize) -> String {
    loop {
        let pin: String = random_bytes::<12>()[..digits]
            .iter()
            .map(|b| char::from(b'0' + b % 10))
            .collect();
        if ops::passwords::check_pin(&Secret::new(pin.clone())).is_ok() {
            return pin;
        }
    }
}
