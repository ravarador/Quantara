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
fn the_migration_scan_of_the_repository_finds_v001_only() {
    let m = migrate::scan(&repo_db()).unwrap();
    assert_eq!(
        m.iter()
            .map(|m| (m.version, m.name.as_str()))
            .collect::<Vec<_>>(),
        [(1, "baseline")]
    );
    assert!(matches!(
        migrate::compare(&m, &[])[..],
        [Problem::Pending { version: 1, .. }]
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
