//! The service's start-up and heartbeats, run in-process with a stand-in for DPAPI, and the program itself.
//!
//! The tests marked `needs SQL Server` are ignored by a plain `cargo test`; they make their own database and drop it
//! at the end. To run them, see crates/store/tests/sqlserver.rs: `TRADING_TEST_SQL_LOGIN=sa
//! TRADING_TEST_SQL_PASSWORD=... cargo test -p tradingd -- --include-ignored`. The server is 127.0.0.1:1433,
//! unless TRADING_TEST_SQL_HOST and TRADING_TEST_SQL_PORT name another one (crates/store/tests/sqlserver.rs).

use ops::secrets::{DpapiScope, Protector, SecretError};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use store::{Login, Settings};
use tokio::sync::watch;
use tradingd::{Refusal, Wiring};
use zeroize::Zeroizing;

/// A stand-in for DPAPI: XOR with a key standing for the account, plus a checksum, so the wrong key fails as DPAPI
/// does instead of returning garbage. Key 0 refuses every call, like DPAPI under a profile it can't load.
struct FakeDpapi(u8);

fn checksum(data: &[u8]) -> u8 {
    data.iter().fold(0x5a, |h, b| h.rotate_left(3) ^ b)
}

impl Protector for FakeDpapi {
    fn protect(&self, plain: &[u8]) -> Result<Vec<u8>, SecretError> {
        if self.0 == 0 {
            return Err(SecretError::Protect(
                "CryptProtectData: access is denied".into(),
            ));
        }
        let mut v: Vec<u8> = plain.iter().map(|b| b ^ self.0).collect();
        v.push(checksum(plain));
        Ok(v)
    }
    fn unprotect(&self, blob: &[u8]) -> Result<Zeroizing<Vec<u8>>, SecretError> {
        if self.0 == 0 {
            return Err(SecretError::Protect(
                "CryptUnprotectData: access is denied".into(),
            ));
        }
        let (sum, body) = blob
            .split_last()
            .ok_or_else(|| SecretError::Protect("empty blob".into()))?;
        let plain: Vec<u8> = body.iter().map(|b| b ^ self.0).collect();
        if checksum(&plain) != *sum {
            return Err(SecretError::Protect(
                "CryptUnprotectData: the data is invalid".into(),
            ));
        }
        Ok(Zeroizing::new(plain))
    }
}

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

/// The test server: TRADING_TEST_SQL_HOST and TRADING_TEST_SQL_PORT, by default 127.0.0.1 and 1433.
fn test_server() -> (String, u16) {
    let host = std::env::var("TRADING_TEST_SQL_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let port = match std::env::var("TRADING_TEST_SQL_PORT") {
        Ok(p) => p
            .parse()
            .unwrap_or_else(|_| panic!("TRADING_TEST_SQL_PORT must be a port number, not {p:?}")),
        Err(_) => 1433,
    };
    (host, port)
}

/// A port on 127.0.0.1, for the tests that need a server that isn't there or never answers.
fn settings(port: u16, database: &str, login: Login) -> Settings {
    Settings {
        host: "127.0.0.1".into(),
        port,
        database: database.into(),
        login,
        application_name: "tradingd-tests".into(),
    }
}

fn on_test_server(database: &str, login: Login) -> Settings {
    let (host, port) = test_server();
    Settings {
        host,
        ..settings(port, database, login)
    }
}

fn repo_db() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../db")
}

/// A port on this machine with nothing listening on it.
fn closed_port() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

/// A fresh database with the production options and V001 applied, dropped by [`TestDb::drop_db`].
struct TestDb {
    name: String,
}

impl TestDb {
    async fn create(tag: &str, migrated: bool) -> TestDb {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .subsec_nanos();
        let name = format!("TradingdTest_{tag}_{}_{nanos}", std::process::id());
        let mut m = store::connect(&on_test_server("master", admin_login()))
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
        if migrated {
            let r = store::migrate::run(&mut db.admin().await, &repo_db())
                .await
                .unwrap();
            assert_eq!(r.applied.len(), 4, "V001 to V004 applied");
        }
        db
    }

    async fn admin(&self) -> store::Client {
        store::connect(&on_test_server(&self.name, admin_login()))
            .await
            .expect("connect as the admin")
    }

    /// A SQL login standing in for `NT SERVICE\tradingd`: a user in `app_engine` and nothing more (Doc 3, 3.13).
    /// Its password is random and lives only in this process. A server that takes Windows logins only, as on your
    /// PC, can't be signed in to with a SQL login, so there the service runs as you, and the service's rights are
    /// checked by T007 with the real login and by store's tests (Doc 13, 13.4).
    async fn engine_login(&self) -> Login {
        if matches!(admin_login(), Login::Windows) {
            return Login::Windows;
        }
        let user = format!("{}_engine", self.name);
        let mut bytes = [0u8; 16];
        ops::selftest::fill_random(&mut bytes).unwrap();
        let password: String = std::iter::once("Td1!".to_string())
            .chain(bytes.iter().map(|b| format!("{b:02x}")))
            .collect();
        let mut m = store::connect(&on_test_server("master", admin_login()))
            .await
            .unwrap();
        m.simple_query(format!(
            "CREATE LOGIN [{user}] WITH PASSWORD = '{password}', CHECK_POLICY = OFF, DEFAULT_DATABASE = [{}];",
            self.name
        ))
        .await
        .unwrap()
        .into_results()
        .await
        .unwrap();
        self.admin()
            .await
            .simple_query(format!("CREATE USER [{user}] FOR LOGIN [{user}]; ALTER ROLE app_engine ADD MEMBER [{user}];"))
            .await
            .unwrap()
            .into_results()
            .await
            .unwrap();
        Login::Sql { user, password }
    }

    async fn drop_db(self) {
        let mut m = store::connect(&on_test_server("master", admin_login()))
            .await
            .unwrap();
        m.simple_query(format!(
            "ALTER DATABASE [{0}] SET SINGLE_USER WITH ROLLBACK IMMEDIATE; DROP DATABASE [{0}];
             IF SUSER_ID(N'{0}_engine') IS NOT NULL DROP LOGIN [{0}_engine];",
            self.name
        ))
        .await
        .unwrap()
        .into_results()
        .await
        .unwrap();
    }

    /// `ops.SystemEvent` in order: (type, env, details).
    async fn events(&self) -> Vec<(String, Option<String>, Option<Value>)> {
        let rows = self
            .admin()
            .await
            .simple_query("SELECT EventType, Env, DetailsJson FROM ops.SystemEvent ORDER BY Seq")
            .await
            .unwrap()
            .into_first_result()
            .await
            .unwrap();
        rows.iter()
            .map(|r| {
                (
                    r.get::<&str, _>(0).unwrap().to_string(),
                    r.get::<&str, _>(1).map(str::to_string),
                    r.get::<&str, _>(2)
                        .map(|j| serde_json::from_str(j).unwrap()),
                )
            })
            .collect()
    }

    /// The service's heartbeat row: (status, detail, seconds since it was written).
    async fn heartbeat(&self) -> Option<(String, Option<String>, i32)> {
        let rows = self
            .admin()
            .await
            .simple_query(
                "SELECT Status, Detail, DATEDIFF(SECOND, LastBeatUtc, SYSUTCDATETIME()) FROM ops.Heartbeat \
                 WHERE Component = 'tradingd'",
            )
            .await
            .unwrap()
            .into_first_result()
            .await
            .unwrap();
        rows.first().map(|r| {
            (
                r.get::<&str, _>(0).unwrap().to_string(),
                r.get::<&str, _>(1).map(str::to_string),
                r.get::<i32, _>(2).unwrap(),
            )
        })
    }

    /// True once start number `n` has written its events and then a heartbeat.
    async fn has_beaten_after_start(&self, n: i32) -> bool {
        let row = self
            .admin()
            .await
            .query(
                "SELECT COUNT(*) FROM ops.Heartbeat
                 WHERE Component = 'tradingd'
                   AND LastBeatUtc >= (SELECT MAX(OccurredUtc) FROM ops.SystemEvent WHERE EventType = 'SERVICE_STARTED')
                   AND (SELECT COUNT(*) FROM ops.SystemEvent WHERE EventType = 'SERVICE_STARTED') = @P1",
                &[&n],
            )
            .await
            .unwrap()
            .into_row()
            .await
            .unwrap()
            .unwrap();
        row.get::<i32, _>(0).unwrap() == 1
    }
}

/// The service's JSON log lines in `dir`, oldest first, after checking the files' names.
fn log_lines(dir: &Path) -> Vec<Value> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let date = name
            .strip_prefix("tradingd.")
            .and_then(|r| r.strip_suffix(".log"));
        assert!(
            date.is_some_and(|d| chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").is_ok()),
            "log file named {name}, not tradingd.YYYY-MM-DD.log"
        );
        for line in std::fs::read_to_string(&path).unwrap().lines() {
            out.push(
                serde_json::from_str(line)
                    .unwrap_or_else(|e| panic!("not a JSON line ({e}): {line}")),
            );
        }
    }
    out
}

/// (level, event) for each log line that names an event.
fn log_events(lines: &[Value]) -> Vec<(String, String)> {
    lines
        .iter()
        .filter_map(|l| {
            let event = l["fields"]["event"].as_str()?;
            Some((l["level"].as_str().unwrap().to_string(), event.to_string()))
        })
        .collect()
}

fn names(events: &[(String, String)]) -> Vec<&str> {
    events.iter().map(|(_, e)| e.as_str()).collect()
}

fn wiring(
    data: &Path,
    protector: FakeDpapi,
    database: Settings,
    db_dir: &Path,
) -> Wiring<FakeDpapi> {
    Wiring {
        data_dir: data.to_path_buf(),
        scope: DpapiScope::User,
        protector,
        database,
        db_dir: db_dir.to_path_buf(),
        api: None,
        disk: None,
        day: None,
    }
}

/// Runs the service with its log in `logs`, waits until `ready` says so (at most 30 seconds), then asks it to stop.
/// Returns its result and how long it took to stop once asked.
async fn run_until<F, Fut>(
    w: Wiring<FakeDpapi>,
    logs: &Path,
    mut ready: F,
) -> (Result<(), Refusal>, Duration)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let (subscriber, guard) = tradingd::file_logger(logs).unwrap();
    let scope = tracing::subscriber::set_default(subscriber);
    let (stop_tx, stop_rx) = watch::channel(false);
    let service = tradingd::run(w, stop_rx);
    tokio::pin!(service);
    let deadline = Instant::now() + Duration::from_secs(30);
    let early = loop {
        tokio::select! {
            r = &mut service => break Some(r),
            () = tokio::time::sleep(Duration::from_millis(100)) => {
                if ready().await {
                    break None;
                }
                assert!(Instant::now() < deadline, "the service never got ready");
            }
        }
    };
    let asked = Instant::now();
    let result = match early {
        Some(r) => r,
        None => {
            stop_tx.send(true).unwrap();
            service.await
        }
    };
    let took = asked.elapsed();
    drop(scope);
    drop(guard); // flushes the log
    (result, took)
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn starts_beats_and_stops_and_records_each_self_test_result() {
    let db = TestDb::create("starts", true).await;
    let engine = db.engine_login().await;
    let data = tempfile::tempdir().unwrap();
    let logs = tempfile::tempdir().unwrap();

    // First start: no self-test file yet.
    let w = wiring(
        data.path(),
        FakeDpapi(7),
        on_test_server(&db.name, engine.clone()),
        &repo_db(),
    );
    let (r, took) = run_until(w, logs.path(), || db.has_beaten_after_start(1)).await;
    assert_eq!(r, Ok(()));
    assert!(took < Duration::from_secs(3), "stopping took {took:?}");
    let selftest = std::fs::read(data.path().join("dpapi-selftest.json"))
        .expect("the self-test file was made");
    let ev = db.events().await;
    let types: Vec<&str> = ev.iter().map(|(t, _, _)| t.as_str()).collect();
    assert_eq!(
        types,
        [
            "SERVICE_STARTED",
            "DPAPI_SELFTEST_CREATED",
            "SERVICE_STOPPED"
        ]
    );
    assert!(
        ev.iter().all(|(_, env, _)| env.is_none()),
        "service events belong to no environment"
    );
    assert_eq!(
        ev[0].2.as_ref().unwrap()["version"],
        tradingd::version_line()
    );
    assert_eq!(ev[1].2.as_ref().unwrap()["scope"], "user");
    let (status, detail, age) = db.heartbeat().await.expect("a heartbeat row");
    assert_eq!((status.as_str(), detail), ("OK", None));
    assert!(age < 60, "the heartbeat is {age} s old");
    let first = log_events(&log_lines(logs.path()));
    assert_eq!(
        names(&first),
        [
            "SERVICE_STARTING",
            "DPAPI_SELFTEST_CREATED",
            "DATABASE_READY",
            "SERVICE_STOPPED"
        ]
    );
    assert!(first.iter().all(|(level, _)| level == "INFO"), "{first:?}");
    let lines = log_lines(logs.path());
    assert_eq!(
        lines[0]["fields"]["version"],
        tradingd::version_line(),
        "the first line names the build"
    );

    // Second start: the same file reads back.
    let w = wiring(
        data.path(),
        FakeDpapi(7),
        on_test_server(&db.name, engine.clone()),
        &repo_db(),
    );
    let (r, _) = run_until(w, logs.path(), || db.has_beaten_after_start(2)).await;
    assert_eq!(r, Ok(()));
    let ev = db.events().await;
    assert_eq!(ev[3].0, "SERVICE_STARTED");
    assert_eq!(ev[4].0, "DPAPI_SELFTEST_OK");
    assert_eq!(
        std::fs::read(data.path().join("dpapi-selftest.json")).unwrap(),
        selftest
    );

    // Third start: DPAPI refuses. The failure is logged as an error and recorded, the file is left alone, and the
    // service still beats so the health board sees it.
    let w = wiring(
        data.path(),
        FakeDpapi(0),
        on_test_server(&db.name, engine),
        &repo_db(),
    );
    let (r, _) = run_until(w, logs.path(), || db.has_beaten_after_start(3)).await;
    assert_eq!(r, Ok(()));
    let ev = db.events().await;
    let types: Vec<&str> = ev.iter().map(|(t, _, _)| t.as_str()).collect();
    assert_eq!(
        types,
        [
            "SERVICE_STARTED",
            "DPAPI_SELFTEST_CREATED",
            "SERVICE_STOPPED",
            "SERVICE_STARTED",
            "DPAPI_SELFTEST_OK",
            "SERVICE_STOPPED",
            "SERVICE_STARTED",
            "DPAPI_SELFTEST_FAIL",
            "SERVICE_STOPPED"
        ]
    );
    let fail = ev[7].2.as_ref().unwrap();
    assert!(
        fail["detail"]
            .as_str()
            .unwrap()
            .contains("access is denied"),
        "{fail}"
    );
    assert_eq!(
        std::fs::read(data.path().join("dpapi-selftest.json")).unwrap(),
        selftest
    );
    let all = log_events(&log_lines(logs.path()));
    assert!(
        all.contains(&("ERROR".into(), "DPAPI_SELFTEST_FAIL".into())),
        "{all:?}"
    );
    assert_eq!(db.heartbeat().await.unwrap().0, "OK");

    db.drop_db().await;
}

/// A stop that comes while a heartbeat waits on the database. Another session holds a lock on the heartbeat table,
/// so the beat waits for as long as the test chooses. Released within a second, the beat finishes and the stop is
/// recorded; held longer, the beat is cut off after a second and the service stops without the record.
#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn a_stop_during_a_heartbeat_gives_it_a_second_to_finish() {
    let db = TestDb::create("beatstop", true).await;
    let engine = db.engine_login().await;
    let data = tempfile::tempdir().unwrap();
    let cases = [
        (
            Duration::from_millis(300),
            [
                "SERVICE_STARTED",
                "DPAPI_SELFTEST_CREATED",
                "SERVICE_STOPPED",
            ]
            .as_slice(),
        ),
        (
            Duration::from_millis(2500),
            ["SERVICE_STARTED", "DPAPI_SELFTEST_OK"].as_slice(),
        ),
    ];
    for (hold, expected) in cases {
        let mut blocker = db.admin().await;
        blocker
            .simple_query(
                "BEGIN TRAN; SELECT TOP (0) * FROM ops.Heartbeat WITH (TABLOCKX, HOLDLOCK);",
            )
            .await
            .unwrap()
            .into_results()
            .await
            .unwrap();
        let before = db.events().await.len();
        let w = wiring(
            data.path(),
            FakeDpapi(7),
            on_test_server(&db.name, engine.clone()),
            &repo_db(),
        );
        let (stop_tx, stop_rx) = watch::channel(false);
        let service = tradingd::run(w, stop_rx);
        tokio::pin!(service);
        // The start-up events are written, then the first beat waits on the lock.
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            tokio::select! {
                r = &mut service => panic!("the service ended early: {r:?}"),
                () = tokio::time::sleep(Duration::from_millis(100)) => {
                    if db.events().await.len() >= before + 2 {
                        break;
                    }
                    assert!(Instant::now() < deadline, "the service never wrote its start-up events");
                }
            }
        }
        tokio::select! {
            r = &mut service => panic!("the service ended early: {r:?}"),
            () = tokio::time::sleep(Duration::from_millis(500)) => {}
        }
        let asked = Instant::now();
        stop_tx.send(true).unwrap();
        let release = tokio::spawn(async move {
            tokio::time::sleep(hold).await;
            blocker
                .simple_query("COMMIT")
                .await
                .unwrap()
                .into_results()
                .await
                .unwrap();
        });
        assert_eq!(service.await, Ok(()));
        let took = asked.elapsed();
        release.await.unwrap();
        let ev = db.events().await;
        let types: Vec<&str> = ev[before..].iter().map(|(t, _, _)| t.as_str()).collect();
        assert_eq!(types, expected, "lock held {hold:?}");
        let least = hold.min(Duration::from_secs(1));
        assert!(
            took >= least && took < Duration::from_secs(3),
            "lock held {hold:?}: stopping took {took:?}"
        );
    }
    db.drop_db().await;
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn refuses_a_database_that_doesnt_match_its_db_folder() {
    let db = TestDb::create("schema", true).await;
    let engine = db.engine_login().await;
    let data = tempfile::tempdir().unwrap();

    // An edited V001, as after a hand fix to the installed copy.
    let edited = tempfile::tempdir().unwrap();
    let mut v001 = std::fs::read(repo_db().join("V001__baseline.sql")).unwrap();
    v001.extend_from_slice(b"\n-- tidied up\n");
    std::fs::write(edited.path().join("V001__baseline.sql"), v001).unwrap();
    let logs = tempfile::tempdir().unwrap();
    let w = wiring(
        data.path(),
        FakeDpapi(7),
        on_test_server(&db.name, engine.clone()),
        edited.path(),
    );
    let (r, _) = run_until(w, logs.path(), || async { false }).await;
    match r {
        Err(Refusal::Schema(m)) => {
            assert!(m.contains("V001 was changed after it was applied"), "{m}")
        }
        other => panic!("expected a schema refusal, got {other:?}"),
    }
    let ev = log_events(&log_lines(logs.path()));
    assert_eq!(
        names(&ev),
        [
            "SERVICE_STARTING",
            "DPAPI_SELFTEST_CREATED",
            "SCHEMA_MISMATCH"
        ]
    );
    assert_eq!(ev[2].0, "ERROR");

    // A newer build's V005 that migrate hasn't applied yet.
    let newer = tempfile::tempdir().unwrap();
    for file in [
        "V001__baseline.sql",
        "V002__engine_restore.sql",
        "V003__phase4_tables.sql",
        "V004__ai_picks.sql",
    ] {
        std::fs::copy(repo_db().join(file), newer.path().join(file)).unwrap();
    }
    std::fs::write(
        newer.path().join("V005__next.sql"),
        "CREATE TABLE ops.NextThing (Id INT NOT NULL);\nGO\n",
    )
    .unwrap();
    let logs = tempfile::tempdir().unwrap();
    let w = wiring(
        data.path(),
        FakeDpapi(7),
        on_test_server(&db.name, engine),
        newer.path(),
    );
    let (r, _) = run_until(w, logs.path(), || async { false }).await;
    assert_eq!(
        r,
        Err(Refusal::Schema(
            "V005 (next) is not applied yet: run tradingctl migrate".into()
        ))
    );

    // Nothing was written to a database the service refused.
    assert!(db.events().await.is_empty());
    assert!(db.heartbeat().await.is_none());
    db.drop_db().await;
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn refuses_a_database_where_migrate_never_ran() {
    // Before V001 there is no app_engine role, so the administrator stands in for the service's login.
    let db = TestDb::create("empty", false).await;
    let data = tempfile::tempdir().unwrap();
    let logs = tempfile::tempdir().unwrap();
    let w = wiring(
        data.path(),
        FakeDpapi(7),
        on_test_server(&db.name, admin_login()),
        &repo_db(),
    );
    let (r, _) = run_until(w, logs.path(), || async { false }).await;
    assert_eq!(
        r,
        Err(Refusal::Schema(
            "V001 (baseline) is not applied yet: run tradingctl migrate\n\
             V002 (engine_restore) is not applied yet: run tradingctl migrate\n\
             V003 (phase4_tables) is not applied yet: run tradingctl migrate\n\
             V004 (ai_picks) is not applied yet: run tradingctl migrate"
                .into()
        ))
    );
    db.drop_db().await;
}

#[tokio::test]
async fn waits_for_a_database_that_isnt_there_and_still_stops_promptly() {
    let data = tempfile::tempdir().unwrap();
    let logs = tempfile::tempdir().unwrap();
    let login = Login::Sql {
        user: "nobody".into(),
        password: "unused".into(),
    };
    let w = wiring(
        data.path(),
        FakeDpapi(7),
        settings(closed_port(), "Trading", login),
        &repo_db(),
    );
    let started = Instant::now();
    let (r, took) = run_until(w, logs.path(), || {
        let t = started.elapsed();
        async move { t > Duration::from_millis(2500) }
    })
    .await;
    assert_eq!(r, Ok(()));
    assert!(took < Duration::from_secs(1), "stopping took {took:?}");
    let lines = log_lines(logs.path());
    let ev = log_events(&lines);
    // Several attempts in 2.5 seconds, but one line: the next would come a minute later.
    assert_eq!(
        names(&ev),
        [
            "SERVICE_STARTING",
            "DPAPI_SELFTEST_CREATED",
            "DATABASE_UNAVAILABLE",
            "SERVICE_STOPPED"
        ]
    );
    assert_eq!(ev[2].0, "WARN");
    let unavailable = lines
        .iter()
        .find(|l| l["fields"]["event"] == "DATABASE_UNAVAILABLE")
        .unwrap();
    assert!(
        unavailable["fields"]["database"]
            .as_str()
            .unwrap()
            .contains("Trading"),
        "{unavailable}"
    );
    assert!(
        !unavailable.to_string().contains("unused"),
        "a log line must never hold a password"
    );
}

#[tokio::test]
async fn a_stop_is_not_held_up_by_a_server_that_never_answers() {
    // Accepts the connection (the backlog does) and never says anything, like a hung SQL Server.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = silent.local_addr().unwrap().port();
    let data = tempfile::tempdir().unwrap();
    let logs = tempfile::tempdir().unwrap();
    let login = Login::Sql {
        user: "nobody".into(),
        password: "unused".into(),
    };
    let w = wiring(
        data.path(),
        FakeDpapi(7),
        settings(port, "Trading", login),
        &repo_db(),
    );
    let started = Instant::now();
    let (r, took) = run_until(w, logs.path(), || {
        let t = started.elapsed();
        async move { t > Duration::from_millis(1500) }
    })
    .await;
    assert_eq!(r, Ok(()));
    assert!(
        took < Duration::from_secs(1),
        "stopping took {took:?}, but the connect limit is 15 s"
    );
    let ev = log_events(&log_lines(logs.path()));
    assert_eq!(
        names(&ev),
        [
            "SERVICE_STARTING",
            "DPAPI_SELFTEST_CREATED",
            "SERVICE_STOPPED"
        ]
    );
    drop(silent);
}

#[tokio::test]
async fn refuses_to_start_without_its_migrations() {
    let data = tempfile::tempdir().unwrap();
    let login = || Login::Sql {
        user: "nobody".into(),
        password: "unused".into(),
    };

    let logs = tempfile::tempdir().unwrap();
    let missing = data.path().join("no-such-folder");
    let w = wiring(
        data.path(),
        FakeDpapi(7),
        settings(closed_port(), "Trading", login()),
        &missing,
    );
    let (r, _) = run_until(w, logs.path(), || async { false }).await;
    match r {
        Err(Refusal::Install(m)) => assert!(m.contains("can't read the migrations folder"), "{m}"),
        other => panic!("expected an install refusal, got {other:?}"),
    }
    let ev = log_events(&log_lines(logs.path()));
    assert_eq!(
        names(&ev),
        [
            "SERVICE_STARTING",
            "DPAPI_SELFTEST_CREATED",
            "INSTALL_BROKEN"
        ]
    );
    assert_eq!(ev[2].0, "ERROR");

    // A folder with only the create-database script holds no migrations.
    let logs = tempfile::tempdir().unwrap();
    let only_create = tempfile::tempdir().unwrap();
    std::fs::copy(
        repo_db().join("00__create_database.sql"),
        only_create.path().join("00__create_database.sql"),
    )
    .unwrap();
    let w = wiring(
        data.path(),
        FakeDpapi(7),
        settings(closed_port(), "Trading", login()),
        only_create.path(),
    );
    let (r, _) = run_until(w, logs.path(), || async { false }).await;
    assert_eq!(
        r,
        Err(Refusal::Install(format!(
            "no V###__name.sql files in {}",
            only_create.path().display()
        )))
    );
}

fn tradingd(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_tradingd"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn version_prints_the_build() {
    let out = tradingd(&["--version"]);
    assert!(out.status.success());
    let commit = option_env!("TRADING_COMMIT").unwrap_or("dev");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!(
            "tradingd {} (commit {commit}, features: none)\n",
            env!("CARGO_PKG_VERSION")
        )
    );
}

#[test]
fn other_arguments_get_the_usage() {
    let out = tradingd(&["--console"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8(out.stderr)
            .unwrap()
            .starts_with("Usage: tradingd --version")
    );
}

#[cfg(not(windows))]
#[test]
fn outside_windows_it_only_prints_its_version() {
    let out = tradingd(&[]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        String::from_utf8(out.stderr).unwrap(),
        "tradingd runs as a Windows service; on this system only --version works.\n"
    );
}

/// A free port on 127.0.0.1, for the API to listen on.
fn free_port() -> u16 {
    closed_port()
}

fn api_on(port: u16, ui: Option<&Path>) -> tradingd::ApiWiring {
    tradingd::ApiWiring {
        listen: format!("127.0.0.1:{port}").parse().unwrap(),
        config: api::Config {
            allowed_hosts: vec![format!("127.0.0.1:{port}")],
            ui_dir: ui.map(Path::to_path_buf),
        },
        vault: None,
        heartbeat: api::heartbeat::Heartbeat::default(),
        backups: api::backups::Backups::default(),
    }
}

/// One HTTP/1.1 request over a fresh connection, as a browser on the dashboard's own page sends it. Returns the
/// status, the raw head and the body; `None` when nothing listens.
async fn http(
    port: u16,
    method: &str,
    path: &str,
    cookie: Option<&str>,
    body: &str,
) -> Option<(u16, String, String)> {
    http_as(
        &format!("127.0.0.1:{port}"),
        port,
        method,
        path,
        cookie,
        body,
    )
    .await
}

/// The same with another Host header, as a page on a rebound domain sends it.
async fn http_as(
    host: &str,
    port: u16,
    method: &str,
    path: &str,
    cookie: Option<&str>,
    body: &str,
) -> Option<(u16, String, String)> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .ok()?;
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nOrigin: http://{host}\r\nSec-Fetch-Site: same-origin\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    if !body.is_empty() {
        head.push_str("Content-Type: application/json\r\n");
    }
    if let Some(c) = cookie {
        head.push_str(&format!("Cookie: {c}\r\n"));
    }
    head.push_str("\r\n");
    s.write_all(head.as_bytes()).await.ok()?;
    s.write_all(body.as_bytes()).await.ok()?;
    let mut out = Vec::new();
    s.read_to_end(&mut out).await.ok()?;
    let text = String::from_utf8_lossy(&out).to_string();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head.split(' ').nth(1)?.parse().ok()?;
    Some((status, head.to_string(), body.to_string()))
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn serves_the_dashboard_and_its_api_until_it_stops() {
    let db = TestDb::create("api", true).await;
    let engine = db.engine_login().await;
    let (password, pin) = ("correct horse battery", "482913");
    let hash = |s: &str| ops::passwords::hash(&ops::secrets::Secret::new(s.into())).unwrap();
    store::tables::create_user(&mut db.admin().await, "ravni", &hash(password), &hash(pin))
        .await
        .unwrap();
    let data = tempfile::tempdir().unwrap();
    let logs = tempfile::tempdir().unwrap();
    let ui = tempfile::tempdir().unwrap();
    std::fs::write(
        ui.path().join("index.html"),
        "<!doctype html><title>DASHBOARD</title>",
    )
    .unwrap();
    let port = free_port();
    let mut w = wiring(
        data.path(),
        FakeDpapi(7),
        on_test_server(&db.name, engine),
        &repo_db(),
    );
    w.api = Some(api_on(port, Some(ui.path())));

    let login = format!(r#"{{"username":"ravni","password":"{password}"}}"#);
    let seen = std::sync::Mutex::new(Vec::new());
    let (r, took) = run_until(w, logs.path(), || async {
        if !db.has_beaten_after_start(1).await {
            return false;
        }
        let Some((status, head, _)) = http(port, "POST", "/api/v1/auth/login", None, &login).await
        else {
            return false;
        };
        assert_eq!(status, 200, "{head}");
        let cookie = head
            .lines()
            .find_map(|l| l.strip_prefix("set-cookie: "))
            .and_then(|c| c.split(';').next())
            .unwrap()
            .to_string();
        let me = http(port, "GET", "/api/v1/auth/me", Some(&cookie), "")
            .await
            .unwrap();
        let page = http(port, "GET", "/journal/2026-11-27", None, "")
            .await
            .unwrap();
        let health = http(port, "GET", "/api/v1/health", None, "").await.unwrap();
        // The heartbeats report into the board the health page reads.
        // The beat's row is written a moment before the beat reports into the board, so wait for the report.
        let status = http(port, "GET", "/api/v1/status", Some(&cookie), "")
            .await
            .unwrap();
        let board: serde_json::Value = serde_json::from_str(&status.2).unwrap_or_default();
        if board["checks"][0]["state"] == "missing" {
            return false;
        }
        let rebound = http_as(
            &format!("evil.example:{port}"),
            port,
            "POST",
            "/api/v1/auth/login",
            None,
            &login,
        )
        .await
        .unwrap();
        seen.lock()
            .unwrap()
            .extend([me, page, health, rebound, status]);
        true
    })
    .await;
    assert_eq!(r, Ok(()));
    assert!(took < Duration::from_secs(5), "stopping took {took:?}");
    let seen = seen.into_inner().unwrap();
    assert_eq!(seen[0].0, 200);
    assert!(seen[0].2.contains(r#""username":"ravni""#), "{:?}", seen[0]);
    assert_eq!(
        (seen[1].0, seen[1].2.contains("DASHBOARD")),
        (200, true),
        "{:?}",
        seen[1]
    );
    assert_eq!((seen[2].0, seen[2].2.as_str()), (200, r#"{"status":"up"}"#));
    assert_eq!(seen[3].0, 421, "the Host allowlist is on: {:?}", seen[3]);
    let status: serde_json::Value = serde_json::from_str(&seen[4].2).unwrap();
    assert_eq!(seen[4].0, 200, "{:?}", seen[4]);
    assert_eq!(status["checks"][0]["key"], "database");
    assert_eq!(status["checks"][0]["state"], "healthy", "{status}");
    assert!(
        status["version"].as_str().unwrap().starts_with("tradingd "),
        "{status}"
    );
    assert!(
        http(port, "GET", "/api/v1/health", None, "")
            .await
            .is_none(),
        "nothing listens after the stop"
    );
    let ev = log_events(&log_lines(logs.path()));
    assert_eq!(
        names(&ev),
        [
            "SERVICE_STARTING",
            "DPAPI_SELFTEST_CREATED",
            "API_LISTENING",
            "DATABASE_READY",
            "SERVICE_STOPPED"
        ]
    );
    db.drop_db().await;
}

#[tokio::test]
async fn the_api_answers_its_health_check_before_the_database_does() {
    let data = tempfile::tempdir().unwrap();
    let logs = tempfile::tempdir().unwrap();
    let port = free_port();
    let login = Login::Sql {
        user: "nobody".into(),
        password: "unused".into(),
    };
    let mut w = wiring(
        data.path(),
        FakeDpapi(7),
        settings(closed_port(), "Trading", login),
        &repo_db(),
    );
    w.api = Some(api_on(port, None));
    let answers = std::sync::Mutex::new(Vec::new());
    let (r, _) = run_until(w, logs.path(), || async {
        let Some(h) = http(port, "GET", "/api/v1/health", None, "").await else {
            return false;
        };
        let l = http(
            port,
            "POST",
            "/api/v1/auth/login",
            None,
            r#"{"username":"ravni","password":"correct horse battery"}"#,
        )
        .await
        .unwrap();
        answers.lock().unwrap().extend([h, l]);
        true
    })
    .await;
    assert_eq!(r, Ok(()));
    let a = answers.into_inner().unwrap();
    assert_eq!(a[0].0, 200);
    assert_eq!(a[1].0, 503, "{:?}", a[1]);
    assert!(
        a[1].2.contains("DB_UNAVAILABLE") && a[1].1.to_lowercase().contains("retry-after: 5"),
        "{:?}",
        a[1]
    );
}

#[tokio::test]
async fn refuses_to_start_when_the_dashboards_port_is_taken() {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    let data = tempfile::tempdir().unwrap();
    let logs = tempfile::tempdir().unwrap();
    let login = Login::Sql {
        user: "nobody".into(),
        password: "unused".into(),
    };
    let mut w = wiring(
        data.path(),
        FakeDpapi(7),
        settings(closed_port(), "Trading", login),
        &repo_db(),
    );
    w.api = Some(api_on(port, None));
    let (r, _) = run_until(w, logs.path(), || async { false }).await;
    match r {
        Err(Refusal::Listen(m)) => assert!(m.starts_with(&format!("127.0.0.1:{port}: ")), "{m}"),
        other => panic!("expected a listen refusal, got {other:?}"),
    }
    let ev = log_events(&log_lines(logs.path()));
    assert_eq!(
        names(&ev),
        [
            "SERVICE_STARTING",
            "DPAPI_SELFTEST_CREATED",
            "API_LISTEN_FAILED"
        ]
    );
    drop(taken);
}

/// Signs in on the service's API and returns the `tsid=...` pair.
async fn sign_in(port: u16, login: &str) -> Option<String> {
    let (status, head, _) = http(port, "POST", "/api/v1/auth/login", None, login).await?;
    if status != 200 {
        return None;
    }
    head.lines()
        .find_map(|l| l.strip_prefix("set-cookie: "))
        .and_then(|c| c.split(';').next())
        .map(str::to_string)
}

/// Live's entries gate on the health page: (open, reasons).
fn live_gate(status: &Value) -> (bool, Vec<String>) {
    let g = status["environments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["env"] == "live")
        .unwrap();
    (
        g["entries"]["open"].as_bool().unwrap(),
        g["entries"]["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r.as_str().unwrap().to_string())
            .collect(),
    )
}

/// Criterion 9's restart (Stage 5, B44): Live armed through the service's own API, the service stopped and started
/// again on the same database, and the new start is disarmed, with Live's entries gate closed, though the audit log's
/// last word is the arming. Each arming and disarming is written as the service's own login, and the chain verifies.
#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn live_comes_back_disarmed_after_every_restart() {
    let db = TestDb::create("arming", true).await;
    let engine = db.engine_login().await;
    let (password, pin) = ("correct horse battery", "482913");
    let hash = |s: &str| ops::passwords::hash(&ops::secrets::Secret::new(s.into())).unwrap();
    store::tables::create_user(&mut db.admin().await, "ravni", &hash(password), &hash(pin))
        .await
        .unwrap();
    let data = tempfile::tempdir().unwrap();
    let port = free_port();
    let login = format!(r#"{{"username":"ravni","password":"{password}"}}"#);
    let arm = format!(r#"{{"confirm":"ARM LIVE","pin":"{pin}"}}"#);

    for start in 0..3 {
        let logs = tempfile::tempdir().unwrap();
        let mut w = wiring(
            data.path(),
            FakeDpapi(7),
            on_test_server(&db.name, engine.clone()),
            &repo_db(),
        );
        w.api = Some(api_on(port, None));
        let seen = std::sync::Mutex::new(Vec::<(String, u16, Value)>::new());
        let (r, _) = run_until(w, logs.path(), || async {
            // This start's own events and a heartbeat after them: counting only the first start's would find the
            // last start's heartbeat at once, before this start had written anything.
            if !db.has_beaten_after_start(start + 1).await {
                return false;
            }
            let Some(cookie) = sign_in(port, &login).await else {
                return false;
            };
            let get = |path: &'static str| {
                let cookie = cookie.clone();
                async move {
                    let (s, _, b) = http(port, "GET", path, Some(&cookie), "").await.unwrap();
                    (s, serde_json::from_str::<Value>(&b).unwrap_or_default())
                }
            };
            let (s, before) = get("/api/v1/env/live/arming").await;
            let (_, status_before) = get("/api/v1/status").await;
            let (armed_status, _, armed) =
                http(port, "POST", "/api/v1/env/live/arm", Some(&cookie), &arm)
                    .await
                    .unwrap();
            let (_, status_armed) = get("/api/v1/status").await;
            let mut v: Vec<(String, u16, Value)> = vec![
                ("before".into(), s, before),
                ("status before".into(), 200, status_before),
                (
                    "armed".into(),
                    armed_status,
                    serde_json::from_str(&armed).unwrap_or_default(),
                ),
                ("status armed".into(), 200, status_armed),
            ];
            if start == 1 {
                // The second start also disarms from the dashboard before it stops, then arms again.
                let (s, _, b) = http(port, "POST", "/api/v1/env/live/disarm", Some(&cookie), "")
                    .await
                    .unwrap();
                v.push((
                    "disarmed".into(),
                    s,
                    serde_json::from_str(&b).unwrap_or_default(),
                ));
                let (s, _, b) = http(port, "POST", "/api/v1/env/live/arm", Some(&cookie), &arm)
                    .await
                    .unwrap();
                v.push((
                    "armed again".into(),
                    s,
                    serde_json::from_str(&b).unwrap_or_default(),
                ));
            }
            seen.lock().unwrap().extend(v);
            true
        })
        .await;
        assert_eq!(r, Ok(()), "start {start}");
        let seen = seen.into_inner().unwrap();
        let (_, s, before) = &seen[0];
        assert_eq!(*s, 200, "start {start}: {before}");
        assert_eq!(
            before["armed"], false,
            "start {start} comes back disarmed: {before}"
        );
        let (open, reasons) = live_gate(&seen[1].2);
        assert!(!open, "start {start}");
        assert!(
            reasons.iter().any(|r| r == api::arming::NOT_ARMED),
            "start {start}: {reasons:?}"
        );
        let (_, s, armed) = &seen[2];
        assert_eq!(
            (*s, &armed["armed"]),
            (200, &Value::Bool(true)),
            "start {start}: {armed}"
        );
        let (_, reasons) = live_gate(&seen[3].2);
        assert!(
            !reasons.iter().any(|r| r == api::arming::NOT_ARMED),
            "start {start}: {reasons:?}"
        );
        if start == 1 {
            assert_eq!((seen[4].1, &seen[4].2["armed"]), (200, &Value::Bool(false)));
            assert_eq!((seen[5].1, &seen[5].2["armed"]), (200, &Value::Bool(true)));
        }
        let ev = log_events(&log_lines(logs.path()));
        assert!(names(&ev).contains(&"LIVE_ARMED"), "start {start}: {ev:?}");
    }

    // The log holds every arming and disarming, as the service's login wrote them, the last one an arming; nothing
    // read it back. The chain verifies.
    let rows = db
        .admin()
        .await
        .simple_query(
            "SELECT Action, Actor, Env, EntityType, DetailsJson FROM ops.AuditLog
             WHERE Action LIKE 'LIVE[_]%' ORDER BY Seq",
        )
        .await
        .unwrap()
        .into_first_result()
        .await
        .unwrap();
    let actions: Vec<String> = rows
        .iter()
        .map(|r| r.get::<&str, _>(0).unwrap().to_string())
        .collect();
    assert_eq!(
        actions,
        [
            "LIVE_ARMED",
            "LIVE_ARMED",
            "LIVE_DISARMED",
            "LIVE_ARMED",
            "LIVE_ARMED"
        ]
    );
    for r in &rows {
        assert_eq!(
            (
                r.get::<&str, _>(1),
                r.get::<&str, _>(2),
                r.get::<&str, _>(3)
            ),
            (Some("USER"), Some("LIVE"), Some("LiveArming"))
        );
        let d: Value = serde_json::from_str(r.get::<&str, _>(4).unwrap()).unwrap();
        assert_eq!(
            (d["username"].as_str(), d["via"].as_str()),
            (Some("ravni"), Some("dashboard"))
        );
    }
    let check = db
        .admin()
        .await
        .simple_query(
            "DECLARE @b BIGINT, @n BIGINT, @h BINARY(32);
             EXEC ops.usp_VerifyAuditChain @FirstBadSeq = @b OUTPUT, @RowsChecked = @n OUTPUT, @LastHash = @h OUTPUT;
             SELECT @b, @n;",
        )
        .await
        .unwrap()
        .into_first_result()
        .await
        .unwrap();
    assert_eq!(check[0].get::<i64, _>(0), None, "the chain verifies");
    assert!(check[0].get::<i64, _>(1).unwrap() >= 5);
    db.drop_db().await;
}

/// The bot's `trd.Bot.Status`, or `None` before the account exists.
async fn bot_status(db: &TestDb) -> Option<String> {
    let rows = db
        .admin()
        .await
        .simple_query("SELECT Status FROM trd.Bot WHERE Env = 'VIRTUAL'")
        .await
        .unwrap()
        .into_first_result()
        .await
        .unwrap();
    rows.first()
        .map(|r| r.get::<&str, _>(0).unwrap().to_string())
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn with_virtual_turned_on_the_day_starts_beside_the_api_waits_for_the_gateway_and_stops_with_the_service()
 {
    let db = TestDb::create("day", true).await;
    let engine = db.engine_login().await;
    let limits = risk::Limits::virtual_defaults(rust_decimal::Decimal::from(25_000));
    store::accounts::create_virtual(
        &mut db.admin().await,
        &store::accounts::NewVirtual {
            name: "Virtual",
            starting_cad: rust_decimal::Decimal::from(25_000),
            bot_name: "Momentum",
            limits: &limits,
            created_by: "test",
        },
    )
    .await
    .unwrap();
    let data = tempfile::tempdir().unwrap();
    let logs = tempfile::tempdir().unwrap();
    let port = free_port();
    let mut w = wiring(
        data.path(),
        FakeDpapi(7),
        on_test_server(&db.name, engine),
        &repo_db(),
    );
    w.api = Some(api_on(port, None));
    // No Gateway listens on this port, as when IB Gateway isn't running yet.
    w.day = Some(tradingd::DayWiring {
        gateway: tradingd::day_ibkr::IbkrGateway {
            address: format!("127.0.0.1:{}", closed_port()),
            client_id: 12,
            account: "DU1234567".into(),
            session: tradingd::day_ibkr::Session::Paper,
            delayed_prices: false,
        },
        settings: tradingd::day::DaySettings::default(),
        paper: None,
        live: None,
    });

    let (r, took) = run_until(w, logs.path(), || async {
        db.events()
            .await
            .iter()
            .any(|(e, env, _)| e == "VIRTUAL_DAY_STARTED" && env.as_deref() == Some("VIRTUAL"))
            && bot_status(&db).await.as_deref() == Some("STARTING")
            && log_events(&log_lines(logs.path()))
                .iter()
                .any(|(_, e)| e == "GATEWAY_UNAVAILABLE")
    })
    .await;
    assert_eq!(r, Ok(()));
    assert!(took < Duration::from_secs(15), "stopping took {took:?}");
    let lines = log_lines(logs.path());
    if std::env::var("DAY_LOG").is_ok() {
        for l in &lines {
            println!("{l}");
        }
    }
    let ev = log_events(&lines);
    let names = names(&ev);
    for e in [
        "VIRTUAL_DAY_STARTING",
        "VIRTUAL_DAY_STARTED",
        "GATEWAY_UNAVAILABLE",
        "VIRTUAL_DAY_STOPPING",
        "VIRTUAL_DAY_STOPPED",
        "SERVICE_STOPPED",
    ] {
        assert!(names.contains(&e), "{e} missing from {names:?}");
    }
    assert!(!names.contains(&"VIRTUAL_DAY_FAILED"), "{names:?}");
    assert_eq!(
        names
            .iter()
            .filter(|n| **n == "VIRTUAL_DAY_STOPPED")
            .count(),
        1
    );
    // Started in the evening, or at any time after the scanner's: one alert for the events already past, not one
    // each.
    let late: Vec<&str> = lines
        .iter()
        .filter(|l| l["fields"]["event"] == "TRADING_ALERT")
        .filter_map(|l| l["fields"]["detail"].as_str())
        .filter(|d| d.contains(" due at ") || d.contains("the engine started at"))
        .collect();
    let now_ny = chrono::Utc::now().with_timezone(&chrono_tz::America::New_York);
    let cal = calendar::Calendar::nyse();
    let after_scanner = cal
        .day(now_ny.date_naive())
        .ok()
        .and_then(|d| d.session().cloned())
        .is_some_and(|s| chrono::Utc::now() > s.plan(&calendar::Schedule::default()).scanner);
    if after_scanner {
        assert_eq!(late.len(), 1, "{late:?}");
        assert!(late[0].starts_with("the engine started at "), "{late:?}");
    } else {
        assert!(late.is_empty(), "{late:?}");
    }
    // The run waited for the day, which left the bot Stopped.
    assert_eq!(bot_status(&db).await.as_deref(), Some("STOPPED"));
    db.drop_db().await;
}
