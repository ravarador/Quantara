//! A start's work on what an earlier version left in the database, against a real SQL Server and as the service's
//! `app_engine` role: the strategies are listed and the trades saved without one are filed under theirs
//! (`store::strategies`), and the daily balances saved without their USD.CAD rate are put right
//! ([`tradingd::balances`]).
//!
//! Ignored by a plain `cargo test`. Run it as the store's SQL Server tests are run:
//!     TRADING_TEST_SQL_LOGIN=sa TRADING_TEST_SQL_PASSWORD=... cargo test -p tradingd --test balances_sql -- --ignored
//! or TRADING_TEST_SQL_LOGIN=windows on Windows. The test makes its own database and drops it at the end.

use chrono::{DateTime, NaiveDate, TimeDelta, TimeZone, Utc};
use domain::{BotId, Currency, IntentId, Side, Symbol, Virtual};
use engine::snapshot::{self, Snapshot};
use execution::ledger::{
    EntryContext, ExitReason, Fill, FxConversion, FxReason, Ledger, Link, Past, RateSource, Why,
};
use rust_decimal::Decimal;
use std::path::Path;
use store::book as rows;
use store::{Login, Settings};
use tradingd::day::{AuditRow, DayStore, check_balances};
use tradingd::day_sql::SqlDayStore;

const STOCKS: [(&str, u128); 2] = [("NCLH", 0x1_0001), ("S", 0x1_0002)];

fn d(x: &str) -> Decimal {
    x.parse().unwrap()
}

fn date(day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, day).unwrap()
}

fn utc(day: u32, h: u32, m: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, day, h, m, 0).unwrap()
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
    Settings {
        host: std::env::var("TRADING_TEST_SQL_HOST").unwrap_or_else(|_| "127.0.0.1".into()),
        port: std::env::var("TRADING_TEST_SQL_PORT").map_or(1433, |p| p.parse().unwrap()),
        database: database.into(),
        login,
        application_name: "tradingd-balances-tests".into(),
    }
}

async fn batch(c: &mut store::Client, sql: String) {
    let done = c.simple_query(sql).await.unwrap();
    done.into_results().await.unwrap();
}

async fn text(c: &mut store::Client, sql: &str) -> Vec<String> {
    let rows = c.simple_query(sql).await.unwrap();
    let rows = rows.into_first_result().await.unwrap();
    rows.iter()
        .map(|r| r.get::<&str, _>(0).unwrap_or_default().to_string())
        .collect()
}

/// `qty` below zero sells.
fn fill(
    n: u128,
    at: DateTime<Utc>,
    s: &str,
    qty: &str,
    price: &str,
    rate: &str,
    reason: &str,
) -> Past {
    let q = d(qty);
    let buy = q > Decimal::ZERO;
    Past::Fill(Fill {
        exec_id: format!("SIM-{n}"),
        intent: Some(IntentId::from_u128(0x1000 + n)),
        bot: Some(BotId::from_u128(1)),
        symbol: Symbol::new(s).unwrap(),
        side: if buy { Side::Buy } else { Side::Sell },
        qty: q.abs(),
        price: d(price),
        commission: d("1"),
        at,
        session: at.date_naive(),
        usd_cad: d(rate),
        why: if buy {
            Why::Entry(EntryContext {
                strategy: None,
                strategy_version: None,
                ai_decision: None,
                regime: None,
                features: None,
                reason: reason.into(),
            })
        } else {
            Why::Exit(ExitReason::Target)
        },
    })
}

fn convert(at: DateTime<Utc>, cad: &str, usd: &str, rate: &str, fee: &str) -> Past {
    Past::Conversion(FxConversion {
        id: 0,
        from: Currency::Cad,
        to: Currency::Usd,
        from_amount: d(cad),
        to_amount: d(usd),
        rate: d(rate),
        fee: d(fee),
        fee_currency: Currency::Cad,
        source: RateSource::IbkrQuote,
        reason: FxReason::AutoForOrder,
        intent: None,
        at,
    })
}

fn past() -> Vec<Past> {
    vec![
        Past::Deposit {
            currency: Currency::Cad,
            amount: d("1000"),
            at: utc(3, 18, 0),
        },
        convert(utc(8, 15, 0), "284", "200", "1.42", "0.05"),
        fill(
            1,
            utc(8, 15, 1),
            "NCLH",
            "10",
            "18",
            "1.42",
            "TREND_PULLBACK",
        ),
        fill(2, utc(10, 15, 0), "NCLH", "-10", "20", "1.43", ""),
        fill(3, utc(10, 15, 30), "S", "3", "31.8", "1.431", "BREAKOUT"),
    ]
}

/// Each session's closing prices and rate.
const DAYS: [(u32, &str, &str, &str); 5] = [
    (7, "17.2", "33", "1.41"),
    (8, "18.5", "33.6", "1.425"),
    (9, "19", "32.1", "1.4275"),
    (10, "20.5", "31.9", "1.435"),
    (11, "21", "31", "1.436"),
];

/// The balances as the engine first took them at 16:05.
fn right() -> Vec<Snapshot> {
    let mut out: Vec<Snapshot> = Vec::new();
    for (day, nclh, s, rate) in DAYS {
        let taken = utc(day, 21, 5);
        let mut l =
            Ledger::<Virtual>::replay(past().into_iter().filter(|p| p.at() <= taken)).unwrap();
        l.value_at(&Symbol::new("NCLH").unwrap(), d(nclh));
        l.value_at(&Symbol::new("S").unwrap(), d(s));
        out.push(snapshot::take(
            &l,
            out.last(),
            date(day),
            taken,
            d(rate),
            RateSource::IbkrQuote,
        ));
    }
    out
}

/// The same as a start after the close saved them again: at a rate of 1, the shares at cost, no results that day.
fn spoiled(s: &Snapshot) -> Snapshot {
    let taken = s.taken_at + TimeDelta::hours(5);
    let l = Ledger::<Virtual>::replay(past().into_iter().filter(|p| p.at() <= taken)).unwrap();
    snapshot::take(
        &l,
        Some(s),
        s.as_of,
        taken,
        Decimal::ONE,
        RateSource::IbkrQuote,
    )
}

/// The account's rows as the service saves them, from its history.
fn step(past: Vec<Past>, balances: &[Snapshot]) -> rows::Step {
    let l = Ledger::<Virtual>::replay(past).unwrap();
    let mut step = rows::Step::default();
    for (n, x) in l.executions().iter().enumerate() {
        let n = n as u128 + 1;
        step.risks.push(rows::Risk {
            id: 0x1000 + n,
            symbol: x.symbol.to_string(),
            is_entry: x.side == Side::Buy,
            requested: x.qty,
            approved: Some(x.qty),
            failed_rule: None,
            checks_json: "[]".into(),
            engine_version: "test".into(),
            at: x.at,
        });
        step.intents.push(rows::Intent {
            id: 0x1000 + n,
            symbol: x.symbol.to_string(),
            purpose: if x.side == Side::Buy {
                "ENTRY"
            } else {
                "TARGET"
            },
            side: x.side.as_str(),
            qty: x.qty,
            order_type: "LMT",
            limit: Some(x.price),
            stop: None,
            tif: "DAY",
            strategy: None,
            parent: None,
            at: x.at,
        });
        step.executions.push(rows::Execution {
            id: 0xE000 + n,
            exec_ref: x.exec_id.clone(),
            intent: 0x1000 + n,
            symbol: x.symbol.to_string(),
            side: x.side.as_str(),
            qty: x.qty,
            price: x.price,
            commission: x.commission,
            usd_cad: x.usd_cad,
            at: x.at,
        });
    }
    let execution = |name: &str| {
        let n = l.executions().iter().position(|x| x.exec_id == name);
        0xE001 + n.unwrap() as u128
    };
    for f in l.conversions() {
        step.conversions.push(rows::Fx {
            id: 0xF000 + u128::from(f.id),
            from: f.from.as_str(),
            to: f.to.as_str(),
            from_amount: f.from_amount,
            to_amount: f.to_amount,
            rate: f.rate,
            rate_source: f.source.db_name(),
            fee: f.fee,
            fee_currency: f.fee_currency.as_str(),
            reason: f.reason.db_name(),
            intent: None,
            at: f.at,
        });
    }
    for c in l.entries() {
        step.cash.push(rows::Cash {
            id: 0xC000 + u128::from(c.seq),
            currency: c.currency.as_str(),
            amount: c.amount,
            entry_type: c.kind.db_name(),
            execution: match &c.link {
                Link::Execution(x) => Some(execution(x)),
                _ => None,
            },
            fx: match &c.link {
                Link::Fx(id) => Some(0xF000 + u128::from(*id)),
                _ => None,
            },
            corporate_action: None,
            note: None,
            at: c.at,
        });
    }
    for (n, t) in l.trades().iter().enumerate() {
        step.trades.push(rows::Trade {
            id: 0x7000 + n as u128,
            symbol: t.symbol.to_string(),
            strategy: None,
            regime: None,
            features: None,
            opened_at: t.opened_at,
            max_qty: t.max_qty,
            avg_entry: (t.bought_usd / t.bought_qty).round_dp(6),
            entry_reason: t.context.reason.clone(),
            executions: t.executions.iter().map(|x| execution(x)).collect(),
            closed: t.closed.as_ref().map(|c| rows::Closed {
                at: c.at,
                avg_exit: c.avg_exit,
                gross: c.gross_usd,
                net: c.net_usd,
                trading_pnl_cad: c.trading_pnl_cad,
                fx_at_close: c.fx_at_close,
                holding_minutes: c.holding_minutes as i32,
                held_overnight: c.held_overnight,
                exit_reason: c.reason.db_name(),
                mae_pct: c.mae_pct,
                mfe_pct: c.mfe_pct,
            }),
        });
    }
    step.positions = Some(
        l.positions()
            .iter()
            .map(|(s, p)| rows::Position {
                symbol: s.to_string(),
                qty: p.qty,
                avg_cost: p.avg_cost,
                acb_cad: p.acb_cad,
                trade: 0x7000 + p.trade as u128,
                stop: None,
                opened_at: p.opened_at,
                last_at: p.last_at,
            })
            .collect(),
    );
    step.snapshots = balances.iter().map(tradingd::book::snapshot_row).collect();
    let last = balances.last().map(snapshot::to_kept);
    step.state = Some(serde_json::json!({ "v": 1, "snapshot": last }).to_string());
    step
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn a_start_lists_the_strategies_files_the_trades_and_puts_the_balances_right() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .subsec_nanos();
    let name = format!("TradingBalances_{}_{nanos}", std::process::id());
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
    for f in std::fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../db")).unwrap() {
        let f = f.unwrap();
        if f.file_type().unwrap().is_file() {
            std::fs::copy(f.path(), db.path().join(f.file_name())).unwrap();
        }
    }
    store::migrate::run(&mut admin, db.path()).await.unwrap();
    let login = match admin_login() {
        Login::Windows => Login::Windows,
        Login::Sql { .. } => {
            let user = format!("{name}_engine");
            let password = format!("Te5t!{}aA", std::process::id());
            batch(
                &mut m,
                format!("CREATE LOGIN [{user}] WITH PASSWORD = '{password}', CHECK_POLICY = OFF, DEFAULT_DATABASE = [{name}];"),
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
    let limits = risk::Limits::virtual_defaults(Decimal::from(1_000));
    let made = store::accounts::create_virtual(
        &mut admin,
        &store::accounts::NewVirtual {
            name: "Virtual",
            starting_cad: Decimal::from(1_000),
            bot_name: "Momentum",
            limits: &limits,
            created_by: "test",
        },
    )
    .await
    .unwrap();
    let mut prices = String::new();
    for (symbol, id) in STOCKS {
        let id = uuid::Uuid::from_u128(id);
        prices += &format!(
            "INSERT ref.Instrument (InstrumentId, Symbol, PrimaryExchange, Currency, Name) VALUES ('{id}', '{symbol}', 'NYSE', 'USD', N'{symbol}');\n"
        );
        for (day, nclh, sent, _) in DAYS {
            let c = if symbol == "NCLH" { nclh } else { sent };
            prices += &match day {
                // The last session's daily bar isn't there yet: its 1-minute bars are, and one from after the close.
                11 => format!(
                    "INSERT md.Bar1m (InstrumentId, BarStartUtc, [Open], High, Low, [Close], Volume, Source, PriceLabel) VALUES
                       ('{id}', '2026-12-11T20:58:00', 30, 30, 30, 30, 1, 'RT5S_AGG', 'LIVE'),
                       ('{id}', '2026-12-11T20:59:00', {c}, {c}, {c}, {c}, 1, 'RT5S_AGG', 'LIVE'),
                       ('{id}', '2026-12-11T21:00:00', 40, 40, 40, 40, 1, 'RT5S_AGG', 'LIVE');\n"
                ),
                _ => format!(
                    "INSERT md.BarDaily (InstrumentId, TradingDate, [Open], High, Low, [Close], Volume, Source)
                     VALUES ('{id}', '2026-12-{day:02}', {c}, {c}, {c}, {c}, 1, 'IBKR_HIST');\n"
                ),
            };
        }
    }
    batch(&mut admin, prices).await;

    // What the earlier version left: every balance saved again after the close, the trades under no strategy, and two
    // summaries for each day, the first of them right except the 9th's.
    let right = right();
    let wrong: Vec<Snapshot> = right.iter().map(spoiled).collect();
    s.save_book(made.account_id, made.bot_id, &step(past(), &wrong))
        .await
        .unwrap();
    for (n, (r, w)) in right.iter().zip(&wrong).enumerate() {
        let first = if r.as_of == date(9) { w } else { r };
        for (k, equity) in [first.equity_cad, w.equity_cad].into_iter().enumerate() {
            s.save_audit(&AuditRow {
                actor: "SYSTEM",
                action: "SUMMARY".into(),
                env: Some("VIRTUAL"),
                entity: None,
                details_json: serde_json::json!({
                    "session": r.as_of.to_string(),
                    "equity_cad": equity.round_dp(4).to_string(),
                    "engine": { "at": "x", "row": format!("{n}-{k}") },
                })
                .to_string(),
            })
            .await
            .unwrap();
        }
    }
    let by_strategy = "SELECT CONCAT(i.Symbol, ' ', s.Code, ' v', s.Version) FROM trd.Trade t
        JOIN ref.Instrument i ON i.InstrumentId = t.InstrumentId
        LEFT JOIN ref.Strategy s ON s.StrategyId = t.EntryStrategyId ORDER BY i.Symbol";
    assert_eq!(text(&mut admin, by_strategy).await, ["NCLH  v", "S  v"]);

    // The strategies are listed once, and each trade is filed by the reason its entry gave.
    assert_eq!(s.list_strategies().await.unwrap(), 2);
    assert_eq!(s.list_strategies().await.unwrap(), 0);
    assert_eq!(
        text(&mut admin, by_strategy).await,
        ["NCLH TREND_PULLBACK v1", "S BREAKOUT_SWING v1"]
    );
    assert_eq!(
        text(&mut admin, "SELECT CONCAT(Code, ' ', Version, ' ', Horizon, ' ', DATALENGTH(CodeHash)) FROM ref.Strategy ORDER BY Code, Version").await,
        [
            "BREAKOUT_SWING 1 MULTIDAY 32",
            "NO_TRADE 1 INTRADAY 32",
            "ORB 1 INTRADAY 32",
            "TREND_PULLBACK 1 MULTIDAY 32",
            "TREND_PULLBACK 2 MULTIDAY 32",
            "VWAP_RECLAIM 1 INTRADAY 32"
        ]
    );
    // A trade saved from now on names its strategy itself. One listed with other code is left as it is, and named.
    let odd = store::strategies::Listed {
        code: "ORB".into(),
        version: 1,
        horizon: "INTRADAY",
        description: "changed".into(),
        envelope_json: "[]".into(),
        default_params_json: "{}".into(),
        code_hash: [9; 32],
    };
    assert_eq!(
        store::strategies::list(&mut admin, &[odd]).await.unwrap(),
        ["ORB v1"]
    );
    assert_eq!(
        text(
            &mut admin,
            "SELECT Description FROM ref.Strategy WHERE Code = 'ORB' AND Description = N'changed'"
        )
        .await,
        Vec::<String>::new()
    );

    // The balances: what the start makes of them, and what is saved.
    let setup = s.setup(utc(14, 12, 0)).await.unwrap().unwrap();
    let saved = s.load_book(made.account_id).await.unwrap();
    assert_eq!(
        saved
            .trades
            .iter()
            .map(|t| t.strategy.clone().unwrap())
            .collect::<std::collections::BTreeSet<_>>(),
        [("BREAKOUT_SWING".into(), 1), ("TREND_PULLBACK".into(), 1)].into()
    );
    let mut books = tradingd::book::rebuild(&saved, made.bot_id).unwrap();
    let before = s.balances(made.account_id, date(3)).await.unwrap();
    assert_eq!(before.days.len(), 5);
    assert_eq!(before.days[4].usd_cad, Decimal::ONE);
    assert_eq!(before.summaries[&date(8)], right[1].equity_cad.round_dp(4));
    assert_eq!(
        before.closes[&("S".to_string(), date(11))],
        d("31"),
        "the last bar before the close"
    );
    let fixed = check_balances(&s, &setup, &saved, &mut books)
        .await
        .unwrap();
    assert_eq!(
        fixed.iter().map(|(b, _)| b.as_of).collect::<Vec<_>>(),
        [date(8), date(9), date(10), date(11)],
        "no USD was held on the 7th, so its balance was right"
    );
    for ((was, is), want) in fixed.iter().zip(&right[1..]) {
        assert_eq!(was.usd_cad, Decimal::ONE);
        // The 9th's own rate is lost: the sale of the next morning is the nearest.
        let rate = if want.as_of == date(9) {
            d("1.43")
        } else {
            want.usd_cad
        };
        assert!(
            (is.usd_cad - rate).abs() < d("0.000001"),
            "{} {}",
            want.as_of,
            is.usd_cad
        );
        let equity = want.cash_cad + (want.cash_usd + want.market_value_usd) * rate;
        assert_eq!(
            is.equity_cad.round_dp(4),
            equity.round_dp(4),
            "{}",
            want.as_of
        );
        assert_eq!(is.trades_closed, want.trades_closed);
        assert_eq!(is.open_positions, want.open_positions);
    }
    let kept: serde_json::Value = serde_json::from_str(&books.kept).unwrap();
    let last = snapshot::from_kept(&kept["snapshot"]).unwrap();
    assert_eq!(
        &last, &fixed[3].1,
        "the next day starts from the right balance"
    );
    assert_eq!(last.taken_at, wrong[4].taken_at);
    s.save_book(
        made.account_id,
        made.bot_id,
        &rows::Step {
            snapshots: fixed
                .iter()
                .map(|(_, x)| tradingd::book::snapshot_row(x))
                .collect(),
            state: Some(books.kept.clone()),
            ..rows::Step::default()
        },
    )
    .await
    .unwrap();
    // By hand, with 715.95 CAD left after the conversion: (19 + 185) x 1.425 on the 8th, (19 + 190) x 1.43 on the
    // 9th, (121.60 + 95.70) x 1.435 on the 10th and (121.60 + 93) x 1.436 on the 11th.
    assert_eq!(
        text(
            &mut admin,
            "SELECT CONCAT(AsOfDate, ' ', UsdCadRate, ' ', EquityCad, ' ', TradesClosed) FROM trd.DailyAccountSnapshot ORDER BY AsOfDate"
        )
        .await,
        [
            "2026-12-07 1.00000000 1000.0000 0",
            "2026-12-08 1.42500000 1006.6500 0",
            "2026-12-09 1.43000000 1014.8200 0",
            "2026-12-10 1.43500000 1027.7755 1",
            "2026-12-11 1.43600000 1024.1156 0"
        ]
    );

    // The next start finds nothing to do, and doesn't look for summaries or prices.
    let saved = s.load_book(made.account_id).await.unwrap();
    let mut books = tradingd::book::rebuild(&saved, made.bot_id).unwrap();
    let after = s.balances(made.account_id, date(3)).await.unwrap();
    assert!(after.summaries.is_empty() && after.closes.is_empty());
    assert_eq!(
        check_balances(&s, &setup, &saved, &mut books)
            .await
            .unwrap(),
        vec![]
    );
    assert_eq!(books.kept, saved.state.unwrap());

    // A trade is filed under the version of its strategy that made it, and read back with it: what Claude is told
    // of each version is its own.
    for (id, version) in [(0x9001, 1), (0x9002, 2)] {
        let trade = rows::Trade {
            id,
            symbol: "S".into(),
            strategy: Some(("TREND_PULLBACK".into(), version)),
            regime: None,
            features: None,
            opened_at: utc(11, 16, 0),
            max_qty: d("1"),
            avg_entry: d("31"),
            entry_reason: "TEST".into(),
            executions: Vec::new(),
            closed: None,
        };
        let step = rows::Step {
            trades: vec![trade],
            ..rows::Step::default()
        };
        s.save_book(made.account_id, made.bot_id, &step)
            .await
            .unwrap();
    }
    assert_eq!(
        text(
            &mut admin,
            "SELECT CONCAT(s.Code, ' v', s.Version) FROM trd.Trade t
             JOIN ref.Strategy s ON s.StrategyId = t.EntryStrategyId WHERE t.EntryReason = 'TEST' ORDER BY t.TradeId"
        )
        .await,
        ["TREND_PULLBACK v1", "TREND_PULLBACK v2"]
    );
    batch(
        &mut admin,
        "UPDATE t SET EntryStrategyId = s.StrategyId FROM trd.Trade t
         JOIN ref.Strategy s ON s.Code = 'TREND_PULLBACK' AND s.Version = 2 WHERE t.EntryReason = 'TREND_PULLBACK';"
            .into(),
    )
    .await;
    let saved = s.load_book(made.account_id).await.unwrap();
    let books = tradingd::book::rebuild(&saved, made.bot_id).unwrap();
    let made_by: Vec<(Option<&str>, Option<u32>)> = books
        .ledger
        .trades()
        .iter()
        .map(|t| (t.context.strategy.as_deref(), t.context.strategy_version))
        .collect();
    assert_eq!(
        made_by,
        [
            (Some("TREND_PULLBACK"), Some(2)),
            (Some("BREAKOUT_SWING"), Some(1))
        ]
    );
    drop((s, admin));
    batch(
        &mut m,
        format!("ALTER DATABASE [{name}] SET SINGLE_USER WITH ROLLBACK IMMEDIATE; DROP DATABASE [{name}];"),
    )
    .await;
    if let Login::Sql { .. } = admin_login() {
        batch(&mut m, format!("DROP LOGIN [{name}_engine];")).await;
    }
}
