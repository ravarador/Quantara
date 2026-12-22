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
        assert_eq!(r.applied.len(), 4, "V001 to V004 applied");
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

/// Closed trades for the journal test, as the in-memory backend keeps them: in all three environments, at the edges
/// of New York's days (winter and summer, and the morning the clocks went back), in USD and CAD, one with no CAD
/// result, with and without a strategy, a bot and a regime.
fn journal_trades() -> Vec<api::backend::StoredTrade> {
    use api::types::Env;
    use chrono::{DateTime, Duration, Utc};
    use rust_decimal::Decimal;
    let at = |s: &str| DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc);
    let closes = [
        "2026-10-29T19:59:59.999Z",
        "2026-10-30T03:59:59.999Z",
        "2026-10-30T04:00:00.000Z",
        "2026-11-01T05:30:00.000Z",
        "2026-11-01T06:30:00.000Z",
        "2026-11-20T15:00:00.000Z",
        "2026-11-20T15:00:00.000Z",
        "2026-11-27T20:59:00.123Z",
        "2026-11-28T04:59:59.999Z",
        "2026-11-28T05:00:00.000Z",
    ];
    let mut v = Vec::new();
    for n in 0..60_u32 {
        let i = usize::try_from(n).unwrap();
        let (env, account, account_name) = match n % 4 {
            0 | 1 => (Env::Virtual, 1_u128, "Virtual"),
            2 => (Env::Paper, 2, "Paper"),
            _ => (Env::Live, 3, "Live"),
        };
        let closed = at(closes[i % closes.len()]) + Duration::minutes(i64::from(n / 10) * 7);
        let (symbol, currency) = [("AAPL", "USD"), ("SHOP", "CAD"), ("MSFT", "USD")][i % 3];
        let strategy = [
            Some(("ORB", 1)),
            Some(("ORB", 2)),
            Some(("VWAP_RECLAIM", 1)),
            None,
        ][(i / 3) % 4];
        let cents = [
            1_234_i64, -875, 4_210, 0, -1_590, 655, 2_005, -3_120, 991, -5,
        ][i % 10];
        let held = if n % 6 == 1 {
            1_500
        } else {
            15 + i64::from(n % 9) * 20
        };
        v.push(api::backend::StoredTrade {
            trade_id: uuid::Uuid::from_u128(
                0x00AB_0000_0000_4000_8000_0000_0000_0000 + u128::from(n),
            ),
            account_id: uuid::Uuid::from_u128(0x0002_0000_0000_0000 + account),
            account_name: account_name.into(),
            env,
            bot_name: (env == Env::Virtual).then(|| "Bot 1".to_string()),
            symbol: symbol.into(),
            currency: currency.into(),
            strategy: strategy.map(|(c, _)| c.to_string()),
            strategy_version: strategy.map(|(_, v)| v),
            regime: [Some("TREND_UP"), Some("RANGE"), None][i % 3].map(str::to_string),
            opened_utc: closed - Duration::minutes(held),
            closed_utc: closed,
            max_qty: Decimal::from(5 + n % 3 * 5),
            avg_entry_price: Decimal::new(23_145 + i64::from(n), 2),
            avg_exit_price: Decimal::new(23_145 + i64::from(n) + cents / 10, 2),
            gross_pnl: Some(Decimal::new(cents + 207, 2)),
            fees: Decimal::new(207 + i64::from(n % 4), 2),
            net_pnl: Decimal::new(cents, 2),
            // a CAD stock's own net P&L is its CAD result; trade 7 is a USD trade with neither a result nor a rate
            trading_pnl_cad: (currency == "USD" && n != 7)
                .then(|| Decimal::new(cents * 140 + 5, 4)),
            fx_rate_at_close: (currency == "USD" && n != 7).then(|| Decimal::new(139_812_345, 8)),
            holding_minutes: Some(i32::try_from(held).unwrap()),
            held_overnight: held > 400,
            entry_reason: format!("Entry {n}, with a comma, and a \"quote\""),
            exit_reason: if cents < 0 { "STOP" } else { "TARGET" }.into(),
            exit_note: (n % 5 == 0).then(|| "=1+1".to_string()),
            mae_pct: Some(Decimal::new(-41 - i64::from(n), 4)),
            mfe_pct: Some(Decimal::new(93 + i64::from(n), 4)),
        });
    }
    v
}

fn journal_days() -> Vec<api::backend::StoredDay> {
    use api::types::Env;
    use rust_decimal::Decimal;
    let mut v = Vec::new();
    for (i, day) in ["2026-11-25", "2026-11-26", "2026-11-27"]
        .iter()
        .enumerate()
    {
        let i = i64::try_from(i).unwrap();
        for (account, env, name) in [(1_u128, Env::Virtual, "Virtual"), (2, Env::Paper, "Paper")] {
            v.push(api::backend::StoredDay {
                account_id: uuid::Uuid::from_u128(0x0002_0000_0000_0000 + account),
                account_name: name.into(),
                env,
                as_of: day.parse().unwrap(),
                equity_cad: Decimal::new(250_000_000 + i * 123_457, 4),
                realized_trading_pnl_cad: Decimal::new(12_345 - i * 10_000, 4),
                unrealized_pnl_cad: Decimal::new(-12_350, 4),
                fx_pnl_cad: Decimal::new(-505 + i, 4),
                fees_cad: Decimal::new(35_000, 4),
                high_water_mark_cad: Decimal::new(251_000_000, 4),
                drawdown_pct: Decimal::new(4_050, 4),
                open_positions: 1,
                trades_closed: 2,
            });
        }
    }
    v
}

fn sql_text(s: &str) -> String {
    format!("N'{}'", s.replace('\'', "''"))
}

fn sql_or_null<T: std::fmt::Display>(v: Option<T>) -> String {
    v.map_or_else(|| "NULL".into(), |x| x.to_string())
}

/// The rows behind [`journal_trades`] and [`journal_days`], with the instruments, strategies and bot they name, an
/// open trade, which the journal leaves out, and a trade closing on 27 Nov in each environment's other accounts.
fn journal_fixtures(
    trades: &[api::backend::StoredTrade],
    days: &[api::backend::StoredDay],
) -> String {
    let mut sql = String::from(
        "INSERT ref.Instrument (InstrumentId, Symbol, PrimaryExchange, Currency) VALUES
          ('00000000-0000-0000-0001-000000000002', 'SHOP', 'TSX', 'CAD'),
          ('00000000-0000-0000-0001-000000000003', 'MSFT', 'NASDAQ', 'USD');
         INSERT ref.Strategy (StrategyId, Code, Version, Horizon, Description, EnvelopeJson, DefaultParamsJson, CodeHash) VALUES
          ('00000000-0000-0000-0008-000000000001', 'ORB', 1, 'INTRADAY', N'ORB', N'{}', N'{}', 0x01),
          ('00000000-0000-0000-0008-000000000002', 'ORB', 2, 'INTRADAY', N'ORB', N'{}', N'{}', 0x02),
          ('00000000-0000-0000-0008-000000000003', 'VWAP_RECLAIM', 1, 'INTRADAY', N'VWAP', N'{}', N'{}', 0x03);
         INSERT trd.Bot (BotId, AccountId, Env, Name) VALUES
          ('00000000-0000-0000-0009-000000000001', '00000000-0000-0000-0002-000000000001', 'VIRTUAL', N'Bot 1');
        ",
    );
    let instrument = |s: &str| match s {
        "AAPL" => "'00000000-0000-0000-0001-000000000001'",
        "SHOP" => "'00000000-0000-0000-0001-000000000002'",
        _ => "'00000000-0000-0000-0001-000000000003'",
    };
    let strategy = |s: Option<&str>, v: Option<i32>| match (s, v) {
        (Some("ORB"), Some(1)) => "'00000000-0000-0000-0008-000000000001'",
        (Some("ORB"), Some(2)) => "'00000000-0000-0000-0008-000000000002'",
        (Some(_), _) => "'00000000-0000-0000-0008-000000000003'",
        (None, _) => "NULL",
    };
    let time =
        |t: chrono::DateTime<chrono::Utc>| format!("'{}'", t.format("%Y-%m-%dT%H:%M:%S%.3f"));
    for t in trades {
        sql.push_str(&format!(
            "INSERT trd.Trade (TradeId, AccountId, Env, BotId, InstrumentId, EntryStrategyId, RegimeAtEntry, Currency,
                OpenedUtc, ClosedUtc, MaxQty, AvgEntryPrice, AvgExitPrice, GrossPnlNative, FeesNative, NetPnlNative,
                TradingPnlCad, FxRateAtClose, HoldingMinutes, HeldOvernight, EntryReason, ExitReason, ExitNote, MaePct, MfePct)
             VALUES ('{}', '{}', '{}', {}, {}, {}, {}, '{}', {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, '{}', {}, {}, {});\n",
            t.trade_id,
            t.account_id,
            t.env.domain().as_str(),
            if t.bot_name.is_some() { "'00000000-0000-0000-0009-000000000001'" } else { "NULL" },
            instrument(&t.symbol),
            strategy(t.strategy.as_deref(), t.strategy_version),
            t.regime.as_deref().map_or_else(|| "NULL".into(), |r| format!("'{r}'")),
            t.currency,
            time(t.opened_utc),
            time(t.closed_utc),
            t.max_qty,
            t.avg_entry_price,
            t.avg_exit_price,
            sql_or_null(t.gross_pnl),
            t.fees,
            t.net_pnl,
            sql_or_null(t.trading_pnl_cad),
            sql_or_null(t.fx_rate_at_close),
            sql_or_null(t.holding_minutes),
            u8::from(t.held_overnight),
            sql_text(&t.entry_reason),
            t.exit_reason,
            t.exit_note.as_deref().map_or_else(|| "NULL".into(), sql_text),
            sql_or_null(t.mae_pct),
            sql_or_null(t.mfe_pct),
        ));
    }
    // Still open: never in the journal, whatever the filters.
    sql.push_str(
        "INSERT trd.Trade (TradeId, AccountId, Env, InstrumentId, Currency, OpenedUtc, MaxQty, AvgEntryPrice, EntryReason)
         VALUES ('00000000-0000-0000-000a-000000000001', '00000000-0000-0000-0002-000000000001', 'VIRTUAL',
                 '00000000-0000-0000-0001-000000000001', 'USD', '2026-11-27T15:00:00', 10, 231.45, N'open');\n",
    );
    for d in days {
        sql.push_str(&format!(
            "INSERT trd.DailyAccountSnapshot (AccountId, Env, AsOfDate, CashCad, CashUsd, MarketValueUsd, UsdCadRate, RateSource,
                EquityCad, RealizedTradingPnlCad, UnrealizedPnlCad, FxPnlCad, FeesCad, HighWaterMarkCad, DrawdownPct,
                OpenPositions, TradesClosed, CalcVersion)
             VALUES ('{}', '{}', '{}', 1000, 0, 0, 1.4, 'TEST', {}, {}, {}, {}, {}, {}, {}, {}, {}, 'test');\n",
            d.account_id,
            d.env.domain().as_str(),
            d.as_of,
            d.equity_cad,
            d.realized_trading_pnl_cad,
            d.unrealized_pnl_cad,
            d.fx_pnl_cad,
            d.fees_cad,
            d.high_water_mark_cad,
            d.drawdown_pct,
            d.open_positions,
            d.trades_closed,
        ));
    }
    sql
}

/// Criterion 10 on real rows, read as the service's own login: for every filter, the SQL backend's journal, review,
/// export and equity curve answer exactly as the in-memory backend does on the same trades (whose answers
/// `tests/review.rs` checks), and the review's totals equal the journal's. The open trade never shows.
#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn the_journal_and_the_review_on_real_rows_agree_for_every_filter() {
    let db = TestDb::create("journal").await;
    let (trades, days) = (journal_trades(), journal_days());
    let mut admin = db.admin().await;
    batch(&mut admin, FIXTURES).await;
    batch(&mut admin, &journal_fixtures(&trades, &days)).await;
    drop(admin);
    let (p, n) = hashes();
    store::tables::create_user(&mut db.admin().await, USER, p, n)
        .await
        .unwrap();
    let pool = db.engine_pool().await;
    let sql = api::Api::new(SqlBackend::new(pool.clone()), config());
    let sql_cookie = signed_in(&api::router(sql.clone(), true)).await;
    let (memory, b) = setup();
    {
        let mut m = b.0.lock().unwrap();
        m.trades = trades.clone();
        m.days = days.clone();
    }
    let memory_cookie = signed_in(&app(&memory)).await;
    // Each request on a router of its own, sharing the sessions: the API takes 20 requests a second (Doc 4, 4.8).
    let ask_sql = |uri: String| {
        let mut fresh = api::Api::new(SqlBackend::new(pool.clone()), config());
        fresh.sessions = sql.sessions.clone();
        let c = sql_cookie.clone();
        async move {
            send(
                &api::router(fresh, true),
                browser("GET", &uri, Some(&c), ""),
            )
            .await
        }
    };
    let ask_memory = |uri: String| {
        let mut fresh = api::Api::new(b.clone(), config());
        fresh.sessions = memory.sessions.clone();
        let c = memory_cookie.clone();
        async move { send(&app(&fresh), browser("GET", &uri, Some(&c), "")).await }
    };

    let dates = [
        (None, None),
        (Some("2026-10-29"), Some("2026-10-29")),
        (Some("2026-10-30"), None),
        (Some("2026-11-01"), Some("2026-11-01")),
        (None, Some("2026-11-27")),
        (Some("2026-11-28"), None),
    ];
    let (mut checked, mut counted) = (0, 0);
    for env in ["virtual", "paper", "live"] {
        for (from, to) in dates {
            for strategy in [None, Some("orb"), Some("VWAP_RECLAIM"), Some("NONE")] {
                for symbol in [None, Some("AAPL"), Some("SHOP")] {
                    let mut q = Vec::new();
                    for (k, v) in [
                        ("from", from),
                        ("to", to),
                        ("strategy", strategy),
                        ("symbol", symbol),
                    ] {
                        if let Some(v) = v {
                            q.push(format!("{k}={v}"));
                        }
                    }
                    let q = q.join("&");
                    let journal = format!("/api/v1/env/{env}/trades?{q}");
                    let (s, m) = (
                        ask_sql(journal.clone()).await,
                        ask_memory(journal.clone()).await,
                    );
                    assert_eq!(s.status, StatusCode::OK, "{journal}: {}", s.text);
                    assert_eq!(
                        s.json, m.json,
                        "{journal}: the database's journal and memory's differ"
                    );
                    counted += s.json["trades"].as_array().unwrap().len();
                    for by in ["strategy", "stock", "regime", "weekday", "overnight"] {
                        let review = format!("/api/v1/env/{env}/performance?{q}&groupBy={by}");
                        let r = ask_sql(review.clone()).await;
                        assert_eq!(r.status, StatusCode::OK, "{review}: {}", r.text);
                        assert_eq!(
                            r.json["total"]["totals"], s.json["totals"],
                            "criterion 10: {review}"
                        );
                        assert_eq!(r.json, ask_memory(review.clone()).await.json, "{review}");
                    }
                    let csv = format!("/api/v1/env/{env}/trades.csv?{q}");
                    let (s, m) = (ask_sql(csv.clone()).await, ask_memory(csv.clone()).await);
                    assert_eq!(s.status, StatusCode::OK, "{csv}: {}", s.text);
                    assert_eq!(s.text, m.text, "{csv}");
                    checked += 1;
                }
            }
            let curve = format!(
                "/api/v1/env/{env}/equity-curve?{}",
                [("from", from), ("to", to)]
                    .iter()
                    .filter_map(|(k, v)| v.map(|v| format!("{k}={v}")))
                    .collect::<Vec<_>>()
                    .join("&")
            );
            let (s, m) = (
                ask_sql(curve.clone()).await,
                ask_memory(curve.clone()).await,
            );
            assert_eq!(s.status, StatusCode::OK, "{curve}: {}", s.text);
            assert_eq!(s.json, m.json, "{curve}");
        }
    }
    assert_eq!(checked, 3 * 6 * 4 * 3);
    assert!(
        counted > 300,
        "not vacuous: {counted} trades across the filters"
    );

    // The whole of each environment: every closed trade once, the open one never.
    let mut seen = 0;
    for env in ["virtual", "paper", "live"] {
        let j = ask_sql(format!("/api/v1/env/{env}/trades")).await.json;
        let rows = j["trades"].as_array().unwrap();
        assert!(
            rows.iter()
                .all(|t| t["tradeId"] != "00000000-0000-0000-000a-000000000001")
        );
        assert!(rows.iter().all(|t| t["simulated"] == (env == "virtual")));
        seen += rows.len();
    }
    assert_eq!(seen, trades.len());
    let e = ask_sql("/api/v1/env/virtual/equity-curve".into())
        .await
        .json;
    assert_eq!(e["accounts"][0]["days"][0]["equityCad"], "25000.00");
    assert_eq!(e["accounts"][0]["days"][1]["equityCad"], "25012.35");
    db.drop_db().await;
}

const STOCK_FIXTURES: &str = "
INSERT ref.Instrument (InstrumentId, Symbol, PrimaryExchange, Currency, Name) VALUES
 ('00000000-0000-0000-0001-000000000002', 'SHOP', 'NYSE', 'USD', N'Shopify Inc'),
 ('00000000-0000-0000-0001-000000000003', 'SHOP', 'TSX',  'CAD', N'Shopify Inc'),
 ('00000000-0000-0000-0001-000000000004', 'MSFT', 'NASDAQ', 'USD', N'Microsoft Corp');
INSERT trd.Bot (BotId, AccountId, Env, Name, Status)
SELECT '00000000-0000-0000-0003-00000000000' + RIGHT(AccountId, 1), AccountId, Env, Name + N' momentum', 'RUNNING'
FROM trd.Account WHERE Env <> 'LIVE';
INSERT trd.Bot (BotId, AccountId, Env, Name, Status, PromotedFromBotId, PromotedFromEnv) VALUES
 ('00000000-0000-0000-0003-000000000003', '00000000-0000-0000-0002-000000000003', 'LIVE', N'Live momentum', 'PAUSED',
  '00000000-0000-0000-0003-000000000002', 'PAPER');
INSERT md.Bar1m (InstrumentId, BarStartUtc, [Open], High, Low, [Close], Volume, Source, PriceLabel)
SELECT '00000000-0000-0000-0001-000000000001', DATEADD(MINUTE, n, '2026-11-27T14:30:00'), 230 + n, 231 + n, 229 + n,
    230.5 + n, 1000 * (n + 1), 'IBKR_HIST', 'HISTORICAL'
FROM (SELECT TOP (60) ROW_NUMBER() OVER (ORDER BY object_id) - 1 AS n FROM sys.all_objects) AS v;
INSERT md.BarDaily (InstrumentId, TradingDate, [Open], High, Low, [Close], Volume, Source) VALUES
 ('00000000-0000-0000-0001-000000000003', '2026-11-26', 150, 152, 149, 151, 900000, 'IBKR_HIST'),
 ('00000000-0000-0000-0001-000000000003', '2026-11-27', 151, 155, 150, 154, 700000, 'IBKR_HIST');";

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn the_stock_routes_on_real_rows_keep_each_environment_apart_and_touch_no_order() {
    let db = TestDb::create("stocks").await;
    let mut admin = db.admin().await;
    batch(&mut admin, FIXTURES).await;
    batch(&mut admin, STOCK_FIXTURES).await;
    drop(admin);
    let (p, n) = hashes();
    store::tables::create_user(&mut db.admin().await, USER, p, n)
        .await
        .unwrap();
    let pool = db.engine_pool().await;
    let st = api::Api::new(SqlBackend::new(pool.clone()), config());
    let c = signed_in(&api::router(st.clone(), true)).await;
    // Each request on a router of its own, sharing the sessions: the API takes 20 requests a second (Doc 4, 4.8).
    let fresh = || {
        let mut f = api::Api::new(SqlBackend::new(pool.clone()), config());
        f.sessions = st.sessions.clone();
        api::router(f, true)
    };
    let call = |method: &'static str, uri: String, body: String| {
        let (app, c) = (fresh(), c.clone());
        async move { send(&app, browser(method, &uri, Some(&c), &body)).await }
    };
    let untouched = "SELECT (SELECT COUNT(*) FROM trd.OrderIntent) * 100 + (SELECT COUNT(*) FROM trd.Position) * 10
        + (SELECT COUNT(*) FROM trd.RiskLimitSet)";
    let count = |sql: &'static str| {
        let db = &db;
        async move {
            db.admin()
                .await
                .simple_query(sql)
                .await
                .unwrap()
                .into_row()
                .await
                .unwrap()
                .unwrap()
                .get::<i32, _>(0)
                .unwrap()
        }
    };
    let before = count(untouched).await;

    let a = call("GET", "/api/v1/instruments?q=sh".into(), String::new()).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    let found: Vec<String> = a.json["stocks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            format!(
                "{}/{}",
                s["symbol"].as_str().unwrap(),
                s["exchange"].as_str().unwrap()
            )
        })
        .collect();
    assert_eq!(found, ["SHOP/NYSE", "SHOP/TSX"]);
    let a = call("GET", "/api/v1/instruments?q=apple".into(), String::new()).await;
    assert_eq!(a.json["stocks"][0]["name"], "Apple Inc", "{}", a.text);
    let nvda = r#"{"symbol":"nvda","exchange":"NASDAQ","currency":"USD","name":"NVIDIA Corp"}"#;
    let a = call("POST", "/api/v1/instruments".into(), nvda.into()).await;
    assert_eq!(a.status, StatusCode::CREATED, "{}", a.text);
    let nvda_id = a.json["instrumentId"].as_str().unwrap().to_string();
    let a = call("POST", "/api/v1/instruments".into(), nvda.into()).await;
    assert!(
        a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
        "{}",
        a.text
    );

    let a = call(
        "POST",
        "/api/v1/watchlists".into(),
        r#"{"name":"Tech"}"#.into(),
    )
    .await;
    assert_eq!(a.status, StatusCode::CREATED, "{}", a.text);
    let tech = a.json["watchlistId"].as_str().unwrap().to_string();
    let a = call(
        "POST",
        "/api/v1/watchlists".into(),
        r#"{"name":"TECH"}"#.into(),
    )
    .await;
    assert!(
        a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
        "{}",
        a.text
    );
    let aapl = "00000000-0000-0000-0001-000000000001";
    for id in [aapl, nvda_id.as_str()] {
        let a = call(
            "POST",
            format!("/api/v1/watchlists/{tech}/items"),
            format!(r#"{{"instrumentId":"{id}"}}"#),
        )
        .await;
        assert_eq!(a.status, StatusCode::NO_CONTENT, "{}", a.text);
    }
    let a = call(
        "DELETE",
        format!("/api/v1/watchlists/{tech}/items/{aapl}"),
        String::new(),
    )
    .await;
    assert_eq!(a.status, StatusCode::NO_CONTENT, "{}", a.text);
    let a = call(
        "POST",
        format!("/api/v1/watchlists/{tech}/items"),
        r#"{"instrumentId":"00000000-0000-0000-0001-000000000099"}"#.into(),
    )
    .await;
    assert!(a.is(StatusCode::NOT_FOUND, "NOT_FOUND"), "{}", a.text);
    let a = call("GET", "/api/v1/watchlists".into(), String::new()).await;
    assert_eq!(
        a.json[0]["items"].as_array().unwrap().len(),
        1,
        "{}",
        a.text
    );
    assert_eq!(a.json[0]["items"][0]["stock"]["symbol"], "NVDA");
    assert_eq!(
        count(untouched).await,
        before,
        "a watchlist changes no order, position or limit"
    );

    let a = call("GET", "/api/v1/env/virtual/universe".into(), String::new()).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json["bots"][0]["name"], "Virtual momentum");
    let today = a.json["today"].as_str().unwrap().to_string();
    let approval = |bot: &str, stock: &str, scope: &str, date: Option<&str>| {
        let mut v = serde_json::json!({"botId": bot, "instrumentId": stock, "scope": scope, "canMonitor": true, "canTrade": true});
        if let Some(d) = date {
            v["date"] = serde_json::json!(d);
        }
        v.to_string()
    };
    let (vbot, pbot) = (
        "00000000-0000-0000-0003-000000000001",
        "00000000-0000-0000-0003-000000000002",
    );
    let a = call(
        "POST",
        "/api/v1/env/virtual/universe".into(),
        approval(vbot, aapl, "standing", None),
    )
    .await;
    assert_eq!(a.status, StatusCode::CREATED, "{}", a.text);
    assert_eq!(
        (&a.json["env"], &a.json["botName"]),
        (
            &serde_json::json!("virtual"),
            &serde_json::json!("Virtual momentum")
        )
    );
    let entry = a.json["entryId"].as_str().unwrap().to_string();
    let a = call(
        "POST",
        "/api/v1/env/virtual/universe".into(),
        approval(vbot, aapl, "standing", None),
    )
    .await;
    assert!(
        a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
        "already: {}",
        a.text
    );
    let a = call(
        "POST",
        "/api/v1/env/virtual/universe".into(),
        approval(pbot, aapl, "standing", None),
    )
    .await;
    assert!(a.is(StatusCode::CONFLICT, "ENV_MISMATCH"), "{}", a.text);
    assert_eq!(a.json["detail"], "It belongs to paper");
    let a = call(
        "POST",
        "/api/v1/env/virtual/universe".into(),
        approval(
            vbot,
            "00000000-0000-0000-0001-000000000003",
            "day",
            Some(&today),
        ),
    )
    .await;
    assert_eq!(
        (a.status, &a.json["tradingDate"]),
        (StatusCode::CREATED, &serde_json::json!(today)),
        "{}",
        a.text
    );
    let a = call(
        "POST",
        "/api/v1/env/virtual/universe".into(),
        approval(
            vbot,
            "00000000-0000-0000-0001-000000000004",
            "day",
            Some("2026-01-02"),
        ),
    )
    .await;
    assert!(
        a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
        "a past day: {}",
        a.text
    );
    let a = call(
        "POST",
        "/api/v1/env/paper/universe".into(),
        approval(pbot, aapl, "standing", None),
    )
    .await;
    assert_eq!(a.status, StatusCode::CREATED, "Paper's own: {}", a.text);

    let perms = r#"{"canMonitor":true,"canTrade":false}"#;
    let a = call(
        "PUT",
        format!("/api/v1/env/virtual/universe/{entry}"),
        perms.into(),
    )
    .await;
    assert_eq!(
        (a.status, &a.json["canTrade"]),
        (StatusCode::OK, &serde_json::json!(false)),
        "{}",
        a.text
    );
    let a = call(
        "PUT",
        format!("/api/v1/env/paper/universe/{entry}"),
        perms.into(),
    )
    .await;
    assert!(a.is(StatusCode::CONFLICT, "ENV_MISMATCH"), "{}", a.text);
    let a = call(
        "DELETE",
        format!("/api/v1/env/live/universe/{entry}"),
        String::new(),
    )
    .await;
    assert!(a.is(StatusCode::CONFLICT, "ENV_MISMATCH"), "{}", a.text);
    assert_eq!(a.json["detail"], "It belongs to virtual");
    let a = call(
        "DELETE",
        format!("/api/v1/env/virtual/universe/{entry}"),
        String::new(),
    )
    .await;
    assert_eq!(a.status, StatusCode::NO_CONTENT, "{}", a.text);
    let a = call(
        "DELETE",
        format!("/api/v1/env/virtual/universe/{entry}"),
        String::new(),
    )
    .await;
    assert!(a.is(StatusCode::NOT_FOUND, "NOT_FOUND"), "{}", a.text);
    let a = call("GET", "/api/v1/env/virtual/universe".into(), String::new()).await;
    let shown: Vec<String> = a.json["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            format!(
                "{}/{} {}",
                e["stock"]["symbol"].as_str().unwrap(),
                e["stock"]["currency"].as_str().unwrap(),
                e["scope"].as_str().unwrap()
            )
        })
        .collect();
    assert_eq!(shown, ["SHOP/CAD day"], "{}", a.text);
    let a = call("GET", "/api/v1/env/paper/universe".into(), String::new()).await;
    assert_eq!(a.json["entries"].as_array().unwrap().len(), 1, "{}", a.text);
    assert_eq!(
        count(untouched).await,
        before,
        "no order, position or limit moved"
    );

    let a = call(
        "GET",
        "/api/v1/market/AAPL/bars?interval=1m&from=2026-11-27&to=2026-11-27".into(),
        String::new(),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    let bars = a.json["bars"].as_array().unwrap();
    assert_eq!(
        (bars.len(), &a.json["more"]),
        (60, &serde_json::json!(false))
    );
    assert_eq!(
        (&bars[0]["startUtc"], &bars[0]["close"]),
        (
            &serde_json::json!("2026-11-27T14:30:00Z"),
            &serde_json::json!("230.5")
        )
    );
    assert_eq!(
        (&bars[18]["sma20"], &bars[19]["sma20"]),
        (&serde_json::Value::Null, &serde_json::json!("240")),
        "closes 230.5 to 249.5"
    );
    assert_eq!(bars[59]["sma50"], "265", "closes 240.5 to 289.5");
    let a = call(
        "GET",
        "/api/v1/market/SHOP/bars?from=2026-11-01&to=2026-11-27".into(),
        String::new(),
    )
    .await;
    assert!(
        a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
        "two listings: {}",
        a.text
    );
    let a = call(
        "GET",
        "/api/v1/market/SHOP/bars?from=2026-11-01&to=2026-11-27&currency=CAD".into(),
        String::new(),
    )
    .await;
    let days: Vec<&str> = a.json["bars"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["startUtc"].as_str().unwrap())
        .collect();
    assert_eq!(
        days,
        ["2026-11-26T00:00:00Z", "2026-11-27T00:00:00Z"],
        "{}",
        a.text
    );
    assert_eq!(a.json["bars"][1]["label"], "HISTORICAL");
    let a = call("GET", "/api/v1/market/AAPL/quote".into(), String::new()).await;
    assert_eq!(a.json["available"], false, "{}", a.text);

    let a = call("GET", "/api/v1/audit?limit=50".into(), String::new()).await;
    let mut actions: Vec<String> = a.json["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            format!(
                "{} {}",
                e["action"].as_str().unwrap(),
                e["env"].as_str().unwrap_or("-")
            )
        })
        .filter(|a| !a.starts_with("SIGN_IN") && !a.starts_with("USER_CREATED"))
        .collect();
    actions.reverse();
    assert_eq!(
        actions,
        [
            "INSTRUMENT_ADDED -",
            "WATCHLIST_CREATED -",
            "WATCHLIST_ITEM_ADDED -",
            "WATCHLIST_ITEM_ADDED -",
            "WATCHLIST_ITEM_REMOVED -",
            "UNIVERSE_APPROVED virtual",
            "UNIVERSE_APPROVED virtual",
            "UNIVERSE_APPROVED paper",
            "UNIVERSE_CHANGED virtual",
            "UNIVERSE_REVOKED virtual",
        ],
        "{}",
        a.text
    );
    let added = a.json["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| {
            r["action"] == "WATCHLIST_ITEM_ADDED" && r["details"].as_str().unwrap().contains("NVDA")
        })
        .unwrap();
    let details: serde_json::Value =
        serde_json::from_str(added["details"].as_str().unwrap()).unwrap();
    assert_eq!(
        details["instrumentId"], nvda_id,
        "ids as the API spells them"
    );
    let a = call("POST", "/api/v1/audit/verify".into(), String::new()).await;
    assert_eq!(
        (&a.json["firstBadSeq"], &a.json["rowsChecked"]),
        (&serde_json::Value::Null, &serde_json::json!(12)),
        "the chain is whole: {}",
        a.text
    );
    db.drop_db().await;
}

/// DPAPI's stand-in for the secrets tests: the bytes flipped, so the file never holds a value as typed.
struct Flip;

impl ops::secrets::Protector for Flip {
    fn protect(&self, plain: &[u8]) -> Result<Vec<u8>, ops::secrets::SecretError> {
        Ok(plain.iter().map(|b| !b).collect())
    }
    fn unprotect(
        &self,
        blob: &[u8],
    ) -> Result<zeroize::Zeroizing<Vec<u8>>, ops::secrets::SecretError> {
        Ok(zeroize::Zeroizing::new(blob.iter().map(|b| !b).collect()))
    }
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn alerts_and_secrets_on_real_rows_as_the_service() {
    let db = TestDb::create("alerts").await;
    let (p, n) = hashes();
    store::tables::create_user(&mut db.admin().await, USER, p, n)
        .await
        .unwrap();
    let pool = db.engine_pool().await;
    let st = api::Api::new(SqlBackend::new(pool.clone()), config());
    let dir = tempfile::tempdir().unwrap();
    let st = st.with_vault(std::sync::Arc::new(ops::secrets::SecretStore::new(
        dir.path().join("secrets.dpapi"),
        Flip,
    )));
    let app = api::router(st.clone(), true);
    let looping = tokio::spawn(api::alerts::run(st.clone()));
    let watcher = tokio::spawn(api::watch_resets(st.clone(), Duration::from_millis(100)));
    let cookie = signed_in(&app).await;

    // A secret stored with the PIN: its audit row names it, and the security alert is saved in ops.AlertLog.
    let token = "123456789:AAH-d1zZ9x_EXAMPLE-only-for-tests_00";
    let body = serde_json::json!({ "value": token, "pin": PIN }).to_string();
    let a = send(
        &app,
        browser(
            "PUT",
            "/api/v1/secrets/telegram_bot_token",
            Some(&cookie),
            &body,
        ),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    let audit = db.audit().await;
    let (action, has_id, details) = audit.last().unwrap();
    assert_eq!(action, "SECRET_STORED");
    assert!(!has_id);
    assert_eq!(
        details,
        &serde_json::json!({ "username": USER, "via": "dashboard", "name": "telegram_bot_token" })
    );

    // tradingctl user set-pin, on the PC: the watcher raises the security alert from its row.
    tokio::time::sleep(Duration::from_millis(300)).await;
    store::tables::set_pin(&mut db.admin().await, &hashes().1)
        .await
        .unwrap();

    let saved = || async {
        db.admin()
            .await
            .simple_query(
                "SELECT DedupKey, Severity, Category, Message, IIF(AcknowledgedUtc IS NULL, 0, 1), CONVERT(NCHAR(36), AlertId)
                 FROM ops.AlertLog ORDER BY Seq;",
            )
            .await
            .unwrap()
            .into_first_result()
            .await
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r.get::<&str, _>(0).unwrap().to_string(),
                    r.get::<&str, _>(1).unwrap().to_string(),
                    r.get::<&str, _>(2).unwrap().to_string(),
                    r.get::<&str, _>(3).unwrap().to_string(),
                    r.get::<i32, _>(4).unwrap() == 1,
                    r.get::<&str, _>(5).unwrap().to_lowercase(),
                )
            })
            .collect::<Vec<_>>()
    };
    let t0 = std::time::Instant::now();
    let rows = loop {
        let rows = saved().await;
        if rows.len() == 2 {
            break rows;
        }
        assert!(t0.elapsed() < Duration::from_secs(10), "{rows:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(
        rows.iter()
            .map(|r| (r.0.as_str(), r.1.as_str(), r.2.as_str(), r.4))
            .collect::<Vec<_>>(),
        [
            ("security.secret", "WARN", "security", false),
            ("security.pin_set", "WARN", "security", false),
        ]
    );
    assert_eq!(
        rows[0].3,
        "The Telegram bot token was stored from Settings."
    );
    assert!(!rows.iter().any(|r| r.3.contains(token)));

    // Acknowledged from the dashboard: saved too.
    let id = rows[0].5.clone();
    let a = send(
        &app,
        browser(
            "POST",
            &format!("/api/v1/alerts/{id}/ack"),
            Some(&cookie),
            "",
        ),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    let t0 = std::time::Instant::now();
    while !saved().await[0].4 {
        assert!(t0.elapsed() < Duration::from_secs(10));
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // After a restart, the list has them back: the one acknowledged in the history only.
    looping.abort();
    watcher.abort();
    let again = api::Api::new(SqlBackend::new(pool), config());
    let looping = tokio::spawn(api::alerts::run(again.clone()));
    let t0 = std::time::Instant::now();
    while again.alerts.recent().len() < 2 {
        assert!(t0.elapsed() < Duration::from_secs(15));
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let active: Vec<String> = again.alerts.active().into_iter().map(|a| a.key).collect();
    assert_eq!(active, ["security.pin_set"]);
    looping.abort();
    db.drop_db().await;
}

/// Rows of `ops.TradingHalt`, oldest first: (scope, action, actor, reason).
async fn halt_rows(db: &TestDb) -> Vec<(String, String, String, String)> {
    db.admin()
        .await
        .simple_query("SELECT Scope, Action, Actor, Reason FROM ops.TradingHalt ORDER BY Seq;")
        .await
        .unwrap()
        .into_first_result()
        .await
        .unwrap()
        .iter()
        .map(|r| {
            let s = |i| r.get::<&str, _>(i).unwrap().to_string();
            (s(0), s(1), s(2), s(3))
        })
        .collect()
}

/// The newest audit row's actor and environment.
async fn last_audit_actor(db: &TestDb) -> (String, Option<String>) {
    let r = db
        .admin()
        .await
        .simple_query("SELECT TOP (1) Actor, Env FROM ops.AuditLog ORDER BY Seq DESC;")
        .await
        .unwrap()
        .into_row()
        .await
        .unwrap()
        .unwrap();
    (
        r.get::<&str, _>(0).unwrap().to_string(),
        r.get::<&str, _>(1).map(str::to_string),
    )
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn halts_and_the_telegram_chat_on_real_rows_as_the_service() {
    use common::service::{ME, eventually, pin};
    use common::telegram::FakeTelegram;
    use serde_json::json;

    let db = TestDb::create("halts").await;
    let (p, n) = hashes();
    store::tables::create_user(&mut db.admin().await, USER, p, n)
        .await
        .unwrap();
    let pool = db.engine_pool().await;
    let tg = FakeTelegram::start(TOKEN).await;
    let dir = tempfile::tempdir().unwrap();
    let vault = std::sync::Arc::new(ops::secrets::SecretStore::new(
        dir.path().join("secrets.dpapi"),
        Scramble,
    ));
    api::alerts::Vault::set(
        &*vault,
        api::telegram::TOKEN,
        &ops::secrets::Secret::new(TOKEN.into()),
        "2026-11-29T12:00:00Z",
    )
    .unwrap();
    let start = || {
        api::Api::new(SqlBackend::new(pool.clone()), config())
            .with_vault(vault.clone())
            .with_telegram(api::telegram::Telegram::at(&tg.base))
    };
    let st = start();
    let app = api::router(st.clone(), true);
    let looping = tokio::spawn(api::alerts::run(st.clone()));
    let telegram = tokio::spawn(api::telegram::run(st.clone()));
    let cookie = signed_in(&app).await;

    // A halt from the dashboard: its row and its audit row, by you.
    let a = send(
        &app,
        browser(
            "POST",
            "/api/v1/halts",
            Some(&cookie),
            r#"{"scope":"paper"}"#,
        ),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json["saved"], true);
    assert_eq!(
        halt_rows(&db).await,
        [(
            "PAPER".into(),
            "HALT".into(),
            "USER".into(),
            "Halted from the dashboard".into()
        )]
    );
    let (action, has_id, details) = db.audit().await.last().cloned().unwrap();
    assert_eq!((action.as_str(), has_id), ("HALT", true));
    assert_eq!(
        details,
        json!({ "username": USER, "via": "dashboard", "scope": "PAPER" })
    );
    assert_eq!(
        last_audit_actor(&db).await,
        ("USER".into(), Some("PAPER".into()))
    );

    // Connecting your chat: a GLOBAL settings row and its audit row, keeping the settings already there.
    batch(
        &mut db.admin().await,
        "INSERT ops.SettingsVersion (Scope, SettingsJson, EffectiveFromUtc, CreatedBy, Reason)
         VALUES ('GLOBAL', N'{\"displayTimezone\":\"America/Toronto\"}', '2026-01-01', N'test', N'before');",
    )
    .await;
    for _ in 0..250 {
        if st.telegram.view().bot.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let a = send(
        &app,
        browser(
            "POST",
            "/api/v1/telegram/connect",
            Some(&cookie),
            &pin(Some(PIN)),
        ),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    let code = a.json["pairing"]["code"].as_str().unwrap().to_string();
    tg.says(ME, "trader", &format!("/start {code}"));
    tg.wait_sent(ME, "Connected.", 10).await;
    let chat = store::halts::telegram_chat(&mut db.admin().await)
        .await
        .unwrap()
        .expect("the chat saved");
    assert_eq!((chat.chat_id, chat.name.as_str()), (ME, "@trader"));
    let (action, _, details) = db.audit().await.last().cloned().unwrap();
    assert_eq!(action, "TELEGRAM_CONNECTED");
    assert_eq!(
        details,
        json!({ "username": USER, "via": "dashboard", "chat": "@trader" })
    );

    // The security alert went to the chat, and ops.AlertLog says so.
    tg.wait_sent(ME, "Telegram alerts now go to @trader", 10)
        .await;
    let status = || async {
        db.admin()
            .await
            .simple_query("SELECT TelegramStatus FROM ops.AlertLog WHERE DedupKey = 'security.telegram_chat';")
            .await
            .unwrap()
            .into_row()
            .await
            .unwrap()
            .and_then(|r| r.get::<&str, _>(0).map(str::to_string))
    };
    let t0 = std::time::Instant::now();
    while status().await.as_deref() != Some("SENT") {
        assert!(
            t0.elapsed() < Duration::from_secs(10),
            "{:?}",
            status().await
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // /halt from the chat: by TELEGRAM, naming the chat, for every environment.
    tg.says(ME, "trader", "/halt");
    tg.wait_sent(ME, "Halted every environment", 10).await;
    assert_eq!(
        halt_rows(&db).await.last().unwrap(),
        &(
            "ALL".into(),
            "HALT".into(),
            "TELEGRAM".into(),
            "/halt from Telegram".into()
        )
    );
    let (action, _, details) = db.audit().await.last().cloned().unwrap();
    assert_eq!(action, "HALT");
    assert_eq!(
        details,
        json!({ "chat": "@trader", "via": "telegram", "scope": "ALL" })
    );
    assert_eq!(last_audit_actor(&db).await, ("TELEGRAM".into(), None));

    // The database itself refuses a resume by Telegram.
    let refused = store::halts::record_halt(
        &mut db.admin().await,
        &store::halts::HaltWrite {
            scope: "ALL".into(),
            action: "RESUME".into(),
            actor: "TELEGRAM".into(),
            reason: "no".into(),
            details_json: "{}".into(),
        },
    )
    .await;
    assert!(refused.is_err(), "CK_Halt_TelegramHaltsOnly");
    assert_eq!(halt_rows(&db).await.len(), 2);

    // Resuming ALL with the PIN: Paper stays halted by its own row.
    let a = send(
        &app,
        browser(
            "POST",
            "/api/v1/halts/resume",
            Some(&cookie),
            &json!({ "scope": "all", "pin": PIN }).to_string(),
        ),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    let latest = store::halts::latest_halts(&mut db.admin().await)
        .await
        .unwrap();
    assert_eq!(
        latest
            .iter()
            .map(|h| (h.scope.as_str(), h.action.as_str(), h.actor.as_str()))
            .collect::<Vec<_>>(),
        [("ALL", "RESUME", "USER"), ("PAPER", "HALT", "USER")]
    );

    // After a restart: the halts and the chat come back from the rows, and the chat's commands still work.
    looping.abort();
    telegram.abort();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let again = start();
    let looping = tokio::spawn(api::alerts::run(again.clone()));
    let telegram = tokio::spawn(api::telegram::run(again.clone()));
    eventually(15, "the halts loaded", || again.halts.loaded()).await;
    let h = again.halts.current();
    assert!(h.halted(ops::health::Env::Paper));
    assert!(!h.halted(ops::health::Env::Virtual));
    let before = tg.sent().len();
    tg.says(ME, "trader", "/status");
    let s = tg
        .wait_sent(ME, "Paper: halted from the dashboard", 10)
        .await;
    assert!(s.contains("Virtual: entries"), "{s}");
    assert_eq!(tg.sent().len(), before + 1);

    // Disconnecting forgets the chat and keeps every other setting.
    let app = api::router(again.clone(), true);
    let cookie = signed_in(&app).await;
    let a = send(
        &app,
        browser("DELETE", "/api/v1/telegram", Some(&cookie), &pin(Some(PIN))),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert!(
        store::halts::telegram_chat(&mut db.admin().await)
            .await
            .unwrap()
            .is_none()
    );
    let (action, _, details) = db.audit().await.last().cloned().unwrap();
    assert_eq!(action, "TELEGRAM_DISCONNECTED");
    assert_eq!(
        details,
        json!({ "username": USER, "via": "dashboard", "chat": null })
    );
    let rows: Vec<serde_json::Value> = db
        .admin()
        .await
        .simple_query(
            "SELECT SettingsJson FROM ops.SettingsVersion WHERE Scope = 'GLOBAL' ORDER BY Seq;",
        )
        .await
        .unwrap()
        .into_first_result()
        .await
        .unwrap()
        .iter()
        .map(|r| serde_json::from_str(r.get::<&str, _>(0).unwrap()).unwrap())
        .collect();
    assert_eq!(
        rows.len(),
        3,
        "the one before, one to connect, one to disconnect"
    );
    assert_eq!(rows[1]["displayTimezone"], "America/Toronto");
    assert_eq!(rows[1]["telegram"]["chatId"], ME.to_string());
    assert_eq!(rows[2], json!({ "displayTimezone": "America/Toronto" }));
    looping.abort();
    telegram.abort();
    drop(dir);
    db.drop_db().await;
}

const SCANNER_FIXTURES: &str = "
DECLARE @today DATE = CAST(SYSUTCDATETIME() AT TIME ZONE 'UTC' AT TIME ZONE 'Eastern Standard Time' AS DATE);
INSERT trd.ScannerSuggestion (SuggestionId, BotId, Env, TradingDate, InstrumentId, ScanCode, ScanRank, MetricsJson, Reason)
VALUES
 ('00000000-0000-0000-0005-000000000001', '00000000-0000-0000-0003-000000000001', 'VIRTUAL', @today,
  '00000000-0000-0000-0001-000000000001', 'HOT_BY_VOLUME', 1, N'{\"atrPct\":\"2.1\",\"earnDays\":-1}', N'Hot by volume #1'),
 ('00000000-0000-0000-0005-000000000002', '00000000-0000-0000-0003-000000000001', 'VIRTUAL', @today,
  '00000000-0000-0000-0001-000000000004', 'TOP_PERC_GAIN', 2, NULL, N'Top % gain #4'),
 ('00000000-0000-0000-0005-000000000003', '00000000-0000-0000-0003-000000000002', 'PAPER', @today,
  '00000000-0000-0000-0001-000000000002', 'HOT_BY_VOLUME', 1, NULL, N'Hot by volume #2'),
 ('00000000-0000-0000-0005-000000000004', '00000000-0000-0000-0003-000000000002', 'PAPER', DATEADD(DAY, -1, @today),
  '00000000-0000-0000-0001-000000000004', 'TOP_PERC_GAIN', 1, NULL, N'Yesterday''s, never decided');";

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn the_scanner_earnings_and_corporate_action_routes_on_real_rows_as_the_service() {
    let db = TestDb::create("scanner").await;
    let mut admin = db.admin().await;
    batch(&mut admin, FIXTURES).await;
    batch(&mut admin, STOCK_FIXTURES).await;
    batch(&mut admin, SCANNER_FIXTURES).await;
    drop(admin);
    let (p, n) = hashes();
    store::tables::create_user(&mut db.admin().await, USER, p, n)
        .await
        .unwrap();
    let pool = db.engine_pool().await;
    let st = api::Api::new(SqlBackend::new(pool.clone()), config());
    let c = signed_in(&api::router(st.clone(), true)).await;
    let fresh = || {
        let mut f = api::Api::new(SqlBackend::new(pool.clone()), config());
        f.sessions = st.sessions.clone();
        api::router(f, true)
    };
    let call = |method: &'static str, uri: String, body: String| {
        let (app, c) = (fresh(), c.clone());
        async move { send(&app, browser(method, &uri, Some(&c), &body)).await }
    };
    let s1 = "00000000-0000-0000-0005-000000000001";
    let s2 = "00000000-0000-0000-0005-000000000002";
    let s3 = "00000000-0000-0000-0005-000000000003";
    let s4 = "00000000-0000-0000-0005-000000000004";
    let aapl = "00000000-0000-0000-0001-000000000001";
    let shop = "00000000-0000-0000-0001-000000000002";

    // The list, this environment's only.
    let a = call(
        "GET",
        "/api/v1/env/virtual/scanner/suggestions".into(),
        String::new(),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    let list = a.json["suggestions"].as_array().unwrap();
    assert_eq!(list.len(), 2, "{}", a.text);
    assert_eq!(
        (
            &list[0]["stock"]["symbol"],
            &list[0]["metrics"]["atrPct"],
            &list[1]["metrics"]
        ),
        (
            &serde_json::json!("AAPL"),
            &serde_json::json!("2.1"),
            &serde_json::Value::Null
        )
    );
    assert_eq!(
        (&a.json["universeCount"], &a.json["universeCap"]),
        (&serde_json::json!(0), &serde_json::json!(45))
    );

    // The cap through the settings: 1 stock.
    let settings = call(
        "GET",
        "/api/v1/env/virtual/scanner/settings".into(),
        String::new(),
    )
    .await;
    assert_eq!(settings.status, StatusCode::OK, "{}", settings.text);
    let mut body = settings.json.clone();
    body["universeCap"] = serde_json::json!(1);
    body["minPriceUsd"] = serde_json::json!("7.5");
    let a = call(
        "PUT",
        "/api/v1/env/virtual/scanner/settings".into(),
        body.to_string(),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(
        (&a.json["universeCap"], &a.json["minPriceUsd"]),
        (&serde_json::json!(1), &serde_json::json!("7.5"))
    );
    let paper = call(
        "GET",
        "/api/v1/env/paper/scanner/settings".into(),
        String::new(),
    )
    .await;
    assert_eq!(
        (&paper.json["universeCap"], &paper.json["minPriceUsd"]),
        (&serde_json::json!(1), &serde_json::json!("5"))
    );

    // Approve AAPL for the day; MSFT is then over the cap; Paper's suggestion is Paper's.
    let approve = |s: &'static str, env: &'static str, scope: &'static str| {
        call(
            "POST",
            format!("/api/v1/env/{env}/scanner/suggestions/{s}/approve"),
            format!(r#"{{"scope":"{scope}","canMonitor":true,"canTrade":true}}"#),
        )
    };
    let a = approve(s1, "virtual", "day").await;
    assert_eq!(a.status, StatusCode::CREATED, "{}", a.text);
    assert_eq!(a.json["scope"], "day");
    let a = approve(s1, "virtual", "standing").await;
    assert!(
        a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
        "{}",
        a.text
    );
    assert!(a.text.contains("approved day"), "{}", a.text);
    let a = approve(s2, "virtual", "standing").await;
    assert!(
        a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
        "{}",
        a.text
    );
    assert_eq!(
        a.json["fields"],
        serde_json::json!(["canMonitor"]),
        "{}",
        a.text
    );
    let a = approve(s3, "virtual", "day").await;
    assert!(a.is(StatusCode::CONFLICT, "ENV_MISMATCH"), "{}", a.text);
    let a = call(
        "POST",
        format!("/api/v1/env/paper/scanner/suggestions/{s3}/reject"),
        String::new(),
    )
    .await;
    assert_eq!(a.status, StatusCode::NO_CONTENT, "{}", a.text);
    // Yesterday's suggestion, still pending, can't be approved now: its day has passed in New York.
    let a = approve(s4, "paper", "day").await;
    assert!(
        a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
        "{}",
        a.text
    );
    assert!(a.text.contains("day has passed"), "{}", a.text);
    let a = call(
        "GET",
        "/api/v1/env/virtual/scanner/suggestions".into(),
        String::new(),
    )
    .await;
    assert_eq!(
        (
            &a.json["suggestions"][0]["status"],
            &a.json["universeCount"]
        ),
        (&serde_json::json!("APPROVED_DAY"), &serde_json::json!(1))
    );
    let a = call("GET", "/api/v1/env/virtual/universe".into(), String::new()).await;
    assert_eq!(a.json["entries"].as_array().unwrap().len(), 1, "{}", a.text);

    // Earnings: yours, then withdrawn.
    let soon = (chrono::Utc::now()
        .with_timezone(&chrono_tz::America::New_York)
        .date_naive()
        + chrono::Duration::days(3))
    .to_string();
    let a = call(
        "POST",
        "/api/v1/earnings".into(),
        format!(r#"{{"instrumentId":"{aapl}","date":"{soon}","timing":"AMC"}}"#),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(
        (&a.json["source"], &a.json["timing"]),
        (&serde_json::json!("MANUAL"), &serde_json::json!("AMC"))
    );
    let a = call(
        "GET",
        format!("/api/v1/earnings?instrumentId={aapl}"),
        String::new(),
    )
    .await;
    assert_eq!(a.json["dates"].as_array().unwrap().len(), 1, "{}", a.text);
    assert_eq!(a.json["lastFetchUtc"], serde_json::Value::Null);
    let a = call(
        "POST",
        "/api/v1/earnings".into(),
        r#"{"instrumentId":"00000000-0000-0000-0001-000000000099","date":"2099-01-01","timing":"BMO"}"#.into(),
    )
    .await;
    assert!(a.is(StatusCode::NOT_FOUND, "NOT_FOUND"), "{}", a.text);
    let a = call(
        "DELETE",
        format!("/api/v1/earnings/{aapl}/{soon}"),
        String::new(),
    )
    .await;
    assert_eq!(a.status, StatusCode::NO_CONTENT, "{}", a.text);
    let a = call("GET", "/api/v1/earnings".into(), String::new()).await;
    assert_eq!(a.json["dates"], serde_json::json!([]), "{}", a.text);
    let a = call(
        "DELETE",
        format!("/api/v1/earnings/{aapl}/{soon}"),
        String::new(),
    )
    .await;
    assert!(a.is(StatusCode::NOT_FOUND, "NOT_FOUND"), "{}", a.text);

    // Corporate actions.
    let a = call(
        "POST",
        "/api/v1/corporate-actions".into(),
        format!(
            r#"{{"instrumentId":"{shop}","kind":"SPLIT","exDate":"2027-01-11","splitRatio":"10"}}"#
        ),
    )
    .await;
    assert_eq!(a.status, StatusCode::CREATED, "{}", a.text);
    assert_eq!(a.json["splitRatio"], "10");
    let a = call(
        "POST",
        "/api/v1/corporate-actions".into(),
        format!(
            r#"{{"instrumentId":"{aapl}","kind":"DIVIDEND","exDate":"2027-02-08","payDate":"2027-02-12","cashPerShare":"0.27","currency":"USD"}}"#
        ),
    )
    .await;
    assert_eq!(a.status, StatusCode::CREATED, "{}", a.text);
    assert_eq!(a.json["cashPerShare"], "0.27");
    let a = call(
        "POST",
        "/api/v1/corporate-actions".into(),
        format!(
            r#"{{"instrumentId":"{shop}","kind":"SPLIT","exDate":"2027-01-11","splitRatio":"2"}}"#
        ),
    )
    .await;
    assert!(
        a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
        "{}",
        a.text
    );
    let a = call(
        "GET",
        "/api/v1/corporate-actions?from=2027-02-01".into(),
        String::new(),
    )
    .await;
    assert_eq!(a.json.as_array().unwrap().len(), 1, "{}", a.text);
    assert_eq!(a.json[0]["kind"], "DIVIDEND");

    // Each change, audited by the service in the same transaction, and the chain whole.
    let actions: Vec<String> = db
        .admin()
        .await
        .simple_query("SELECT Action FROM ops.AuditLog WHERE Action NOT IN ('SIGN_IN', 'USER_CREATED') ORDER BY Seq")
        .await
        .unwrap()
        .into_first_result()
        .await
        .unwrap()
        .iter()
        .map(|r| r.get::<&str, _>(0).unwrap().to_string())
        .collect();
    assert_eq!(
        actions,
        [
            "SCANNER_SETTINGS_CHANGED",
            "UNIVERSE_CAP_CHANGED",
            "UNIVERSE_APPROVED",
            "SCANNER_REJECTED",
            "EARNINGS_ENTERED",
            "EARNINGS_WITHDRAWN",
            "CORPORATE_ACTION_RECORDED",
            "CORPORATE_ACTION_RECORDED",
        ]
    );
    let a = call("POST", "/api/v1/audit/verify".into(), String::new()).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json["firstBadSeq"], serde_json::Value::Null, "{}", a.text);
    db.drop_db().await;
}

const PROMOTION_WORLD: &str = "
SET NOCOUNT ON;
DECLARE @av UNIQUEIDENTIFIER = '00000000-0000-0000-0002-000000000001', @ap UNIQUEIDENTIFIER = '00000000-0000-0000-0002-000000000002',
        @bv UNIQUEIDENTIFIER = '00000000-0000-0000-0003-000000000001', @i1 UNIQUEIDENTIFIER = '00000000-0000-0000-0001-000000000001',
        @s UNIQUEIDENTIFIER = '00000000-0000-0000-0004-000000000001';
INSERT ref.Instrument (InstrumentId, Symbol, PrimaryExchange, Currency, IbkrConId, Name, MinTick) VALUES
 (@i1, 'AAPL', 'NASDAQ', 'USD', 265598, N'Apple Inc', 0.01);
INSERT ref.Strategy (StrategyId, Code, Version, Horizon, Description, EnvelopeJson, DefaultParamsJson, CodeHash, CreatedUtc) VALUES
 (@s, 'ORB', 1, 'INTRADAY', N'Opening range breakout', N'{}', N'{\"or_minutes\":15}', HASHBYTES('SHA2_256', 'orb-v1'), '2026-11-10T00:00:00');
INSERT trd.Account (AccountId, Env, Name, BrokerAccountCode, StartingCapital, CreatedUtc) VALUES
 (@av, 'VIRTUAL', N'Virtual', NULL, 10000, '2026-11-01T00:00:00'), (@ap, 'PAPER', N'Paper', 'DU1234567', NULL, '2026-11-01T00:00:00');
INSERT trd.Bot (BotId, AccountId, Env, Name, CreatedUtc) VALUES (@bv, @av, 'VIRTUAL', N'Momentum', '2026-11-01T00:00:00');
INSERT trd.StrategyAssignment (BotId, Env, InstrumentId, StrategyId, ParamsJson, Source) VALUES
 (@bv, 'VIRTUAL', @i1, @s, N'{\"or_minutes\":5}', 'USER');
INSERT trd.UniverseEntry (BotId, Env, InstrumentId, Scope, TradingDate, CanMonitor, CanTrade, RevokedUtc) VALUES
 (@bv, 'VIRTUAL', @i1, 'STANDING', NULL, 1, 1, NULL);";

async fn count(db: &TestDb, sql: &str) -> i32 {
    db.admin()
        .await
        .simple_query(sql)
        .await
        .unwrap()
        .into_row()
        .await
        .unwrap()
        .unwrap()
        .get(0)
        .unwrap()
}

/// B63 on real rows, through the service's own login: the check reads its evidence, a blocked promotion writes
/// nothing, and the write commits once with its bot, its record and its audit row.
#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn the_promotion_check_and_its_record_on_real_rows_as_the_service() {
    use api::backend::{Backend, Promoted, PromotionWrite};
    use api::types::Env;
    use uuid::Uuid;

    let db = TestDb::create("promote").await;
    batch(&mut db.admin().await, PROMOTION_WORLD).await;
    let (st, app) = with_user(&db).await;
    let c = signed_in(&app).await;
    let (av, ap, bv) = (
        "00000000-0000-0000-0002-000000000001",
        "00000000-0000-0000-0002-000000000002",
        "00000000-0000-0000-0003-000000000001",
    );
    const WRITTEN: &str = "SELECT (SELECT COUNT(*) FROM trd.Promotion) + (SELECT COUNT(*) FROM trd.Bot WHERE Env = 'PAPER')
        + (SELECT COUNT(*) FROM ops.AuditLog WHERE Action = 'BOT_PROMOTED');";

    // The check finds the bot and where it would go, and says no: a new bot has no sessions and no trades.
    let a = send(
        &app,
        browser("GET", "/api/v1/promotions/check?from=virtual", Some(&c), ""),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json["bot"]["botId"], bv, "{}", a.text);
    assert_eq!(a.json["targets"][0]["accountId"], ap, "{}", a.text);
    assert_eq!(a.json["problems"], serde_json::json!([]), "{}", a.text);
    assert_eq!(a.json["allowed"], false, "{}", a.text);
    let items = a.json["items"].as_array().unwrap();
    let state = |id: &str| {
        items
            .iter()
            .find(|i| i["id"] == id)
            .unwrap_or_else(|| panic!("no item {id}: {}", a.text))["passed"]
            .clone()
    };
    assert_eq!(state("C1"), true, "the audit chain is whole: {}", a.text);
    assert_eq!(state("C2"), true, "no open difference: {}", a.text);
    assert_eq!(state("V1"), false, "no sessions yet: {}", a.text);

    // Paper has no bot to promote onward, and says so rather than failing.
    let a = send(
        &app,
        browser("GET", "/api/v1/promotions/check?from=paper", Some(&c), ""),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json["allowed"], false);

    // Blocked through the route: 409, and nothing written.
    let a = send(
        &app,
        browser(
            "POST",
            "/api/v1/promotions",
            Some(&c),
            &format!(r#"{{"from":"virtual","pin":"{PIN}"}}"#),
        ),
    )
    .await;
    assert_eq!(a.status, StatusCode::CONFLICT, "{}", a.text);
    assert_eq!(count(&db, WRITTEN).await, 0);

    // The same write, straight at the backend. A judge that says no inside the transaction: rolled back.
    let w = PromotionWrite {
        username: USER.into(),
        from: Env::Virtual,
        to: Env::Paper,
        bot_id: Uuid::parse_str(bv).unwrap(),
        account_id: Uuid::parse_str(av).unwrap(),
        to_account_id: Uuid::parse_str(ap).unwrap(),
        bot_name: "Momentum".into(),
        note: Some("first try".into()),
    };
    let r = st.backend.promote(&w, &|_| None).await.unwrap();
    let Promoted::Blocked(f) = r else {
        panic!("not blocked: {r:?}")
    };
    assert!(f.trips.is_empty());
    assert_eq!(f.open_recon_diffs, 0);
    assert_eq!(count(&db, WRITTEN).await, 0);

    // A difference that opens between the check and the row: the database's own refusal, and nothing written.
    batch(
        &mut db.admin().await,
        &format!(
            "DECLARE @run UNIQUEIDENTIFIER = NEWID();
             INSERT trd.ReconciliationRun (RunId, AccountId, Env, TriggerType, StartedUtc) VALUES (@run, '{av}', 'VIRTUAL', 'PERIODIC', SYSUTCDATETIME());
             INSERT trd.ReconciliationDiff (DiffId, RunId, Kind, Expected, Actual) VALUES ('00000000-0000-0000-0009-000000000001', @run, 'CASH', N'1', N'2');"
        ),
    )
    .await;
    let r = st
        .backend
        .promote(&w, &|_| Some(r#"{"allowed":true}"#.into()))
        .await
        .unwrap();
    assert_eq!(r, Promoted::OpenDifference);
    assert_eq!(count(&db, WRITTEN).await, 0);
    batch(
        &mut db.admin().await,
        "UPDATE trd.ReconciliationDiff SET ResolvedUtc = SYSUTCDATETIME(), Resolution = N'test' WHERE ResolvedUtc IS NULL;",
    )
    .await;

    // A judge that says yes: the bot, its copies, the record and the audit row, committed.
    let r = st
        .backend
        .promote(&w, &|_| Some(r#"{"allowed":true}"#.into()))
        .await
        .unwrap();
    let Promoted::Done {
        bot_id,
        assignments,
        universe_entries,
        ..
    } = r
    else {
        panic!("not done: {r:?}")
    };
    assert_eq!((assignments, universe_entries), (1, 1));
    assert_eq!(count(&db, WRITTEN).await, 3);
    assert_eq!(
        count(
            &db,
            &format!(
                "SELECT COUNT(*) FROM trd.Bot b JOIN trd.Promotion p ON p.ToBotId = b.BotId
                 WHERE b.BotId = '{bot_id}' AND b.Env = 'PAPER' AND b.Status = 'CREATED' AND b.AccountId = '{ap}'
                   AND b.PromotedFromBotId = '{bv}' AND p.FromBotId = '{bv}' AND p.GateResultsJson = N'{{\"allowed\":true}}'
                   AND p.Note = N'first try';"
            )
        )
        .await,
        1
    );
    let (first_bad, _) = store::tables::verify_audit_chain(&mut db.admin().await)
        .await
        .unwrap();
    assert_eq!(first_bad, None);

    // Once: a second write is refused, and the check says why.
    let r = st
        .backend
        .promote(&w, &|_| Some(r#"{"allowed":true}"#.into()))
        .await
        .unwrap();
    assert_eq!(r, Promoted::AlreadyPromoted);
    assert_eq!(count(&db, WRITTEN).await, 3);
    let a = send(
        &app,
        browser("GET", "/api/v1/promotions/check?from=virtual", Some(&c), ""),
    )
    .await;
    assert_eq!(
        a.json["problems"],
        serde_json::json!(["This bot was promoted to Paper already."]),
        "{}",
        a.text
    );
    // And the Paper bot is now there to be checked for Live.
    let a = send(
        &app,
        browser("GET", "/api/v1/promotions/check?from=paper", Some(&c), ""),
    )
    .await;
    assert_eq!(a.json["bot"]["botId"], bot_id.to_string(), "{}", a.text);
    assert_eq!(a.json["allowed"], false);
    db.drop_db().await;
}

/// The test market's AAPL and MSFT bars as rows of `md.Bar1m` and `md.BarDaily`, a thousand rows a statement.
fn market_rows(m: &common::market::Market) -> Vec<String> {
    let id = |s: &str| match s {
        "AAPL" => "00000000-0000-0000-0001-000000000001",
        _ => "00000000-0000-0000-0001-000000000003",
    };
    let (mut minutes, mut daily) = (Vec::new(), Vec::new());
    for s in ["AAPL", "MSFT"] {
        for b in &m.minutes[s] {
            minutes.push(format!(
                "('{}', '{}', {}, {}, {}, {}, {}, 'IBKR_HIST', 'HISTORICAL')",
                id(s),
                b.start.format("%Y-%m-%dT%H:%M:%S"),
                b.open,
                b.high,
                b.low,
                b.close,
                b.volume
            ));
        }
        for (date, b) in &m.daily[s] {
            daily.push(format!(
                "('{}', '{date}', {}, {}, {}, {}, {}, 'IBKR_HIST')",
                id(s),
                b.open,
                b.high,
                b.low,
                b.close,
                b.volume
            ));
        }
    }
    let mut out = Vec::new();
    for chunk in minutes.chunks(1000) {
        out.push(format!(
            "INSERT md.Bar1m (InstrumentId, BarStartUtc, [Open], High, Low, [Close], Volume, Source, PriceLabel) VALUES {};",
            chunk.join(",")
        ));
    }
    for chunk in daily.chunks(1000) {
        out.push(format!(
            "INSERT md.BarDaily (InstrumentId, TradingDate, [Open], High, Low, [Close], Volume, Source) VALUES {};",
            chunk.join(",")
        ));
    }
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn a_backtest_on_real_rows_is_the_same_as_in_memory_and_writes_nothing() {
    use common::market;
    let db = TestDb::create("backtest").await;
    let (trades, days) = (journal_trades(), journal_days());
    let m = market::market();
    let mut admin = db.admin().await;
    batch(&mut admin, FIXTURES).await;
    batch(&mut admin, &journal_fixtures(&trades, &days)).await;
    for sql in market_rows(&m) {
        batch(&mut admin, &sql).await;
    }
    drop(admin);
    let (p, n) = hashes();
    store::tables::create_user(&mut db.admin().await, USER, p, n)
        .await
        .unwrap();
    let sql = api::Api::new(SqlBackend::new(db.engine_pool().await), config());
    let sql_app = api::router(sql.clone(), true);
    let sql_cookie = signed_in(&sql_app).await;
    let (memory, b) = setup();
    market::store(&b, &m);
    b.0.lock().unwrap().trades = trades.clone();
    let memory_app = app(&memory);
    let memory_cookie = signed_in(&memory_app).await;

    let rows =
        "SELECT (SELECT COUNT(*) FROM trd.Trade) + (SELECT COUNT(*) FROM trd.OrderIntent) * 1000
        + (SELECT COUNT(*) FROM md.Bar1m) * 10000";
    let audit = "SELECT COUNT(*) FROM ops.AuditLog";
    let (rows_before, audit_before) = (count(&db, rows).await, count(&db, audit).await);

    let run_days = market::run_dates();
    let body = market::request(&["AAPL", "MSFT"], run_days[0], run_days[4]).to_string();
    let on_sql = send(
        &sql_app,
        browser("POST", "/api/v1/backtests", Some(&sql_cookie), &body),
    )
    .await;
    assert_eq!(on_sql.status, StatusCode::OK, "{}", on_sql.text);
    let in_memory = send(
        &memory_app,
        browser("POST", "/api/v1/backtests", Some(&memory_cookie), &body),
    )
    .await;
    assert_eq!(in_memory.status, StatusCode::OK, "{}", in_memory.text);
    assert_eq!(on_sql.json, in_memory.json);
    // It traded, read every bar, and found the journals' trades of the same strategy versions.
    assert!(!on_sql.json["trades"].as_array().unwrap().is_empty());
    for s in on_sql.json["stocks"].as_array().unwrap() {
        assert_eq!(
            (&s["bars"], &s["dailyBars"]),
            (&serde_json::json!(1950), &serde_json::json!(60)),
            "{s}"
        );
    }
    let orb = &on_sql.json["comparison"][0];
    assert_eq!(orb["strategy"], "ORB");
    let journal_orb = |env: api::types::Env| {
        trades
            .iter()
            .filter(|t| {
                t.env == env
                    && t.strategy.as_deref() == Some("ORB")
                    && t.strategy_version == Some(1)
            })
            .count()
    };
    assert_eq!(
        orb["virtual"]["stats"]["totals"]["trades"],
        serde_json::json!(journal_orb(api::types::Env::Virtual))
    );
    assert_eq!(
        orb["paper"]["stats"]["totals"]["trades"],
        serde_json::json!(journal_orb(api::types::Env::Paper))
    );
    assert!(
        journal_orb(api::types::Env::Virtual) > 0,
        "the fixtures must have some"
    );
    // Nothing written but the sign-in's own audit row, which was there before the run.
    assert_eq!(count(&db, rows).await, rows_before);
    assert_eq!(count(&db, audit).await, audit_before);

    // A stock that isn't in ref.Instrument is refused; so is a range with no stored bars.
    let mut other = market::request(&["AAPL"], run_days[0], run_days[4]);
    other["stocks"][0]["symbol"] = serde_json::json!("TSLA");
    let a = send(
        &sql_app,
        browser(
            "POST",
            "/api/v1/backtests",
            Some(&sql_cookie),
            &other.to_string(),
        ),
    )
    .await;
    assert!(
        a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
        "{}",
        a.text
    );
    let empty = market::request(
        &["AAPL"],
        chrono::NaiveDate::from_ymd_opt(2026, 9, 14).unwrap(),
        chrono::NaiveDate::from_ymd_opt(2026, 9, 18).unwrap(),
    );
    let a = send(
        &sql_app,
        browser(
            "POST",
            "/api/v1/backtests",
            Some(&sql_cookie),
            &empty.to_string(),
        ),
    )
    .await;
    assert!(
        a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
        "{}",
        a.text
    );
    db.drop_db().await;
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn the_calibration_report_on_real_rows_keeps_paper_and_live_apart() {
    let db = TestDb::create("calib").await;
    batch(&mut db.admin().await, FIXTURES).await;
    // Paper's one order: predicted 10 shares at 231.40, 300 ms after the send; IBKR filled 10 at 231.45, 420 ms
    // after it, and acknowledged it after 280 ms. So: 120 ms late, 0.05 a share worse, 0.50 USD.
    // Live's one order: nothing predicted, IBKR filled 4. Its row was written a week later.
    batch(
        &mut db.admin().await,
        "INSERT trd.SimShadow (IntentId, Env, SimModelVersion, PredictedFirstFillUtc, PredictedQty, PredictedAvgPrice, PredictedBasis,
            ActualFirstFillUtc, ActualQty, ActualAvgPrice, CreatedUtc) VALUES
 ('00000000-0000-0000-0007-000000000002', 'PAPER', 'sim-2', '2026-12-02T15:00:00.300', 10, 231.40, 'Marketable',
  '2026-12-02T15:00:00.420', 10, 231.45, '2026-12-02T15:00:06'),
 ('00000000-0000-0000-0007-000000000003', 'LIVE', 'sim-2', NULL, 0, NULL, NULL, '2026-12-09T15:00:01', 4, 231.50, '2026-12-09T15:00:06');
INSERT trd.OrderEvent (IntentId, Env, EventType, Source, EventUtc) VALUES
 ('00000000-0000-0000-0007-000000000002', 'PAPER', 'SUBMIT_REQUESTED', 'SYSTEM', '2026-12-02T15:00:00.000'),
 ('00000000-0000-0000-0007-000000000002', 'PAPER', 'ACKNOWLEDGED', 'BROKER', '2026-12-02T15:00:00.280'),
 ('00000000-0000-0000-0007-000000000003', 'LIVE', 'SUBMIT_REQUESTED', 'SYSTEM', '2026-12-09T15:00:00.000'),
 ('00000000-0000-0000-0007-000000000003', 'LIVE', 'ACKNOWLEDGED', 'BROKER', '2026-12-09T15:00:00.090');",
    )
    .await;
    let (_, app) = with_user(&db).await;
    let c = signed_in(&app).await;
    let get = |uri: &'static str| {
        let (app, c) = (app.clone(), c.clone());
        async move { send(&app, browser("GET", uri, Some(&c), "")).await }
    };
    let spread =
        |n: u32, v: &str| serde_json::json!({ "count": n, "median": v, "min": v, "max": v });

    let a = get("/api/v1/env/paper/calibration?to=2026-12-04").await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(
        (&a.json["env"], &a.json["from"], &a.json["to"]),
        (
            &serde_json::json!("paper"),
            &serde_json::json!("2026-11-28"),
            &serde_json::json!("2026-12-04")
        )
    );
    assert_eq!(
        a.json["versions"].as_array().unwrap().len(),
        1,
        "{}",
        a.text
    );
    let v = &a.json["versions"][0];
    assert_eq!(
        (&v["orders"], &v["both"], &v["current"]),
        (
            &serde_json::json!(1),
            &serde_json::json!(1),
            &serde_json::json!(true)
        )
    );
    assert_eq!(v["lateMs"], spread(1, "120"));
    assert_eq!(v["worsePerShare"], spread(1, "0.05"));
    assert_eq!(v["worseUsd"], "0.50");
    assert_eq!(
        (&v["predictedShares"], &v["actualShares"]),
        (&serde_json::json!("10"), &serde_json::json!("10"))
    );
    assert_eq!(v["byBasis"][0]["basis"], "Marketable");
    assert_eq!(a.json["arrival"]["measured"], spread(1, "280"));

    // Live that week: nothing. Live the week after: its own order and acknowledgement, and none of Paper's.
    let a = get("/api/v1/env/live/calibration?to=2026-12-04").await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json["versions"], serde_json::json!([]));
    assert_eq!(a.json["arrival"]["measured"], serde_json::Value::Null);
    let a = get("/api/v1/env/live/calibration?to=2026-12-11").await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    let v = &a.json["versions"][0];
    assert_eq!(
        (&v["orders"], &v["brokerOnly"], &v["actualShares"]),
        (
            &serde_json::json!(1),
            &serde_json::json!(1),
            &serde_json::json!("4")
        )
    );
    assert_eq!(a.json["arrival"]["measured"], spread(1, "90"));
    let a = get("/api/v1/env/paper/calibration?to=2026-12-11").await;
    assert_eq!(a.json["versions"], serde_json::json!([]), "{}", a.text);

    // With no date it is the week ending today.
    let a = get("/api/v1/env/paper/calibration").await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json["to"], a.json["today"]);
    db.drop_db().await;
}

/// The reconciliation screen on real rows, through the service's own login: it reads the account, its checks,
/// its open differences and your shares, and resolving a difference and marking shares each write their row with
/// its audit row.
#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn the_reconciliation_screen_on_real_rows_as_the_service() {
    use serde_json::json;
    let db = TestDb::create("reconscreen").await;
    let mut admin = db.admin().await;
    batch(&mut admin, PROMOTION_WORLD).await;
    batch(
        &mut admin,
        "DECLARE @ap UNIQUEIDENTIFIER = '00000000-0000-0000-0002-000000000002';
         INSERT trd.ReconciliationRun (RunId, AccountId, Env, TriggerType, StartedUtc, FinishedUtc, Result, DiffCount) VALUES
          ('00000000-0000-0000-0008-000000000001', @ap, 'PAPER', 'STARTUP', '2026-12-03T14:00:00', '2026-12-03T14:00:01', 'OK', 0),
          ('00000000-0000-0000-0008-000000000002', @ap, 'PAPER', 'PERIODIC', '2026-12-03T14:05:00', '2026-12-03T14:05:02', 'MISMATCH', 1);
         INSERT trd.ReconciliationDiff (DiffId, RunId, Kind, InstrumentId, Expected, Actual) VALUES
          ('00000000-0000-0000-0009-0000000000aa', '00000000-0000-0000-0008-000000000002', 'POSITION',
           '00000000-0000-0000-0001-000000000001', N'10 shares', N'8 shares');",
    )
    .await;
    let (st, app) = with_user(&db).await;
    let c = signed_in(&app).await;
    const BASE: &str = "/api/v1/env/paper/reconciliation";
    let post = |path: &'static str, body: serde_json::Value| {
        let (app, c) = (app.clone(), c.clone());
        async move {
            send(
                &app,
                browser(
                    "POST",
                    &format!("{BASE}{path}"),
                    Some(&c),
                    &body.to_string(),
                ),
            )
            .await
        }
    };

    let a = send(&app, browser("GET", BASE, Some(&c), "")).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json["account"]["name"], "Paper");
    assert_eq!(
        a.json["account"]["accountId"],
        "00000000-0000-0000-0002-000000000002"
    );
    assert_eq!(a.json["running"], false);
    let open: Vec<_> = a.json["differences"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["diffId"] == "00000000-0000-0000-0009-0000000000aa")
        .collect();
    assert_eq!(open.len(), 1, "{}", a.text);
    assert_eq!(open[0]["kind"], "POSITION");
    assert_eq!(open[0]["symbol"], "AAPL");
    assert_eq!(open[0]["expected"], "10 shares");
    assert_eq!(open[0]["foundUtc"], "2026-12-03T14:05:00Z");
    let before = a.json["differences"].as_array().unwrap().len();
    let checks = a.json["checks"].as_array().unwrap();
    assert_eq!(
        checks[0],
        json!({
            "runId": "00000000-0000-0000-0008-000000000002", "trigger": "PERIODIC",
            "startedUtc": "2026-12-03T14:05:00Z", "finishedUtc": "2026-12-03T14:05:02Z",
            "result": "MISMATCH", "diffCount": 1
        })
    );
    assert_eq!(checks[1]["trigger"], "STARTUP");
    assert_eq!(a.json["holdings"], json!([]));

    // Live has no account in this database.
    let a = send(
        &app,
        browser("GET", "/api/v1/env/live/reconciliation", Some(&c), ""),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json["account"], serde_json::Value::Null);

    // Resolve the difference: gone from the open ones, kept with what you wrote, audited once.
    let path = "/differences/00000000-0000-0000-0009-0000000000aa/resolve";
    let a = post(path, json!({ "pin": "000000", "note": "sold by hand" })).await;
    assert!(a.is(StatusCode::FORBIDDEN, "PIN_INVALID"), "{}", a.text);
    let a = post(path, json!({ "pin": PIN, "note": "sold by hand" })).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json["differences"].as_array().unwrap().len(), before - 1);
    let a = post(path, json!({ "pin": PIN, "note": "again" })).await;
    assert!(a.is(StatusCode::NOT_FOUND, "NOT_FOUND"), "{}", a.text);
    let n: i32 = admin
        .query(
            "SELECT COUNT(*) FROM trd.ReconciliationDiff AS d JOIN ops.AuditLog AS a ON a.EntityId = d.DiffId
             WHERE d.Resolution = N'sold by hand' AND d.ResolvedUtc IS NOT NULL AND a.Action = 'RECON_DIFF_RESOLVED'
               AND a.Actor = 'USER' AND a.Env = 'PAPER' AND JSON_VALUE(a.DetailsJson, '$.username') = @P1;",
            &[&USER],
        )
        .await
        .unwrap()
        .into_row()
        .await
        .unwrap()
        .unwrap()
        .get(0)
        .unwrap();
    assert_eq!(n, 1);

    // Mark shares as yours, then none.
    let a = post(
        "/holdings",
        json!({ "pin": PIN, "symbol": "zzzz", "qty": "3" }),
    )
    .await;
    assert!(
        a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
        "{}",
        a.text
    );
    let a = post(
        "/holdings",
        json!({ "pin": PIN, "symbol": "aapl", "qty": "3.5", "note": "mine" }),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    let held = a.json["holdings"].as_array().unwrap();
    assert_eq!(held.len(), 1);
    assert_eq!(held[0]["symbol"], "AAPL");
    assert_eq!(
        held[0]["qty"].as_str().unwrap().parse::<f64>().unwrap(),
        3.5
    );
    assert_eq!(held[0]["markedBy"], USER);
    assert_eq!(held[0]["note"], "mine");
    let a = send(
        &app,
        browser(
            "POST",
            "/api/v1/env/live/reconciliation/holdings",
            Some(&c),
            &json!({ "pin": PIN, "symbol": "AAPL", "qty": "1" }).to_string(),
        ),
    )
    .await;
    assert!(a.is(StatusCode::NOT_FOUND, "NOT_FOUND"), "{}", a.text);
    let a = post(
        "/holdings",
        json!({ "pin": PIN, "symbol": "AAPL", "qty": "0" }),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json["holdings"], json!([]));
    let n: i32 = admin
        .query(
            "SELECT (SELECT COUNT(*) FROM trd.ManualHolding) * 10 + (SELECT COUNT(*) FROM ops.AuditLog WHERE Action = 'SHARES_MARKED_YOURS');",
            &[],
        )
        .await
        .unwrap()
        .into_row()
        .await
        .unwrap()
        .unwrap()
        .get(0)
        .unwrap();
    assert_eq!(n, 22, "two rows, each with its audit row");

    // What the trading day carries out in memory is audited here, as the service, before the day hears of it.
    let mut day = st.desks.paper.listen();
    st.desks.paper.publish(api::recon::DeskState {
        running: true,
        blocked_by_your_orders: vec!["AAPL".into()],
        ..Default::default()
    });
    for (path, body) in [
        ("/cash", json!({ "pin": PIN })),
        (
            "/order-block/clear",
            json!({ "pin": PIN, "symbol": "AAPL" }),
        ),
        ("/resume", json!({ "pin": PIN })),
    ] {
        let a = post(path, body).await;
        assert_eq!(a.status, StatusCode::OK, "{path}: {}", a.text);
        assert!(day.try_recv().is_ok(), "{path}");
    }
    let rows = admin
        .query(
            "SELECT Action + ':' + ISNULL(JSON_VALUE(DetailsJson, '$.symbol'), '-') FROM ops.AuditLog
             WHERE EntityType = 'Reconciliation' AND Actor = 'USER' AND Env = 'PAPER'
               AND JSON_VALUE(DetailsJson, '$.username') = @P1 ORDER BY Seq;",
            &[&USER],
        )
        .await
        .unwrap()
        .into_first_result()
        .await
        .unwrap();
    let rows: Vec<String> = rows
        .iter()
        .map(|r| r.get::<&str, _>(0).unwrap().to_string())
        .collect();
    assert_eq!(
        rows,
        [
            "RECON_CASH_TAKEN:-",
            "ORDER_BLOCK_CLEARED:AAPL",
            "RECON_RESUMED:-"
        ]
    );

    // The hold panel's clear is audited the same way, against the bot, in Virtual too.
    let mut virt = st.desks.simulated.listen();
    st.desks.simulated.publish(api::recon::DeskState {
        running: true,
        holds: vec!["DRAWDOWN".into()],
        ..Default::default()
    });
    let a = send(
        &app,
        browser(
            "POST",
            "/api/v1/env/virtual/holds/clear",
            Some(&c),
            &json!({ "pin": PIN, "hold": "DRAWDOWN" }).to_string(),
        ),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert!(virt.try_recv().is_ok());
    let rows = admin
        .query(
            "SELECT Env + ':' + EntityType + ':' + JSON_VALUE(DetailsJson, '$.hold') FROM ops.AuditLog
             WHERE Action = 'HOLD_CLEARED' AND Actor = 'USER' AND JSON_VALUE(DetailsJson, '$.username') = @P1;",
            &[&USER],
        )
        .await
        .unwrap()
        .into_first_result()
        .await
        .unwrap();
    let rows: Vec<String> = rows
        .iter()
        .map(|r| r.get::<&str, _>(0).unwrap().to_string())
        .collect();
    assert_eq!(rows, ["VIRTUAL:Bot:DRAWDOWN"]);
    let (bad, _) = store::tables::verify_audit_chain(&mut admin).await.unwrap();
    assert_eq!(bad, None);
    drop(admin);
    db.drop_db().await;
}
