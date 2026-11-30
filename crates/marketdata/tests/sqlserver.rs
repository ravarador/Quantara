//! [`marketdata::StoreSink`] against a real SQL Server, as the service's `app_engine` role: a second's bars and gaps,
//! the same batch again after a retry, an instrument the database doesn't know, and a backfill.
//!
//! Ignored by a plain `cargo test`. Run it as the store's SQL Server tests are run (`crates/store/tests/sqlserver.rs`):
//!     TRADING_TEST_SQL_LOGIN=sa TRADING_TEST_SQL_PASSWORD=... cargo test -p marketdata --test sqlserver -- --ignored
//! or TRADING_TEST_SQL_LOGIN=windows on Windows. The server is 127.0.0.1:1433 unless TRADING_TEST_SQL_HOST and
//! TRADING_TEST_SQL_PORT say otherwise. The test makes its own database and drops it at the end.

use chrono::{DateTime, Duration, TimeZone, Utc};
use domain::{Bar, GapReason, PriceLabel, Symbol};
use marketdata::hub::GapKey;
use marketdata::{Batch, GapRow, Sink, StoreSink};
use rust_decimal::Decimal;
use std::path::Path;
use std::sync::atomic::Ordering;
use store::{Login, Settings};

fn admin_login() -> Login {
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

fn settings(database: &str, login: Login) -> Settings {
    let host = std::env::var("TRADING_TEST_SQL_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let port = std::env::var("TRADING_TEST_SQL_PORT")
        .map(|p| {
            p.parse()
                .expect("TRADING_TEST_SQL_PORT must be a port number")
        })
        .unwrap_or(1433);
    Settings {
        host,
        port,
        database: database.into(),
        login,
        application_name: "marketdata-tests".into(),
    }
}

async fn batch(c: &mut store::Client, sql: String) {
    c.simple_query(sql)
        .await
        .unwrap()
        .into_results()
        .await
        .unwrap();
}

async fn count(c: &mut store::Client, sql: &str) -> i32 {
    c.simple_query(sql)
        .await
        .unwrap()
        .into_row()
        .await
        .unwrap()
        .unwrap()
        .get::<i32, _>(0)
        .unwrap()
}

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 30, 14, 31, 0).unwrap()
}

fn bar(s: &str, start: DateTime<Utc>, seconds: u32, label: PriceLabel) -> Bar {
    Bar {
        symbol: Symbol::new(s).unwrap(),
        start,
        seconds,
        open: "189.13".parse().unwrap(),
        high: "189.20".parse().unwrap(),
        low: "189.05".parse().unwrap(),
        close: "189.15".parse().unwrap(),
        volume: Decimal::from(1200),
        label,
    }
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn the_hub_s_writes_reach_sql_server_once_each_as_the_service() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .subsec_nanos();
    let name = format!("TradingMdTest_{}_{nanos}", std::process::id());
    let mut m = store::connect(&settings("master", admin_login()))
        .await
        .unwrap();
    batch(
        &mut m,
        format!(
            "CREATE DATABASE [{name}] COLLATE Latin1_General_100_CI_AS_SC;
             ALTER DATABASE [{name}] SET READ_COMMITTED_SNAPSHOT ON WITH ROLLBACK IMMEDIATE;
             ALTER DATABASE [{name}] SET ALLOW_SNAPSHOT_ISOLATION ON;"
        ),
    )
    .await;
    let mut admin = store::connect(&settings(&name, admin_login()))
        .await
        .unwrap();
    let db = tempfile::tempdir().unwrap();
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../db");
    for f in ["00__create_database.sql", "V001__baseline.sql"] {
        std::fs::copy(repo.join(f), db.path().join(f)).unwrap();
    }
    store::migrate::run(&mut admin, db.path()).await.unwrap();
    batch(
        &mut admin,
        "INSERT ref.Instrument (InstrumentId, Symbol, PrimaryExchange, Currency, Name) VALUES
          ('00000000-0000-0000-0001-000000000001', 'AAPL', 'NASDAQ', 'USD', N'Apple Inc');
         INSERT ref.Instrument (InstrumentId, Symbol, PrimaryExchange, Currency, SecType) VALUES
          ('00000000-0000-0000-0001-000000000009', 'USD.CAD', 'IDEALPRO', 'CAD', 'CASH');"
            .into(),
    )
    .await;

    // The service's login: app_engine and nothing more. On a Windows-only server it is your own login.
    let login = match admin_login() {
        Login::Windows => Login::Windows,
        Login::Sql { .. } => {
            let user = format!("{name}_engine");
            let password = format!("Te5t!{}aA", std::process::id());
            batch(
                &mut m,
                format!(
                    "CREATE LOGIN [{user}] WITH PASSWORD = '{password}', CHECK_POLICY = OFF, DEFAULT_DATABASE = [{name}];"
                ),
            )
            .await;
            batch(
                &mut admin,
                format!("CREATE USER [{user}] FOR LOGIN [{user}]; ALTER ROLE app_engine ADD MEMBER [{user}];"),
            )
            .await;
            Login::Sql { user, password }
        }
    };
    let sink = StoreSink::new(store::pool(settings(&name, login), 2));

    let fives: Vec<Bar> = (0..12)
        .map(|i| bar("AAPL", t0() + Duration::seconds(5 * i), 5, PriceLabel::Live))
        .collect();
    let one = Batch {
        bars_5s: fives,
        bars_1m: vec![
            bar("AAPL", t0(), 60, PriceLabel::Live),
            bar("USD.CAD", t0(), 60, PriceLabel::Delayed),
            bar("ZZZZ", t0(), 60, PriceLabel::Live),
        ],
        gaps: vec![
            GapRow {
                key: GapKey(1),
                symbol: Symbol::new("AAPL").unwrap(),
                from: t0() - Duration::minutes(3),
                to: t0(),
                reason: GapReason::LinkLost,
            },
            GapRow {
                key: GapKey(2),
                symbol: Symbol::new("ZZZZ").unwrap(),
                from: t0() - Duration::minutes(3),
                to: t0(),
                reason: GapReason::LinkLost,
            },
        ],
    };
    sink.write(&one).await.unwrap();
    // A retry of the same second changes nothing.
    sink.write(&one).await.unwrap();
    assert_eq!(
        count(
            &mut admin,
            "SELECT COUNT(*) FROM md.Bar5s WHERE PriceLabel = 'LIVE'"
        )
        .await,
        12
    );
    assert_eq!(
        count(
            &mut admin,
            "SELECT COUNT(*) FROM md.Bar1m WHERE Source = 'RT5S_AGG'"
        )
        .await,
        2
    );
    assert_eq!(
        count(
            &mut admin,
            "SELECT COUNT(*) FROM md.Bar1m b JOIN ref.Instrument i ON i.InstrumentId = b.InstrumentId
             WHERE (i.Symbol = 'USD.CAD' AND b.PriceLabel = 'DELAYED') OR (i.Symbol = 'AAPL' AND b.PriceLabel = 'LIVE')"
        )
        .await,
        2,
        "each bar keeps its label"
    );
    assert_eq!(
        count(
            &mut admin,
            "SELECT COUNT(*) FROM md.DataGap WHERE Reason = 'LINK_LOST' AND BackfilledUtc IS NULL"
        )
        .await,
        1
    );
    // ZZZZ isn't in ref.Instrument: its bar and its gap are skipped and counted, twice (both writes).
    assert_eq!(sink.unknown.load(Ordering::SeqCst), 4);

    // The backfill's IBKR bars, and the gap marked; again, and nothing changes.
    let history: Vec<Bar> = (1..4)
        .map(|m| {
            bar(
                "AAPL",
                t0() - Duration::minutes(m),
                60,
                PriceLabel::Historical,
            )
        })
        .collect();
    sink.backfilled(GapKey(1), &history).await.unwrap();
    sink.backfilled(GapKey(1), &history).await.unwrap();
    assert_eq!(
        count(
            &mut admin,
            "SELECT COUNT(*) FROM md.Bar1m WHERE Source = 'IBKR_HIST' AND PriceLabel = 'HISTORICAL'"
        )
        .await,
        3
    );
    assert_eq!(
        count(
            &mut admin,
            "SELECT COUNT(*) FROM md.DataGap WHERE BackfilledUtc IS NOT NULL"
        )
        .await,
        1
    );

    drop(sink);
    drop(admin);
    batch(
        &mut m,
        format!(
            "ALTER DATABASE [{name}] SET SINGLE_USER WITH ROLLBACK IMMEDIATE; DROP DATABASE [{name}];
             IF SUSER_ID(N'{name}_engine') IS NOT NULL DROP LOGIN [{name}_engine];"
        ),
    )
    .await;
}
