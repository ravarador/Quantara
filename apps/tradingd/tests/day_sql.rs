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
        snapshot: None,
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

    // The simulator's settings, as the service's login reads them: the defaults until saved, then the saved ones.
    assert_eq!(s.sim_model().await.unwrap(), sim::model::Model::default());
    let saved = sim::model::Model {
        params: sim::engine::Params::top_of_book(),
        ..Default::default()
    };
    store::simulator::save(&mut admin, "ravni", &saved)
        .await
        .unwrap();
    assert_eq!(s.sim_model().await.unwrap(), saved);
    store::simulator::save(&mut admin, "ravni", &sim::model::Model::default())
        .await
        .unwrap();
    assert_eq!(s.sim_model().await.unwrap().version(), "sim-2");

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
        .history(
            &Symbol::new("AAPL").unwrap(),
            AAPL,
            day(),
            day::DAILY_SESSIONS,
        )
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
    // The minutes IBKR's history is wanted for: every one of the last ten sessions, the last one too, since it
    // stops at its sixth minute.
    let session = |date: NaiveDate| {
        let x = cal.day(date).unwrap().session().unwrap().clone();
        (x.open, x.close)
    };
    let last_ten: Vec<_> = dates[55..].iter().map(|d| session(*d)).collect();
    assert_eq!(h.minutes_missing, last_ten);
    // The whole last session kept from IBKR's history: the six minutes already there stay as they were, the rest
    // are new, and that session is no longer wanted. Keeping them again adds nothing.
    let (_, close) = session(last);
    let whole: Vec<Bar> = (0..(close - open).num_minutes())
        .map(|i| Bar {
            label: PriceLabel::Historical,
            ..minute(i, 7)
        })
        .collect();
    assert_eq!(whole.len(), 390);
    assert_eq!(s.keep_minute_bars(AAPL, &whole).await.unwrap(), 384);
    assert_eq!(s.keep_minute_bars(AAPL, &whole).await.unwrap(), 0);
    let h = s
        .history(
            &Symbol::new("AAPL").unwrap(),
            AAPL,
            day(),
            day::DAILY_SESSIONS,
        )
        .await
        .unwrap();
    assert_eq!(h.volumes.len(), 1);
    assert_eq!(h.volumes[0].len(), 390);
    assert_eq!(
        h.volumes[0][..8],
        [1000, 1001, 1002, 1003, 1004, 7, 7, 9].map(Decimal::from)
    );
    assert_eq!(h.minutes_missing, last_ten[..9]);
    assert_eq!(
        text(
            &mut admin,
            &format!(
                "SELECT CAST(COUNT(*) AS VARCHAR(9)) FROM md.Bar1m WHERE InstrumentId = '{}' AND Source = 'IBKR_HIST' AND PriceLabel = 'HISTORICAL'",
                guid(AAPL)
            )
        )
        .await,
        ["384"]
    );
    // A day before the bars: none of them.
    let early = s
        .history(
            &Symbol::new("AAPL").unwrap(),
            AAPL,
            dates[0],
            day::DAILY_SESSIONS,
        )
        .await
        .unwrap();
    assert!(early.daily.is_empty() && early.volumes.is_empty());

    // The market's funds go in as instruments the first time they are asked for, and are the same ones after that.
    // Their history is as long as the 200-day average wants it.
    let funds = s.market_funds().await.unwrap();
    assert_eq!(s.market_funds().await.unwrap(), funds);
    let names: Vec<&str> = funds.iter().map(|(f, _)| f.as_str()).collect();
    assert_eq!(names, ["SPY", "QQQ"]);
    assert_eq!(
        text(
            &mut admin,
            "SELECT i.Symbol + ' ' + i.PrimaryExchange + ' ' + i.Currency + ' ' + a.Actor + ' '
                 + JSON_VALUE(a.DetailsJson, '$.via')
             FROM ref.Instrument i JOIN ops.AuditLog a ON a.EntityId = CAST(i.InstrumentId AS NVARCHAR(64))
             WHERE a.Action = 'INSTRUMENT_ADDED' ORDER BY i.PrimaryExchange"
        )
        .await,
        ["SPY ARCA USD SYSTEM market", "QQQ NASDAQ USD SYSTEM market"]
    );
    let (spy, id) = &funds[0];
    let dates = sessions_before(225);
    let daily: Vec<DailyBar> = dates
        .iter()
        .map(|date| DailyBar {
            date: *date,
            open: d("600"),
            high: d("603"),
            low: d("598"),
            close: d("601"),
            volume: Decimal::from(50_000_000),
        })
        .collect();
    s.keep_daily_bars(*id, &daily).await.unwrap();
    let h = s
        .history(spy, *id, day(), day::FUND_SESSIONS)
        .await
        .unwrap();
    let got: Vec<NaiveDate> = h.daily.iter().map(|(date, _)| *date).collect();
    assert_eq!(got, dates[5..]);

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

    // 9. The account's books (B54 part 2), in the shapes the scripted day's ORB trade in AAPL gives them: the
    // deposit, the entry with its conversion, two fills with the stop and target, the stop-out, the day's snapshot.
    use store::book::{Cash, Closed, Execution, Fx, Intent, Position, Risk, Snapshot, Step, Trade};
    let (acct, bot) = (made.account_id, made.bot_id);
    let t = |h: u32, m: u32| Utc.with_ymd_and_hms(2026, 12, 1, h, m, 2).unwrap();
    let cash = |id: u128, currency, amount: &str, entry_type, execution, fx, at| Cash {
        id,
        currency,
        amount: d(amount),
        entry_type,
        execution,
        fx,
        corporate_action: None,
        note: None,
        at,
    };
    let risk = |id: u128, is_entry: bool, at| Risk {
        id,
        symbol: "AAPL".into(),
        is_entry,
        requested: d("119"),
        approved: Some(d("119")),
        failed_rule: None,
        checks_json: if is_entry {
            r#"[{"rule":"R00_INPUT","outcome":"PASS"}]"#.into()
        } else {
            "[]".into()
        },
        engine_version: "tradingd 0.1.0".into(),
        at,
    };
    let intent =
        |id: u128, purpose, side, order_type, limit: Option<&str>, stop: Option<&str>, tif, at| {
            Intent {
                id,
                symbol: "AAPL".into(),
                purpose,
                side,
                qty: d("119"),
                order_type,
                limit: limit.map(d),
                stop: stop.map(d),
                tif,
                strategy: Some(("ORB".into(), 1)),
                parent: None,
                at,
            }
        };
    let fill =
        |id: u128, n: u32, intent: u128, side, qty: &str, price: &str, commission: &str, at| {
            Execution {
                id,
                exec_ref: format!("SIM-4ca83a71-{n:010}"),
                intent,
                symbol: "AAPL".into(),
                side,
                qty: d(qty),
                price: d(price),
                commission: d(commission),
                usd_cad: d("1.3950"),
                at,
            }
        };
    let trade = |executions: Vec<u128>, closed| Trade {
        id: 0x7001,
        symbol: "AAPL".into(),
        strategy: Some(("ORB".into(), 1)),
        regime: Some("TREND_UP".into()),
        features: Some("{\"stock\":{\"last\":\"149.88\"}}".into()),
        opened_at: t(14, 44),
        max_qty: d("119"),
        avg_entry: d("149.88159663865546218487394958"),
        entry_reason: "ORB_BREAKOUT".into(),
        executions,
        closed,
    };
    let steps = [
        Step {
            cash: vec![cash(
                0xC001,
                "CAD",
                "25000",
                "DEPOSIT",
                None,
                None,
                t(12, 50),
            )],
            ..Step::default()
        },
        Step {
            // A refused entry has a decision and no intent.
            risks: vec![
                risk(0x1001, true, t(14, 43)),
                Risk {
                    id: 0x1009,
                    approved: None,
                    failed_rule: Some("R15_SPREAD".into()),
                    ..risk(0x1009, true, t(14, 43))
                },
            ],
            intents: vec![intent(
                0x1001,
                "ENTRY",
                "BUY",
                "LMT",
                Some("149.94"),
                None,
                "DAY",
                t(14, 43),
            )],
            conversions: vec![Fx {
                id: 0xF001,
                from: "CAD",
                to: "USD",
                from_amount: d("24901.18"),
                to_amount: d("17843.91"),
                rate: d("0.71658893"),
                rate_source: "IBKR_QUOTE",
                fee: d("7.48"),
                fee_currency: "CAD",
                reason: "AUTO_FOR_ORDER",
                intent: Some(0x1001),
                at: t(14, 43),
            }],
            cash: vec![
                cash(
                    0xC002,
                    "CAD",
                    "-24901.18",
                    "FX_CONVERT",
                    None,
                    Some(0xF001),
                    t(14, 43),
                ),
                cash(
                    0xC003,
                    "USD",
                    "17843.91",
                    "FX_CONVERT",
                    None,
                    Some(0xF001),
                    t(14, 43),
                ),
                cash(
                    0xC004,
                    "CAD",
                    "-7.48",
                    "FX_FEE",
                    None,
                    Some(0xF001),
                    t(14, 43),
                ),
            ],
            ..Step::default()
        },
        Step {
            risks: vec![
                risk(0x1002, false, t(14, 44)),
                risk(0x1003, false, t(14, 44)),
            ],
            intents: vec![
                intent(
                    0x1002,
                    "TARGET",
                    "SELL",
                    "LMT",
                    Some("151.21"),
                    None,
                    "GTC",
                    t(14, 44),
                ),
                intent(
                    0x1003,
                    "STOP",
                    "SELL",
                    "STP",
                    None,
                    Some("149.20"),
                    "GTC",
                    t(14, 44),
                ),
            ],
            executions: vec![
                fill(
                    0xE001,
                    1,
                    0x1001,
                    "BUY",
                    "100",
                    "149.88",
                    "1.0003",
                    t(14, 44),
                ),
                fill(
                    0xE002,
                    2,
                    0x1001,
                    "BUY",
                    "19",
                    "149.89",
                    "0.0001",
                    t(14, 44),
                ),
            ],
            cash: vec![
                cash(
                    0xC005,
                    "USD",
                    "-14988.00",
                    "BUY",
                    Some(0xE001),
                    None,
                    t(14, 44),
                ),
                cash(
                    0xC006,
                    "USD",
                    "-1.0003",
                    "COMMISSION",
                    Some(0xE001),
                    None,
                    t(14, 44),
                ),
                cash(
                    0xC007,
                    "USD",
                    "-2847.91",
                    "BUY",
                    Some(0xE002),
                    None,
                    t(14, 44),
                ),
                cash(
                    0xC008,
                    "USD",
                    "-0.0001",
                    "COMMISSION",
                    Some(0xE002),
                    None,
                    t(14, 44),
                ),
            ],
            trades: vec![trade(vec![0xE001, 0xE002], None)],
            positions: Some(vec![Position {
                symbol: "AAPL".into(),
                qty: d("119"),
                avg_cost: d("149.89000336134453781512605042"),
                acb_cad: d("24882.49000800"),
                trade: 0x7001,
                stop: Some(d("149.20")),
                opened_at: t(14, 44),
                last_at: t(14, 44),
            }]),
            state: Some(r#"{"v":1,"held":"AAPL"}"#.into()),
            ..Step::default()
        },
        Step {
            executions: vec![fill(
                0xE003,
                3,
                0x1003,
                "SELL",
                "119",
                "148.9684",
                "1.3657",
                t(15, 21),
            )],
            cash: vec![
                cash(
                    0xC009,
                    "USD",
                    "17727.24",
                    "SELL",
                    Some(0xE003),
                    None,
                    t(15, 21),
                ),
                cash(
                    0xC00A,
                    "USD",
                    "-1.3657",
                    "COMMISSION",
                    Some(0xE003),
                    None,
                    t(15, 21),
                ),
            ],
            trades: vec![trade(
                vec![0xE001, 0xE002, 0xE003],
                Some(Closed {
                    at: t(15, 21),
                    avg_exit: d("148.96840336134453781512605042"),
                    gross: d("-108.67"),
                    net: d("-111.0360"),
                    trading_pnl_cad: d("-154.8952"),
                    fx_at_close: d("1.3950"),
                    holding_minutes: 37,
                    held_overnight: false,
                    exit_reason: "STOP",
                    mae_pct: d("-0.6149"),
                    mfe_pct: d("0.1991"),
                }),
            )],
            positions: Some(Vec::new()),
            state: Some(r#"{"v":1,"held":"nothing"}"#.into()),
            // The exit is of simulator settings you saved; the other fills give none, so they are of the defaults.
            sim_model: Some("sim-0a1b2c3d".into()),
            ..Step::default()
        },
        Step {
            snapshots: vec![Snapshot {
                as_of: day(),
                cash_cad: d("91.34"),
                cash_usd: d("17732.8740"),
                market_value_usd: d("0"),
                usd_cad: d("1.3950"),
                rate_source: "IBKR_QUOTE",
                equity_cad: d("24828.69923000"),
                realized_trading_pnl_cad: d("-151.59465000"),
                unrealized_pnl_cad: d("0"),
                fx_pnl_cad: d("-8.92555000"),
                fees_cad: d("10.78057000"),
                high_water_mark_cad: d("25000"),
                drawdown_pct: d("0.6852"),
                open_positions: 0,
                trades_closed: 1,
                calc_version: "snapshot-v1".into(),
            }],
            ..Step::default()
        },
    ];
    // A first run finds no earlier rows. Every step is saved twice, as after a lost answer: nothing doubles.
    assert!(!s.begin_book(acct, t(12, 50)).await.unwrap());
    for (i, step) in steps.iter().enumerate() {
        s.save_book(acct, bot, step).await.unwrap();
        s.save_book(acct, bot, step).await.unwrap();
        if i == 2 {
            assert_eq!(
                text(
                    &mut admin,
                    "SELECT CONCAT(i.Symbol, ' ', CAST(p.Qty AS INT), ' ', p.AvgCost, ' ', p.ProtectiveStop)
                     FROM trd.Position p JOIN ref.Instrument i ON i.InstrumentId = p.InstrumentId"
                )
                .await,
                ["AAPL 119 149.890003 149.200000"]
            );
            // The stocks the account's bot holds, and nobody else's.
            assert_eq!(
                s.held(acct, bot).await.unwrap(),
                std::collections::BTreeMap::from([(Symbol::new("AAPL").unwrap(), AAPL)])
            );
            assert!(s.held(acct, 0x99).await.unwrap().is_empty());
            assert!(s.held(0x99, bot).await.unwrap().is_empty());
            assert_eq!(
                text(
                    &mut admin,
                    "SELECT CAST(COUNT(*) AS VARCHAR(9)) FROM trd.Trade WHERE ClosedUtc IS NULL"
                )
                .await,
                ["1"]
            );
            // The overview's open trades: the one round trip not closed yet, with its shares, stop and target.
            let open = store::activity::open_trades(&mut admin, "VIRTUAL")
                .await
                .unwrap();
            assert_eq!(open.len(), 1);
            let o = &open[0];
            assert_eq!(
                (
                    o.symbol.as_str(),
                    o.currency.as_str(),
                    o.entry_reason.as_str(),
                    o.opened_utc,
                    o.qty.normalize(),
                    o.avg_entry_price.round_dp(2),
                    o.stop.map(|p| p.normalize()),
                    o.target.map(|p| p.normalize()),
                ),
                (
                    "AAPL",
                    "USD",
                    "ORB_BREAKOUT",
                    t(14, 44),
                    d("119"),
                    d("149.88"),
                    Some(d("149.2")),
                    Some(d("151.21")),
                )
            );
            assert!(
                store::activity::open_trades(&mut admin, "PAPER")
                    .await
                    .unwrap()
                    .is_empty()
            );
            // A start now reads the books back and makes the same ledger of them: the position at its exact
            // cost, which the table itself keeps rounded, and the engine's notes as they were saved.
            let saved = s.load_book(acct).await.unwrap();
            assert_eq!(saved.cash.len(), 8);
            let r = tradingd::book::rebuild(&saved, bot).unwrap();
            let p = &r.ledger.positions()[&Symbol::new("AAPL").unwrap()];
            assert_eq!(
                (p.qty, p.avg_cost, p.acb_cad),
                (
                    d("119"),
                    d("149.89000336134453781512605042"),
                    d("24882.49000800")
                )
            );
            assert_eq!(r.kept, r#"{"v":1,"held":"AAPL"}"#);
            assert_eq!(r.trades, [0x7001]);
            assert!(r.ledger.trades()[0].closed.is_none());
            assert_eq!(r.ledger.trades()[0].context.reason, "ORB_BREAKOUT");
        }
    }
    // And after the close: the trade closed as the journal has it, both balances to the cent of a cent, and
    // each fill and trade under the id it has in the tables.
    let saved = s.load_book(acct).await.unwrap();
    let r = tradingd::book::rebuild(&saved, bot).unwrap();
    assert_eq!(r.kept, r#"{"v":1,"held":"nothing"}"#);
    assert!(r.ledger.positions().is_empty());
    assert_eq!(
        (
            r.ledger.cash(domain::Currency::Cad),
            r.ledger.cash(domain::Currency::Usd)
        ),
        (d("91.34"), d("17732.8739"))
    );
    let closed = r.ledger.trades()[0].closed.clone().unwrap();
    assert_eq!(
        (closed.reason, closed.net_usd, closed.trading_pnl_cad),
        (
            execution::ledger::ExitReason::Stop,
            // The rows' own arithmetic: 17727.24 sold, 17835.91 bought, 2.3661 of commissions, at 1.3950.
            d("-111.0361"),
            d("-154.8954")
        )
    );
    assert_eq!(r.trades, [0x7001]);
    assert_eq!(
        r.executions.values().copied().collect::<Vec<u128>>(),
        [0xE001, 0xE002, 0xE003]
    );
    assert_eq!(r.ledger.conversions().len(), 1);
    let counts = "SELECT CONCAT(
        (SELECT COUNT(*) FROM trd.RiskDecision), ' ', (SELECT COUNT(*) FROM trd.OrderIntent), ' ',
        (SELECT COUNT(*) FROM trd.Execution), ' ', (SELECT COUNT(*) FROM trd.Commission), ' ',
        (SELECT COUNT(*) FROM trd.FxConversion), ' ', (SELECT COUNT(*) FROM trd.CashLedger), ' ',
        (SELECT COUNT(*) FROM trd.Trade), ' ', (SELECT COUNT(*) FROM trd.TradeExecution), ' ',
        (SELECT COUNT(*) FROM trd.Position), ' ', (SELECT COUNT(*) FROM trd.DailyAccountSnapshot))";
    assert_eq!(text(&mut admin, counts).await, ["4 3 3 3 1 10 1 3 0 1"]);
    assert_eq!(
        text(
            &mut admin,
            "SELECT CONCAT(Source, ' ', SimModelVersion) FROM trd.Execution ORDER BY Seq"
        )
        .await,
        [
            "SIMULATED sim-2",
            "SIMULATED sim-2",
            "SIMULATED sim-0a1b2c3d"
        ]
    );
    assert_eq!(
        text(
            &mut admin,
            "SELECT CONCAT(Currency, ' ', Balance) FROM trd.vCashBalance ORDER BY Currency"
        )
        .await,
        ["CAD 91.3400", "USD 17732.8739"]
    );
    assert_eq!(
        text(
            &mut admin,
            "SELECT CONCAT(Outcome, ' ', FailedRule, ' ', IsEntry) FROM trd.RiskDecision ORDER BY Seq"
        )
        .await,
        ["APPROVE  1", "REJECT R15_SPREAD 1", "APPROVE  0", "APPROVE  0"]
    );
    // The journal reads the closed trade as the Trades page will.
    let journal = {
        let mut c = store::connect(&settings(&name, admin_login()))
            .await
            .unwrap();
        store::journal::trades(
            &mut c,
            "VIRTUAL",
            &store::journal::TradeQuery {
                limit: 10,
                ..Default::default()
            },
        )
        .await
        .unwrap()
    };
    assert_eq!(journal.len(), 1);
    let j = &journal[0];
    assert_eq!((j.symbol.as_str(), j.max_qty), ("AAPL", d("119")));
    assert_eq!(j.closed_utc, t(15, 21));
    assert_eq!(
        text(
            &mut admin,
            "SELECT CONCAT(ExitReason, ' ', NetPnlNative, ' ', TradingPnlCad, ' ', HoldingMinutes, ' ', AvgExitPrice)
             FROM trd.Trade"
        )
        .await,
        ["STOP -111.0360 -154.8952 37 148.968403"]
    );
    // Its fees are what its fills were charged, in the table and in the journal. Each fill's is
    // rounded to a hundredth of a cent, so the sum may be off by that much a fill.
    let charged = text(
        &mut admin,
        "SELECT CONCAT(SUM(c.Amount), '') FROM trd.TradeExecution x JOIN trd.Commission c ON c.ExecutionId = x.ExecutionId",
    )
    .await;
    let charged = d(&charged[0]);
    assert!(charged > Decimal::ONE, "{charged}");
    let paid = |fees: Decimal| (fees - charged).abs() <= d("0.0002");
    let saved = text(&mut admin, "SELECT CONCAT(FeesNative, '') FROM trd.Trade").await;
    assert!(paid(d(&saved[0])), "{saved:?}, charged {charged}");
    assert_eq!(j.fees, d(&saved[0]));
    // A trade closed before its fees were saved holds 0 there, and the journal still reads what it paid.
    admin
        .execute("UPDATE trd.Trade SET FeesNative = 0", &[])
        .await
        .unwrap();
    let old = {
        let mut c = store::connect(&settings(&name, admin_login()))
            .await
            .unwrap();
        store::journal::trades(
            &mut c,
            "VIRTUAL",
            &store::journal::TradeQuery {
                limit: 10,
                ..Default::default()
            },
        )
        .await
        .unwrap()
    };
    assert!(paid(old[0].fees), "{}, charged {charged}", old[0].fees);
    // What held at its entry is as the first save had it.
    assert_eq!(
        text(
            &mut admin,
            "SELECT CONCAT(RegimeAtEntry, ' ', JSON_VALUE(FeaturesAtEntryJson, '$.stock.last')) FROM trd.Trade"
        )
        .await,
        ["TREND_UP 149.88"]
    );
    assert_eq!(
        text(
            &mut admin,
            "SELECT CONCAT(EquityCad, ' ', TradesClosed, ' ', CalcVersion) FROM trd.DailyAccountSnapshot"
        )
        .await,
        ["24828.6992 1 snapshot-v1"]
    );

    // Each order's history, saved twice: every event once, and each order's state as its last event left it. A
    // request to cancel changes no status.
    let event =
        |n: u128, intent: u128, kind: &'static str, filled: &str, left: &str, avg: Option<&str>| {
            store::book::OrderEvent {
                id: 0xEE00 + n,
                intent,
                event_type: kind,
                source: if kind.ends_with("REQUESTED") {
                    "SYSTEM"
                } else {
                    "SIMULATED"
                },
                filled: d(filled),
                remaining: d(left),
                avg_fill_price: avg.map(d),
                message: None,
                at: t(14, 44),
            }
        };
    let history = Step {
        events: vec![
            event(1, 0x1001, "SUBMIT_REQUESTED", "0", "119", None),
            event(2, 0x1001, "ACKNOWLEDGED", "0", "119", None),
            event(3, 0x1001, "PARTIALLY_FILLED", "100", "19", Some("149.88")),
            event(4, 0x1001, "FILLED", "119", "0", Some("149.881597")),
            event(5, 0x1002, "SUBMIT_REQUESTED", "0", "119", None),
            event(6, 0x1002, "ACKNOWLEDGED", "0", "119", None),
            event(7, 0x1003, "SUBMIT_REQUESTED", "0", "119", None),
            event(8, 0x1003, "ACKNOWLEDGED", "0", "119", None),
            event(9, 0x1002, "CANCEL_REQUESTED", "0", "119", None),
        ],
        ..Step::default()
    };
    s.save_book(acct, bot, &history).await.unwrap();
    s.save_book(acct, bot, &history).await.unwrap();
    let states = "SELECT CONCAT(i.Purpose, ' ', o.Status, ' ', CAST(o.FilledQty AS INT), '/', CAST(o.CurrentQty AS INT),
                         ' ', o.AvgFillPrice, ' ', e.EventType)
                  FROM trd.OrderState o JOIN trd.OrderIntent i ON i.IntentId = o.IntentId
                  JOIN trd.OrderEvent e ON e.Seq = o.LastEventSeq ORDER BY i.Purpose";
    assert_eq!(
        text(&mut admin, states).await,
        [
            "ENTRY FILLED 119/119 149.881597 FILLED",
            "STOP WORKING 0/119  ACKNOWLEDGED",
            "TARGET WORKING 0/119  CANCEL_REQUESTED"
        ]
    );
    let events = "SELECT CAST(COUNT(*) AS VARCHAR(9)) FROM trd.OrderEvent";
    assert_eq!(text(&mut admin, events).await, ["9"]);
    // At the next start the two orders still working are closed off, once, and say why.
    assert_eq!(s.end_orders(acct, t(20, 0)).await.unwrap(), 2);
    assert_eq!(s.end_orders(acct, t(20, 0)).await.unwrap(), 0);
    assert_eq!(text(&mut admin, events).await, ["11"]);
    assert_eq!(
        text(&mut admin, states).await,
        [
            "ENTRY FILLED 119/119 149.881597 FILLED",
            "STOP CANCELLED 0/119  CANCELLED",
            "TARGET CANCELLED 0/119  CANCELLED"
        ]
    );
    assert_eq!(
        text(
            &mut admin,
            "SELECT DISTINCT CONCAT(Source, ' ', Message) FROM trd.OrderEvent WHERE Message IS NOT NULL"
        )
        .await,
        ["SYSTEM ended with the run of tradingd that sent it"]
    );

    // A second run: the engine starts the account again, so the books take each currency to zero first, once.
    assert!(s.begin_book(acct, t(20, 0)).await.unwrap());
    assert!(s.begin_book(acct, t(20, 0)).await.unwrap());
    assert_eq!(
        text(
            &mut admin,
            "SELECT CONCAT(Currency, ' ', Amount) FROM trd.CashLedger WHERE EntryType = 'RESET' ORDER BY Currency"
        )
        .await,
        ["CAD -91.3400", "USD -17732.8739"]
    );
    s.save_book(
        acct,
        bot,
        &Step {
            cash: vec![cash(
                0xD001,
                "CAD",
                "25000",
                "DEPOSIT",
                None,
                None,
                t(20, 0),
            )],
            ..Step::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        text(
            &mut admin,
            "SELECT CONCAT(Currency, ' ', Balance) FROM trd.vCashBalance ORDER BY Currency"
        )
        .await,
        ["CAD 25000.0000", "USD 0.0000"]
    );
    // What a start reads now is only what came after the account began again.
    let saved = s.load_book(acct).await.unwrap();
    assert_eq!(saved.cash.len(), 1);
    assert!(saved.executions.is_empty() && saved.trades.is_empty());
    let r = tradingd::book::rebuild(&saved, bot).unwrap();
    assert_eq!(
        (
            r.ledger.cash(domain::Currency::Cad),
            r.ledger.cash(domain::Currency::Usd)
        ),
        (d("25000"), d("0"))
    );
    assert!(r.ledger.trades().is_empty());

    // A step the tables refuse saves none of itself: here its fill names an intent nobody saved.
    let bad = Step {
        cash: vec![cash(
            0xD002,
            "USD",
            "-10",
            "BUY",
            Some(0xE009),
            None,
            t(20, 1),
        )],
        executions: vec![fill(0xE009, 9, 0x1FFF, "BUY", "1", "10", "0", t(20, 1))],
        ..Step::default()
    };
    assert!(matches!(
        s.save_book(acct, bot, &bad).await,
        Err(day::BookError::Refused(m)) if m.contains("FK_Execution_Intent")
    ));
    assert_eq!(
        text(
            &mut admin,
            "SELECT CAST(COUNT(*) AS VARCHAR(9)) FROM trd.CashLedger"
        )
        .await,
        ["13"]
    );

    // The engine's audit rows: appended to the database's own chain, once each however often they are sent, and
    // the chain still verifies.
    let before: i64 = text(
        &mut admin,
        "SELECT CAST(COUNT(*) AS VARCHAR(9)) FROM ops.AuditLog",
    )
    .await[0]
        .parse()
        .unwrap();
    let row = |action: &str, n: u32| day::AuditRow {
        actor: "SYSTEM",
        action: action.into(),
        env: Some("VIRTUAL"),
        entity: None,
        details_json: format!(
            r#"{{"trigger":"DAILY_LOSS","engine":{{"at":"2026-12-01T15:21:02.000Z","row":"19a-{n}"}}}}"#
        ),
    };
    for r in [
        row("TRIGGER_RAISED", 1),
        row("TRIGGER_RAISED", 1),
        row("TRIGGER_CLEARED", 2),
        row("TRIGGER_RAISED", 3),
    ] {
        s.save_audit(&r).await.unwrap();
    }
    assert_eq!(
        text(
            &mut admin,
            &format!(
                "SELECT CONCAT(Actor, ' ', Action, ' ', Env, ' ', JSON_VALUE(DetailsJson, '$.engine.row'))
                 FROM ops.AuditLog ORDER BY Seq OFFSET {before} ROWS"
            )
        )
        .await,
        [
            "SYSTEM TRIGGER_RAISED VIRTUAL 19a-1",
            "SYSTEM TRIGGER_CLEARED VIRTUAL 19a-2",
            "SYSTEM TRIGGER_RAISED VIRTUAL 19a-3"
        ]
    );
    {
        let mut c = store::connect(&settings(&name, admin_login()))
            .await
            .unwrap();
        let (first_bad, checked) = store::tables::verify_audit_chain(&mut c).await.unwrap();
        assert_eq!((first_bad, checked), (None, before + 3));
    }
    // The overview's assignments: each stock's newest ASSIGNMENT row of the environment, with Claude's reason
    // where the row keeps one. Rows of another shape or environment aren't assignments of this one.
    assert!(
        store::activity::open_trades(&mut admin, "VIRTUAL")
            .await
            .unwrap()
            .is_empty(),
        "the round trip closed since"
    );
    let assigned = |n: u32, env: &'static str, details: &str| day::AuditRow {
        actor: "AI",
        action: "ASSIGNMENT".into(),
        env: Some(env),
        entity: None,
        details_json: format!(
            r#"{{{details},"engine":{{"at":"2026-12-01T15:21:02.000Z","row":"19b-{n}"}}}}"#
        ),
    };
    for r in [
        assigned(
            1,
            "VIRTUAL",
            r#""symbol":"NCLH","strategy":"NO_TRADE","version":null,"params":{},"confidence":"0.5""#,
        ),
        assigned(
            2,
            "VIRTUAL",
            r#""symbol":"CMCSA","strategy":"BREAKOUT_SWING","version":1,"params":{"x":"1"},"confidence":"0.600","explanation":"0.88% below its 20-day high""#,
        ),
        assigned(
            3,
            "VIRTUAL",
            r#""symbol":"NCLH","strategy":"TREND_PULLBACK","version":1,"params":{},"confidence":"0.4","explanation":"Above MA20 and MA50, RSI2 16""#,
        ),
        assigned(
            4,
            "PAPER",
            r#""symbol":"NCLH","strategy":"ORB","version":2,"params":{},"confidence":"0.9","explanation":"paper's own""#,
        ),
        assigned(5, "VIRTUAL", r#""note":"no symbol""#),
    ] {
        s.save_audit(&r).await.unwrap();
    }
    let long_ago = Utc::now() - chrono::Duration::days(1);
    let got: Vec<_> = store::activity::assignments(&mut admin, "VIRTUAL", long_ago)
        .await
        .unwrap()
        .into_iter()
        .map(|a| {
            (
                a.symbol,
                a.strategy,
                a.version,
                a.confidence.map(|c| c.normalize()),
                a.explanation,
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            (
                "CMCSA".to_string(),
                "BREAKOUT_SWING".to_string(),
                Some(1),
                Some(d("0.6")),
                Some("0.88% below its 20-day high".to_string())
            ),
            (
                "NCLH".to_string(),
                "TREND_PULLBACK".to_string(),
                Some(1),
                Some(d("0.4")),
                Some("Above MA20 and MA50, RSI2 16".to_string())
            ),
        ]
    );
    let paper = store::activity::assignments(&mut admin, "PAPER", long_ago)
        .await
        .unwrap();
    assert_eq!(paper.len(), 1);
    assert_eq!(paper[0].strategy, "ORB");
    assert!(
        store::activity::assignments(
            &mut admin,
            "VIRTUAL",
            Utc::now() + chrono::Duration::hours(1)
        )
        .await
        .unwrap()
        .is_empty(),
        "none since a time still to come"
    );

    // A row the table refuses is told apart from an outage, so the writer can drop it and go on.
    let mut bad = row("TRIGGER_RAISED", 4);
    bad.details_json = "not json".into();
    assert!(matches!(
        s.save_audit(&bad).await,
        Err(day::BookError::Refused(_))
    ));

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
