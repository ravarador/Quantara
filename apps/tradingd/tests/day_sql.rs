//! The Virtual day's database ([`tradingd::day_sql::SqlDayStore`]) against a real SQL Server, as the service's
//! `app_engine` role: the account `tradingctl account add-virtual` makes, the approvals, the limits, a stock's
//! history, an AI call's row saved twice, a system event and the bot's state.
//!
//! Ignored by a plain `cargo test`. Run it as the store's SQL Server tests are run:
//!     TRADING_TEST_SQL_LOGIN=sa TRADING_TEST_SQL_PASSWORD=... cargo test -p tradingd --test day_sql -- --ignored
//! or TRADING_TEST_SQL_LOGIN=windows on Windows. The server is 127.0.0.1:1433 unless TRADING_TEST_SQL_HOST and
//! TRADING_TEST_SQL_PORT say otherwise. The test makes its own database and drops it at the end.

use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use domain::{Bar, PriceLabel, Symbol};
use marketdata::{Batch, Sink};
use ports::DailyBar;
use rust_decimal::Decimal;
use std::path::Path;
use std::str::FromStr;
use store::{Login, Settings};
use tradingd::day::{self, DayStore};
use tradingd::day_sql::SqlDayStore;

const AAPL: u128 = 0x0000_0000_0000_0000_0001_0000_0000_0001;
const MSFT: u128 = 0x0000_0000_0000_0000_0001_0000_0000_0002;
const NVDA: u128 = 0x0000_0000_0000_0000_0001_0000_0000_0003;
const SHOP: u128 = 0x0000_0000_0000_0000_0001_0000_0000_0004;

fn d(x: &str) -> Decimal {
    Decimal::from_str(x).unwrap()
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
        application_name: "tradingd-day-tests".into(),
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

async fn text(c: &mut store::Client, sql: &str) -> Vec<String> {
    c.simple_query(sql)
        .await
        .unwrap()
        .into_first_result()
        .await
        .unwrap()
        .iter()
        .map(|r| r.get::<&str, _>(0).unwrap_or_default().to_string())
        .collect()
}

fn guid(id: u128) -> String {
    uuid::Uuid::from_u128(id).to_string()
}

fn day() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, 1).unwrap()
}

fn sessions_before(n: usize) -> Vec<NaiveDate> {
    let cal = calendar::Calendar::nyse();
    let mut out = Vec::new();
    let mut at = day();
    while out.len() < n {
        at = day::previous_session(&cal, at).unwrap();
        out.push(at);
    }
    out.reverse();
    out
}

fn call(id: u128, bot: u128, cost: &str, at: DateTime<Utc>) -> store::ai::CallRow {
    store::ai::CallRow {
        call_id: id,
        bot_id: bot,
        env: "VIRTUAL".into(),
        purpose: "MORNING".into(),
        trigger_note: None,
        model_requested: "claude-opus-5-5".into(),
        model_returned: Some("claude-opus-5-5".into()),
        effort: "medium".into(),
        request_hash: [7u8; 32],
        input_tokens: Some(2000),
        output_tokens: Some(1500),
        cache_read_tokens: Some(0),
        cache_write_tokens: Some(0),
        cost_usd: d(cost),
        http_status: Some(200),
        stop_reason: Some("end_turn".into()),
        provider_request_id: Some("req_011CTestRequestId0001".into()),
        outcome: "OK".into(),
        request_json: Some("{\"model\":\"claude-opus-5-5\"}".into()),
        response_json: Some("{\"id\":\"msg_01\"}".into()),
        started_utc: at,
        finished_utc: Some(at + Duration::seconds(30)),
    }
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn the_virtual_day_reads_and_writes_sql_server_as_the_service() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .subsec_nanos();
    let name = format!("TradingDayTest_{}_{nanos}", std::process::id());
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
    for f in std::fs::read_dir(&repo).unwrap() {
        let f = f.unwrap();
        if f.file_type().unwrap().is_file() {
            std::fs::copy(f.path(), db.path().join(f.file_name())).unwrap();
        }
    }
    store::migrate::run(&mut admin, db.path()).await.unwrap();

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
    let s = SqlDayStore::new(store::pool(settings(&name, login), 2));
    let now = Utc.with_ymd_and_hms(2026, 12, 1, 13, 0, 0).unwrap();

    // 1. Before `tradingctl account add-virtual`, there is nothing to run.
    assert!(s.setup(now).await.unwrap().is_none());

    // The account as add-virtual makes it: CAD 25,000, its bot CREATED, the defaults in effect.
    let limits = risk::Limits::virtual_defaults(Decimal::from(25_000));
    let made = store::accounts::create_virtual(
        &mut admin,
        &store::accounts::NewVirtual {
            name: "Virtual",
            starting_cad: Decimal::from(25_000),
            bot_name: "Momentum",
            limits: &limits,
            created_by: "test",
        },
    )
    .await
    .unwrap();
    let bot = made.bot_id;
    let (b, a) = (guid(bot), guid(made.account_id));
    batch(
        &mut admin,
        format!(
            "INSERT ref.Instrument (InstrumentId, Symbol, PrimaryExchange, Currency, Name) VALUES
              ('{}', 'AAPL', 'NASDAQ', 'USD', N'Apple Inc'),
              ('{}', 'MSFT', 'NASDAQ', 'USD', N'Microsoft'),
              ('{}', 'NVDA', 'NASDAQ', 'USD', N'NVIDIA'),
              ('{}', 'SHOP', 'TSX', 'CAD', N'Shopify');
             INSERT trd.UniverseEntry (BotId, Env, InstrumentId, Scope, TradingDate, CanMonitor, CanTrade, RevokedUtc) VALUES
              ('{b}', 'VIRTUAL', '{}', 'STANDING', NULL, 1, 1, NULL),
              ('{b}', 'VIRTUAL', '{}', 'DAY', '2026-12-01', 1, 0, NULL),
              ('{b}', 'VIRTUAL', '{}', 'DAY', '2026-11-30', 1, 1, NULL),
              ('{b}', 'VIRTUAL', '{}', 'STANDING', NULL, 1, 1, '2026-11-30T15:00:00'),
              ('{b}', 'VIRTUAL', '{}', 'STANDING', NULL, 1, 1, NULL);",
            guid(AAPL),
            guid(MSFT),
            guid(NVDA),
            guid(SHOP),
            guid(AAPL),
            guid(MSFT),
            guid(NVDA),
            guid(NVDA),
            guid(SHOP),
        ),
    )
    .await;
    // Last month's call and this month's: only this month's counts.
    s.save_call(&call(
        0x11,
        bot,
        "1.50",
        Utc.with_ymd_and_hms(2026, 11, 20, 15, 0, 0).unwrap(),
    ))
    .await
    .unwrap();
    s.save_call(&call(
        0x12,
        bot,
        "0.25",
        Utc.with_ymd_and_hms(2026, 12, 1, 12, 0, 0).unwrap(),
    ))
    .await
    .unwrap();

    // 2. The setup: the account, its bot, its limits, the default cap, this month's spend.
    let setup = s.setup(now).await.unwrap().expect("the account is there");
    assert_eq!(setup.account_id, made.account_id);
    assert_eq!(setup.bot_id, bot);
    assert_eq!(setup.starting_cad, Decimal::from(25_000));
    assert_eq!(setup.limits, limits);
    assert_eq!(setup.budget, ai::budget::BudgetPolicy::default());
    assert_eq!(setup.spent_this_month_usd, d("0.25"));
    assert_eq!(
        s.limits(made.account_id).await.unwrap(),
        Some(limits.clone())
    );
    assert_eq!(s.limits(0x99).await.unwrap(), None);

    // 3. The approvals in force on the day: AAPL standing, MSFT for the day only and watch-only; not yesterday's
    //    NVDA, not the revoked one, and not SHOP, which trades in CAD.
    let mut u = s.universe(bot, day()).await.unwrap();
    u.sort_by(|x, y| x.approval.symbol.cmp(&y.approval.symbol));
    let got: Vec<(&str, Option<NaiveDate>, bool, u128)> = u
        .iter()
        .map(|w| {
            (
                w.approval.symbol.as_str(),
                w.approval.day,
                w.approval.can_trade,
                w.instrument_id,
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            ("AAPL", None, true, AAPL),
            ("MSFT", Some(day()), false, MSFT)
        ]
    );
    assert!(s.universe(0x99, day()).await.unwrap().is_empty());
    assert!(s.earnings(&[AAPL], day()).await.unwrap().is_empty());
    assert!(s.actions(day()).await.unwrap().is_empty());

    // 4. A stock's history: sixty daily bars kept from IBKR, and the minutes of the session before, from its open
    //    to the first missing minute.
    let dates = sessions_before(65);
    let daily: Vec<DailyBar> = dates
        .iter()
        .enumerate()
        .map(|(i, date)| DailyBar {
            date: *date,
            open: Decimal::from(100 + i as i64),
            high: Decimal::from(102 + i as i64),
            low: Decimal::from(99 + i as i64),
            close: Decimal::from(101 + i as i64),
            volume: Decimal::from(3_000_000),
        })
        .collect();
    s.keep_daily_bars(AAPL, &daily).await.unwrap();
    s.keep_daily_bars(AAPL, &daily[60..]).await.unwrap();
    let cal = calendar::Calendar::nyse();
    let last = *dates.last().unwrap();
    let open = cal.day(last).unwrap().session().unwrap().open;
    let minute = |i: i64, volume: i64| Bar {
        symbol: Symbol::new("AAPL").unwrap(),
        start: open + Duration::minutes(i),
        seconds: 60,
        open: d("150"),
        high: d("150.5"),
        low: d("149.5"),
        close: d("150.2"),
        volume: Decimal::from(volume),
        label: PriceLabel::Live,
    };
    let minutes: Vec<Bar> = (0..5)
        .map(|i| minute(i, 1000 + i))
        .chain([minute(7, 9)])
        .collect();
    Sink::write(
        &s,
        &Batch {
            bars_1m: minutes,
            ..Batch::default()
        },
    )
    .await
    .unwrap();
    let h = s
        .history(&Symbol::new("AAPL").unwrap(), AAPL, day())
        .await
        .unwrap();
    assert_eq!(h.daily.len(), day::DAILY_SESSIONS as usize);
    assert_eq!(h.daily.last().unwrap().0, last);
    assert_eq!(h.daily.first().unwrap().0, dates[5]);
    let (_, bar) = h.daily.last().unwrap();
    assert_eq!(
        (bar.open, bar.close, bar.start),
        (Decimal::from(164), Decimal::from(165), open)
    );
    assert_eq!(bar.label, PriceLabel::Historical);
    assert_eq!(
        h.volumes,
        [(1000..1005).map(Decimal::from).collect::<Vec<_>>()]
    );
    // A day before the bars: none of them.
    let early = s
        .history(&Symbol::new("AAPL").unwrap(), AAPL, dates[0])
        .await
        .unwrap();
    assert!(early.daily.is_empty() && early.volumes.is_empty());

    // 5. A call's row saved again, as after a lost answer, is still one row.
    let row = call(0x13, bot, "0.10", now);
    s.save_call(&row).await.unwrap();
    s.save_call(&row).await.unwrap();
    assert_eq!(
        text(
            &mut admin,
            &format!(
                "SELECT CAST(COUNT(*) AS VARCHAR(9)) FROM ai.[Call] WHERE AiCallId = '{}'",
                guid(0x13)
            )
        )
        .await,
        ["1"]
    );

    // 6. The day's system event, for Virtual, and the bot's state.
    s.record_event(
        "DAY_REVIEWED",
        r#"{"session":"2026-12-01","differences":[]}"#,
    )
    .await
    .unwrap();
    assert_eq!(
        text(
            &mut admin,
            "SELECT Env + ' ' + DetailsJson FROM ops.SystemEvent WHERE EventType = 'DAY_REVIEWED'"
        )
        .await,
        [r#"VIRTUAL {"session":"2026-12-01","differences":[]}"#]
    );
    s.bot_status(bot, "RUNNING").await.unwrap();
    assert_eq!(
        text(
            &mut admin,
            &format!("SELECT Status FROM trd.Bot WHERE BotId = '{b}'")
        )
        .await,
        ["RUNNING"]
    );
    s.bot_status(bot, "STOPPED").await.unwrap();
    assert_eq!(
        text(
            &mut admin,
            &format!("SELECT Status FROM trd.Bot WHERE BotId = '{b}'")
        )
        .await,
        ["STOPPED"]
    );
    assert_eq!(
        text(
            &mut admin,
            &format!("SELECT Status FROM trd.Account WHERE AccountId = '{a}'")
        )
        .await,
        ["ACTIVE"]
    );

    drop(s);
    drop(admin);
    batch(
        &mut m,
        format!(
            "ALTER DATABASE [{name}] SET SINGLE_USER WITH ROLLBACK IMMEDIATE; DROP DATABASE [{name}];"
        ),
    )
    .await;
    if let Login::Sql { .. } = admin_login() {
        batch(&mut m, format!("DROP LOGIN [{name}_engine];")).await;
    }
}
