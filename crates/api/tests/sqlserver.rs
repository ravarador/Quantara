//! The API against a real SQL Server, through the service's own login (`app_engine`): sign-in and PIN lockouts
//! kept in `ops.AppUser` by the database's clock, each with its audit row and the chain whole afterwards; every
//! session ending after `tradingctl user reset`; and the environment routes on real rows.
//!
//! Ignored by a plain `cargo test`. To run them: TRADING_TEST_SQL_LOGIN=windows (your Windows login, Windows only),
//! or TRADING_TEST_SQL_LOGIN=sa TRADING_TEST_SQL_PASSWORD=... as in this project's container, then
//! `cargo test -p api -- --include-ignored`. The server is 127.0.0.1:1433 unless TRADING_TEST_SQL_HOST and
//! TRADING_TEST_SQL_PORT say otherwise.

mod common;
use api::sql::SqlBackend;
use axum::http::StatusCode;
use common::*;
use std::path::{Path, PathBuf};
use std::time::Duration;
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

fn on_test_server(database: &str, login: Login) -> Settings {
    let host = std::env::var("TRADING_TEST_SQL_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let port = std::env::var("TRADING_TEST_SQL_PORT")
        .map_or(1433, |p| p.parse().expect("TRADING_TEST_SQL_PORT"));
    Settings {
        host,
        port,
        database: database.into(),
        login,
        application_name: "api-tests".into(),
    }
}

fn repo_db() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../db")
}

async fn batch(c: &mut store::Client, sql: &str) {
    c.simple_query(sql)
        .await
        .unwrap()
        .into_results()
        .await
        .unwrap();
}

/// A fresh database with the production options and V001, dropped by [`TestDb::drop_db`].
struct TestDb {
    name: String,
}

impl TestDb {
    async fn create(tag: &str) -> TestDb {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .subsec_nanos();
        let name = format!("ApiTest_{tag}_{}_{nanos}", std::process::id());
        let mut m = store::connect(&on_test_server("master", admin_login()))
            .await
            .expect("connect to master");
        batch(
            &mut m,
            &format!(
                "CREATE DATABASE [{name}] COLLATE Latin1_General_100_CI_AS_SC;
                 ALTER DATABASE [{name}] SET RECOVERY FULL;
                 ALTER DATABASE [{name}] SET READ_COMMITTED_SNAPSHOT ON WITH ROLLBACK IMMEDIATE;
                 ALTER DATABASE [{name}] SET ALLOW_SNAPSHOT_ISOLATION ON;"
            ),
        )
        .await;
        let db = TestDb { name };
        let r = store::migrate::run(&mut db.admin().await, &repo_db())
            .await
            .unwrap();
        assert_eq!(r.applied.len(), 1, "V001 applied");
        db
    }

    async fn admin(&self) -> store::Client {
        store::connect(&on_test_server(&self.name, admin_login()))
            .await
            .expect("connect as the admin")
    }

    /// A SQL login standing in for `NT SERVICE\tradingd`: a user in `app_engine` and nothing more. With Windows
    /// logins only, as on your PC, the tests run as you instead.
    async fn engine_pool(&self) -> store::Pool {
        let login = if matches!(admin_login(), Login::Windows) {
            Login::Windows
        } else {
            let user = format!("{}_engine", self.name);
            let mut bytes = [0u8; 16];
            ops::selftest::fill_random(&mut bytes).unwrap();
            let password: String = std::iter::once("Ap1!".to_string())
                .chain(bytes.iter().map(|b| format!("{b:02x}")))
                .collect();
            let mut m = store::connect(&on_test_server("master", admin_login()))
                .await
                .unwrap();
            batch(&mut m, &format!("CREATE LOGIN [{user}] WITH PASSWORD = '{password}', CHECK_POLICY = OFF, DEFAULT_DATABASE = [{}];", self.name)).await;
            batch(&mut self.admin().await, &format!("CREATE USER [{user}] FOR LOGIN [{user}]; ALTER ROLE app_engine ADD MEMBER [{user}];")).await;
            Login::Sql { user, password }
        };
        store::pool(on_test_server(&self.name, login), 4)
    }

    async fn drop_db(self) {
        let mut m = store::connect(&on_test_server("master", admin_login()))
            .await
            .unwrap();
        batch(
            &mut m,
            &format!(
                "ALTER DATABASE [{0}] SET SINGLE_USER WITH ROLLBACK IMMEDIATE; DROP DATABASE [{0}];
                 IF SUSER_ID(N'{0}_engine') IS NOT NULL DROP LOGIN [{0}_engine];",
                self.name
            ),
        )
        .await;
    }

    /// `ops.AuditLog`: (action, entity id is set, details).
    async fn audit(&self) -> Vec<(String, bool, serde_json::Value)> {
        let rows = self
            .admin()
            .await
            .simple_query("SELECT Action, IIF(EntityId IS NULL, 0, 1), DetailsJson FROM ops.AuditLog ORDER BY Seq;")
            .await
            .unwrap()
            .into_first_result()
            .await
            .unwrap();
        rows.iter()
            .map(|r| {
                (
                    r.get::<&str, _>(0).unwrap().to_string(),
                    r.get::<i32, _>(1).unwrap() == 1,
                    serde_json::from_str(r.get::<&str, _>(2).unwrap_or("null")).unwrap(),
                )
            })
            .collect()
    }

    async fn user_counts(&self) -> (i32, i32, bool, i32) {
        let r = self
            .admin()
            .await
            .simple_query(
                "SELECT FailedLoginCount, FailedPinCount, IIF(LastLoginUtc IS NULL, 0, 1),
                        ISNULL(DATEDIFF(SECOND, SYSUTCDATETIME(), PinLockedUntilUtc), -1) FROM ops.AppUser;",
            )
            .await
            .unwrap()
            .into_row()
            .await
            .unwrap()
            .unwrap();
        (
            r.get(0).unwrap(),
            r.get(1).unwrap(),
            r.get::<i32, _>(2).unwrap() == 1,
            r.get(3).unwrap(),
        )
    }
}

async fn with_user(db: &TestDb) -> (api::Api<SqlBackend>, axum::Router) {
    let (p, n) = hashes();
    store::tables::create_user(&mut db.admin().await, USER, p, n)
        .await
        .unwrap();
    let st = api::Api::new(SqlBackend::new(db.engine_pool().await), config());
    let app = api::router(st.clone(), true);
    (st, app)
}

fn pin_change(new_pin: &str, pin: &str) -> String {
    format!(r#"{{"newPin":"{new_pin}","pin":"{pin}"}}"#)
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn sign_ins_and_pins_are_kept_in_the_database_with_their_audit_rows() {
    let db = TestDb::create("user").await;
    let (_, app) = with_user(&db).await;

    let a = send(
        &app,
        browser(
            "POST",
            "/api/v1/auth/login",
            None,
            r#"{"username":"ravni","password":"not it at all"}"#,
        ),
    )
    .await;
    assert!(a.is(StatusCode::UNAUTHORIZED, "LOGIN_FAILED"), "{}", a.text);
    let a = send(
        &app,
        browser(
            "POST",
            "/api/v1/auth/login",
            None,
            r#"{"username":"intruder","password":"not it at all"}"#,
        ),
    )
    .await;
    assert!(a.is(StatusCode::UNAUTHORIZED, "LOGIN_FAILED"), "{}", a.text);
    assert_eq!(
        db.user_counts().await,
        (1, 0, false, -1),
        "only the user's own name counts against it"
    );
    let c = signed_in(&app).await;
    assert_eq!(
        db.user_counts().await,
        (0, 0, true, -1),
        "a sign-in clears the count and keeps the time"
    );

    for _ in 0..4 {
        let a = send(
            &app,
            browser(
                "POST",
                "/api/v1/auth/pin",
                Some(&c),
                &pin_change("135792", "111111"),
            ),
        )
        .await;
        assert!(a.is(StatusCode::FORBIDDEN, "PIN_INVALID"), "{}", a.text);
    }
    assert_eq!(db.user_counts().await.1, 4);
    let a = send(
        &app,
        browser(
            "POST",
            "/api/v1/auth/pin",
            Some(&c),
            &pin_change("135792", "111111"),
        ),
    )
    .await;
    assert!(a.is(StatusCode::LOCKED, "PIN_LOCKED"), "{}", a.text);
    let (_, pins, _, left) = db.user_counts().await;
    assert_eq!(pins, 0, "the count starts again with the lockout");
    assert!(
        (890..=900).contains(&left),
        "15 minutes by the database's clock: {left} s"
    );
    let a = send(
        &app,
        browser(
            "POST",
            "/api/v1/auth/pin",
            Some(&c),
            &pin_change("135792", PIN),
        ),
    )
    .await;
    assert!(
        a.is(StatusCode::LOCKED, "PIN_LOCKED"),
        "the right PIN waits too: {}",
        a.text
    );
    let me = send(&app, browser("GET", "/api/v1/auth/me", Some(&c), "")).await;
    assert!(me.json["pinLockedUntilUtc"].is_string(), "{}", me.text);

    // tradingctl user set-pin clears the lockout; then the dashboard can change the PIN.
    let n2 = ops::passwords::hash(&ops::secrets::Secret::new("975310".into())).unwrap();
    store::tables::set_pin(&mut db.admin().await, &n2)
        .await
        .unwrap();
    let a = send(
        &app,
        browser(
            "POST",
            "/api/v1/auth/pin",
            Some(&c),
            &pin_change("246801", "975310"),
        ),
    )
    .await;
    assert_eq!(a.status, StatusCode::NO_CONTENT, "{}", a.text);
    let a = send(
        &app,
        browser(
            "POST",
            "/api/v1/auth/password",
            Some(&c),
            r#"{"newPassword":"a much longer passphrase","pin":"246801"}"#,
        ),
    )
    .await;
    assert_eq!(a.status, StatusCode::NO_CONTENT, "{}", a.text);

    let audit = db.audit().await;
    let actions: Vec<&str> = audit.iter().map(|(a, _, _)| a.as_str()).collect();
    assert_eq!(
        actions,
        [
            "USER_CREATED",
            "SIGN_IN_FAILED",
            "SIGN_IN_FAILED",
            "SIGN_IN",
            "PIN_WRONG",
            "PIN_WRONG",
            "PIN_WRONG",
            "PIN_WRONG",
            "PIN_WRONG",
            "PIN_LOCKED",
            "PIN_SET",
            "PIN_CHANGED",
            "PASSWORD_CHANGED"
        ]
    );
    assert_eq!(audit[1].2["failedSignIns"], 1);
    assert_eq!(
        (audit[2].1, audit[2].2.clone()),
        (
            false,
            serde_json::json!({ "knownUser": false, "via": "dashboard" })
        ),
        "nothing typed is kept"
    );
    assert_eq!(audit[8].2["wrongPins"], 5);
    assert!(
        audit[9].2["lockedUntilUtc"]
            .as_str()
            .unwrap()
            .ends_with('Z'),
        "{:?}",
        audit[9]
    );
    for (action, _, details) in &audit {
        let text = details.to_string();
        assert!(
            !text.contains(PIN) && !text.contains("argon2") && !text.contains("passphrase"),
            "{action}: {text}"
        );
    }
    let (bad, rows) = store::tables::verify_audit_chain(&mut db.admin().await)
        .await
        .unwrap();
    assert_eq!((bad, rows), (None, 13), "the audit chain is whole");
    db.drop_db().await;
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn five_wrong_sign_ins_record_the_slow_down() {
    let db = TestDb::create("slow").await;
    let (_, app) = with_user(&db).await;
    for _ in 0..5 {
        send(
            &app,
            browser(
                "POST",
                "/api/v1/auth/login",
                None,
                r#"{"username":"ravni","password":"not it at all"}"#,
            ),
        )
        .await;
    }
    let a = send(&app, browser("POST", "/api/v1/auth/login", None, LOGIN)).await;
    assert!(
        a.is(StatusCode::TOO_MANY_REQUESTS, "RATE_LIMITED"),
        "{}",
        a.text
    );
    let actions: Vec<String> = db.audit().await.into_iter().map(|(a, _, _)| a).collect();
    assert_eq!(
        actions.last().map(String::as_str),
        Some("SIGN_IN_SLOWED"),
        "{actions:?}"
    );
    assert_eq!(db.user_counts().await.0, 5);
    db.drop_db().await;
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn tradingctl_user_reset_ends_every_session() {
    let db = TestDb::create("reset").await;
    let (st, app) = with_user(&db).await;
    let watcher = tokio::spawn(api::watch_resets(st.clone(), Duration::from_millis(100)));
    let (c1, c2) = (signed_in(&app).await, signed_in(&app).await);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(st.sessions.count(), 2, "nothing ends without a reset");
    let (p, n) = (
        ops::passwords::hash(&ops::secrets::Secret::new("another long password".into())).unwrap(),
        ops::passwords::hash(&ops::secrets::Secret::new("864200".into())).unwrap(),
    );
    store::tables::reset_user(&mut db.admin().await, &p, &n)
        .await
        .unwrap();
    let t0 = std::time::Instant::now();
    while st.sessions.count() > 0 {
        assert!(
            t0.elapsed() < Duration::from_secs(5),
            "the sessions didn't end"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    for c in [&c1, &c2] {
        assert!(
            send(&app, browser("GET", "/api/v1/auth/me", Some(c), ""))
                .await
                .is(StatusCode::UNAUTHORIZED, "AUTH_REQUIRED")
        );
    }
    assert_eq!(
        send(&app, browser("POST", "/api/v1/auth/login", None, LOGIN))
            .await
            .code(),
        "LOGIN_FAILED",
        "the old password"
    );
    let a = send(
        &app,
        browser(
            "POST",
            "/api/v1/auth/login",
            None,
            r#"{"username":"ravni","password":"another long password"}"#,
        ),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    watcher.abort();
    db.drop_db().await;
}

/// Not ignored: nothing listens, so no server is needed. The pool gives up after its 10-second checkout limit.
#[tokio::test]
async fn a_database_that_isnt_there_is_db_unavailable_not_a_bug() {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let login = Login::Sql {
        user: "nobody".into(),
        password: "unused".into(),
    };
    let settings = Settings {
        host: "127.0.0.1".into(),
        port,
        database: "Trading".into(),
        login,
        application_name: "api-tests".into(),
    };
    let st = api::Api::new(SqlBackend::new(store::pool(settings, 1)), config());
    let a = send(
        &api::router(st, true),
        browser("POST", "/api/v1/auth/login", None, LOGIN),
    )
    .await;
    assert!(
        a.is(StatusCode::SERVICE_UNAVAILABLE, "DB_UNAVAILABLE"),
        "{}",
        a.text
    );
}

const FIXTURES: &str = "
INSERT ref.Instrument (InstrumentId, Symbol, PrimaryExchange, Currency, IbkrConId, Name, MinTick) VALUES
 ('00000000-0000-0000-0001-000000000001', 'AAPL', 'NASDAQ', 'USD', 265598, N'Apple Inc', 0.01);
INSERT trd.Account (AccountId, Env, Name, BrokerAccountCode, StartingCapital) VALUES
 ('00000000-0000-0000-0002-000000000001', 'VIRTUAL', N'Virtual', NULL, 25000),
 ('00000000-0000-0000-0002-000000000002', 'PAPER',   N'Paper',   'DU1234567', NULL),
 ('00000000-0000-0000-0002-000000000003', 'LIVE',    N'Live',    'U7654321', NULL);
INSERT trd.RiskLimitSet (RiskLimitSetId, AccountId, Env, RiskPerTradePct, MaxPositionPct, MaxStrategySharePct, MaxOpenPositions,
    MaxTradesPerDay, MaxOrdersPerMinute, MaxDailyLossPct, MaxDrawdownPct, MaxOvernightExposurePct, MaxOrderValueCad, MaxHoldingDays,
    MinPrice, MaxSpreadBps, MaxParticipationPct, AllowWeekendHolds, HoldThroughEarnings, EntryCutoffMinutes, EffectiveFromUtc, CreatedBy)
SELECT '00000000-0000-0000-0005-00000000000' + RIGHT(AccountId, 1), AccountId, Env, 0.50, 20, 50, 5, 20, 10, 2, 10, 50, 5000, 5, 5, 30,
    5, 0, 0, 15, SYSUTCDATETIME(), N'test' FROM trd.Account;
INSERT trd.RiskDecision (RiskDecisionId, AccountId, Env, InstrumentId, IsEntry, Outcome, RequestedQty, ApprovedQty, ChecksJson,
    RiskLimitSetId, EngineVersion)
SELECT '00000000-0000-0000-0006-00000000000' + RIGHT(AccountId, 1), AccountId, Env, '00000000-0000-0000-0001-000000000001', 1,
    'APPROVE', 10, 10, N'[]', '00000000-0000-0000-0005-00000000000' + RIGHT(AccountId, 1), 'risk-1' FROM trd.Account;
INSERT trd.OrderIntent (IntentId, AccountId, Env, InstrumentId, Purpose, Side, Qty, OrderType, LimitPrice, TimeInForce, RiskDecisionId)
SELECT '00000000-0000-0000-0007-00000000000' + RIGHT(AccountId, 1), AccountId, Env, '00000000-0000-0000-0001-000000000001', 'ENTRY',
    'BUY', 10, 'LMT', 231.45, 'DAY', '00000000-0000-0000-0006-00000000000' + RIGHT(AccountId, 1) FROM trd.Account;";

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn environment_routes_on_real_rows_refuse_another_environments_ids() {
    let db = TestDb::create("envs").await;
    batch(&mut db.admin().await, FIXTURES).await;
    let (_, app) = with_user(&db).await;
    let c = signed_in(&app).await;
    let envs = ["virtual", "paper", "live"];
    for (i, env) in envs.iter().enumerate() {
        let a = send(
            &app,
            browser("GET", &format!("/api/v1/env/{env}/accounts"), Some(&c), ""),
        )
        .await;
        assert_eq!(a.status, StatusCode::OK, "{}", a.text);
        assert_eq!(a.json.as_array().unwrap().len(), 1, "{env}: {}", a.text);
        assert_eq!(
            a.json[0]["accountId"],
            format!("00000000-0000-0000-0002-00000000000{}", i + 1)
        );
        for (j, owner) in envs.iter().enumerate() {
            for (what, kind) in [("accounts", 2), ("orders", 7)] {
                let path = format!(
                    "/api/v1/env/{env}/{what}/00000000-0000-0000-000{kind}-00000000000{}",
                    j + 1
                );
                let a = send(&app, browser("GET", &path, Some(&c), "")).await;
                if i == j {
                    assert_eq!(a.status, StatusCode::OK, "{path}: {}", a.text);
                    assert_eq!(a.json["env"], *env);
                } else {
                    assert!(
                        a.is(StatusCode::CONFLICT, "ENV_MISMATCH"),
                        "{path}: {}",
                        a.text
                    );
                    assert_eq!(a.json["detail"], format!("It belongs to {owner}"));
                }
            }
        }
    }
    let a = send(
        &app,
        browser("GET", "/api/v1/env/virtual/accounts", Some(&c), ""),
    )
    .await;
    assert_eq!(a.json[0]["startingCapital"], "25000.0000", "{}", a.text);
    let a = send(
        &app,
        browser(
            "GET",
            "/api/v1/env/paper/orders/00000000-0000-0000-0007-000000000002",
            Some(&c),
            "",
        ),
    )
    .await;
    assert_eq!(
        (
            a.json["symbol"].as_str(),
            a.json["qty"].as_str(),
            a.json["limitPrice"].as_str(),
            a.json["stopPrice"].is_null()
        ),
        (Some("AAPL"), Some("10.0000"), Some("231.450000"), true),
        "{}",
        a.text
    );
    let a = send(
        &app,
        browser(
            "GET",
            "/api/v1/env/live/orders/00000000-0000-0000-0007-000000000009",
            Some(&c),
            "",
        ),
    )
    .await;
    assert!(a.is(StatusCode::NOT_FOUND, "NOT_FOUND"), "{}", a.text);
    db.drop_db().await;
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn the_audit_page_reads_the_log_and_checks_its_chain_as_the_service() {
    let db = TestDb::create("audit").await;
    let (_, app) = with_user(&db).await;
    let cookie = signed_in(&app).await;
    for _ in 0..2 {
        send(
            &app,
            browser(
                "POST",
                "/api/v1/auth/login",
                None,
                r#"{"username":"ravni","password":"not it at all"}"#,
            ),
        )
        .await;
    }
    // USER_CREATED by tradingctl, SIGN_IN, then two SIGN_IN_FAILED.
    let all = db.audit().await;
    assert_eq!(all.len(), 4, "{all:?}");

    let a = send(
        &app,
        browser("GET", "/api/v1/audit?limit=3", Some(&cookie), ""),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    let rows = a.json["rows"].as_array().unwrap();
    let seqs: Vec<i64> = rows.iter().map(|r| r["seq"].as_i64().unwrap()).collect();
    assert_eq!(seqs.len(), 3);
    assert!(
        seqs.windows(2).all(|w| w[0] > w[1]),
        "newest first: {seqs:?}"
    );
    assert_eq!(rows[0]["action"], "SIGN_IN_FAILED");
    assert_eq!(rows[0]["actor"], "USER");
    assert_eq!(rows[0]["entityType"], "AppUser");
    assert!(rows[0]["occurredUtc"].as_str().unwrap().ends_with('Z'));
    let details: serde_json::Value =
        serde_json::from_str(rows[0]["details"].as_str().unwrap()).unwrap();
    assert_eq!(details["via"], "dashboard");
    let cursor = a.json["nextCursor"].as_str().unwrap().to_string();
    assert_eq!(cursor, seqs[2].to_string());
    let a = send(
        &app,
        browser(
            "GET",
            &format!("/api/v1/audit?before={cursor}"),
            Some(&cookie),
            "",
        ),
    )
    .await;
    let older = a.json["rows"].as_array().unwrap();
    assert_eq!(older.len(), 1, "{}", a.text);
    assert_eq!(older[0]["action"], all[0].0);
    assert_eq!(a.json["nextCursor"], serde_json::Value::Null);

    let a = send(
        &app,
        browser("POST", "/api/v1/audit/verify", Some(&cookie), ""),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json["firstBadSeq"], serde_json::Value::Null, "{}", a.text);
    assert_eq!(a.json["rowsChecked"], 4);
    assert_eq!(a.json["lastHash"], rows[0]["rowHash"]);
    let hash = a.json["lastHash"].as_str().unwrap();
    assert!(
        hash.len() == 64
            && hash
                .chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_lowercase()),
        "{hash}"
    );
    db.drop_db().await;
}

/// The fixtures' limits for each account, as `trd.vEffectiveRiskLimits` has them now: (account's last digit,
/// MaxOpenPositions, MaxTradesPerDay, HoldThroughEarnings).
async fn effective_limits(db: &TestDb) -> Vec<(u8, i32, i32, bool)> {
    let rows = db
        .admin()
        .await
        .simple_query(
            "SELECT RIGHT(CONVERT(VARCHAR(36), AccountId), 1), MaxOpenPositions, MaxTradesPerDay, HoldThroughEarnings
             FROM trd.vEffectiveRiskLimits ORDER BY AccountId;",
        )
        .await
        .unwrap()
        .into_first_result()
        .await
        .unwrap();
    rows.iter()
        .map(|r| {
            (
                r.get::<&str, _>(0).unwrap().parse().unwrap(),
                r.get(1).unwrap(),
                r.get(2).unwrap(),
                r.get(3).unwrap(),
            )
        })
        .collect()
}

/// Stands in for the 15 minutes passing: moves the account's waiting rows back by 906 seconds, as the administrator,
/// past the append-only trigger, which the service's own login can't do.
async fn wait_out_the_cooling_off(db: &TestDb) {
    batch(
        &mut db.admin().await,
        "DISABLE TRIGGER trd.TR_RiskLimitSet_AppendOnly ON trd.RiskLimitSet;
         UPDATE trd.RiskLimitSet SET EffectiveFromUtc = DATEADD(SECOND, -906, EffectiveFromUtc),
             CreatedUtc = DATEADD(SECOND, -906, CreatedUtc)
         WHERE EffectiveFromUtc > SYSUTCDATETIME();
         ENABLE TRIGGER trd.TR_RiskLimitSet_AppendOnly ON trd.RiskLimitSet;",
    )
    .await;
}

const PAPER_ACCOUNT: &str = "00000000-0000-0000-0002-000000000002";

fn limits_change(account: &str, changes: serde_json::Value, pin: Option<&str>) -> String {
    let mut body = serde_json::json!({ "accountId": account, "changes": changes });
    if let Some(p) = pin {
        body["pin"] = serde_json::json!(p);
    }
    body.to_string()
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn limits_on_real_rows_lower_at_once_and_raise_after_the_databases_cooling_off() {
    let db = TestDb::create("limits").await;
    batch(&mut db.admin().await, FIXTURES).await;
    let (st, app) = with_user(&db).await;
    let c = signed_in(&app).await;
    let get = |env: &'static str| {
        let (app, c) = (app.clone(), c.clone());
        async move {
            let a = send(
                &app,
                browser("GET", &format!("/api/v1/env/{env}/limits"), Some(&c), ""),
            )
            .await;
            assert_eq!(a.status, StatusCode::OK, "{}", a.text);
            a.json["accounts"][0].clone()
        }
    };
    let p = get("paper").await;
    assert_eq!(p["accountId"], PAPER_ACCOUNT);
    assert_eq!(p["effective"]["values"]["riskPerTradePct"], "0.5");
    assert_eq!(p["effective"]["values"]["maxOrderValueCad"], "5000");
    assert_eq!(p["effective"]["createdBy"], "test");
    assert_eq!(p["pending"], serde_json::json!([]));
    assert_eq!(
        effective_limits(&db).await,
        [(1, 5, 20, false), (2, 5, 20, false), (3, 5, 20, false)]
    );

    // A lowering applies at once and takes no PIN.
    let post = |body: String| {
        let (app, c) = (app.clone(), c.clone());
        async move {
            send(
                &app,
                browser("POST", "/api/v1/env/paper/limits", Some(&c), &body),
            )
            .await
        }
    };
    let a = post(limits_change(
        PAPER_ACCOUNT,
        serde_json::json!({"maxOpenPositions": 4}),
        None,
    ))
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(effective_limits(&db).await[1], (2, 4, 20, false));

    // A raise takes the PIN and starts 905 seconds from the database's clock.
    let raise = serde_json::json!({"maxTradesPerDay": 30, "maxOpenPositions": 3, "holdThroughEarnings": true});
    let a = post(limits_change(PAPER_ACCOUNT, raise.clone(), None)).await;
    assert!(a.is(StatusCode::FORBIDDEN, "PIN_REQUIRED"), "{}", a.text);
    let a = post(limits_change(PAPER_ACCOUNT, raise, Some(PIN))).await;
    assert_eq!(a.status, StatusCode::ACCEPTED, "{}", a.text);
    assert_eq!(
        a.json["sets"].as_array().unwrap().len(),
        2,
        "lowerings now, the whole change later: {}",
        a.text
    );
    let waits = db
        .admin()
        .await
        .simple_query(
            "SELECT DATEDIFF(MILLISECOND, CreatedUtc, EffectiveFromUtc), DATEDIFF(MILLISECOND, SYSUTCDATETIME(), EffectiveFromUtc)
             FROM trd.RiskLimitSet WHERE EffectiveFromUtc > SYSUTCDATETIME();",
        )
        .await
        .unwrap()
        .into_first_result()
        .await
        .unwrap();
    assert_eq!(waits.len(), 1, "one set waits");
    let (after_created, ahead) = (
        waits[0].get::<i32, _>(0).unwrap(),
        waits[0].get::<i32, _>(1).unwrap(),
    );
    assert!(
        (904_000..=905_500).contains(&after_created),
        "{after_created} ms after it was saved"
    );
    assert!(ahead > 900_000, "{ahead} ms from now");
    assert_eq!(
        effective_limits(&db).await[1],
        (2, 3, 20, false),
        "only the lowering applies now"
    );
    let p = get("paper").await;
    assert_eq!(p["effective"]["values"]["maxOpenPositions"], 3);
    assert_eq!(p["pending"][0]["values"]["maxTradesPerDay"], 30);
    assert_eq!(p["pending"][0]["values"]["holdThroughEarnings"], true);

    wait_out_the_cooling_off(&db).await;
    assert_eq!(
        effective_limits(&db).await[1],
        (2, 3, 30, true),
        "the whole change, once its time has come"
    );
    let p = get("paper").await;
    assert_eq!(p["effective"]["values"]["maxTradesPerDay"], 30);
    assert_eq!(p["pending"], serde_json::json!([]));

    // A raise that waits, then any newer change, replaces it.
    let a = post(limits_change(
        PAPER_ACCOUNT,
        serde_json::json!({"maxTradesPerDay": 40}),
        Some(PIN),
    ))
    .await;
    assert_eq!(a.status, StatusCode::ACCEPTED, "{}", a.text);
    let a = post(limits_change(PAPER_ACCOUNT, serde_json::json!({}), None)).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json["replacedPending"], true);
    assert_eq!(
        get("paper").await["pending"],
        serde_json::json!([]),
        "the replaced raise no longer waits, though its time hasn't come"
    );
    wait_out_the_cooling_off(&db).await;
    assert_eq!(
        effective_limits(&db).await[1],
        (2, 3, 30, true),
        "the replaced raise never applied"
    );
    assert_eq!(get("paper").await["pending"], serde_json::json!([]));

    // Virtual and Live were untouched; the rows are written by the service's login with their audit rows.
    let all = effective_limits(&db).await;
    assert_eq!((all[0], all[2]), ((1, 5, 20, false), (3, 5, 20, false)));
    let audit: Vec<_> = db
        .audit()
        .await
        .into_iter()
        .filter(|r| r.0 == "LIMITS_CHANGED")
        .collect();
    assert_eq!(audit.len(), 4, "{audit:?}");
    assert!(audit.iter().all(|r| r.1), "each names its set");
    let d = &audit[1].2;
    assert_eq!(d["username"], USER);
    assert_eq!(d["via"], "dashboard");
    assert_eq!(d["accountId"], PAPER_ACCOUNT);
    assert_eq!(d["tightened"], serde_json::json!(["maxOpenPositions"]));
    assert_eq!(
        d["loosened"],
        serde_json::json!(["maxTradesPerDay", "holdThroughEarnings"])
    );
    assert_eq!(
        d["changes"]["maxTradesPerDay"],
        serde_json::json!({"from": 20, "to": 30})
    );
    assert_eq!(d["coolingOff"], true);
    assert!(
        d["effectiveFromUtc"].as_str().unwrap().ends_with('Z'),
        "{d}"
    );
    let by = db
        .admin()
        .await
        .simple_query("SELECT DISTINCT CreatedBy FROM trd.RiskLimitSet WHERE CreatedBy <> N'test';")
        .await
        .unwrap()
        .into_first_result()
        .await
        .unwrap();
    assert_eq!(by.len(), 1);
    assert_eq!(by[0].get::<&str, _>(0), Some(USER));
    let a = send(&app, browser("POST", "/api/v1/audit/verify", Some(&c), "")).await;
    assert_eq!(a.json["firstBadSeq"], serde_json::Value::Null, "{}", a.text);

    // The database is the backstop: a raise asked to start now is refused by its trigger (51010) and writes nothing,
    // and a change worked out on limits that have moved since is refused before anything is written.
    use api::Backend;
    let snap = st.backend.limits(api::types::Env::Paper).await.unwrap();
    let (cur, _) = snap.of(uuid::Uuid::parse_str(PAPER_ACCOUNT).unwrap());
    let cur = cur.unwrap();
    let mut up = cur.limits.clone();
    up.max_trades_per_day += 1;
    let write = |expected: Option<i64>| api::backend::LimitsWrite {
        username: USER.into(),
        env: api::types::Env::Paper,
        account_id: cur.account_id,
        expected_effective: expected,
        expected_latest: expected,
        now: Some(up.clone()),
        later: None,
        reason: None,
        details: serde_json::Map::new(),
    };
    let before = db.audit().await.len();
    let e = st
        .backend
        .save_limits(&write(Some(cur.seq)))
        .await
        .unwrap_err();
    assert!(e.to_string().contains("cooling-off"), "{e}");
    assert_eq!(
        st.backend.save_limits(&write(Some(cur.seq - 1))).await,
        Ok(None)
    );
    assert_eq!(db.audit().await.len(), before);
    assert_eq!(effective_limits(&db).await[1], (2, 3, 30, true));
    db.drop_db().await;
}
