//! Against a real SQL Server. Each test makes its own database and drops it at the end.
//!
//! These are ignored by a plain `cargo test`. To run them, point them at a server where they may create databases:
//!     TRADING_TEST_SQL_LOGIN=windows                  your own Windows login (Windows only)
//!     TRADING_TEST_SQL_LOGIN=sa TRADING_TEST_SQL_PASSWORD=...   a SQL login, as in this project's container
//! then `cargo test -p store -- --ignored`. The server is 127.0.0.1:1433, unless TRADING_TEST_SQL_HOST and
//! TRADING_TEST_SQL_PORT name another one on this PC, such as a second SQL Server for trading only.

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use store::migrate::{self, Problem};
use store::tables::{self, BeatStatus};
use store::{Login, Settings, StoreError};

const PHC_1: &str =
    "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaGhhc2hoYXNoaGFzaGg";
const PHC_2: &str =
    "$argon2id$v=19$m=19456,t=2,p=1$b3RoZXJzYWx0eHl6$b3RoZXJoYXNob3RoZXJoYXNob3RoZXJoYXNoYQ";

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

fn settings(database: &str, login: Login) -> Settings {
    let (host, port) = test_server();
    Settings {
        host,
        port,
        database: database.into(),
        login,
        application_name: "store-tests".into(),
    }
}

fn repo_db() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../db")
}

/// A fresh database with the production options (`db/00__create_database.sql`), dropped by [`TestDb::drop_db`].
struct TestDb {
    name: String,
}

impl TestDb {
    async fn create(tag: &str) -> TestDb {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .subsec_nanos();
        let name = format!("TradingStoreTest_{tag}_{}_{nanos}", std::process::id());
        let mut m = store::connect(&settings("master", admin_login()))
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
        TestDb { name }
    }

    async fn admin(&self) -> store::Client {
        store::connect(&settings(&self.name, admin_login()))
            .await
            .expect("connect as the admin")
    }

    /// A connection with `app_engine`'s rights and nothing more, standing in for `NT SERVICE\tradingd` (Doc 3,
    /// 3.13): the admin's own connection, turned for good into a database user that has no login. It needs no SQL
    /// login, so it works on a server that takes Windows logins only, as on your PC.
    async fn engine_client(&self) -> store::Client {
        let user = format!("{}_engine_user", self.name);
        let mut c = self.admin().await;
        c.simple_query(format!(
            "CREATE USER [{user}] WITHOUT LOGIN; ALTER ROLE app_engine ADD MEMBER [{user}];
             EXECUTE AS USER = N'{user}' WITH NO REVERT;"
        ))
        .await
        .unwrap()
        .into_results()
        .await
        .unwrap();
        c
    }

    /// A SQL login standing in for `NT SERVICE\tradingd`, for a test that opens its own connections: a user in
    /// `app_engine` and nothing more (Doc 3, 3.13). A server that takes Windows logins only, as on your PC, can't be
    /// signed in to with a SQL login, so there it is your own login; [`TestDb::engine_client`] and T007 check the
    /// service's rights there (Doc 13, 13.4).
    async fn engine_login(&self) -> Login {
        if matches!(admin_login(), Login::Windows) {
            return Login::Windows;
        }
        let user = format!("{}_engine", self.name);
        let password = format!("Te5t!{}aA", std::process::id());
        let mut m = store::connect(&settings("master", admin_login()))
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
        let mut d = self.admin().await;
        d.simple_query(format!(
            "CREATE USER [{user}] FOR LOGIN [{user}]; ALTER ROLE app_engine ADD MEMBER [{user}];"
        ))
        .await
        .unwrap()
        .into_results()
        .await
        .unwrap();
        Login::Sql { user, password }
    }

    async fn drop_db(self) {
        let mut m = store::connect(&settings("master", admin_login()))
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
}

/// A copy of the repository's `db/` top level: `00__create_database.sql` and the migrations.
fn copy_of_db_folder() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    for f in ["00__create_database.sql", "V001__baseline.sql"] {
        std::fs::copy(repo_db().join(f), d.path().join(f)).unwrap();
    }
    d
}

/// The repository's whole `db/` top level, every migration: for what a later migration added.
fn whole_db_folder() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    for entry in std::fs::read_dir(repo_db()).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|x| x == "sql") {
            std::fs::copy(&path, d.path().join(path.file_name().unwrap())).unwrap();
        }
    }
    d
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

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn migrate_applies_v001_once_records_its_checksum_and_refuses_a_changed_file() {
    let db = TestDb::create("migrate").await;
    let dir = copy_of_db_folder();
    let mut c = db.admin().await;

    let r = migrate::run(&mut c, dir.path()).await.unwrap();
    assert_eq!(r.applied, [(1, "baseline".to_string(), 68)]);
    assert_eq!(r.already, 0);
    assert_eq!(count(&mut c, "SELECT COUNT(*) FROM sys.tables").await, 48);
    assert_eq!(count(&mut c, "SELECT COUNT(*) FROM sys.triggers").await, 23);
    assert_eq!(
        count(&mut c, "SELECT COUNT(*) FROM sys.check_constraints").await,
        141
    );
    assert_eq!(
        count(&mut c, "SELECT COUNT(*) FROM sys.foreign_keys").await,
        73
    );

    let applied = migrate::applied(&mut c).await.unwrap();
    let file_sum = Sha256::digest(std::fs::read(dir.path().join("V001__baseline.sql")).unwrap());
    assert_eq!(applied.len(), 1);
    assert_eq!(applied[0].checksum, file_sum.as_slice());
    let hex: String = applied[0]
        .checksum
        .iter()
        .take(4)
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(hex, "2c929ece", "the checksum Stage 5 quotes for V001");

    let again = migrate::run(&mut c, dir.path()).await.unwrap();
    assert!(again.applied.is_empty());
    assert_eq!(again.already, 1);
    migrate::verify(&mut c, &migrate::scan(dir.path()).unwrap())
        .await
        .unwrap();
    // An install with no migration files is broken, even though there is nothing to differ from.
    let e = migrate::verify(&mut c, &[]).await.unwrap_err().to_string();
    assert!(e.contains("no V###__name.sql files"), "{e}");

    // An edited V001: migrate refuses and so would the service; nothing runs.
    let v001 = dir.path().join("V001__baseline.sql");
    let original = std::fs::read(&v001).unwrap();
    let mut edited = original.clone();
    edited.extend_from_slice(b"\n-- tidied up\n");
    std::fs::write(&v001, &edited).unwrap();
    let e = migrate::run(&mut c, dir.path())
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("V001 was changed after it was applied"), "{e}");
    let e = migrate::verify(&mut c, &migrate::scan(dir.path()).unwrap())
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("V001 was changed"), "{e}");
    assert_eq!(
        count(&mut c, "SELECT COUNT(*) FROM ops.SchemaVersion").await,
        1
    );

    // CRLF line endings, as Git for Windows would write them without .gitattributes, are a change too.
    let crlf: Vec<u8> = String::from_utf8(original.clone())
        .unwrap()
        .replace('\n', "\r\n")
        .into_bytes();
    std::fs::write(&v001, crlf).unwrap();
    assert!(
        migrate::verify(&mut c, &migrate::scan(dir.path()).unwrap())
            .await
            .is_err()
    );
    std::fs::write(&v001, &original).unwrap();
    migrate::verify(&mut c, &migrate::scan(dir.path()).unwrap())
        .await
        .unwrap();

    // A new file is pending for the service until migrate applies it.
    std::fs::write(
        dir.path().join("V002__extra.sql"),
        "CREATE TABLE ops.Extra (Id INT NOT NULL);\nGO\n",
    )
    .unwrap();
    let e = migrate::verify(&mut c, &migrate::scan(dir.path()).unwrap())
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("V002 (extra) is not applied yet"), "{e}");
    let r = migrate::run(&mut c, dir.path()).await.unwrap();
    assert_eq!(r.applied, [(2, "extra".to_string(), 1)]);
    migrate::verify(&mut c, &migrate::scan(dir.path()).unwrap())
        .await
        .unwrap();

    // An older build, whose folder lacks V002, is refused.
    std::fs::remove_file(dir.path().join("V002__extra.sql")).unwrap();
    let e = migrate::verify(&mut c, &migrate::scan(dir.path()).unwrap())
        .await
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("V002 (extra) is applied in the database, but there is no file"),
        "{e}"
    );
    drop(c);
    db.drop_db().await;
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn a_failed_migration_leaves_nothing_behind() {
    let db = TestDb::create("failed").await;
    let dir = copy_of_db_folder();
    let mut c = db.admin().await;
    migrate::run(&mut c, dir.path()).await.unwrap();
    std::fs::write(
        dir.path().join("V002__broken.sql"),
        "CREATE TABLE ops.ShouldNotExist (Id INT NOT NULL);\nGO\nCREATE TABLE ops.Broken (Id INT REFERENCES ops.NoSuchTable (Id));\nGO\n",
    )
    .unwrap();
    let e = migrate::run(&mut c, dir.path())
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("V002, batch 2 of 2"), "{e}");
    assert_eq!(
        count(
            &mut c,
            "SELECT COUNT(*) FROM sys.tables WHERE name IN ('ShouldNotExist', 'Broken')"
        )
        .await,
        0
    );
    assert_eq!(
        count(
            &mut c,
            "SELECT COUNT(*) FROM ops.SchemaVersion WHERE Version = 2"
        )
        .await,
        0
    );
    assert_eq!(
        count(&mut c, "SELECT @@TRANCOUNT").await,
        0,
        "the connection is usable again"
    );
    std::fs::write(
        dir.path().join("V002__broken.sql"),
        "CREATE TABLE ops.NowFine (Id INT NOT NULL);\n",
    )
    .unwrap();
    assert_eq!(
        migrate::run(&mut c, dir.path())
            .await
            .unwrap()
            .applied
            .len(),
        1
    );
    drop(c);
    db.drop_db().await;
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn the_guarded_pool_never_hands_out_an_open_transaction() {
    let db = TestDb::create("pool").await;
    migrate::run(&mut db.admin().await, copy_of_db_folder().path())
        .await
        .unwrap();
    let engine = db.engine_login().await;
    let pool = store::pool(settings(&db.name, engine.clone()), 1);
    {
        let mut c = pool.get().await.unwrap();
        c.simple_query(
            "BEGIN TRANSACTION; INSERT ops.SystemEvent (EventType) VALUES ('ABANDONED');",
        )
        .await
        .unwrap()
        .into_results()
        .await
        .unwrap();
        // dropped here, without COMMIT or ROLLBACK, as a cancelled task would
    }
    {
        let mut c = pool.get().await.unwrap();
        assert_eq!(
            count(&mut c, "SELECT @@TRANCOUNT").await,
            0,
            "a fresh connection, not the abandoned one"
        );
        tables::record_event(&mut c, "NEXT_TASK", None, None)
            .await
            .unwrap();
    }
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let mut observer = store::connect(&settings(&db.name, engine)).await.unwrap();
    assert_eq!(
        count(
            &mut observer,
            "SELECT COUNT(*) FROM ops.SystemEvent WHERE EventType = 'NEXT_TASK'"
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &mut observer,
            "SELECT COUNT(*) FROM ops.SystemEvent WHERE EventType = 'ABANDONED'"
        )
        .await,
        0
    );
    drop((observer, pool));
    db.drop_db().await;
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn the_service_role_writes_heartbeats_and_events_and_can_change_neither_the_schema_nor_history()
 {
    let db = TestDb::create("beat").await;
    let dir = copy_of_db_folder();
    migrate::run(&mut db.admin().await, dir.path())
        .await
        .unwrap();
    let mut e = db.engine_client().await;
    // The service's own start-up check works with app_engine's rights.
    migrate::verify(&mut e, &migrate::scan(dir.path()).unwrap())
        .await
        .unwrap();
    for _ in 0..3 {
        let took = tables::beat(&mut e, "tradingd", BeatStatus::Ok, Some("phase 0"))
            .await
            .unwrap();
        assert!(took < std::time::Duration::from_secs(1), "{took:?}");
    }
    tables::beat(&mut e, "tradingd", BeatStatus::Degraded, None)
        .await
        .unwrap();
    assert_eq!(count(&mut e, "SELECT COUNT(*) FROM ops.Heartbeat WHERE Component = 'tradingd' AND Status = 'DEGRADED'").await, 1);
    tables::record_event(
        &mut e,
        "DPAPI_SELFTEST_OK",
        None,
        Some(r#"{"detail":"ok"}"#),
    )
    .await
    .unwrap();
    let err = tables::record_event(&mut e, "X", None, Some("not json"))
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some(547), "CK_SystemEvent_Json: {err}");
    let err = e
        .simple_query("UPDATE ops.SystemEvent SET EventType = 'EDITED'")
        .await
        .map(|_| ())
        .unwrap_err();
    assert_eq!(StoreError::from(err).code(), Some(229));
    let err = e
        .simple_query("CREATE TABLE ops.Sneaky (Id INT)")
        .await
        .map(|_| ())
        .unwrap_err();
    assert_eq!(StoreError::from(err).code(), Some(262));
    drop(e);
    db.drop_db().await;
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn one_user_with_argon2id_hashes_and_every_change_audited() {
    let db = TestDb::create("user").await;
    migrate::run(&mut db.admin().await, copy_of_db_folder().path())
        .await
        .unwrap();
    let mut c = db.admin().await;
    let e = tables::reset_user(&mut c, PHC_1, PHC_2)
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("no user yet"), "{e}");

    tables::create_user(&mut c, "trader", PHC_1, PHC_2)
        .await
        .unwrap();
    let e = tables::create_user(&mut c, "someone", PHC_1, PHC_2)
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("a user exists already"), "{e}");
    let u = tables::users(&mut c).await.unwrap();
    assert_eq!(u.len(), 1);
    assert_eq!(
        (
            u[0].username.as_str(),
            u[0].password_hash.as_str(),
            u[0].pin_hash.as_str()
        ),
        ("trader", PHC_1, PHC_2)
    );

    // V001's check refuses anything but an Argon2id string, and the failed insert leaves no audit row.
    c.simple_query("DELETE FROM ops.AppUser")
        .await
        .unwrap()
        .into_results()
        .await
        .unwrap();
    let err = tables::create_user(&mut c, "trader", "plain-text-password", PHC_2)
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some(547), "{err}");
    tables::create_user(&mut c, "trader", PHC_1, PHC_2)
        .await
        .unwrap();

    c.simple_query("UPDATE ops.AppUser SET FailedLoginCount = 4, FailedPinCount = 5, PinLockedUntilUtc = DATEADD(MINUTE, 15, SYSUTCDATETIME())")
        .await.unwrap().into_results().await.unwrap();
    assert!(tables::users(&mut c).await.unwrap()[0].pin_locked);
    assert_eq!(
        tables::reset_user(&mut c, PHC_2, PHC_1).await.unwrap(),
        "trader"
    );
    let u = &tables::users(&mut c).await.unwrap()[0];
    assert_eq!(
        (u.password_hash.as_str(), u.pin_hash.as_str()),
        (PHC_2, PHC_1)
    );
    assert_eq!(
        (u.failed_logins, u.failed_pins, u.pin_locked),
        (0, 0, false)
    );

    c.simple_query("UPDATE ops.AppUser SET FailedPinCount = 5, PinLockedUntilUtc = DATEADD(MINUTE, 15, SYSUTCDATETIME())")
        .await.unwrap().into_results().await.unwrap();
    tables::set_pin(&mut c, PHC_2).await.unwrap();
    let u = &tables::users(&mut c).await.unwrap()[0];
    assert_eq!(
        (
            u.password_hash.as_str(),
            u.pin_hash.as_str(),
            u.failed_pins,
            u.pin_locked
        ),
        (PHC_2, PHC_2, 0, false)
    );

    let rows = c
        .simple_query("SELECT Action, DetailsJson FROM ops.AuditLog ORDER BY Seq")
        .await
        .unwrap()
        .into_first_result()
        .await
        .unwrap();
    let audit: Vec<(String, String)> = rows
        .iter()
        .map(|r| {
            (
                r.get::<&str, _>(0).unwrap().to_string(),
                r.get::<&str, _>(1).unwrap().to_string(),
            )
        })
        .collect();
    let actions: Vec<&str> = audit.iter().map(|(a, _)| a.as_str()).collect();
    assert_eq!(
        actions,
        ["USER_CREATED", "USER_CREATED", "USER_RESET", "PIN_SET"]
    );
    for (_, details) in &audit {
        assert_eq!(details, r#"{"username":"trader","via":"tradingctl"}"#);
        assert!(!details.contains("argon2"), "no hash in the audit log");
    }
    assert_eq!(tables::verify_audit_chain(&mut c).await.unwrap(), (None, 4));
    drop(c);
    db.drop_db().await;
}

#[test]
fn the_migration_scan_of_the_repository_finds_v001_to_v004() {
    let m = migrate::scan(&repo_db()).unwrap();
    assert_eq!(
        m.iter()
            .map(|m| (m.version, m.name.as_str()))
            .collect::<Vec<_>>(),
        [
            (1, "baseline"),
            (2, "engine_restore"),
            (3, "phase4_tables"),
            (4, "ai_picks")
        ]
    );
    assert!(matches!(
        migrate::compare(&m, &[])[..],
        [
            Problem::Pending { version: 1, .. },
            Problem::Pending { version: 2, .. },
            Problem::Pending { version: 3, .. },
            Problem::Pending { version: 4, .. }
        ]
    ));
}

/// `ops.AuditLog` read back with the texts SQL Server hashes, and SQL Server's own canonical text for each row.
async fn audit_rows(c: &mut store::Client) -> Vec<(ops::audit::Row, String, String)> {
    let rows = c
        .simple_query(
            "SELECT Seq, CONVERT(NCHAR(36), AuditId), CONVERT(NVARCHAR(30), OccurredUtc, 127), Actor, Action, Env,
                    EntityType, CONVERT(NCHAR(36), EntityId), DetailsJson, CONVERT(NVARCHAR(64), PrevHash, 2),
                    CONVERT(NVARCHAR(64), RowHash, 2),
                    ops.fn_AuditCanonical(AuditId, OccurredUtc, Actor, Action, Env, EntityType, EntityId, DetailsJson, PrevHash)
             FROM ops.AuditLog ORDER BY Seq",
        )
        .await
        .unwrap()
        .into_first_result()
        .await
        .unwrap();
    let unhex = |t: &str| -> [u8; 32] {
        let bytes: Vec<u8> = (0..t.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&t[i..i + 2], 16).unwrap())
            .collect();
        bytes.try_into().unwrap()
    };
    rows.iter()
        .map(|r| {
            let text = |i: usize| r.get::<&str, _>(i).map(str::to_string);
            let time = text(2).unwrap();
            let at = chrono::NaiveDateTime::parse_from_str(&time, "%Y-%m-%dT%H:%M:%S%.f")
                .unwrap_or_else(|e| panic!("{time:?}: {e}"))
                .and_utc();
            let event = ops::audit::Event {
                actor: ops::audit::Actor::from_db(&text(3).unwrap()).unwrap(),
                action: text(4).unwrap(),
                env: text(5).map(|e| ops::health::Env::from_db(&e).unwrap()),
                entity_type: text(6),
                entity_id: text(7).map(|g| ops::audit::parse_guid(&g).unwrap()),
                details_json: text(8),
            };
            let row = ops::audit::Row {
                seq: u64::try_from(r.get::<i64, _>(0).unwrap()).unwrap(),
                audit_id: ops::audit::parse_guid(&text(1).unwrap()).unwrap(),
                at,
                event,
                prev_hash: unhex(&text(9).unwrap()),
                row_hash: unhex(&text(10).unwrap()),
            };
            (row, time, text(11).unwrap())
        })
        .collect()
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn the_audit_chain_in_rust_is_the_databases_byte_for_byte() {
    use ops::audit::{self, Actor, Chain, Event};
    use ops::health::Env;

    // 1. Rows written by ops.usp_AppendAudit, as the service writes them, are what Rust works out from their fields.
    let db = TestDb::create("audit").await;
    migrate::run(&mut db.admin().await, copy_of_db_folder().path())
        .await
        .unwrap();
    let mut e = db.engine_client().await;
    let details = serde_json::json!({"note": "café 📈", "quote": "a \"b\" \\ c", "qty": 12.5});
    let entity = "0f8fad5b-d9cb-469f-a165-70867728950e"; // lower case in, upper case out
    let written: Vec<Event> = vec![
        Event::new(Actor::User, "LOGIN"),
        Event::new(Actor::System, "ORDER_SENT")
            .env(Env::Virtual)
            .entity("ORDER", audit::parse_guid(entity).unwrap())
            .details(&details),
        Event::new(Actor::Telegram, "HALT")
            .env(Env::Paper)
            .details(&serde_json::json!({})),
        Event::new(Actor::Ai, "ASSIGNMENT")
            .env(Env::Live)
            .details(&serde_json::json!(["é", "📈", null])),
    ];
    for ev in &written {
        ev.check().unwrap();
        let entity_text = if ev.entity_id.is_some() {
            Some(entity)
        } else {
            None
        };
        e.execute(
            "EXEC ops.usp_AppendAudit @Actor = @P1, @Action = @P2, @Env = @P3, @EntityType = @P4,
                  @EntityId = @P5, @DetailsJson = @P6",
            &[
                &ev.actor.db_name(),
                &ev.action.as_str(),
                &ev.env.map(Env::db_name),
                &ev.entity_type.as_deref(),
                &entity_text,
                &ev.details_json.as_deref(),
            ],
        )
        .await
        .unwrap();
    }
    // Reading the canonical text takes the admin: the service may append and verify, not call the function itself.
    let back = audit_rows(&mut db.admin().await).await;
    assert_eq!(back.len(), written.len());
    for ((row, time, sql_canonical), ev) in back.iter().zip(&written) {
        assert_eq!(&row.event, ev, "the fields come back as written");
        assert_eq!(audit::time_text(row.at), *time);
        assert_eq!(
            audit::canonical(row.audit_id, row.at, &row.event, &row.prev_hash),
            *sql_canonical,
            "row {}",
            row.seq
        );
        assert_eq!(row.expected_hash(), row.row_hash, "row {}", row.seq);
    }
    let rows: Vec<audit::Row> = back.iter().map(|(r, _, _)| r.clone()).collect();
    let v = audit::verify(&rows);
    assert!(v.is_whole(), "{v:?}");
    assert_eq!(v.rows_checked, 4);
    assert_eq!(tables::verify_audit_chain(&mut e).await.unwrap(), (None, 4));
    drop(e);
    db.drop_db().await;

    // 2. A chain kept in Rust, written into an empty log, is whole to the database; a forged row is caught where it is.
    let db = TestDb::create("audit2").await;
    migrate::run(&mut db.admin().await, copy_of_db_folder().path())
        .await
        .unwrap();
    let mut chain = Chain::new();
    let day = chrono::NaiveDate::from_ymd_opt(2026, 12, 1)
        .unwrap()
        .and_hms_opt(14, 30, 0)
        .unwrap()
        .and_utc();
    let ms = chrono::TimeDelta::milliseconds;
    chain
        .append(
            0x1111_2222_3333_4444_5555_6666_7777_8888,
            day,
            Event::new(Actor::System, "STARTED").env(Env::Virtual),
        )
        .unwrap();
    chain
        .append(
            0xAAAA_BBBB_CCCC_DDDD_EEEE_FFFF_0000_0001,
            day + ms(5),
            Event::new(Actor::System, "ORDER_SENT")
                .env(Env::Virtual)
                .entity("ORDER", 0x0123_4567_89AB_CDEF_0123_4567_89AB_CDEF)
                .details(&details),
        )
        .unwrap();
    chain
        .append(
            0x0000_0000_0000_0000_0000_0000_0000_0003,
            day + ms(120),
            Event::new(Actor::User, "HALT"),
        )
        .unwrap();
    let mut forged = Chain::new();
    for r in chain.rows() {
        forged.append(r.audit_id, r.at, r.event.clone()).unwrap();
    }
    forged
        .append(
            0x0000_0000_0000_0000_0000_0000_0000_0004,
            day + ms(1_000),
            Event::new(Actor::System, "STOPPED"),
        )
        .unwrap();
    let mut fourth = forged.rows()[3].clone();
    fourth.event.action = "STOPPED_EDITED".into(); // the fields change, the hash stays

    let mut a = db.admin().await;
    for r in chain.rows().iter().chain([&fourth]) {
        a.execute(
            "INSERT ops.AuditLog (AuditId, OccurredUtc, Actor, Action, Env, EntityType, EntityId, DetailsJson, PrevHash, RowHash)
             VALUES (@P1, @P2, @P3, @P4, @P5, @P6, @P7, @P8, CONVERT(BINARY(32), @P9, 2), CONVERT(BINARY(32), @P10, 2))",
            &[
                &audit::guid_text(r.audit_id),
                &r.at.format("%Y-%m-%dT%H:%M:%S%.3f").to_string(),
                &r.event.actor.db_name(),
                &r.event.action.as_str(),
                &r.event.env.map(Env::db_name),
                &r.event.entity_type.as_deref(),
                &r.event.entity_id.map(audit::guid_text),
                &r.event.details_json.as_deref(),
                &audit::hex(&r.prev_hash),
                &audit::hex(&r.row_hash),
            ],
        )
        .await
        .unwrap();
        if r.seq == 3 {
            assert_eq!(tables::verify_audit_chain(&mut a).await.unwrap(), (None, 3));
        }
    }
    assert_eq!(
        tables::verify_audit_chain(&mut a).await.unwrap(),
        (Some(4), 4)
    );
    let back = audit_rows(&mut a).await;
    let times: Vec<&str> = back.iter().map(|(_, t, _)| t.as_str()).collect();
    assert_eq!(
        times,
        [
            "2026-12-01T14:30:00",
            "2026-12-01T14:30:00.005",
            "2026-12-01T14:30:00.120",
            "2026-12-01T14:30:01"
        ]
    );
    for ((row, _, sql_canonical), mine) in back.iter().zip(chain.rows().iter().chain([&fourth])) {
        assert_eq!(row, mine);
        assert_eq!(
            audit::canonical(row.audit_id, row.at, &row.event, &row.prev_hash),
            *sql_canonical
        );
    }
    let rows: Vec<audit::Row> = back.into_iter().map(|(r, _, _)| r).collect();
    assert_eq!(audit::verify(&rows).first_bad, Some(4));
    drop(a);
    db.drop_db().await;
}

const STOCK_FIXTURES: &str = "
INSERT ref.Instrument (InstrumentId, Symbol, PrimaryExchange, Currency, Name) VALUES
 ('00000000-0000-0000-0001-000000000001', 'AAPL', 'NASDAQ', 'USD', N'Apple Inc'),
 ('00000000-0000-0000-0001-000000000002', 'SHOP', 'TSX',    'CAD', N'Shopify Inc'),
 ('00000000-0000-0000-0001-000000000003', 'SHOP', 'NYSE',   'USD', N'Shopify Inc'),
 ('00000000-0000-0000-0001-000000000004', 'AB',   'NYSE',   'USD', N'AllianceBernstein 100% Units'),
 ('00000000-0000-0000-0001-000000000005', 'OLD',  'NYSE',   'USD', N'Delisted Apple Farms');
UPDATE ref.Instrument SET IsActive = 0 WHERE Symbol = 'OLD';
INSERT ref.Instrument (InstrumentId, Symbol, PrimaryExchange, Currency, SecType) VALUES
 ('00000000-0000-0000-0001-000000000009', 'USD.CAD', 'IDEALPRO', 'CAD', 'CASH');
INSERT trd.Account (AccountId, Env, Name, BrokerAccountCode, StartingCapital) VALUES
 ('00000000-0000-0000-0002-000000000001', 'VIRTUAL', N'Virtual', NULL, 25000),
 ('00000000-0000-0000-0002-000000000002', 'PAPER',   N'Paper',   'DU1234567', NULL);
INSERT trd.Bot (BotId, AccountId, Env, Name, Status) VALUES
 ('00000000-0000-0000-0003-000000000001', '00000000-0000-0000-0002-000000000001', 'VIRTUAL', N'Momentum', 'RUNNING'),
 ('00000000-0000-0000-0003-000000000002', '00000000-0000-0000-0002-000000000002', 'PAPER', N'Paper momentum', 'PAUSED');
INSERT md.Bar1m (InstrumentId, BarStartUtc, [Open], High, Low, [Close], Volume, Source, PriceLabel)
SELECT '00000000-0000-0000-0001-000000000001', DATEADD(MINUTE, n, '2026-11-27T14:30:00'), 230 + n, 231 + n, 229 + n,
    230.5 + n, 1000 * (n + 1), 'IBKR_HIST', 'HISTORICAL'
FROM (VALUES (0), (1), (2), (3), (4)) AS v(n);
INSERT md.Bar5s (InstrumentId, BarStartUtc, [Open], High, Low, [Close], Volume, PriceLabel) VALUES
 ('00000000-0000-0000-0001-000000000001', '2026-11-27T14:30:00', 230, 230.2, 229.9, 230.1, 100, 'DELAYED'),
 ('00000000-0000-0000-0001-000000000001', '2026-11-27T14:30:05', 230.1, 230.3, 230, 230.2, 120, 'DELAYED');
INSERT md.BarDaily (InstrumentId, TradingDate, [Open], High, Low, [Close], Volume, Source) VALUES
 ('00000000-0000-0000-0001-000000000001', '2026-11-25', 228, 232, 227, 231, 50000000, 'IBKR_HIST'),
 ('00000000-0000-0000-0001-000000000001', '2026-11-26', 231, 233, 230, 232, 41000000, 'IBKR_HIST'),
 ('00000000-0000-0000-0001-000000000001', '2026-11-27', 232, 236, 231, 235, 30000000, 'IBKR_HIST');";

/// A day's approval is refused once its New York day has passed, and the approvals listed are today's in New York:
/// both by the database's date, which must be New York's in the evening too, when UTC is already on the next day.
#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn the_databases_new_york_date_turns_at_new_york_midnight_summer_and_winter() {
    use chrono::NaiveDate;
    let db = TestDb::create("nydate").await;
    let mut c = db.admin().await;
    let sql = format!(
        "SELECT {}",
        store::stocks::ny_date("CAST(@P1 AS DATETIME2(0))")
    );
    for (utc, ny) in [
        // Winter, UTC-5: 7 PM in New York is midnight UTC.
        ("2026-11-28T00:00:00", "2026-11-27"),
        ("2026-11-28T04:59:59", "2026-11-27"),
        ("2026-11-28T05:00:00", "2026-11-28"),
        // Summer, UTC-4.
        ("2026-07-01T03:59:59", "2026-06-30"),
        ("2026-07-01T04:00:00", "2026-07-01"),
        // The day the clocks go back: midnight is still summer time.
        ("2026-11-01T03:59:59", "2026-10-31"),
        ("2026-11-01T04:00:00", "2026-11-01"),
    ] {
        let row = c
            .query(sql.as_str(), &[&utc])
            .await
            .unwrap()
            .into_row()
            .await
            .unwrap()
            .unwrap();
        let got: NaiveDate = row.get(0).unwrap();
        assert_eq!(got.to_string(), ny, "{utc}");
    }
    drop(c);
    db.drop_db().await;
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn stocks_watchlists_and_approvals_as_the_service_each_with_its_audit_row() {
    use chrono::{Duration, NaiveDate, TimeZone, Utc};
    use rust_decimal::Decimal;
    use store::stocks::{self, Approval, Approved, Interval, ListChange, NewInstrument};

    let db = TestDb::create("stocks").await;
    migrate::run(&mut db.admin().await, copy_of_db_folder().path())
        .await
        .unwrap();
    db.admin()
        .await
        .simple_query(STOCK_FIXTURES)
        .await
        .unwrap()
        .into_results()
        .await
        .unwrap();
    let mut e = db.engine_client().await;
    let uuid = |kind: u32, n: u32| -> u128 {
        format!("00000000-0000-0000-{kind:04}-{n:012}")
            .parse::<tiberius::Uuid>()
            .unwrap()
            .as_u128()
    };
    let symbols = |v: &[stocks::Instrument]| -> Vec<String> {
        v.iter()
            .map(|i| format!("{}/{}", i.symbol, i.currency))
            .collect()
    };

    // Search: the symbol first, then symbols that start with it, then names; never a delisted stock or a currency.
    let found = stocks::search(&mut e, "sh", 20).await.unwrap();
    assert_eq!(symbols(&found), ["SHOP/USD", "SHOP/CAD"]);
    let found = stocks::search(&mut e, "AB", 20).await.unwrap();
    assert_eq!(symbols(&found), ["AB/USD"]);
    let found = stocks::search(&mut e, "in", 20).await.unwrap();
    assert_eq!(
        symbols(&found),
        ["AAPL/USD", "AB/USD", "SHOP/USD", "SHOP/CAD"]
    );
    let found = stocks::search(&mut e, "apple", 20).await.unwrap();
    assert_eq!(symbols(&found), ["AAPL/USD"], "not the delisted one");
    assert_eq!(
        symbols(&stocks::search(&mut e, "100%", 20).await.unwrap()),
        ["AB/USD"]
    );
    assert!(
        stocks::search(&mut e, "1_0", 20).await.unwrap().is_empty(),
        "_ is only itself"
    );
    assert!(
        stocks::search(&mut e, "[A]", 20).await.unwrap().is_empty(),
        "[ is only itself"
    );
    assert!(stocks::search(&mut e, "USD", 20).await.unwrap().is_empty());
    assert_eq!(stocks::search(&mut e, "in", 2).await.unwrap().len(), 2);
    assert_eq!(
        symbols(&stocks::listings(&mut e, "SHOP").await.unwrap()),
        ["SHOP/USD", "SHOP/CAD"]
    );

    // A stock by hand, once.
    let n = NewInstrument {
        username: "trader",
        symbol: "MSFT",
        exchange: "NASDAQ",
        currency: "USD",
        name: Some("Microsoft Corp"),
    };
    let msft = stocks::add_instrument(&mut e, &n)
        .await
        .unwrap()
        .expect("added");
    assert_eq!(
        (msft.symbol.as_str(), msft.name.as_deref()),
        ("MSFT", Some("Microsoft Corp"))
    );
    assert_eq!(
        stocks::add_instrument(&mut e, &n).await.unwrap(),
        None,
        "already there"
    );

    // Watchlists.
    let unchanged =
        "SELECT (SELECT COUNT(*) FROM trd.Position) + (SELECT COUNT(*) FROM trd.OrderIntent) * 100
        + (SELECT COUNT(*) FROM trd.UniverseEntry) * 10000";
    let list = stocks::create_watchlist(&mut e, "trader", "Tech")
        .await
        .unwrap()
        .expect("created");
    assert_eq!(
        stocks::create_watchlist(&mut e, "trader", "tech")
            .await
            .unwrap(),
        None,
        "names ignore case"
    );
    let other = stocks::create_watchlist(&mut e, "trader", "Banks")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        stocks::rename_watchlist(&mut e, "trader", other, "Tech")
            .await
            .unwrap(),
        ListChange::NameTaken
    );
    assert_eq!(
        stocks::rename_watchlist(&mut e, "trader", other, "Banks")
            .await
            .unwrap(),
        ListChange::Unchanged
    );
    assert_eq!(
        stocks::rename_watchlist(&mut e, "trader", other, "Canada")
            .await
            .unwrap(),
        ListChange::Done
    );
    assert_eq!(
        stocks::rename_watchlist(&mut e, "trader", uuid(9, 9), "X")
            .await
            .unwrap(),
        ListChange::NoSuchList
    );
    let aapl = uuid(1, 1);
    assert_eq!(
        stocks::add_to_watchlist(&mut e, "trader", list, aapl)
            .await
            .unwrap(),
        ListChange::Done
    );
    assert_eq!(
        stocks::add_to_watchlist(&mut e, "trader", list, aapl)
            .await
            .unwrap(),
        ListChange::Unchanged
    );
    assert_eq!(
        stocks::add_to_watchlist(&mut e, "trader", list, msft.instrument_id)
            .await
            .unwrap(),
        ListChange::Done
    );
    assert_eq!(
        stocks::add_to_watchlist(&mut e, "trader", list, uuid(1, 9))
            .await
            .unwrap(),
        ListChange::NoSuchStock,
        "a currency"
    );
    assert_eq!(
        stocks::add_to_watchlist(&mut e, "trader", list, uuid(1, 7))
            .await
            .unwrap(),
        ListChange::NoSuchStock
    );
    assert_eq!(
        stocks::add_to_watchlist(&mut e, "trader", uuid(9, 9), aapl)
            .await
            .unwrap(),
        ListChange::NoSuchList
    );
    assert_eq!(
        stocks::add_to_watchlist(&mut e, "trader", other, uuid(1, 2))
            .await
            .unwrap(),
        ListChange::Done
    );
    let before = count(&mut e, unchanged).await;
    assert_eq!(
        stocks::remove_from_watchlist(&mut e, "trader", list, aapl)
            .await
            .unwrap(),
        ListChange::Done
    );
    assert_eq!(
        stocks::remove_from_watchlist(&mut e, "trader", list, aapl)
            .await
            .unwrap(),
        ListChange::Unchanged
    );
    assert_eq!(
        stocks::remove_from_watchlist(&mut e, "trader", uuid(9, 9), aapl)
            .await
            .unwrap(),
        ListChange::NoSuchList
    );
    assert_eq!(
        count(&mut e, unchanged).await,
        before,
        "taking a stock off a list changes nothing else"
    );
    let lists = stocks::watchlists(&mut e).await.unwrap();
    let shown: Vec<(String, Vec<String>)> = lists
        .iter()
        .map(|w| {
            (
                w.name.clone(),
                w.items
                    .iter()
                    .map(|i| i.instrument.symbol.clone())
                    .collect(),
            )
        })
        .collect();
    assert_eq!(
        shown,
        [
            ("Canada".to_string(), vec!["SHOP".to_string()]),
            ("Tech".to_string(), vec!["MSFT".to_string()])
        ]
    );
    assert_eq!(lists[0].items[0].instrument.currency, "CAD");

    // Approvals, each environment its own.
    let u = stocks::universe(&mut e, "VIRTUAL", None).await.unwrap();
    let (today, bots, entries) = (u.day, u.bots, u.entries);
    assert_eq!(u.today, today);
    let ny_today = (Utc::now() - Duration::hours(5)).date_naive();
    assert!(
        (today - ny_today).num_days().abs() <= 1,
        "{today} is New York's date"
    );
    assert_eq!(
        bots.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(),
        ["Momentum"]
    );
    assert!(entries.is_empty());
    let virtual_bot = uuid(3, 1);
    let a = |bot, instrument, day, can_monitor, can_trade| Approval {
        username: "trader",
        env: "VIRTUAL",
        bot_id: bot,
        instrument_id: instrument,
        day,
        can_monitor,
        can_trade,
    };
    let Approved::Done(standing) = stocks::approve(&mut e, &a(virtual_bot, aapl, None, true, true))
        .await
        .unwrap()
    else {
        panic!("approved")
    };
    assert_eq!(
        (
            standing.scope.as_str(),
            standing.trading_date,
            standing.bot_name.as_str()
        ),
        ("STANDING", None, "Momentum")
    );
    assert_eq!(
        stocks::approve(&mut e, &a(virtual_bot, aapl, None, true, false))
            .await
            .unwrap(),
        Approved::Already
    );
    let Approved::Done(day) = stocks::approve(
        &mut e,
        &a(virtual_bot, uuid(1, 2), Some(today), true, false),
    )
    .await
    .unwrap() else {
        panic!("approved for the day")
    };
    assert_eq!(
        (day.scope.as_str(), day.trading_date, day.can_trade),
        ("DAY", Some(today), false)
    );
    let tomorrow = today + Duration::days(1);
    assert!(matches!(
        stocks::approve(
            &mut e,
            &a(virtual_bot, uuid(1, 3), Some(tomorrow), true, true)
        )
        .await
        .unwrap(),
        Approved::Done(_)
    ));
    assert_eq!(
        stocks::approve(
            &mut e,
            &a(
                virtual_bot,
                uuid(1, 3),
                Some(today - Duration::days(1)),
                true,
                true
            )
        )
        .await
        .unwrap(),
        Approved::PastDay
    );
    assert_eq!(
        stocks::approve(&mut e, &a(uuid(3, 2), aapl, None, true, true))
            .await
            .unwrap(),
        Approved::NoSuchBot,
        "Paper's bot"
    );
    assert_eq!(
        stocks::approve(&mut e, &a(virtual_bot, uuid(1, 5), None, true, true))
            .await
            .unwrap(),
        Approved::NoSuchStock,
        "delisted"
    );
    let err = stocks::approve(&mut e, &a(virtual_bot, uuid(1, 4), None, false, true))
        .await
        .unwrap_err();
    assert_eq!(
        err.code(),
        Some(547),
        "CK_Universe_TradeNeedsMonitor: {err}"
    );
    let entries = stocks::universe(&mut e, "VIRTUAL", None)
        .await
        .unwrap()
        .entries;
    assert_eq!(
        entries
            .iter()
            .map(|x| format!(
                "{}/{} {}",
                x.instrument.symbol, x.instrument.currency, x.scope
            ))
            .collect::<Vec<_>>(),
        ["AAPL/USD STANDING", "SHOP/CAD DAY"],
        "tomorrow's isn't in force today"
    );
    let later = stocks::universe(&mut e, "VIRTUAL", Some(tomorrow))
        .await
        .unwrap();
    assert_eq!((later.day, later.today), (tomorrow, today));
    let later = later.entries;
    assert_eq!(
        later
            .iter()
            .map(|x| x.instrument.currency.as_str())
            .collect::<Vec<_>>(),
        ["USD", "USD"]
    );
    let p = stocks::universe(&mut e, "PAPER", None).await.unwrap();
    let (paper_bots, paper) = (p.bots, p.entries);
    assert_eq!(
        (paper_bots.len(), paper.len()),
        (1, 0),
        "Virtual's approvals aren't Paper's"
    );

    let before = count(&mut e, unchanged).await;
    let changed =
        stocks::set_permissions(&mut e, "trader", "VIRTUAL", standing.entry_id, true, false)
            .await
            .unwrap();
    let stocks::Changed::Done(changed) = changed else {
        panic!("not changed: {changed:?}")
    };
    assert_eq!((changed.can_monitor, changed.can_trade), (true, false));
    let same = stocks::set_permissions(&mut e, "trader", "VIRTUAL", standing.entry_id, true, false)
        .await
        .unwrap();
    assert!(matches!(same, stocks::Changed::Done(x) if !x.can_trade));
    let stocks::Changed::Done(off) =
        stocks::set_permissions(&mut e, "trader", "VIRTUAL", standing.entry_id, false, false)
            .await
            .unwrap()
    else {
        panic!("not changed")
    };
    assert_eq!((off.can_monitor, off.can_trade), (false, false));
    assert_eq!(
        stocks::set_permissions(&mut e, "trader", "PAPER", standing.entry_id, true, true)
            .await
            .unwrap(),
        stocks::Changed::NoSuchEntry
    );
    let err = stocks::set_permissions(&mut e, "trader", "VIRTUAL", standing.entry_id, false, true)
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some(547), "{err}");
    assert!(
        !stocks::revoke(&mut e, "trader", "PAPER", standing.entry_id)
            .await
            .unwrap()
    );
    assert!(
        stocks::revoke(&mut e, "trader", "VIRTUAL", standing.entry_id)
            .await
            .unwrap()
    );
    assert!(
        !stocks::revoke(&mut e, "trader", "VIRTUAL", standing.entry_id)
            .await
            .unwrap(),
        "already revoked"
    );
    assert_eq!(
        stocks::set_permissions(&mut e, "trader", "VIRTUAL", standing.entry_id, true, true)
            .await
            .unwrap(),
        stocks::Changed::NoSuchEntry
    );
    assert_eq!(
        count(&mut e, unchanged).await,
        before,
        "no order or position moved"
    );
    let revoked = stocks::entry_by_id(&mut e, standing.entry_id)
        .await
        .unwrap()
        .unwrap();
    assert!(revoked.revoked_utc.is_some());
    assert!(
        matches!(
            stocks::approve(&mut e, &a(virtual_bot, aapl, None, true, true))
                .await
                .unwrap(),
            Approved::Done(_)
        ),
        "approved again after the revoke"
    );
    assert_eq!(stocks::entry_by_id(&mut e, uuid(9, 9)).await.unwrap(), None);

    // Stored bars: the newest within the window, oldest first.
    let t = |h, m, s| Utc.with_ymd_and_hms(2026, 11, 27, h, m, s).unwrap();
    let bars = stocks::bars(
        &mut e,
        aapl,
        Interval::OneMinute,
        t(14, 31, 0),
        t(15, 0, 0),
        2,
    )
    .await
    .unwrap();
    assert_eq!(
        bars.iter().map(|b| b.start_utc).collect::<Vec<_>>(),
        [t(14, 33, 0), t(14, 34, 0)]
    );
    assert_eq!(
        (bars[1].close, bars[1].volume, bars[1].label.as_str()),
        (Decimal::new(2345, 1), Decimal::from(5000), "HISTORICAL")
    );
    let bars = stocks::bars(
        &mut e,
        aapl,
        Interval::OneMinute,
        t(14, 31, 0),
        t(14, 33, 0),
        100,
    )
    .await
    .unwrap();
    assert_eq!(bars.len(), 2, "to is not included");
    let bars = stocks::bars(
        &mut e,
        aapl,
        Interval::FiveSeconds,
        t(14, 0, 0),
        t(15, 0, 0),
        100,
    )
    .await
    .unwrap();
    assert_eq!((bars.len(), bars[0].label.as_str()), (2, "DELAYED"));
    let from = Utc.with_ymd_and_hms(2026, 11, 26, 0, 0, 0).unwrap();
    let bars = stocks::bars(&mut e, aapl, Interval::OneDay, from, t(23, 0, 0), 100)
        .await
        .unwrap();
    assert_eq!(
        bars.iter()
            .map(|b| (b.start_utc.date_naive(), b.label.as_str()))
            .collect::<Vec<_>>(),
        [
            (NaiveDate::from_ymd_opt(2026, 11, 26).unwrap(), "HISTORICAL"),
            (NaiveDate::from_ymd_opt(2026, 11, 27).unwrap(), "HISTORICAL")
        ]
    );
    assert!(
        stocks::bars(&mut e, uuid(1, 2), Interval::OneDay, from, t(23, 0, 0), 100)
            .await
            .unwrap()
            .is_empty()
    );

    // Every change has its audit row, and the chain is whole.
    let actions = e
        .simple_query("SELECT Action, ISNULL(Env, '-') FROM ops.AuditLog ORDER BY Seq")
        .await
        .unwrap()
        .into_first_result()
        .await
        .unwrap()
        .iter()
        .map(|r| {
            format!(
                "{} {}",
                r.get::<&str, _>(0).unwrap(),
                r.get::<&str, _>(1).unwrap()
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        actions,
        [
            "INSTRUMENT_ADDED -",
            "WATCHLIST_CREATED -",
            "WATCHLIST_CREATED -",
            "WATCHLIST_RENAMED -",
            "WATCHLIST_ITEM_ADDED -",
            "WATCHLIST_ITEM_ADDED -",
            "WATCHLIST_ITEM_ADDED -",
            "WATCHLIST_ITEM_REMOVED -",
            "UNIVERSE_APPROVED VIRTUAL",
            "UNIVERSE_APPROVED VIRTUAL",
            "UNIVERSE_APPROVED VIRTUAL",
            "UNIVERSE_CHANGED VIRTUAL",
            "UNIVERSE_CHANGED VIRTUAL",
            "UNIVERSE_REVOKED VIRTUAL",
            "UNIVERSE_APPROVED VIRTUAL",
        ]
    );
    let details = e
        .simple_query("SELECT DetailsJson FROM ops.AuditLog WHERE Action IN ('UNIVERSE_CHANGED', 'WATCHLIST_RENAMED') ORDER BY Seq")
        .await
        .unwrap()
        .into_first_result()
        .await
        .unwrap()
        .iter()
        .map(|r| serde_json::from_str::<serde_json::Value>(r.get::<&str, _>(0).unwrap()).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        details[0],
        serde_json::json!({"from": "Banks", "to": "Canada", "username": "trader"})
    );
    assert_eq!(
        details[1],
        serde_json::json!({"symbol": "AAPL", "canMonitor": {"from": true, "to": true}, "canTrade": {"from": true, "to": false}, "username": "trader"})
    );
    assert_eq!(
        details[2],
        serde_json::json!({"symbol": "AAPL", "canMonitor": {"from": true, "to": false}, "canTrade": {"from": false, "to": false}, "username": "trader"}),
        "the unchanged call wrote no row"
    );
    assert_eq!(details.len(), 3);
    let (first_bad, rows, _) = tables::audit_check(&mut e).await.unwrap();
    assert_eq!((first_bad, rows), (None, 15), "the chain is whole");
    drop(e);
    db.drop_db().await;
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn alerts_and_the_secrets_audit_rows_as_the_service() {
    use chrono::{TimeZone, Utc};
    use store::alerts::{self, AlertRow};

    let db = TestDb::create("alerts").await;
    migrate::run(&mut db.admin().await, copy_of_db_folder().path())
        .await
        .unwrap();
    let mut e = db.engine_client().await;
    let at = |s: u32| {
        Utc.with_ymd_and_hms(2026, 11, 29, 18, 0, s).unwrap() + chrono::Duration::milliseconds(123)
    };
    let row = |n: u128, key: &str, sev: &str, env: Option<&str>, s: u32| AlertRow {
        alert_id: n,
        severity: sev.into(),
        category: key.split('.').next().unwrap().into(),
        env: env.map(str::to_string),
        message: format!("message {n} — with a dash and “quotes”"),
        dedup_key: Some(key.into()),
        created_utc: at(s),
        acknowledged_utc: None,
    };
    let first = row(1, "security.pin_locked", "WARN", None, 1);
    let second = row(2, "gateway.paper", "CRITICAL", Some("PAPER"), 2);
    alerts::save_alert(&mut e, &first).await.unwrap();
    alerts::save_alert(&mut e, &second).await.unwrap();
    // The same id again, after a lost answer, adds nothing.
    alerts::save_alert(&mut e, &first).await.unwrap();
    let back = alerts::recent_alerts(&mut e, 10).await.unwrap();
    assert_eq!(back, vec![second.clone(), first.clone()]);
    assert_eq!(
        alerts::recent_alerts(&mut e, 1).await.unwrap(),
        vec![second.clone()]
    );

    // Acknowledging fills the one column the service may change, and a second time keeps the first.
    alerts::acknowledge_alert(&mut e, 1, at(30)).await.unwrap();
    alerts::acknowledge_alert(&mut e, 1, at(40)).await.unwrap();
    alerts::acknowledge_alert(&mut e, 99, at(40)).await.unwrap();
    let back = alerts::recent_alerts(&mut e, 10).await.unwrap();
    assert_eq!(back[1].acknowledged_utc, Some(at(30)));
    assert_eq!(back[0].acknowledged_utc, None);

    // The table's own rules still hold for the service: no other severity, and nothing deleted.
    let mut bad = row(3, "x", "LOUD", None, 3);
    assert!(alerts::save_alert(&mut e, &bad).await.is_err());
    bad.severity = "INFO".into();
    bad.env = Some("SANDBOX".into());
    assert!(alerts::save_alert(&mut e, &bad).await.is_err());
    assert!(e.execute("DELETE FROM ops.AlertLog;", &[]).await.is_err());
    assert_eq!(
        count(&mut db.admin().await, "SELECT COUNT(*) FROM ops.AlertLog").await,
        2
    );

    // A secret's audit rows name it and who changed it, never its value, and keep the chain whole.
    alerts::secret_changed(&mut e, "ravni", "telegram_bot_token", true)
        .await
        .unwrap();
    alerts::secret_changed(&mut e, "ravni", "telegram_bot_token", false)
        .await
        .unwrap();
    let rows = audit_rows(&mut db.admin().await).await;
    let mine: Vec<_> = rows
        .iter()
        .filter(|(r, _, _)| r.event.action.starts_with("SECRET_"))
        .collect();
    assert_eq!(mine.len(), 2);
    for (r, action) in mine.iter().zip(["SECRET_STORED", "SECRET_REMOVED"]) {
        let (row, _, _) = r;
        assert_eq!(row.event.action, action);
        assert_eq!(row.event.entity_type.as_deref(), Some("Secret"));
        assert_eq!(row.event.actor, ops::audit::Actor::User);
        let d: serde_json::Value =
            serde_json::from_str(row.event.details_json.as_deref().unwrap()).unwrap();
        assert_eq!(
            d,
            serde_json::json!({ "username": "ravni", "via": "dashboard", "name": "telegram_bot_token" })
        );
    }
    let chain: Vec<ops::audit::Row> = rows.into_iter().map(|(r, _, _)| r).collect();
    assert!(ops::audit::verify(&chain).is_whole());
    db.drop_db().await;
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn market_data_bars_and_gaps_as_the_service() {
    use chrono::{Duration, TimeZone, Utc};
    use rust_decimal::Decimal;
    use store::md::{self, BarRow, Source};

    let db = TestDb::create("md").await;
    migrate::run(&mut db.admin().await, copy_of_db_folder().path())
        .await
        .unwrap();
    db.admin()
        .await
        .simple_query(STOCK_FIXTURES)
        .await
        .unwrap()
        .into_results()
        .await
        .unwrap();
    let mut e = db.engine_client().await;
    let uuid = |n: u32| -> u128 {
        format!("00000000-0000-0000-0001-{n:012}")
            .parse::<tiberius::Uuid>()
            .unwrap()
            .as_u128()
    };
    let d = |s: &str| s.parse::<Decimal>().unwrap();

    // The feed's instruments: the USD listing of a stock, the currency pair, never a delisted stock.
    let ids = md::instrument_ids(&mut e, &["AAPL", "SHOP", "USD.CAD", "OLD", "NONE"])
        .await
        .unwrap();
    let mut got: Vec<_> = ids.iter().map(|(s, i)| (s.as_str(), *i)).collect();
    got.sort();
    assert_eq!(
        got,
        [("AAPL", uuid(1)), ("SHOP", uuid(3)), ("USD.CAD", uuid(9))]
    );

    let t0 = Utc.with_ymd_and_hms(2026, 11, 30, 14, 31, 0).unwrap();
    let bar = |start, close: &str, label| BarRow {
        instrument_id: uuid(1),
        start,
        open: d("189.13"),
        high: d("189.20"),
        low: d("189.05"),
        close: d(close),
        volume: d("1200.5"),
        label,
    };

    // 5-second bars: 300 of them, more than one statement holds; again, nothing new.
    let fives: Vec<BarRow> = (0..300)
        .map(|i| bar(t0 + Duration::seconds(5 * i), "189.15", "LIVE"))
        .collect();
    assert_eq!(md::insert_bars_5s(&mut e, &fives).await.unwrap(), 300);
    let mut twice = fives[..3].to_vec();
    twice.push(fives[0].clone());
    assert_eq!(md::insert_bars_5s(&mut e, &twice).await.unwrap(), 0);
    let count = |table: &'static str| {
        format!(
            "SELECT COUNT(*) FROM {table}
             WHERE InstrumentId = '00000000-0000-0000-0001-000000000001' AND BarStartUtc >= '2026-11-30T14:31:00'"
        )
    };
    let n: i32 = e
        .query(count("md.Bar5s"), &[])
        .await
        .unwrap()
        .into_row()
        .await
        .unwrap()
        .unwrap()
        .get(0)
        .unwrap();
    assert_eq!(n, 300);

    // 1-minute bars built here; the bar already there keeps its prices.
    let ones = vec![
        bar(t0 + Duration::minutes(1), "189.15", "LIVE"),
        bar(t0 + Duration::minutes(2), "189.16", "LIVE"),
    ];
    assert_eq!(
        md::insert_bars_1m(&mut e, &ones, Source::Rt5sAgg)
            .await
            .unwrap(),
        2
    );

    // A gap, recorded twice, then backfilled with IBKR's bars: the one already stored stays as it was.
    let gap = 0x0197_a1b2_0000_7000_8000_0000_0000_00aa;
    for _ in 0..2 {
        md::open_gap(
            &mut e,
            gap,
            Some(uuid(1)),
            t0,
            Some(t0 + Duration::minutes(3)),
            "LINK_LOST",
        )
        .await
        .unwrap();
    }
    let g = md::gaps(&mut e, t0, t0 + Duration::minutes(10))
        .await
        .unwrap();
    assert_eq!(
        g,
        [md::Gap {
            gap_id: gap,
            instrument_id: Some(uuid(1)),
            from: t0,
            to: Some(t0 + Duration::minutes(3)),
            reason: "LINK_LOST".into(),
            backfilled: false,
        }]
    );
    let hist: Vec<BarRow> = (0..3)
        .map(|i| bar(t0 + Duration::minutes(i), "189.19", "HISTORICAL"))
        .collect();
    assert_eq!(
        md::backfilled(&mut e, gap, &hist).await.unwrap(),
        1,
        "only 9:31 was missing"
    );
    assert!(
        md::gaps(&mut e, t0, t0 + Duration::minutes(10))
            .await
            .unwrap()[0]
            .backfilled
    );
    let rows = e
        .query(
            "SELECT BarStartUtc, [Close], Source, PriceLabel FROM md.Bar1m
             WHERE InstrumentId = '00000000-0000-0000-0001-000000000001' AND BarStartUtc >= @P1 ORDER BY BarStartUtc",
            &[&t0.naive_utc()],
        )
        .await
        .unwrap()
        .into_first_result()
        .await
        .unwrap();
    let seen: Vec<(String, Decimal, String, String)> = rows
        .iter()
        .map(|r| {
            (
                r.get::<chrono::NaiveDateTime, _>(0).unwrap().to_string(),
                r.get::<Decimal, _>(1).unwrap(),
                r.get::<&str, _>(2).unwrap().to_string(),
                r.get::<&str, _>(3).unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            (
                "2026-11-30 14:31:00".into(),
                d("189.19"),
                "IBKR_HIST".into(),
                "HISTORICAL".into()
            ),
            (
                "2026-11-30 14:32:00".into(),
                d("189.15"),
                "RT5S_AGG".into(),
                "LIVE".into()
            ),
            (
                "2026-11-30 14:33:00".into(),
                d("189.16"),
                "RT5S_AGG".into(),
                "LIVE".into()
            ),
        ]
    );
    // Backfilling again changes nothing, and a gap outside the range isn't listed.
    assert_eq!(md::backfilled(&mut e, gap, &hist).await.unwrap(), 0);
    assert!(
        md::gaps(
            &mut e,
            t0 + Duration::minutes(3),
            t0 + Duration::minutes(10)
        )
        .await
        .unwrap()
        .is_empty()
    );

    // A bar the table refuses (high below low) fails the whole backfill, which leaves the gap open.
    let gap2 = gap + 1;
    md::open_gap(
        &mut e,
        gap2,
        Some(uuid(1)),
        t0 + Duration::hours(1),
        None,
        "STALE",
    )
    .await
    .unwrap();
    let mut bad = bar(t0 + Duration::hours(1), "189.15", "HISTORICAL");
    bad.high = d("1");
    let good = bar(
        t0 + Duration::hours(1) + Duration::minutes(1),
        "189.15",
        "HISTORICAL",
    );
    assert!(md::backfilled(&mut e, gap2, &[good, bad]).await.is_err());
    let open = md::gaps(&mut e, t0 + Duration::hours(1), t0 + Duration::hours(2))
        .await
        .unwrap();
    assert_eq!(
        (open.len(), open[0].backfilled, open[0].to),
        (1, false, None)
    );
    let n: i32 = e
        .query(
            "SELECT COUNT(*) FROM md.Bar1m WHERE BarStartUtc >= @P1",
            &[&(t0 + Duration::hours(1)).naive_utc()],
        )
        .await
        .unwrap()
        .into_row()
        .await
        .unwrap()
        .unwrap()
        .get(0)
        .unwrap();
    assert_eq!(n, 0, "rolled back");
    // The connection is usable afterwards: no transaction left open.
    let open_tx: i32 = e
        .query("SELECT @@TRANCOUNT", &[])
        .await
        .unwrap()
        .into_row()
        .await
        .unwrap()
        .unwrap()
        .get(0)
        .unwrap();
    assert_eq!(open_tx, 0);
    drop(e);
    db.drop_db().await;
}

/// B52's tables as the service: the scanner's stocks, daily bars and suggestions, approving one for the day or as
/// standing in one transaction with its audit row, rejecting one, the universe cap (UNI-5), expiry, the scanner's
/// settings, earnings dates from the feed and by hand, and corporate actions by hand.
#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn the_scanner_earnings_and_corporate_actions_as_the_service() {
    use chrono::{Duration, NaiveDate};
    use rust_decimal::Decimal;
    use store::earnings::{self, Entered, FeedRow, NewAction, Recorded};
    use store::scanner::{self, DailyRow, Decided, Found, NewSuggestion};
    use store::stocks::{self, Approval, Approved};

    let db = TestDb::create("scanner").await;
    migrate::run(&mut db.admin().await, whole_db_folder().path())
        .await
        .unwrap();
    db.admin()
        .await
        .simple_query(STOCK_FIXTURES)
        .await
        .unwrap()
        .into_results()
        .await
        .unwrap();
    let mut e = db.engine_client().await;
    let uuid = |kind: u32, n: u32| -> u128 {
        format!("00000000-0000-0000-{kind:04}-{n:012}")
            .parse::<tiberius::Uuid>()
            .unwrap()
            .as_u128()
    };
    let (aapl, shop_usd) = (uuid(1, 1), uuid(1, 3));
    let (vbot, pbot) = (uuid(3, 1), uuid(3, 2));
    let today = stocks::universe(&mut e, "VIRTUAL", None)
        .await
        .unwrap()
        .today;
    let audit = |action: &'static str| {
        format!("SELECT COUNT(*) FROM ops.AuditLog WHERE Action = '{action}'")
    };

    // The stocks a scan found: AAPL is the one we have, and gets its contract id; NVDA is new.
    let found = [
        Found {
            symbol: "AAPL",
            primary_exchange: "NASDAQ",
            con_id: Some(265598),
        },
        Found {
            symbol: "NVDA",
            primary_exchange: "",
            con_id: Some(4815747),
        },
    ];
    let got: Vec<_> = scanner::ensure_instruments(&mut e, &found, "scanner")
        .await
        .unwrap()
        .into_iter()
        .flatten()
        .collect();
    assert_eq!(got[0].instrument_id, aapl);
    assert_eq!(
        (got[1].symbol.as_str(), got[1].exchange.as_str()),
        ("NVDA", "SMART")
    );
    let nvda = got[1].instrument_id;
    let again: Vec<_> = scanner::ensure_instruments(&mut e, &found, "market")
        .await
        .unwrap()
        .into_iter()
        .flatten()
        .collect();
    assert_eq!(
        (again[0].instrument_id, again[1].instrument_id),
        (aapl, nvda),
        "found again, not added twice"
    );
    assert_eq!(count(&mut e, &audit("INSTRUMENT_ADDED")).await, 1);
    assert_eq!(
        count(
            &mut e,
            "SELECT COUNT(*) FROM ops.AuditLog WHERE Action = 'INSTRUMENT_ADDED'
               AND JSON_VALUE(DetailsJson, '$.via') = 'scanner'"
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &mut e,
            "SELECT COUNT(*) FROM ref.Instrument WHERE IbkrConId = 265598"
        )
        .await,
        1
    );

    // IBKR gives NVDA another contract id on the same exchange. That one has no row and changes nothing, and the
    // stocks beside it are found and added.
    let renumbered = [
        Found {
            symbol: "NVDA",
            primary_exchange: "SMART",
            con_id: Some(999),
        },
        found[0].clone(),
        Found {
            symbol: "MSFT",
            primary_exchange: "NASDAQ",
            con_id: Some(272093),
        },
    ];
    let mixed = scanner::ensure_instruments(&mut e, &renumbered, "scanner")
        .await
        .unwrap();
    assert!(mixed[0].is_none(), "{:?}", mixed[0]);
    assert_eq!(mixed[1].as_ref().unwrap().instrument_id, aapl);
    assert_eq!(mixed[2].as_ref().unwrap().symbol, "MSFT");
    assert_eq!(count(&mut e, &audit("INSTRUMENT_ADDED")).await, 2);
    assert_eq!(
        count(
            &mut e,
            "SELECT COUNT(*) FROM ref.Instrument WHERE Symbol = 'NVDA' AND IbkrConId = 4815747"
        )
        .await,
        1
    );

    // Daily bars, each session once.
    let bar = |d: NaiveDate| DailyRow {
        date: d,
        open: Decimal::new(100, 0),
        high: Decimal::new(105, 0),
        low: Decimal::new(99, 0),
        close: Decimal::new(104, 0),
        volume: Decimal::new(2_000_000, 0),
    };
    let days = [today - Duration::days(3), today - Duration::days(2)];
    let rows: Vec<_> = days.iter().map(|d| bar(*d)).collect();
    assert_eq!(scanner::insert_daily(&mut e, nvda, &rows).await.unwrap(), 2);
    assert_eq!(scanner::insert_daily(&mut e, nvda, &rows).await.unwrap(), 0);

    // Today's suggestions for the Virtual bot, each stock once a day.
    let sug = |inst: u128, rank: i32| NewSuggestion {
        instrument_id: inst,
        scan_code: "HOT_BY_VOLUME".into(),
        rank,
        metrics_json: r#"{"lastClose":"104"}"#.into(),
        reason: "HOT_BY_VOLUME #1".into(),
    };
    let strong = NewSuggestion {
        scan_code: scanner::STRONG_PULLBACK.into(),
        ..sug(shop_usd, 2)
    };
    let list = [sug(aapl, 1), sug(nvda, 2), strong];
    assert_eq!(
        scanner::write_suggestions(&mut e, "VIRTUAL", vbot, today, &list)
            .await
            .unwrap(),
        3
    );
    assert_eq!(
        scanner::write_suggestions(&mut e, "VIRTUAL", vbot, today, &list)
            .await
            .unwrap(),
        0
    );
    let (day, t, s) = scanner::suggestions(&mut e, "VIRTUAL", None).await.unwrap();
    assert_eq!((day, t), (today, today));
    let order: Vec<_> = s
        .iter()
        .map(|x| (x.instrument.symbol.as_str(), x.rank, x.status.as_str()))
        .collect();
    assert_eq!(
        order,
        [
            ("SHOP", 2, "PENDING"),
            ("AAPL", 1, "PENDING"),
            ("NVDA", 2, "PENDING")
        ],
        "the strong stock in a pullback first, then the 8:30 list, each by its own ranks"
    );
    assert!(
        scanner::suggestions(&mut e, "PAPER", None)
            .await
            .unwrap()
            .2
            .is_empty()
    );
    let ctx = scanner::scan_context(&mut e, "VIRTUAL", today)
        .await
        .unwrap();
    assert_eq!(ctx.bots, vec![(vbot, "Momentum".to_string())]);
    assert_eq!(ctx.taken.len(), 3, "suggested today, so not again");
    let (s_shop, s_aapl, s_nvda) = (s[0].suggestion_id, s[1].suggestion_id, s[2].suggestion_id);

    // Approving AAPL for the day: the suggestion, its approval and the audit row together.
    let before = count(&mut e, &audit("UNIVERSE_APPROVED")).await;
    let Decided::Approved(entry) =
        scanner::approve_suggestion(&mut e, "trader", "VIRTUAL", s_aapl, false, true, true)
            .await
            .unwrap()
    else {
        panic!("not approved")
    };
    assert_eq!(
        (entry.scope.as_str(), entry.trading_date, entry.can_trade),
        ("DAY", Some(today), true)
    );
    assert_eq!(count(&mut e, &audit("UNIVERSE_APPROVED")).await, before + 1);
    let linked = format!(
        "SELECT COUNT(*) FROM trd.UniverseEntry WHERE SuggestionId = '{}'",
        tiberius::Uuid::from_u128(s_aapl)
    );
    assert_eq!(count(&mut e, &linked).await, 1);
    assert_eq!(
        scanner::approve_suggestion(&mut e, "trader", "VIRTUAL", s_aapl, true, true, true)
            .await
            .unwrap(),
        Decided::NotPending("APPROVED_DAY".into())
    );
    assert_eq!(
        scanner::approve_suggestion(&mut e, "trader", "PAPER", s_nvda, false, true, true)
            .await
            .unwrap(),
        Decided::NoSuchSuggestion,
        "another environment's suggestion"
    );
    let ctx = scanner::scan_context(&mut e, "VIRTUAL", today)
        .await
        .unwrap();
    assert!(ctx.taken.contains(&(vbot, "AAPL".to_string())));

    // Rejecting NVDA.
    assert_eq!(
        scanner::reject_suggestion(&mut e, "trader", "VIRTUAL", s_nvda)
            .await
            .unwrap(),
        Decided::Rejected
    );
    assert_eq!(count(&mut e, &audit("SCANNER_REJECTED")).await, 1);
    assert_eq!(
        scanner::reject_suggestion(&mut e, "trader", "VIRTUAL", s_nvda)
            .await
            .unwrap(),
        Decided::NotPending("REJECTED".into())
    );
    let unapproved = format!(
        "SELECT COUNT(*) FROM trd.UniverseEntry WHERE InstrumentId = '{}'",
        tiberius::Uuid::from_u128(nvda)
    );
    assert_eq!(
        count(&mut e, &unapproved).await,
        0,
        "a rejected stock is never approved"
    );

    // The universe cap (UNI-5), counted across environments: with a cap of 1, AAPL fills the day.
    assert_eq!(scanner::universe_cap(&mut e).await.unwrap(), 45);
    scanner::save_settings_part(
        &mut e,
        "trader",
        "GLOBAL",
        "$.universe",
        r#"{"cap":1}"#,
        "UNIVERSE_CAP_CHANGED",
    )
    .await
    .unwrap();
    assert_eq!(scanner::universe_cap(&mut e).await.unwrap(), 1);
    assert_eq!(
        scanner::approve_suggestion(&mut e, "trader", "VIRTUAL", s_shop, false, true, true)
            .await
            .unwrap(),
        Decided::Full(1)
    );
    let shop_paper = Approval {
        username: "trader",
        env: "PAPER",
        bot_id: pbot,
        instrument_id: shop_usd,
        day: None,
        can_monitor: true,
        can_trade: false,
    };
    assert_eq!(
        stocks::approve(&mut e, &shop_paper).await.unwrap(),
        Approved::Full(1),
        "Paper shares the lines"
    );
    let aapl_paper = Approval {
        instrument_id: aapl,
        ..shop_paper.clone()
    };
    assert!(
        matches!(
            stocks::approve(&mut e, &aapl_paper).await.unwrap(),
            Approved::Done(_)
        ),
        "AAPL is already streamed, so it takes no line"
    );
    let not_monitored = Approval {
        can_monitor: false,
        ..shop_paper.clone()
    };
    assert!(
        matches!(
            stocks::approve(&mut e, &not_monitored).await.unwrap(),
            Approved::Done(_)
        ),
        "an approval that doesn't monitor takes no line"
    );
    scanner::save_settings_part(
        &mut e,
        "trader",
        "GLOBAL",
        "$.universe",
        r#"{"cap":45}"#,
        "UNIVERSE_CAP_CHANGED",
    )
    .await
    .unwrap();
    let shop_standing =
        match scanner::approve_suggestion(&mut e, "trader", "VIRTUAL", s_shop, true, true, false)
            .await
            .unwrap()
        {
            Decided::Approved(x) if x.scope == "STANDING" && x.trading_date.is_none() => x,
            other => panic!("{other:?}"),
        };
    assert_eq!(count(&mut e, &audit("UNIVERSE_CAP_CHANGED")).await, 2);
    // Revoked, its suggestion can be approved again: back to PENDING, undecided.
    assert!(
        stocks::revoke(&mut e, "trader", "VIRTUAL", shop_standing.entry_id)
            .await
            .unwrap()
    );
    let pending = format!(
        "SELECT COUNT(*) FROM trd.ScannerSuggestion WHERE SuggestionId = '{}' AND Status = 'PENDING' \
         AND DecidedUtc IS NULL",
        tiberius::Uuid::from_u128(s_shop)
    );
    assert_eq!(count(&mut e, &pending).await, 1);
    assert!(matches!(
        scanner::approve_suggestion(&mut e, "trader", "VIRTUAL", s_shop, true, true, false)
            .await
            .unwrap(),
        Decided::Approved(x) if x.scope == "STANDING"
    ));
    assert_eq!(count(&mut e, &pending).await, 0, "approved again");
    // The other settings stay when one part changes.
    db.admin()
        .await
        .simple_query(
            "INSERT ops.SettingsVersion (Scope, SettingsJson, EffectiveFromUtc, CreatedBy, Reason)
             SELECT 'GLOBAL', JSON_MODIFY(SettingsJson, '$.telegram', JSON_QUERY('{\"chatId\":\"7\"}')),
                 EffectiveFromUtc, 'test', 'test'
             FROM ops.SettingsVersion WHERE Seq = (SELECT MAX(Seq) FROM ops.SettingsVersion);",
        )
        .await
        .unwrap()
        .into_results()
        .await
        .unwrap();
    scanner::save_settings_part(
        &mut e,
        "trader",
        "GLOBAL",
        "$.universe",
        r#"{"cap":40}"#,
        "UNIVERSE_CAP_CHANGED",
    )
    .await
    .unwrap();
    assert_eq!(
        scanner::settings_part(&mut e, "GLOBAL", "$.telegram")
            .await
            .unwrap()
            .as_deref(),
        Some(r#"{"chatId":"7"}"#)
    );
    assert_eq!(scanner::universe_cap(&mut e).await.unwrap(), 40);

    // The cash plan's amount (Doc 8, 8.10): none until set, then Paper's own, read as the trading day reads it.
    use store::cash_plan;
    assert_eq!(
        cash_plan::usd_amount(&mut e, "PAPER").await.unwrap(),
        Decimal::ZERO
    );
    scanner::save_settings_part(
        &mut e,
        "trader",
        "PAPER",
        cash_plan::PATH,
        &cash_plan::to_json(Decimal::from(30_000)),
        cash_plan::CHANGED,
    )
    .await
    .unwrap();
    assert_eq!(
        cash_plan::usd_amount(&mut e, "PAPER").await.unwrap(),
        Decimal::from(30_000)
    );
    assert_eq!(
        cash_plan::usd_amount(&mut e, "LIVE").await.unwrap(),
        Decimal::ZERO
    );
    assert_eq!(
        db.admin()
            .await
            .simple_query(
                "SELECT CONCAT(Actor, ' ', Env, ' ', EntityType, ' ', JSON_VALUE(DetailsJson, '$.to.usdAmount'))
                 FROM ops.AuditLog WHERE Action = 'CASH_PLAN_CHANGED';"
            )
            .await
            .unwrap()
            .into_first_result()
            .await
            .unwrap()
            .iter()
            .map(|r| r.get::<&str, _>(0).unwrap().to_string())
            .collect::<Vec<_>>(),
        ["USER PAPER SettingsVersion 30000"]
    );
    // A part a person wrote by hand that can't be used is an error, not a guess.
    scanner::save_settings_part(
        &mut e,
        "trader",
        "LIVE",
        cash_plan::PATH,
        r#"{"usdAmount":"-5"}"#,
        cash_plan::CHANGED,
    )
    .await
    .unwrap();
    assert!(cash_plan::usd_amount(&mut e, "LIVE").await.is_err());

    // The scanner's own settings, per environment.
    assert_eq!(
        scanner::settings_part(&mut e, "VIRTUAL", "$.scanner")
            .await
            .unwrap(),
        None
    );
    scanner::save_settings_part(
        &mut e,
        "trader",
        "VIRTUAL",
        "$.scanner",
        r#"{"minPriceUsd":"7"}"#,
        "SCANNER_SETTINGS_CHANGED",
    )
    .await
    .unwrap();
    assert_eq!(
        scanner::settings_part(&mut e, "VIRTUAL", "$.scanner")
            .await
            .unwrap()
            .as_deref(),
        Some(r#"{"minPriceUsd":"7"}"#)
    );
    assert_eq!(
        scanner::settings_part(&mut e, "PAPER", "$.scanner")
            .await
            .unwrap(),
        None
    );
    assert!(
        scanner::settings_part(&mut e, "virtual", "$.scanner")
            .await
            .is_err()
    );

    // The simulator's settings (Doc 9, 9.10): the defaults, sim-2, until saved; then the saved ones, beside the
    // scanner's part of Virtual's settings, which stays as it was.
    use store::simulator;
    let none = simulator::model(&mut e).await.unwrap();
    assert_eq!(none.version(), "sim-2");
    let mut m = sim::model::Model {
        params: sim::engine::Params::top_of_book(),
        ..Default::default()
    };
    m.reg.taf_per_share = "0.000195".parse().unwrap();
    m.reg.taf_max = Some("9.79".parse().unwrap());
    m.plan = sim::costs::Plan::Fixed;
    simulator::save(&mut e, "trader", &m).await.unwrap();
    let back = simulator::model(&mut e).await.unwrap();
    assert_eq!(back, m);
    assert_eq!(back.version(), m.version());
    assert_ne!(back.version(), "sim-2");
    assert_eq!(
        scanner::settings_part(&mut e, "VIRTUAL", "$.scanner")
            .await
            .unwrap()
            .as_deref(),
        Some(r#"{"minPriceUsd":"7"}"#)
    );
    assert_eq!(
        db.admin()
            .await
            .simple_query(
                "SELECT CONCAT(Actor, ' ', Env, ' ', EntityType, ' ', JSON_VALUE(DetailsJson, '$.to.tafMax'))
                 FROM ops.AuditLog WHERE Action = 'SIM_SETTINGS_CHANGED';"
            )
            .await
            .unwrap()
            .into_first_result()
            .await
            .unwrap()
            .iter()
            .map(|r| r.get::<&str, _>(0).unwrap().to_string())
            .collect::<Vec<_>>(),
        ["USER VIRTUAL SettingsVersion 9.79"]
    );
    // Back to the defaults: sim-2 again.
    simulator::save(&mut e, "trader", &sim::model::Model::default())
        .await
        .unwrap();
    assert_eq!(simulator::model(&mut e).await.unwrap().version(), "sim-2");

    // A suggestion from yesterday, never decided, expires, and can't be approved then.
    let yesterday = today - Duration::days(1);
    scanner::write_suggestions(&mut e, "VIRTUAL", vbot, yesterday, &[sug(nvda, 1)])
        .await
        .unwrap();
    assert_eq!(scanner::expire_suggestions(&mut e).await.unwrap(), 1);
    assert_eq!(scanner::expire_suggestions(&mut e).await.unwrap(), 0);
    let old = scanner::suggestions(&mut e, "VIRTUAL", Some(yesterday))
        .await
        .unwrap()
        .2;
    assert_eq!(old[0].status, "EXPIRED");
    assert!(old[0].decided_utc.is_some());
    assert_eq!(
        scanner::approve_suggestion(
            &mut e,
            "trader",
            "VIRTUAL",
            old[0].suggestion_id,
            false,
            true,
            true
        )
        .await
        .unwrap(),
        Decided::NotPending("EXPIRED".into())
    );
    assert_eq!(
        count(
            &mut e,
            "SELECT COUNT(*) FROM trd.ScannerSuggestion WHERE Status = 'PENDING'"
        )
        .await,
        0
    );

    // Earnings from the feed: two dates, then a fetch that no longer has AAPL's.
    let (d1, d2) = (today + Duration::days(10), today + Duration::days(20));
    let feed = [
        FeedRow {
            instrument_id: aapl,
            date: d1,
        },
        FeedRow {
            instrument_id: nvda,
            date: d2,
        },
        FeedRow {
            instrument_id: nvda,
            date: d2,
        },
    ];
    let stored = earnings::store_feed(&mut e, &feed).await.unwrap();
    assert_eq!((stored.seen, stored.new), (2, 2));
    let up = earnings::upcoming(&mut e, today, None).await.unwrap();
    let got: Vec<_> = up
        .iter()
        .map(|x| {
            (
                x.instrument.symbol.as_str(),
                x.date,
                x.timing.as_str(),
                x.source.as_str(),
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            ("AAPL", d1, "UNKNOWN", "ALPHAVANTAGE"),
            ("NVDA", d2, "UNKNOWN", "ALPHAVANTAGE")
        ]
    );
    // Your date for AAPL, after the close, a day later than the feed's.
    let Entered::Done(mine) =
        earnings::enter(&mut e, "trader", aapl, d1 + Duration::days(1), "AMC")
            .await
            .unwrap()
    else {
        panic!("not entered")
    };
    assert_eq!(
        (mine.source.as_str(), mine.timing.as_str()),
        ("MANUAL", "AMC")
    );
    // NVDA's own feed date, corrected to before the open: it becomes yours.
    earnings::enter(&mut e, "trader", nvda, d2, "BMO")
        .await
        .unwrap();
    // The next fetch has only NVDA's date: AAPL's feed date is no longer in force, and yours are untouched.
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let stored = earnings::store_feed(&mut e, &feed[1..2]).await.unwrap();
    assert_eq!((stored.seen, stored.new), (1, 0));
    let up = earnings::upcoming(&mut e, today, None).await.unwrap();
    let got: Vec<_> = up
        .iter()
        .map(|x| {
            (
                x.instrument.symbol.as_str(),
                x.date,
                x.timing.as_str(),
                x.source.as_str(),
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            ("AAPL", d1 + Duration::days(1), "AMC", "MANUAL"),
            ("NVDA", d2, "BMO", "MANUAL")
        ]
    );
    let only_nvda = earnings::upcoming(&mut e, today, Some(&[nvda]))
        .await
        .unwrap();
    assert_eq!(only_nvda.len(), 1);
    assert_eq!(count(&mut e, &audit("EARNINGS_ENTERED")).await, 2);
    // Withdrawing yours.
    assert!(matches!(
        earnings::withdraw(&mut e, "trader", aapl, d1 + Duration::days(1)).await.unwrap(),
        Entered::Done(x) if x.source == "WITHDRAWN"
    ));
    assert_eq!(
        earnings::withdraw(&mut e, "trader", aapl, d1 + Duration::days(1))
            .await
            .unwrap(),
        Entered::NoSuchDate
    );
    assert_eq!(
        earnings::upcoming(&mut e, today, None).await.unwrap().len(),
        1
    );
    assert_eq!(
        earnings::enter(&mut e, "trader", uuid(1, 999), d1, "AMC")
            .await
            .unwrap(),
        Entered::NoSuchStock
    );
    let bad = earnings::enter(&mut e, "trader", aapl, d1, "LUNCH")
        .await
        .unwrap_err();
    assert_eq!(bad.code(), Some(547), "{bad}");
    // A failed fetch is recorded, without the key.
    earnings::fetch_failed(&mut e, "HTTP 503").await.unwrap();
    let f = earnings::fetches(&mut e, 5).await.unwrap();
    assert_eq!(
        f.iter().map(|x| x.1).collect::<Vec<_>>(),
        [false, true, true]
    );
    let symbols = earnings::known_symbols(&mut e).await.unwrap();
    assert!(symbols.iter().any(|(s, i)| s == "NVDA" && *i == nvda));
    assert!(!symbols.iter().any(|(s, _)| s == "OLD" || s == "USD.CAD"));

    // Corporate actions by hand.
    let split = NewAction {
        username: "trader",
        instrument_id: aapl,
        kind: "SPLIT",
        ex_date: today + Duration::days(5),
        pay_date: None,
        split_ratio: Some(Decimal::new(4, 0)),
        cash_per_share: None,
        currency: None,
    };
    let Recorded::Done(a) = earnings::record_action(&mut e, &split).await.unwrap() else {
        panic!("not recorded")
    };
    assert_eq!(
        (a.kind.as_str(), a.split_ratio, a.source.as_str()),
        ("SPLIT", Some(Decimal::new(4, 0)), "MANUAL")
    );
    assert_eq!(
        earnings::record_action(&mut e, &split).await.unwrap(),
        Recorded::Already
    );
    let dividend = NewAction {
        kind: "DIVIDEND",
        ex_date: today + Duration::days(3),
        pay_date: Some(today + Duration::days(9)),
        split_ratio: None,
        cash_per_share: Some(Decimal::new(26, 2)),
        currency: Some("USD"),
        ..split.clone()
    };
    assert!(matches!(
        earnings::record_action(&mut e, &dividend).await.unwrap(),
        Recorded::Done(_)
    ));
    let wrong = NewAction {
        ex_date: today + Duration::days(6),
        cash_per_share: Some(Decimal::ONE),
        ..split.clone()
    };
    let err = earnings::record_action(&mut e, &wrong).await.unwrap_err();
    assert_eq!(
        err.code(),
        Some(547),
        "a split with cash breaks the check: {err}"
    );
    let listed = earnings::actions(&mut e, Some(today)).await.unwrap();
    assert_eq!(
        listed.iter().map(|a| a.kind.as_str()).collect::<Vec<_>>(),
        ["DIVIDEND", "SPLIT"]
    );
    assert_eq!(count(&mut e, &audit("CORPORATE_ACTION_RECORDED")).await, 2);
    assert_eq!(
        earnings::record_action(
            &mut e,
            &NewAction {
                instrument_id: uuid(1, 999),
                ..split.clone()
            }
        )
        .await
        .unwrap(),
        Recorded::NoSuchStock
    );

    // The audit chain still verifies after all of it.
    let (bad_seq, _) = tables::verify_audit_chain(&mut e).await.unwrap();
    assert_eq!(bad_seq, None);
    db.drop_db().await;
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn ai_calls_as_the_service_with_this_months_spend_and_the_cap() {
    use chrono::{TimeZone, Utc};
    use rust_decimal::Decimal;
    use store::ai::{self, CallRow, SnapshotRow};

    let db = TestDb::create("aicall").await;
    migrate::run(&mut db.admin().await, copy_of_db_folder().path())
        .await
        .unwrap();
    db.admin()
        .await
        .simple_query(
            "INSERT trd.Account (AccountId, Env, Name, BrokerAccountCode, StartingCapital) VALUES
              ('00000000-0000-0000-0002-000000000001', 'VIRTUAL', N'Virtual', NULL, 25000);
             INSERT trd.Bot (BotId, AccountId, Env, Name, Status) VALUES
              ('00000000-0000-0000-0003-000000000001', '00000000-0000-0000-0002-000000000001', 'VIRTUAL', N'Momentum', 'RUNNING');",
        )
        .await
        .unwrap()
        .into_results()
        .await
        .unwrap();
    let mut e = db.engine_client().await;
    let bot = 0x0000_0000_0000_0000_0003_0000_0000_0001u128;
    let at = |d: u32, h: u32, ms: i64| {
        Utc.with_ymd_and_hms(2026, 12, d, h, 0, 0).unwrap() + chrono::Duration::milliseconds(ms)
    };
    let ok = CallRow {
        call_id: 1,
        bot_id: bot,
        env: "VIRTUAL".into(),
        purpose: "MORNING".into(),
        trigger_note: Some("the morning evaluation: 12 approved, 1 held — “quoted”".into()),
        snapshot: Some(SnapshotRow {
            at: at(1, 14, 0),
            regime: "TREND_UP".into(),
            features_json: "{\"SPY\":{\"last\":\"689.50\"}}".into(),
            classifier: "regime-v1".into(),
        }),
        model_requested: "claude-opus-5-5".into(),
        model_returned: Some("claude-opus-5-5".into()),
        effort: "medium".into(),
        request_hash: [7u8; 32],
        input_tokens: Some(2000),
        output_tokens: Some(1500),
        cache_read_tokens: Some(0),
        cache_write_tokens: Some(6000),
        cost_usd: "0.086123".parse().unwrap(),
        http_status: Some(200),
        stop_reason: Some("end_turn".into()),
        provider_request_id: Some("req_011CTestRequestId0001".into()),
        outcome: "OK".into(),
        request_json: Some("{\"model\":\"claude-opus-5-5\"}".into()),
        response_json: Some("{\"id\":\"msg_01\"}".into()),
        started_utc: at(1, 14, 5),
        finished_utc: Some(at(1, 14, 41_250)),
    };
    // A skipped call: no tokens, no status, no JSON, nothing spent. The market has the same label as an hour before.
    let skipped = CallRow {
        call_id: 2,
        purpose: "HOURLY".into(),
        trigger_note: None,
        snapshot: Some(SnapshotRow {
            at: at(1, 15, 0),
            regime: "TREND_UP".into(),
            features_json: "{\"SPY\":{\"last\":\"690.10\"}}".into(),
            classifier: "regime-v1".into(),
        }),
        model_returned: None,
        input_tokens: None,
        output_tokens: None,
        cache_read_tokens: None,
        cache_write_tokens: None,
        cost_usd: Decimal::ZERO,
        http_status: None,
        stop_reason: None,
        provider_request_id: None,
        outcome: "SKIPPED_BUDGET".into(),
        request_json: None,
        response_json: None,
        started_utc: at(1, 15, 0),
        finished_utc: None,
        ..ok.clone()
    };
    // Last month, in New York: 1 December 03:00 UTC is still 30 November there. The review is told no market.
    let november = CallRow {
        call_id: 3,
        purpose: "DAILY_REVIEW".into(),
        snapshot: None,
        cost_usd: "1.5".parse().unwrap(),
        started_utc: Utc.with_ymd_and_hms(2026, 12, 1, 3, 0, 0).unwrap(),
        finished_utc: Some(Utc.with_ymd_and_hms(2026, 12, 1, 3, 0, 20).unwrap()),
        ..ok.clone()
    };
    // The next month's first moment, in New York, with a trigger note longer than its column.
    let january = CallRow {
        call_id: 5,
        trigger_note: Some("x".repeat(300)),
        snapshot: Some(SnapshotRow {
            at: Utc.with_ymd_and_hms(2027, 1, 1, 5, 0, 0).unwrap(),
            regime: "HIGH_VOL".into(),
            features_json: "{}".into(),
            classifier: "regime-v1".into(),
        }),
        cost_usd: "2".parse().unwrap(),
        started_utc: Utc.with_ymd_and_hms(2027, 1, 1, 5, 0, 0).unwrap(),
        finished_utc: Some(Utc.with_ymd_and_hms(2027, 1, 1, 5, 0, 30).unwrap()),
        ..ok.clone()
    };
    for r in [&ok, &skipped, &november, &january] {
        ai::save_call(&mut e, r).await.unwrap();
    }
    // The same id again, after a lost answer, adds nothing.
    ai::save_call(&mut e, &ok).await.unwrap();
    // The market each was told, under the call's own id: a change only where the label isn't the one before it.
    let looks: Vec<String> = db
        .admin()
        .await
        .simple_query(
            "SELECT CONCAT(c.Purpose, ' ', s.Regime, ' ', s.IsMaterialChange, ' ', s.ClassifierVersion, ' ',
                 IIF(s.FeaturesHash = HASHBYTES('SHA2_256', CAST(s.FeaturesJson AS VARCHAR(MAX))), 'hashed', 'WRONG'))
             FROM ai.RegimeSnapshot s LEFT JOIN ai.[Call] c ON c.SnapshotId = s.SnapshotId AND c.AiCallId = s.SnapshotId
             ORDER BY s.Seq;",
        )
        .await
        .unwrap()
        .into_first_result()
        .await
        .unwrap()
        .iter()
        .map(|r| r.get::<&str, _>(0).unwrap().to_string())
        .collect();
    assert_eq!(
        looks,
        [
            "MORNING TREND_UP 1 regime-v1 hashed",
            "HOURLY TREND_UP 0 regime-v1 hashed",
            "MORNING HIGH_VOL 1 regime-v1 hashed"
        ]
    );

    let (from, to) = ::ai::budget::month_bounds(at(15, 12, 0));
    assert_eq!(from, Utc.with_ymd_and_hms(2026, 12, 1, 5, 0, 0).unwrap());
    let back = ai::calls_between(&mut e, from, to).await.unwrap();
    assert_eq!(back, vec![ok.clone(), skipped.clone()]);
    assert_eq!(
        ai::spent_between(&mut e, from, to).await.unwrap(),
        "0.086123".parse::<Decimal>().unwrap()
    );
    assert_eq!(to, january.started_utc);
    let next = ai::calls_between(&mut e, to, to + chrono::Duration::days(1))
        .await
        .unwrap();
    assert_eq!(next.len(), 1);
    assert_eq!(
        next[0].trigger_note.as_deref(),
        Some("x".repeat(200).as_str()),
        "cut to the column's 200 characters"
    );
    let (nf, nt) = ::ai::budget::month_bounds(november.started_utc);
    assert_eq!(nt, from);
    assert_eq!(
        ai::spent_between(&mut e, nf, nt).await.unwrap(),
        "1.5".parse::<Decimal>().unwrap()
    );
    assert_eq!(
        ai::calls_between(&mut e, nf, nt).await.unwrap(),
        vec![november.clone()]
    );

    // The service may not change or delete a call (append-only).
    for sql in [
        "UPDATE ai.[Call] SET CostUsd = 0;",
        "DELETE FROM ai.[Call];",
        "UPDATE ai.RegimeSnapshot SET Regime = 'RANGE';",
        "DELETE FROM ai.RegimeSnapshot;",
    ] {
        let err = e.simple_query(sql).await.err();
        let err = match err {
            Some(err) => err,
            None => panic!("{sql} went through"),
        };
        assert!(err.code().is_some(), "{sql}: {err}");
    }

    // A row the table refuses: an outcome it doesn't know.
    let mut bad = ok.clone();
    bad.call_id = 4;
    bad.outcome = "ERROR".into();
    assert!(ai::save_call(&mut e, &bad).await.is_err());
    // Its snapshot went with it.
    let left = e
        .query(
            "SELECT COUNT(*) FROM ai.RegimeSnapshot WHERE SnapshotId = @P1;",
            &[&tiberius::Uuid::from_u128(4)],
        )
        .await
        .unwrap()
        .into_row()
        .await
        .unwrap()
        .unwrap();
    assert_eq!(left.get::<i32, _>(0), Some(0));

    // No policy yet: the default applies. Then the newest policy in force.
    assert_eq!(ai::budget_policy(&mut e, at(1, 14, 0)).await.unwrap(), None);
    db.admin()
        .await
        .simple_query(
            "INSERT ai.BudgetPolicy (MonthlyCapUsd, AlertPct1, AlertPct2, EffectiveFromUtc, CreatedBy) VALUES
              (30, 50, 80, '2026-11-01T00:00:00', N'seed'),
              (45.50, 60, 90, '2026-12-01T12:00:00', N'ravni'),
              (100, 50, 80, '2027-01-01T00:00:00', N'later');",
        )
        .await
        .unwrap()
        .into_results()
        .await
        .unwrap();
    assert_eq!(
        ai::budget_policy(&mut e, at(1, 11, 0)).await.unwrap(),
        Some((Decimal::from(30), 50, 80))
    );
    assert_eq!(
        ai::budget_policy(&mut e, at(2, 0, 0)).await.unwrap(),
        Some(("45.50".parse().unwrap(), 60, 90))
    );
    drop(e);
    db.drop_db().await;
}

/// The rows a promotion's evidence is read from: a Virtual bot with three trades, one before the count starts, two
/// snapshot days, a start of the service, a halt, a loss trigger, an open difference, an open Critical alert, a
/// position no execution explains, test runs, and two entries of which one got its stop in time.
const PROMOTION_SEED: &str = "
SET NOCOUNT ON;
DECLARE @av UNIQUEIDENTIFIER = '00000000-0000-0000-0002-000000000001', @ap UNIQUEIDENTIFIER = '00000000-0000-0000-0002-000000000002',
        @bv UNIQUEIDENTIFIER = '00000000-0000-0000-0003-000000000001', @i1 UNIQUEIDENTIFIER = '00000000-0000-0000-0001-000000000001',
        @i2 UNIQUEIDENTIFIER = '00000000-0000-0000-0001-000000000002', @i3 UNIQUEIDENTIFIER = '00000000-0000-0000-0001-000000000003',
        @s UNIQUEIDENTIFIER = '00000000-0000-0000-0004-000000000001', @l UNIQUEIDENTIFIER = '00000000-0000-0000-0005-000000000001';
INSERT ref.Instrument (InstrumentId, Symbol, PrimaryExchange, Currency, IbkrConId, Name, MinTick) VALUES
 (@i1, 'AAPL', 'NASDAQ', 'USD', 265598, N'Apple Inc', 0.01), (@i2, 'MSFT', 'NASDAQ', 'USD', 272093, N'Microsoft Corp', 0.01),
 (@i3, 'NVDA', 'NASDAQ', 'USD', 4815747, N'NVIDIA Corp', 0.01);
INSERT ref.Strategy (StrategyId, Code, Version, Horizon, Description, EnvelopeJson, DefaultParamsJson, CodeHash, CreatedUtc) VALUES
 (@s, 'ORB', 1, 'INTRADAY', N'Opening range breakout', N'{}', N'{\"or_minutes\":15}', HASHBYTES('SHA2_256', 'orb-v1'), '2026-11-10T00:00:00');
INSERT trd.Account (AccountId, Env, Name, BrokerAccountCode, StartingCapital, CreatedUtc) VALUES
 (@av, 'VIRTUAL', N'Virtual', NULL, 10000, '2026-11-01T00:00:00'), (@ap, 'PAPER', N'Paper', 'DU1234567', NULL, '2026-11-01T00:00:00');
INSERT trd.Bot (BotId, AccountId, Env, Name, CreatedUtc) VALUES (@bv, @av, 'VIRTUAL', N'Virtual bot', '2026-11-01T00:00:00');
INSERT trd.StrategyAssignment (BotId, Env, InstrumentId, StrategyId, ParamsJson, Source) VALUES
 (@bv, 'VIRTUAL', @i1, @s, N'{\"or_minutes\":5}', 'USER'), (@bv, 'VIRTUAL', @i2, @s, N'{\"or_minutes\":15}', 'DEFAULT');
INSERT trd.StrategyAssignment (BotId, Env, InstrumentId, StrategyId, ParamsJson, Source) VALUES (@bv, 'VIRTUAL', @i1, @s, N'{\"or_minutes\":10}', 'USER');
INSERT trd.StrategyAssignment (BotId, Env, InstrumentId, StrategyId, ParamsJson, Source) VALUES (@bv, 'VIRTUAL', @i3, NULL, NULL, 'USER');
-- MSFT's newest assignment is the AI's. Its decision row isn't needed here, so the link's rule is off for this one row.
ALTER TABLE trd.StrategyAssignment NOCHECK CONSTRAINT CK_Assignment_AiLink;
INSERT trd.StrategyAssignment (BotId, Env, InstrumentId, StrategyId, ParamsJson, Source) VALUES (@bv, 'VIRTUAL', @i2, @s, N'{\"or_minutes\":20}', 'AI');
ALTER TABLE trd.StrategyAssignment CHECK CONSTRAINT CK_Assignment_AiLink;
INSERT trd.UniverseEntry (BotId, Env, InstrumentId, Scope, TradingDate, CanMonitor, CanTrade, RevokedUtc) VALUES
 (@bv, 'VIRTUAL', @i1, 'STANDING', NULL, 1, 1, NULL), (@bv, 'VIRTUAL', @i2, 'STANDING', NULL, 1, 0, NULL),
 (@bv, 'VIRTUAL', @i3, 'STANDING', NULL, 1, 1, '2026-11-15T00:00:00'), (@bv, 'VIRTUAL', @i3, 'DAY', '2026-11-12', 1, 1, NULL),
 (@bv, 'VIRTUAL', @i3, 'DAY', '2099-01-05', 1, 1, NULL);
INSERT trd.Trade (AccountId, Env, BotId, InstrumentId, EntryStrategyId, Currency, OpenedUtc, ClosedUtc, MaxQty, AvgEntryPrice, AvgExitPrice,
                  GrossPnlNative, NetPnlNative, TradingPnlCad, FxRateAtClose, HeldOvernight, EntryReason, ExitReason) VALUES
 (@av, 'VIRTUAL', @bv, @i1, @s, 'USD', '2026-11-05T15:00:00', '2026-11-05T16:00:00', 10, 100, 101, 10, 9, 12.60, 1.40, 0, N'before the count', 'TARGET'),
 (@av, 'VIRTUAL', @bv, @i1, @s, 'USD', '2026-11-12T15:00:00', '2026-11-12T16:00:00', 10, 100, 102, 20, 18, 25.20, 1.40, 0, N'counted', 'TARGET'),
 (@av, 'VIRTUAL', @bv, @i2, @s, 'USD', '2026-11-12T15:30:00', '2026-11-13T15:00:00', 5, 200, 198, -10, -11, -15.40, 1.40, 1, N'counted', 'STOP'),
 (@av, 'VIRTUAL', @bv, @i2, @s, 'USD', '2026-11-13T15:30:00', NULL, 5, 200, NULL, NULL, NULL, NULL, NULL, 0, N'still open', NULL);
INSERT trd.DailyAccountSnapshot (AccountId, Env, AsOfDate, CashCad, CashUsd, MarketValueUsd, UsdCadRate, RateSource, EquityCad,
    RealizedTradingPnlCad, UnrealizedPnlCad, FxPnlCad, FeesCad, HighWaterMarkCad, DrawdownPct, OpenPositions, TradesClosed, CalcVersion) VALUES
 (@av, 'VIRTUAL', '2026-11-05', 10000, 0, 0, 1.4, 'BOC', 10000, 0, 0, 0, 0, 10000, 0, 0, 1, 'v1'),
 (@av, 'VIRTUAL', '2026-11-12', 10000, 0, 0, 1.4, 'BOC', 10000, 0, 0, 0, 0, 10000, 0, 0, 1, 'v1'),
 (@av, 'VIRTUAL', '2026-11-13', 10000, 0, 0, 1.4, 'BOC', 10000, 0, 0, 0, 0, 10000, 0, 0, 1, 'v1');
INSERT ops.SystemEvent (EventType, OccurredUtc) VALUES ('SERVICE_STARTING', '2026-11-04T12:00:00'), ('SERVICE_STARTING', '2026-11-13T16:00:00'),
 ('SERVICE_STOPPED', '2026-11-13T15:59:00'), ('RESTORE_DRILL_OK', '2026-11-08T07:00:00'), ('RESTORE_DRILL_OK', '2026-11-15T07:00:00'),
 ('RESTORE_DRILL_FAIL', '2026-11-16T07:00:00');
INSERT ops.TradingHalt (Scope, Action, Actor, Reason, CreatedUtc) VALUES ('ALL', 'HALT', 'USER', N'test', '2026-11-12T18:00:00'),
 ('ALL', 'RESUME', 'USER', N'test', '2026-11-12T18:05:00'), ('PAPER', 'HALT', 'USER', N'another environment', '2026-11-12T19:00:00');
EXEC ops.usp_AppendAudit @Actor = 'SYSTEM', @Action = 'TRIGGER_RAISED', @Env = 'VIRTUAL', @DetailsJson = N'{\"trigger\":\"DAILY_LOSS\"}';
EXEC ops.usp_AppendAudit @Actor = 'SYSTEM', @Action = 'TRIGGER_RAISED', @Env = 'VIRTUAL', @DetailsJson = N'{\"trigger\":\"HALT\"}';
EXEC ops.usp_AppendAudit @Actor = 'SYSTEM', @Action = 'TRIGGER_RAISED', @Env = 'PAPER', @DetailsJson = N'{\"trigger\":\"DRAWDOWN\"}';
DECLARE @run UNIQUEIDENTIFIER = NEWID(), @runp UNIQUEIDENTIFIER = NEWID();
INSERT trd.ReconciliationRun (RunId, AccountId, Env, TriggerType, StartedUtc) VALUES (@run, @av, 'VIRTUAL', 'PERIODIC', SYSUTCDATETIME()),
 (@runp, @ap, 'PAPER', 'PERIODIC', SYSUTCDATETIME());
INSERT trd.ReconciliationDiff (DiffId, RunId, Kind, Expected, Actual, ResolvedUtc) VALUES
 ('00000000-0000-0000-0009-000000000001', @run, 'POSITION', N'1', N'2', NULL), (NEWID(), @run, 'CASH', N'1', N'2', SYSUTCDATETIME()),
 (NEWID(), @runp, 'CASH', N'1', N'2', NULL);
INSERT ops.AlertLog (AlertId, Severity, Category, Message, AcknowledgedUtc) VALUES
 ('00000000-0000-0000-000A-000000000001', 'CRITICAL', 'TEST', N'open', NULL), (NEWID(), 'CRITICAL', 'TEST', N'seen', SYSUTCDATETIME()),
 (NEWID(), 'WARN', 'TEST', N'only a warning', NULL);
INSERT trd.Position (AccountId, Env, InstrumentId, OwnerBotId, Qty, AvgCost, AcbCad, Currency, OpenedUtc, LastExecutionUtc, UpdatedUtc) VALUES
 (@av, 'VIRTUAL', @i3, @bv, 10, 50, 700, 'USD', SYSUTCDATETIME(), SYSUTCDATETIME(), SYSUTCDATETIME());
INSERT ops.TestRun (Kind, TestNo, Env, Passed, RunUtc, NotesJson, RecordedBy) VALUES
 ('PAPER_PLAN', 3, 'PAPER', 0, '2026-11-12T15:00:00', N'{}', N'ravni'), ('PAPER_PLAN', 3, 'PAPER', 1, '2026-11-13T15:00:00', N'{\"flattenMs\":2400}', N'SYSTEM'),
 ('KILL_DRILL', 1, 'PAPER', 1, '2026-11-13T15:00:00', N'{}', N'SYSTEM'), ('PC_CHECK', 16, 'LIVE', 1, '2026-11-13T15:00:00', N'{}', N'ravni');
INSERT trd.RiskLimitSet (RiskLimitSetId, AccountId, Env, RiskPerTradePct, MaxPositionPct, MaxStrategySharePct, MaxOpenPositions,
    MaxTradesPerDay, MaxOrdersPerMinute, MaxDailyLossPct, MaxDrawdownPct, MaxOvernightExposurePct, MaxOrderValueCad, MaxHoldingDays,
    MinPrice, MaxSpreadBps, MaxParticipationPct, AllowWeekendHolds, HoldThroughEarnings, EntryCutoffMinutes, EffectiveFromUtc, CreatedBy)
 VALUES (@l, @av, 'VIRTUAL', 1, 20, 50, 5, 20, 10, 2, 10, 50, 5000, 5, 5, 30, 5, 0, 0, 15, SYSUTCDATETIME(), N'test');
DECLARE @n INT = 1;
WHILE @n <= 2
BEGIN
    DECLARE @rd UNIQUEIDENTIFIER = NEWID(), @e UNIQUEIDENTIFIER = NEWID(), @st UNIQUEIDENTIFIER = NEWID(),
            @inst UNIQUEIDENTIFIER = CASE @n WHEN 1 THEN @i1 ELSE @i2 END;
    INSERT trd.RiskDecision (RiskDecisionId, AccountId, Env, BotId, InstrumentId, IsEntry, Outcome, RequestedQty, ApprovedQty, ChecksJson, RiskLimitSetId, EngineVersion)
        VALUES (@rd, @av, 'VIRTUAL', @bv, @inst, 1, 'APPROVE', 10, 10, N'[]', @l, 'risk-1.0.0');
    INSERT trd.OrderIntent (IntentId, AccountId, Env, BotId, InstrumentId, Purpose, Side, Qty, OrderType, LimitPrice, TimeInForce, StrategyId, RiskDecisionId, CreatedUtc)
        VALUES (@e, @av, 'VIRTUAL', @bv, @inst, 'ENTRY', 'BUY', 10, 'LMT', 100, 'DAY', @s, @rd, '2026-11-12T15:00:00');
    INSERT trd.OrderIntent (IntentId, AccountId, Env, BotId, InstrumentId, ParentIntentId, Purpose, Side, Qty, OrderType, StopPrice, TimeInForce, StrategyId, RiskDecisionId, CreatedUtc)
        VALUES (@st, @av, 'VIRTUAL', @bv, @inst, @e, 'STOP', 'SELL', 10, 'STP', 95, 'GTC', @s, @rd, '2026-11-12T15:00:00');
    INSERT trd.OrderEvent (IntentId, Env, EventType, Source, EventUtc) VALUES
        (@e, 'VIRTUAL', 'PARTIALLY_FILLED', 'SIMULATED', '2026-11-12T15:00:05'), (@e, 'VIRTUAL', 'FILLED', 'SIMULATED', '2026-11-12T15:00:30'),
        (@st, 'VIRTUAL', 'ACKNOWLEDGED', 'SIMULATED', CASE @n WHEN 1 THEN '2026-11-12T15:00:15' ELSE '2026-11-12T15:00:16' END);
    SET @n += 1;
END;";

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn a_promotions_evidence_and_its_record_as_the_service() {
    use store::promotion;
    let db = TestDb::create("promotion").await;
    let mut admin = db.admin().await;
    store::migrate::run(&mut admin, &repo_db()).await.unwrap();
    admin
        .simple_query(PROMOTION_SEED)
        .await
        .unwrap()
        .into_results()
        .await
        .unwrap();
    let mut c = db.engine_client().await;
    let (av, ap, bv) = (
        0x0002_0000_0000_0001_u128,
        0x0002_0000_0000_0002_u128,
        0x0003_0000_0000_0001_u128,
    );

    let bots = promotion::bots(&mut c, "VIRTUAL").await.unwrap();
    assert_eq!(bots.len(), 1);
    assert_eq!(
        (bots[0].bot_id, bots[0].name.as_str(), bots[0].account_id),
        (bv, "Virtual bot", av)
    );
    assert_eq!(bots[0].promoted_from, None);
    assert!(promotion::bots(&mut c, "PAPER").await.unwrap().is_empty());
    let paper = promotion::accounts(&mut c, "PAPER").await.unwrap();
    assert_eq!(paper.len(), 1);
    assert_eq!(
        (paper[0].account_id, paper[0].status.as_str()),
        (ap, "ACTIVE")
    );

    let f = promotion::facts(&mut c, "VIRTUAL", bv, av).await.unwrap();
    // The newest of the bot's creation (1 Nov) and its strategy's version (10 Nov); no reset, no fills.
    assert_eq!(f.counted_from.to_rfc3339(), "2026-11-10T00:00:00+00:00");
    assert_eq!(
        f.open_recon_diffs, 1,
        "the Paper one and the resolved one don't count"
    );
    assert_eq!(
        f.ledger_mismatches, 1,
        "ten NVDA shares no execution explains"
    );
    assert!(f.sql_edition.contains("Edition"), "{}", f.sql_edition);
    assert_eq!(
        f.drill_ok_utc.map(|t| t.to_rfc3339()).as_deref(),
        Some("2026-11-15T07:00:00+00:00")
    );
    // The trade of 5 Nov is before the count, and the open one isn't a round trip yet.
    assert_eq!(f.trips.len(), 2);
    assert_eq!(f.trips[0].net_cad, Some("25.2000".parse().unwrap()));
    assert_eq!(f.trips[0].exit_reason, "TARGET");
    assert!(!f.trips[0].held_overnight);
    assert_eq!(f.trips[1].net_cad, Some("-15.4000".parse().unwrap()));
    assert_eq!(f.trips[1].exit_reason, "STOP");
    assert!(f.trips[1].held_overnight);
    assert_eq!(
        f.snapshot_days
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        ["2026-11-12", "2026-11-13"]
    );
    assert_eq!(f.service_starts.len(), 1);
    assert_eq!(
        f.service_starts[0].to_rfc3339(),
        "2026-11-13T16:00:00+00:00"
    );
    assert_eq!(
        f.halts
            .iter()
            .map(|h| (h.scope.as_str(), h.halt))
            .collect::<Vec<_>>(),
        [("ALL", true), ("ALL", false)],
        "Paper's halt isn't Virtual's"
    );
    assert_eq!(f.loss_halts.len(), 1, "one daily-loss trigger in Virtual");
    assert_eq!(f.test_runs.len(), 4);
    assert_eq!(
        (
            f.test_runs[1].kind.as_str(),
            f.test_runs[1].test_no,
            f.test_runs[1].passed,
            f.test_runs[1].flatten_ms
        ),
        ("PAPER_PLAN", 3, true, Some(2400))
    );
    assert_eq!(f.test_runs[0].flatten_ms, None);
    // Both entries filled at 15:00:05; one stop was acknowledged at 15:00:15, the other a second too late.
    assert_eq!((f.entries, f.entries_stopped_in_10s), (2, 1));

    // Writing needs the transaction, and the trigger refuses while the Virtual difference is open.
    let n = promotion::NewPromotion {
        from_bot: bv,
        from_env: "VIRTUAL",
        to_env: "PAPER",
        to_account: ap,
        bot_name: "Paper bot",
        gate_json: "{\"step\":\"VIRTUAL_TO_PAPER\"}",
        decided_by: "ravni",
        note: Some("first promotion"),
    };
    let e = promotion::write(&mut c, &n).await.unwrap_err();
    assert_eq!(e.code(), Some(51249), "{e}");
    promotion::begin(&mut c).await.unwrap();
    let e = promotion::write(&mut c, &n).await.unwrap_err();
    assert_eq!(
        e.code(),
        Some(547),
        "the count the row carries is refused first: {e}"
    );
    promotion::rollback(&mut c).await.unwrap();
    promotion::rollback(&mut c).await.unwrap();
    assert_eq!(count(&mut c, "SELECT COUNT(*) FROM trd.Bot;").await, 1);
    assert_eq!(
        count(&mut c, "SELECT COUNT(*) FROM trd.Promotion;").await,
        0
    );

    admin
        .simple_query("UPDATE trd.ReconciliationDiff SET ResolvedUtc = SYSUTCDATETIME() WHERE DiffId = '00000000-0000-0000-0009-000000000001';")
        .await
        .unwrap()
        .into_results()
        .await
        .unwrap();

    // A wrong target, then the real one.
    promotion::begin(&mut c).await.unwrap();
    let wrong = promotion::NewPromotion {
        to_account: av,
        ..n.clone()
    };
    let e = promotion::write(&mut c, &wrong).await.unwrap_err();
    assert_eq!(e.code(), Some(promotion::NO_TARGET_ACCOUNT), "{e}");
    promotion::rollback(&mut c).await.unwrap();
    // A suspended account is no target either.
    for (status, refused) in [("SUSPENDED", true), ("ACTIVE", false)] {
        admin
            .simple_query(format!(
                "UPDATE trd.Account SET Status = '{status}' WHERE Env = 'PAPER';"
            ))
            .await
            .unwrap()
            .into_results()
            .await
            .unwrap();
        if refused {
            promotion::begin(&mut c).await.unwrap();
            let e = promotion::write(&mut c, &n).await.unwrap_err();
            assert_eq!(e.code(), Some(promotion::NO_TARGET_ACCOUNT), "{e}");
            promotion::rollback(&mut c).await.unwrap();
            assert!(
                promotion::accounts(&mut c, "PAPER")
                    .await
                    .unwrap()
                    .iter()
                    .all(|a| a.status == "SUSPENDED")
            );
        }
    }

    promotion::begin(&mut c).await.unwrap();
    let w = promotion::write(&mut c, &n).await.unwrap();
    promotion::commit(&mut c).await.unwrap();
    assert_eq!((w.assignments, w.universe_entries), (3, 3));
    let bots = promotion::bots(&mut c, "PAPER").await.unwrap();
    assert_eq!(bots.len(), 1);
    assert_eq!(
        (
            bots[0].bot_id,
            bots[0].name.as_str(),
            bots[0].status.as_str(),
            bots[0].account_id,
            bots[0].promoted_from
        ),
        (w.bot_id, "Paper bot", "CREATED", ap, Some(bv))
    );
    // The assignments in force, with AAPL's latest parameters and the AI's choice for MSFT copied as yours; the
    // revoked entry and the past day stay behind.
    assert_eq!(
        count(&mut c, "SELECT COUNT(*) FROM trd.vCurrentAssignment AS a JOIN trd.Bot AS b ON b.BotId = a.BotId
                       WHERE b.Env = 'PAPER' AND a.Env = 'PAPER'
                         AND ((a.InstrumentId = '00000000-0000-0000-0001-000000000001' AND a.ParamsJson = N'{\"or_minutes\":10}' AND a.Source = 'USER')
                           OR (a.InstrumentId = '00000000-0000-0000-0001-000000000002' AND a.ParamsJson = N'{\"or_minutes\":20}' AND a.Source = 'USER' AND a.AiDecisionId IS NULL)
                           OR (a.InstrumentId = '00000000-0000-0000-0001-000000000003' AND a.StrategyId IS NULL));").await,
        3
    );
    assert_eq!(
        count(&mut c, "SELECT COUNT(*) FROM trd.UniverseEntry AS u JOIN trd.Bot AS b ON b.BotId = u.BotId
                       WHERE b.Env = 'PAPER' AND u.RevokedUtc IS NULL
                         AND ((u.Scope = 'STANDING' AND u.InstrumentId IN ('00000000-0000-0000-0001-000000000001', '00000000-0000-0000-0001-000000000002'))
                           OR (u.Scope = 'DAY' AND u.TradingDate = '2099-01-05'));").await,
        3
    );
    assert_eq!(
        count(&mut c, "SELECT COUNT(*) FROM trd.UniverseEntry AS u JOIN trd.Bot AS b ON b.BotId = u.BotId
                       WHERE b.Env = 'PAPER' AND u.InstrumentId = '00000000-0000-0000-0001-000000000002' AND u.CanTrade = 0;").await,
        1,
        "watch-only stays watch-only"
    );
    // Flat, with no limits and no money of its own.
    assert_eq!(
        count(
            &mut c,
            "SELECT COUNT(*) FROM trd.Position WHERE Env = 'PAPER';"
        )
        .await,
        0
    );
    assert_eq!(
        count(
            &mut c,
            "SELECT COUNT(*) FROM trd.RiskLimitSet WHERE Env = 'PAPER';"
        )
        .await,
        0
    );
    assert_eq!(
        count(
            &mut c,
            "SELECT COUNT(*) FROM trd.CashLedger WHERE Env = 'PAPER';"
        )
        .await,
        0
    );
    assert_eq!(
        count(&mut c, "SELECT COUNT(*) FROM trd.Promotion WHERE FromEnv = 'VIRTUAL' AND ToEnv = 'PAPER' AND OpenReconDiffs = 0
                       AND DecidedBy = N'ravni' AND Note = N'first promotion' AND JSON_VALUE(GateResultsJson, '$.step') = 'VIRTUAL_TO_PAPER';").await,
        1
    );
    assert_eq!(
        count(&mut admin, "SELECT COUNT(*) FROM ops.AuditLog WHERE Action = 'BOT_PROMOTED' AND Env = 'PAPER' AND Actor = 'USER'
                           AND JSON_VALUE(DetailsJson, '$.username') = 'ravni' AND JSON_VALUE(DetailsJson, '$.assignments') = '3';").await,
        1
    );
    let (bad, _) = store::tables::verify_audit_chain(&mut c).await.unwrap();
    assert_eq!(bad, None);

    // Once is enough.
    promotion::begin(&mut c).await.unwrap();
    let e = promotion::write(&mut c, &n).await.unwrap_err();
    assert_eq!(e.code(), Some(promotion::ALREADY_PROMOTED), "{e}");
    promotion::rollback(&mut c).await.unwrap();
    assert_eq!(count(&mut c, "SELECT COUNT(*) FROM trd.Bot;").await, 2);
    drop(c);
    drop(admin);
    db.drop_db().await;
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn reconciliation_runs_and_their_differences_as_the_service() {
    use chrono::{TimeZone, Utc};
    use store::recon::{self, DiffRow, RunRow};
    let db = TestDb::create("recon").await;
    let mut admin = db.admin().await;
    store::migrate::run(&mut admin, &repo_db()).await.unwrap();
    admin
        .simple_query(PROMOTION_SEED)
        .await
        .unwrap()
        .into_results()
        .await
        .unwrap();
    let mut c = db.engine_client().await;
    let (av, ap, bv) = (
        0x0002_0000_0000_0001_u128,
        0x0002_0000_0000_0002_u128,
        0x0003_0000_0000_0001_u128,
    );
    let at = |s: u32| Utc.with_ymd_and_hms(2026, 12, 2, 15, 0, s).unwrap();
    let before = recon::open_diffs(&mut c, ap, "PAPER").await.unwrap();
    assert_eq!(before.len(), 1, "the seed's open Paper difference");

    // A clean run: a row, and nothing open because of it.
    let ok = RunRow {
        run_id: 0xA1,
        account_id: ap,
        env: "PAPER".into(),
        trigger: "STARTUP".into(),
        started_utc: at(0),
        finished_utc: at(1),
        result: "OK".into(),
        diffs: vec![],
    };
    recon::save_run(&mut c, &ok).await.unwrap();
    assert_eq!(
        recon::open_diffs(&mut c, ap, "PAPER").await.unwrap(),
        before
    );

    let long = "x".repeat(450);
    let bad = RunRow {
        run_id: 0xA2,
        trigger: "PERIODIC".into(),
        started_utc: at(10),
        finished_utc: at(16),
        result: "MISMATCH".into(),
        diffs: vec![
            DiffRow {
                diff_id: 0xD1,
                kind: "POSITION".into(),
                symbol: Some("AAPL".into()),
                expected: "10 shares".into(),
                actual: "8 shares".into(),
            },
            DiffRow {
                diff_id: 0xD2,
                kind: "CASH".into(),
                symbol: None,
                expected: "USD 1000".into(),
                actual: long.clone(),
            },
            // A stock the database doesn't hold: saved, without a stock.
            DiffRow {
                diff_id: 0xD3,
                kind: "OPEN_ORDER".into(),
                symbol: Some("ZZZZ".into()),
                expected: "nothing".into(),
                actual: "an order".into(),
            },
        ],
        ..ok.clone()
    };
    recon::save_run(&mut c, &bad).await.unwrap();
    // The same run again, after a lost answer: nothing doubles.
    recon::save_run(&mut c, &bad).await.unwrap();
    let open = recon::open_diffs(&mut c, ap, "PAPER").await.unwrap();
    assert_eq!(open.len(), before.len() + 3);
    let mine: Vec<_> = open.iter().filter(|d| d.run_id == 0xA2).collect();
    assert_eq!(
        mine.iter()
            .map(|d| (d.diff_id, d.kind.as_str(), d.symbol.as_deref()))
            .collect::<Vec<_>>(),
        [
            (0xD2, "CASH", None),
            (0xD3, "OPEN_ORDER", None),
            (0xD1, "POSITION", Some("AAPL")),
        ]
    );
    assert_eq!(mine[2].expected, "10 shares");
    assert_eq!(mine[2].actual, "8 shares");
    assert_eq!(mine[2].trigger, "PERIODIC");
    assert_eq!(mine[2].found_utc, at(10));
    assert_eq!(
        mine[0].actual,
        "x".repeat(400),
        "cut to the column, not refused"
    );
    assert_eq!(
        count(
            &mut admin,
            "SELECT COUNT(*) FROM trd.ReconciliationRun WHERE RunId IN ('00000000-0000-0000-0000-0000000000A1', '00000000-0000-0000-0000-0000000000A2') AND DiffCount IN (0, 3) AND FinishedUtc IS NOT NULL"
        )
        .await,
        2
    );

    // Another account's differences are its own, and the promotion check counts the new ones (Doc 12, 12.9).
    assert_eq!(
        recon::open_diffs(&mut c, av, "VIRTUAL")
            .await
            .unwrap()
            .len(),
        1
    );
    let virt = RunRow {
        run_id: 0xA3,
        account_id: av,
        env: "VIRTUAL".into(),
        diffs: vec![bad.diffs[0].clone()]
            .into_iter()
            .map(|mut d| {
                d.diff_id = 0xD4;
                d
            })
            .collect(),
        ..bad.clone()
    };
    recon::save_run(&mut c, &virt).await.unwrap();
    let f = store::promotion::facts(&mut c, "VIRTUAL", bv, av)
        .await
        .unwrap();
    assert_eq!(f.open_recon_diffs, 2);
    // Resolved on the screen (here by hand): no longer open.
    admin
        .simple_query("UPDATE trd.ReconciliationDiff SET Resolution = N'checked', ResolvedUtc = SYSUTCDATETIME() WHERE DiffId = '00000000-0000-0000-0000-0000000000D1'")
        .await
        .unwrap()
        .into_results()
        .await
        .unwrap();
    assert_eq!(
        recon::open_diffs(&mut c, ap, "PAPER").await.unwrap().len(),
        before.len() + 2
    );

    // A run with a name the table doesn't allow saves nothing, its differences included.
    let wrong = RunRow {
        run_id: 0xA4,
        trigger: "WHENEVER".into(),
        diffs: vec![DiffRow {
            diff_id: 0xD5,
            ..bad.diffs[0].clone()
        }],
        ..bad.clone()
    };
    assert!(recon::save_run(&mut c, &wrong).await.is_err());
    let odd_kind = RunRow {
        run_id: 0xA5,
        diffs: vec![DiffRow {
            diff_id: 0xD6,
            kind: "OTHER".into(),
            ..bad.diffs[0].clone()
        }],
        ..bad.clone()
    };
    assert!(recon::save_run(&mut c, &odd_kind).await.is_err());
    assert_eq!(
        count(
            &mut admin,
            "SELECT (SELECT COUNT(*) FROM trd.ReconciliationRun WHERE RunId IN ('00000000-0000-0000-0000-0000000000A4', '00000000-0000-0000-0000-0000000000A5')) + (SELECT COUNT(*) FROM trd.ReconciliationDiff WHERE DiffId IN ('00000000-0000-0000-0000-0000000000D5', '00000000-0000-0000-0000-0000000000D6'))"
        )
        .await,
        0
    );
    // The connection is still usable, with no transaction left open.
    assert_eq!(count(&mut c, "SELECT @@TRANCOUNT").await, 0);

    // ---- The reconciliation screen ----
    let acct = recon::screen_account(&mut c, "PAPER")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(acct.account_id, ap);
    assert_eq!(acct.broker_code.as_deref(), Some("DU1234567"));
    assert!(!acct.name.is_empty());
    assert!(
        recon::screen_account(&mut c, "LIVE")
            .await
            .unwrap()
            .is_none()
    );
    // The last checks, newest first, and no more than asked for.
    let runs = recon::recent_runs(&mut c, ap, "PAPER", 20).await.unwrap();
    let ours: Vec<_> = runs
        .iter()
        .filter(|r| r.run_id == 0xA1 || r.run_id == 0xA2)
        .collect();
    assert_eq!(
        ours.iter()
            .map(|r| (
                r.run_id,
                r.trigger.as_str(),
                r.result.as_deref(),
                r.diff_count
            ))
            .collect::<Vec<_>>(),
        [
            (0xA2, "PERIODIC", Some("MISMATCH"), 3),
            (0xA1, "STARTUP", Some("OK"), 0)
        ]
    );
    assert_eq!(ours[0].started_utc, at(10));
    assert_eq!(ours[0].finished_utc, Some(at(16)));
    assert!(
        runs.windows(2)
            .all(|w| w[0].started_utc >= w[1].started_utc)
    );
    assert!(runs.iter().all(|r| r.run_id != 0xA3), "the Virtual run");
    let newest = recon::recent_runs(&mut c, ap, "PAPER", 1).await.unwrap();
    assert_eq!(newest, runs[..1].to_vec());

    // You resolve a difference: once, in its own environment, with an audit row.
    let audits = "SELECT COUNT(*) FROM ops.AuditLog WHERE Action = 'RECON_DIFF_RESOLVED'";
    assert!(
        !recon::resolve(&mut c, "LIVE", 0xD2, "seen", "ravni")
            .await
            .unwrap()
    );
    assert!(
        !recon::resolve(&mut c, "PAPER", 0xDD, "seen", "ravni")
            .await
            .unwrap()
    );
    assert_eq!(count(&mut admin, audits).await, 0);
    assert!(
        recon::resolve(&mut c, "PAPER", 0xD2, &long, "ravni")
            .await
            .unwrap()
    );
    assert!(
        !recon::resolve(&mut c, "PAPER", 0xD2, "again", "ravni")
            .await
            .unwrap(),
        "resolved already"
    );
    assert_eq!(count(&mut admin, audits).await, 1);
    assert_eq!(
        count(
            &mut admin,
            "SELECT COUNT(*) FROM trd.ReconciliationDiff AS d JOIN ops.AuditLog AS a ON a.EntityId = d.DiffId WHERE d.DiffId = '00000000-0000-0000-0000-0000000000D2' AND LEN(d.Resolution) = 400 AND d.ResolvedUtc IS NOT NULL AND a.Actor = 'USER' AND a.Env = 'PAPER' AND JSON_VALUE(a.DetailsJson, '$.username') = 'ravni'"
        )
        .await,
        1
    );
    let open = recon::open_diffs(&mut c, ap, "PAPER").await.unwrap();
    assert_eq!(open.len(), before.len() + 1);
    assert!(open.iter().all(|d| d.diff_id != 0xD2));

    // Shares you hold yourself: the latest row of each stock counts, and none is left out.
    use rust_decimal::Decimal;
    assert_eq!(recon::holdings(&mut c, ap).await.unwrap(), vec![]);
    assert!(
        !recon::mark_holding(&mut c, ap, "PAPER", "ZZZZ", Decimal::from(5), None, "ravni")
            .await
            .unwrap(),
        "no such stock"
    );
    assert!(
        recon::mark_holding(
            &mut c,
            ap,
            "PAPER",
            "AAPL",
            Decimal::from(5),
            Some("bought by hand"),
            "ravni"
        )
        .await
        .unwrap()
    );
    assert!(
        recon::mark_holding(&mut c, ap, "PAPER", "AAPL", Decimal::from(7), None, "ravni")
            .await
            .unwrap()
    );
    assert!(
        recon::mark_holding(
            &mut c,
            ap,
            "PAPER",
            "MSFT",
            Decimal::from(2),
            Some(&long),
            "ravni"
        )
        .await
        .unwrap()
    );
    let held = recon::holdings(&mut c, ap).await.unwrap();
    assert_eq!(
        held.iter()
            .map(|h| (h.symbol.as_str(), h.qty, h.marked_by.as_str()))
            .collect::<Vec<_>>(),
        [
            ("AAPL", Decimal::from(7), "ravni"),
            ("MSFT", Decimal::from(2), "ravni")
        ]
    );
    assert_eq!(held[0].note, None);
    assert_eq!(held[1].note.as_deref(), Some("x".repeat(400).as_str()));
    assert_eq!(recon::holdings(&mut c, av).await.unwrap(), vec![]);
    assert!(
        recon::mark_holding(&mut c, ap, "PAPER", "MSFT", Decimal::ZERO, None, "ravni")
            .await
            .unwrap()
    );
    let held = recon::holdings(&mut c, ap).await.unwrap();
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].symbol, "AAPL");
    assert_eq!(
        count(
            &mut admin,
            "SELECT COUNT(*) FROM ops.AuditLog AS a JOIN trd.ManualHolding AS h ON h.ManualHoldingId = a.EntityId WHERE a.Action = 'SHARES_MARKED_YOURS' AND a.Actor = 'USER' AND a.Env = 'PAPER' AND JSON_VALUE(a.DetailsJson, '$.symbol') IN ('AAPL', 'MSFT') AND CAST(JSON_VALUE(a.DetailsJson, '$.qty') AS DECIMAL(19,4)) = h.Qty"
        )
        .await,
        4
    );
    // A Virtual account has no shares at IBKR: refused whole, the audit row included.
    assert!(
        recon::mark_holding(
            &mut c,
            av,
            "VIRTUAL",
            "AAPL",
            Decimal::from(1),
            None,
            "ravni"
        )
        .await
        .is_err()
    );
    assert_eq!(
        count(
            &mut admin,
            "SELECT COUNT(*) FROM ops.AuditLog WHERE Action = 'SHARES_MARKED_YOURS'"
        )
        .await,
        4
    );
    assert_eq!(count(&mut c, "SELECT @@TRANCOUNT").await, 0);
    let (broken, _) = store::tables::verify_audit_chain(&mut c).await.unwrap();
    assert_eq!(broken, None);
    db.drop_db().await;
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn shadow_rows_and_the_times_to_acknowledge_as_the_service() {
    use chrono::{Duration, TimeZone, Utc};
    use rust_decimal::Decimal;
    use store::shadow::{self, Compared, Filled, ShadowRow};
    let db = TestDb::create("shadow").await;
    let mut admin = db.admin().await;
    store::migrate::run(&mut admin, &repo_db()).await.unwrap();
    admin
        .simple_query(PROMOTION_SEED)
        .await
        .unwrap()
        .into_results()
        .await
        .unwrap();
    // Five Paper orders (1 to 3 buys, 4 and 5 sells) and what was recorded of sending them:
    //   1: requested 15:00:00.000, submitted .050, acknowledged .310 and again 1.000  -> 310 ms
    //   2: submitted 15:01:00.000 (no request row), acknowledged .275                 -> 275 ms
    //   3: requested 15:02:00.000, never acknowledged                                 -> left out
    //   4: requested 15:03:00.000, an ACKNOWLEDGED the system wrote itself at .100,
    //      IBKR's at .420                                                             -> 420 ms
    //   5: requested 14:59:59.999, acknowledged 15:00:00.200                          -> 201 ms, before 15:00
    // and one Virtual order of the seed with an acknowledgement, which is another environment's.
    admin
        .simple_query(
            "SET NOCOUNT ON;
DECLARE @ap UNIQUEIDENTIFIER = '00000000-0000-0000-0002-000000000002', @i1 UNIQUEIDENTIFIER = '00000000-0000-0000-0001-000000000001',
        @l UNIQUEIDENTIFIER = '00000000-0000-0000-0005-000000000002';
INSERT trd.RiskLimitSet (RiskLimitSetId, AccountId, Env, RiskPerTradePct, MaxPositionPct, MaxStrategySharePct, MaxOpenPositions,
    MaxTradesPerDay, MaxOrdersPerMinute, MaxDailyLossPct, MaxDrawdownPct, MaxOvernightExposurePct, MaxOrderValueCad, MaxHoldingDays,
    MinPrice, MaxSpreadBps, MaxParticipationPct, AllowWeekendHolds, HoldThroughEarnings, EntryCutoffMinutes, EffectiveFromUtc, CreatedBy)
 VALUES (@l, @ap, 'PAPER', 1, 20, 50, 5, 20, 10, 2, 10, 50, 5000, 5, 5, 30, 5, 0, 0, 15, SYSUTCDATETIME(), N'test');
DECLARE @n INT = 1;
WHILE @n <= 5
BEGIN
    DECLARE @id UNIQUEIDENTIFIER = CONCAT('00000000-0000-0000-0087-00000000000', @n);
    INSERT trd.RiskDecision (RiskDecisionId, AccountId, Env, BotId, InstrumentId, IsEntry, Outcome, RequestedQty, ApprovedQty, ChecksJson, RiskLimitSetId, EngineVersion)
        VALUES (@id, @ap, 'PAPER', NULL, @i1, CASE WHEN @n <= 3 THEN 1 ELSE 0 END, 'APPROVE', 100, 100, N'[]', @l, 'risk-1.0.0');
    INSERT trd.OrderIntent (IntentId, AccountId, Env, BotId, InstrumentId, Purpose, Side, Qty, OrderType, LimitPrice, TimeInForce, RiskDecisionId, CreatedUtc)
        VALUES (@id, @ap, 'PAPER', NULL, @i1, CASE WHEN @n <= 3 THEN 'ENTRY' ELSE 'FLATTEN' END, CASE WHEN @n <= 3 THEN 'BUY' ELSE 'SELL' END, 100, 'LMT', 10, 'DAY', @id, '2026-12-02T15:00:00');
    SET @n += 1;
END;
INSERT trd.OrderEvent (IntentId, Env, EventType, Source, EventUtc) VALUES
 ('00000000-0000-0000-0087-000000000001', 'PAPER', 'SUBMIT_REQUESTED', 'SYSTEM', '2026-12-02T15:00:00.000'),
 ('00000000-0000-0000-0087-000000000001', 'PAPER', 'SUBMITTED', 'SYSTEM', '2026-12-02T15:00:00.050'),
 ('00000000-0000-0000-0087-000000000001', 'PAPER', 'ACKNOWLEDGED', 'BROKER', '2026-12-02T15:00:00.310'),
 ('00000000-0000-0000-0087-000000000001', 'PAPER', 'ACKNOWLEDGED', 'BROKER', '2026-12-02T15:00:01.000'),
 ('00000000-0000-0000-0087-000000000002', 'PAPER', 'SUBMITTED', 'SYSTEM', '2026-12-02T15:01:00.000'),
 ('00000000-0000-0000-0087-000000000002', 'PAPER', 'ACKNOWLEDGED', 'BROKER', '2026-12-02T15:01:00.275'),
 ('00000000-0000-0000-0087-000000000003', 'PAPER', 'SUBMIT_REQUESTED', 'SYSTEM', '2026-12-02T15:02:00.000'),
 ('00000000-0000-0000-0087-000000000004', 'PAPER', 'SUBMIT_REQUESTED', 'SYSTEM', '2026-12-02T15:03:00.000'),
 ('00000000-0000-0000-0087-000000000004', 'PAPER', 'ACKNOWLEDGED', 'SYSTEM', '2026-12-02T15:03:00.100'),
 ('00000000-0000-0000-0087-000000000004', 'PAPER', 'ACKNOWLEDGED', 'BROKER', '2026-12-02T15:03:00.420'),
 ('00000000-0000-0000-0087-000000000005', 'PAPER', 'SUBMIT_REQUESTED', 'SYSTEM', '2026-12-02T14:59:59.999'),
 ('00000000-0000-0000-0087-000000000005', 'PAPER', 'ACKNOWLEDGED', 'BROKER', '2026-12-02T15:00:00.200');",
        )
        .await
        .unwrap()
        .into_results()
        .await
        .unwrap();
    let mut c = db.engine_client().await;
    let intent = |n: u128| 0x0087_0000_0000_0000_u128 + n;
    let at = |s: u32, ms: i64| {
        Utc.with_ymd_and_hms(2026, 12, 2, 15, 0, s).unwrap() + Duration::milliseconds(ms)
    };
    let d = |s: &str| s.parse::<Decimal>().unwrap();
    let (from, to) = (at(0, 0), at(0, 0) + Duration::days(7));

    assert_eq!(
        shadow::ack_ms(&mut c, "PAPER", from, to).await.unwrap(),
        [310, 275, 420]
    );
    // From a second earlier, order 5 is in and comes first.
    assert_eq!(
        shadow::ack_ms(&mut c, "PAPER", from - Duration::seconds(1), to)
            .await
            .unwrap(),
        [201, 310, 275, 420]
    );
    // The period's end is not in it: ending at order 4's send leaves order 4 out.
    assert_eq!(
        shadow::ack_ms(&mut c, "PAPER", from, at(0, 0) + Duration::minutes(3))
            .await
            .unwrap(),
        [310, 275]
    );
    assert!(
        shadow::ack_ms(&mut c, "LIVE", from, to)
            .await
            .unwrap()
            .is_empty()
    );

    assert!(
        shadow::compared(&mut c, "PAPER", from, to)
            .await
            .unwrap()
            .is_empty()
    );
    let both = ShadowRow {
        intent: intent(1),
        env: "PAPER".into(),
        version: "sim-1".into(),
        predicted: Some((
            Filled {
                first_fill_utc: at(0, 300),
                qty: d("100"),
                avg_price: d("10.004567"),
            },
            "Marketable".into(),
        )),
        actual: Some(Filled {
            first_fill_utc: at(0, 451),
            qty: d("100"),
            avg_price: d("10.02"),
        }),
        ended_utc: at(1, 0),
    };
    let sim_only = ShadowRow {
        intent: intent(4),
        version: "sim-0".into(),
        predicted: Some((
            Filled {
                first_fill_utc: at(20, 250),
                qty: d("80"),
                avg_price: d("9.5"),
            },
            "Stop".into(),
        )),
        actual: None,
        ended_utc: at(30, 0),
        ..both.clone()
    };
    let broker_only = ShadowRow {
        intent: intent(2),
        predicted: None,
        actual: Some(Filled {
            first_fill_utc: at(40, 0),
            qty: d("60.5"),
            avg_price: d("12"),
        }),
        ended_utc: at(45, 0),
        ..both.clone()
    };
    let neither = ShadowRow {
        intent: intent(3),
        predicted: None,
        actual: None,
        ended_utc: at(50, 0),
        ..both.clone()
    };
    // Saved out of order; read back by when the order ended.
    for r in [&neither, &both, &broker_only, &sim_only] {
        shadow::save(&mut c, r).await.unwrap();
    }
    // The same row again, and a different row for the same order: the first one stays.
    shadow::save(&mut c, &both).await.unwrap();
    shadow::save(
        &mut c,
        &ShadowRow {
            actual: None,
            version: "sim-9".into(),
            ..both.clone()
        },
    )
    .await
    .unwrap();
    let read = |r: &ShadowRow, buy: bool| Compared {
        intent: r.intent,
        version: r.version.clone(),
        buy,
        predicted: r.predicted.clone(),
        actual: r.actual,
    };
    let got = shadow::compared(&mut c, "PAPER", from, to).await.unwrap();
    assert_eq!(
        got,
        [
            read(&both, true),
            read(&sim_only, false),
            read(&broker_only, true),
            read(&neither, true),
        ]
    );
    // The period is by when the order ended, start in and end out.
    let got = shadow::compared(&mut c, "PAPER", at(30, 0), at(50, 0))
        .await
        .unwrap();
    assert_eq!(got, [read(&sim_only, false), read(&broker_only, true)]);
    assert!(
        shadow::compared(&mut c, "LIVE", from, to)
            .await
            .unwrap()
            .is_empty()
    );

    // A Virtual order gets no row: the table refuses it, and says so.
    let virt: i32 = count(
        &mut admin,
        "SELECT COUNT(*) FROM trd.OrderIntent WHERE Env = 'VIRTUAL';",
    )
    .await;
    assert!(virt > 0);
    let rows = admin
        .simple_query(
            "SELECT TOP (1) IntentId FROM trd.OrderIntent WHERE Env = 'VIRTUAL' ORDER BY Seq;",
        )
        .await
        .unwrap()
        .into_first_result()
        .await
        .unwrap();
    let virt_id = rows[0].get::<tiberius::Uuid, _>(0).unwrap().as_u128();
    let e = shadow::save(
        &mut c,
        &ShadowRow {
            intent: virt_id,
            env: "VIRTUAL".into(),
            ..both.clone()
        },
    )
    .await
    .unwrap_err();
    assert!(e.to_string().contains("CK_SimShadow_Env"), "{e}");
    // And the service can't change a row once written.
    assert!(
        c.simple_query("UPDATE trd.SimShadow SET ActualQty = 1;")
            .await
            .is_err()
    );
    assert_eq!(
        count(&mut admin, "SELECT COUNT(*) FROM trd.SimShadow;").await,
        4
    );
    drop(c);
    drop(admin);
    db.drop_db().await;
}

/// V004 as the service: Claude's verdicts on the scanner's suggestions. A pick is approved for its day with an AI
/// audit row, a pass still waits, a verdict is kept once, the universe cap holds, and the candidates read are the
/// ones still waiting. The PICKS purpose is one `ai.[Call]` takes.
#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn claudes_picks_as_the_service() {
    type Judged<'a> = (bool, Option<i32>, &'a str);
    type Outcome<'a> = (&'a str, bool, Option<i32>, &'a str, Option<String>);
    use store::scanner::{self, AiApplied, Decided, Found, NewSuggestion};
    use store::stocks;

    let db = TestDb::create("aipicks").await;
    migrate::run(&mut db.admin().await, whole_db_folder().path())
        .await
        .unwrap();
    db.admin()
        .await
        .simple_query(STOCK_FIXTURES)
        .await
        .unwrap()
        .into_results()
        .await
        .unwrap();
    let mut e = db.engine_client().await;
    let uuid = |kind: u32, n: u32| -> u128 {
        format!("00000000-0000-0000-{kind:04}-{n:012}")
            .parse::<tiberius::Uuid>()
            .unwrap()
            .as_u128()
    };
    let (aapl, shop, ab) = (uuid(1, 1), uuid(1, 3), uuid(1, 4));
    let (vbot, pbot) = (uuid(3, 1), uuid(3, 2));
    let today = stocks::universe(&mut e, "VIRTUAL", None)
        .await
        .unwrap()
        .today;
    let nvda = scanner::ensure_instruments(
        &mut e,
        &[Found {
            symbol: "NVDA",
            primary_exchange: "NASDAQ",
            con_id: Some(4815747),
        }],
        "scanner",
    )
    .await
    .unwrap()[0]
        .as_ref()
        .unwrap()
        .instrument_id;
    let sug = |inst: u128, rank: i32| NewSuggestion {
        instrument_id: inst,
        scan_code: "HOT_BY_VOLUME".into(),
        rank,
        metrics_json: r#"{"lastClose":"104"}"#.into(),
        reason: format!("HOT_BY_VOLUME #{rank}"),
    };
    let list = [sug(aapl, 1), sug(nvda, 2), sug(shop, 3), sug(ab, 4)];
    scanner::write_suggestions(&mut e, "VIRTUAL", vbot, today, &list)
        .await
        .unwrap();

    // Before any verdict: all four wait, none judged, and none carries a verdict.
    let (waiting, judged) = scanner::ai_candidates(&mut e, vbot, today).await.unwrap();
    assert_eq!(judged, 0);
    let names: Vec<&str> = waiting
        .iter()
        .map(|s| s.instrument.symbol.as_str())
        .collect();
    assert_eq!(names, ["AAPL", "NVDA", "SHOP", "AB"]);
    assert!(waiting.iter().all(|s| s.ai.is_none()));
    assert_eq!(waiting[1].reason, "HOT_BY_VOLUME #2");
    let id = |sym: &str| {
        waiting
            .iter()
            .find(|s| s.instrument.symbol == sym)
            .unwrap()
            .suggestion_id
    };
    let (s_aapl, s_nvda, s_shop, s_ab) = (id("AAPL"), id("NVDA"), id("SHOP"), id("AB"));
    // Another bot's candidates are its own.
    assert!(
        scanner::ai_candidates(&mut e, pbot, today)
            .await
            .unwrap()
            .0
            .is_empty()
    );

    // You reject SHOP yourself first: Claude's later pick of it is kept and changes nothing else.
    assert_eq!(
        scanner::reject_suggestion(&mut e, "trader", "VIRTUAL", s_shop)
            .await
            .unwrap(),
        Decided::Rejected
    );

    let ai_rows =
        "SELECT COUNT(*) FROM ops.AuditLog WHERE Actor = 'AI' AND Action = 'UNIVERSE_APPROVED'";
    assert_eq!(count(&mut e, ai_rows).await, 0);

    // A pick: the verdict, the approval for the day and the AI audit row together.
    assert_eq!(
        scanner::apply_ai_verdict(
            &mut e,
            "VIRTUAL",
            vbot,
            s_nvda,
            true,
            Some(1),
            "above both averages"
        )
        .await
        .unwrap(),
        AiApplied::Approved("NVDA".into())
    );
    assert_eq!(count(&mut e, ai_rows).await, 1);
    assert_eq!(
        count(
            &mut e,
            "SELECT COUNT(*) FROM trd.UniverseEntry u JOIN ref.Instrument i ON i.InstrumentId = u.InstrumentId
             WHERE i.Symbol = 'NVDA' AND u.Scope = 'DAY' AND u.CanMonitor = 1 AND u.CanTrade = 1
               AND u.RevokedUtc IS NULL AND u.SuggestionId IS NOT NULL"
        )
        .await,
        1
    );
    let details: String = e
        .simple_query("SELECT TOP (1) DetailsJson FROM ops.AuditLog WHERE Actor = 'AI' AND Action = 'UNIVERSE_APPROVED' ORDER BY Seq DESC")
        .await
        .unwrap()
        .into_first_result()
        .await
        .unwrap()[0]
        .get::<&str, _>(0)
        .unwrap()
        .to_string();
    let details: serde_json::Value = serde_json::from_str(&details).unwrap();
    assert_eq!(details["symbol"], "NVDA");
    assert_eq!(details["scope"], "DAY");
    assert_eq!(details["aiRank"], 1);
    assert_eq!(details["aiReason"], "above both averages");
    // The same verdict again, or another one for it: nothing changes.
    for (pick, rank) in [(true, Some(1)), (false, None)] {
        assert_eq!(
            scanner::apply_ai_verdict(&mut e, "VIRTUAL", vbot, s_nvda, pick, rank, "again")
                .await
                .unwrap(),
            AiApplied::Already("NVDA".into())
        );
    }
    assert_eq!(count(&mut e, ai_rows).await, 1);

    // A pass: kept, and the suggestion still waits for you.
    assert_eq!(
        scanner::apply_ai_verdict(
            &mut e,
            "VIRTUAL",
            vbot,
            s_aapl,
            false,
            Some(9),
            "earnings in 1 day"
        )
        .await
        .unwrap(),
        AiApplied::Kept("AAPL".into())
    );
    // A pick of the one you rejected: the verdict is kept, your decision stands.
    assert_eq!(
        scanner::apply_ai_verdict(
            &mut e,
            "VIRTUAL",
            vbot,
            s_shop,
            true,
            Some(2),
            "near the 20-day high"
        )
        .await
        .unwrap(),
        AiApplied::Kept("SHOP".into())
    );
    // Another bot's suggestion, or another environment's, isn't this bot's to judge.
    assert_eq!(
        scanner::apply_ai_verdict(&mut e, "VIRTUAL", pbot, s_ab, true, Some(3), "x")
            .await
            .unwrap(),
        AiApplied::NoSuchSuggestion
    );
    assert_eq!(
        scanner::apply_ai_verdict(&mut e, "PAPER", vbot, s_ab, true, Some(3), "x")
            .await
            .unwrap(),
        AiApplied::NoSuchSuggestion
    );

    // The universe cap (UNI-5) holds for Claude too: with room for one stock only, AB stays a suggestion.
    scanner::save_settings_part(
        &mut e,
        "trader",
        "GLOBAL",
        "$.universe",
        r#"{"cap":1}"#,
        "UNIVERSE_CAP_CHANGED",
    )
    .await
    .unwrap();
    assert_eq!(
        scanner::apply_ai_verdict(&mut e, "VIRTUAL", vbot, s_ab, true, Some(3), "tight range")
            .await
            .unwrap(),
        AiApplied::Full("AB".into(), 1)
    );
    assert_eq!(count(&mut e, ai_rows).await, 1);

    // What the day's list shows now.
    let (_, _, s) = scanner::suggestions(&mut e, "VIRTUAL", None).await.unwrap();
    let shown: Vec<(&str, &str, Option<Judged>)> = s
        .iter()
        .map(|x| {
            (
                x.instrument.symbol.as_str(),
                x.status.as_str(),
                x.ai.as_ref().map(|a| (a.pick, a.rank, a.reason.as_str())),
            )
        })
        .collect();
    assert_eq!(
        shown,
        [
            ("AAPL", "PENDING", Some((false, None, "earnings in 1 day"))),
            (
                "NVDA",
                "APPROVED_DAY",
                Some((true, Some(1), "above both averages"))
            ),
            (
                "SHOP",
                "REJECTED",
                Some((true, Some(2), "near the 20-day high"))
            ),
            ("AB", "PENDING", Some((true, Some(3), "tight range"))),
        ]
    );
    // Nothing is left for Claude to judge today, and the day counts as judged.
    let (waiting, judged) = scanner::ai_candidates(&mut e, vbot, today).await.unwrap();
    assert!(waiting.is_empty());
    assert_eq!(judged, 4);
    // You can still approve what Claude passed on, once there is room.
    scanner::save_settings_part(
        &mut e,
        "trader",
        "GLOBAL",
        "$.universe",
        r#"{"cap":45}"#,
        "UNIVERSE_CAP_CHANGED",
    )
    .await
    .unwrap();
    assert!(matches!(
        scanner::approve_suggestion(&mut e, "trader", "VIRTUAL", s_aapl, false, true, true)
            .await
            .unwrap(),
        Decided::Approved(_)
    ));

    // The database's own rules: a verdict is set once, whole, and is PICK or PASS.
    let mut admin = db.admin().await;
    for (sql, expect) in [
        (
            "UPDATE trd.ScannerSuggestion SET AiReason = N'changed' WHERE AiVerdict = 'PICK'",
            "TR_Suggestion_AiOnce",
        ),
        (
            "UPDATE trd.ScannerSuggestion SET AiVerdict = NULL, AiRank = NULL, AiReason = NULL, AiDecidedUtc = NULL WHERE AiVerdict = 'PASS'",
            "TR_Suggestion_AiOnce",
        ),
        (
            "UPDATE trd.ScannerSuggestion SET AiVerdict = 'PASS', AiRank = NULL WHERE AiVerdict = 'PICK'",
            "TR_Suggestion_AiOnce",
        ),
    ] {
        let err = match admin.simple_query(sql).await {
            Ok(r) => r
                .into_results()
                .await
                .err()
                .map(|e| e.to_string())
                .unwrap_or_default(),
            Err(e) => e.to_string(),
        };
        assert!(err.contains(expect), "{sql}: {err}");
    }
    let yesterday = today - chrono::Duration::days(1);
    scanner::write_suggestions(&mut e, "VIRTUAL", vbot, yesterday, &[sug(ab, 1)])
        .await
        .unwrap();
    for (set, expect) in [
        (
            "AiVerdict = 'HOLD', AiReason = N'x', AiDecidedUtc = SYSUTCDATETIME()",
            "CK_Suggestion_AiVerdict",
        ),
        (
            "AiVerdict = 'PICK', AiReason = N'x', AiDecidedUtc = SYSUTCDATETIME()",
            "CK_Suggestion_Ai",
        ),
        (
            "AiVerdict = 'PICK', AiRank = 0, AiReason = N'x', AiDecidedUtc = SYSUTCDATETIME()",
            "CK_Suggestion_Ai",
        ),
        (
            "AiVerdict = 'PASS', AiRank = 1, AiReason = N'x', AiDecidedUtc = SYSUTCDATETIME()",
            "CK_Suggestion_Ai",
        ),
        (
            "AiVerdict = 'PASS', AiReason = N'', AiDecidedUtc = SYSUTCDATETIME()",
            "CK_Suggestion_Ai",
        ),
        ("AiVerdict = 'PASS', AiReason = N'x'", "CK_Suggestion_Ai"),
        ("AiRank = 1", "CK_Suggestion_Ai"),
    ] {
        let sql = format!(
            "UPDATE trd.ScannerSuggestion SET {set} WHERE TradingDate < '{today}' AND AiVerdict IS NULL"
        );
        let err = match admin.simple_query(sql.as_str()).await {
            Ok(r) => r
                .into_results()
                .await
                .err()
                .map(|e| e.to_string())
                .unwrap_or_default(),
            Err(e) => e.to_string(),
        };
        assert!(err.contains(expect), "{set}: {err}");
    }
    // A pick of a suggestion whose day has passed is kept and approves nothing.
    let old = scanner::suggestions(&mut e, "VIRTUAL", Some(yesterday))
        .await
        .unwrap()
        .2;
    assert_eq!(
        scanner::apply_ai_verdict(
            &mut e,
            "VIRTUAL",
            vbot,
            old[0].suggestion_id,
            true,
            Some(1),
            "late"
        )
        .await
        .unwrap(),
        AiApplied::PastDay("AB".into())
    );

    // The report's rows: what Claude judged, the picks first, each with its day's open and close once the bar is
    // kept. Until then the stock is one the service still has to fetch.
    let missing =
        scanner::ai_outcomes_missing(&mut e, yesterday, today + chrono::Duration::days(1))
            .await
            .unwrap();
    let names: Vec<&str> = missing.iter().map(|m| m.1.as_str()).collect();
    assert_eq!(names, ["AAPL", "AB", "NVDA", "SHOP"]);
    let bar = |open: i64, close: i64| scanner::DailyRow {
        date: today,
        open: rust_decimal::Decimal::new(open, 0),
        high: rust_decimal::Decimal::new(open.max(close) + 1, 0),
        low: rust_decimal::Decimal::new(open.min(close) - 1, 0),
        close: rust_decimal::Decimal::new(close, 0),
        volume: rust_decimal::Decimal::new(2_000_000, 0),
    };
    scanner::insert_daily(&mut e, nvda, &[bar(100, 104)])
        .await
        .unwrap();
    scanner::insert_daily(&mut e, aapl, &[bar(200, 198)])
        .await
        .unwrap();
    let out = scanner::ai_outcomes(&mut e, "VIRTUAL", today, today)
        .await
        .unwrap();
    let rows: Vec<Outcome> = out
        .iter()
        .map(|o| {
            (
                o.symbol.as_str(),
                o.pick,
                o.rank,
                o.status.as_str(),
                o.open
                    .zip(o.close)
                    .map(|(a, b)| format!("{} {}", a.normalize(), b.normalize())),
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            (
                "NVDA",
                true,
                Some(1),
                "APPROVED_DAY",
                Some("100 104".into())
            ),
            ("SHOP", true, Some(2), "REJECTED", None),
            ("AB", true, Some(3), "PENDING", None),
            ("AAPL", false, None, "APPROVED_DAY", Some("200 198".into())),
        ]
    );
    assert!(
        scanner::ai_outcomes(&mut e, "PAPER", yesterday, today)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        scanner::ai_outcomes(&mut e, "VIRTUAL", yesterday, today)
            .await
            .unwrap()
            .len(),
        5
    );
    let missing =
        scanner::ai_outcomes_missing(&mut e, yesterday, today + chrono::Duration::days(1))
            .await
            .unwrap();
    let names: Vec<&str> = missing.iter().map(|m| m.1.as_str()).collect();
    assert_eq!(names, ["AB", "SHOP"]);
    // Asked up to, not including, today: only yesterday's AB.
    let names: Vec<String> = scanner::ai_outcomes_missing(&mut e, yesterday, today)
        .await
        .unwrap()
        .into_iter()
        .map(|m| m.1)
        .collect();
    assert_eq!(names, ["AB"]);

    // The PICKS purpose, and still no purpose the list doesn't name.
    let call = |purpose: &str| {
        format!(
            "INSERT ai.[Call] (BotId, Env, Purpose, ModelRequested, Effort, RequestHash, Outcome, StartedUtc)
             VALUES ('00000000-0000-0000-0003-000000000001', 'VIRTUAL', '{purpose}', 'claude-opus-5-5', 'medium',
                     HASHBYTES('SHA2_256', '{purpose}'), 'OK', SYSUTCDATETIME());"
        )
    };
    e.simple_query(call("PICKS").as_str())
        .await
        .unwrap()
        .into_results()
        .await
        .unwrap();
    let err = match e.simple_query(call("GUESS").as_str()).await {
        Ok(r) => r
            .into_results()
            .await
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default(),
        Err(e) => e.to_string(),
    };
    assert!(err.contains("CK_AiCall_Purpose"), "{err}");
    drop(e);
    drop(admin);
    db.drop_db().await;
}
