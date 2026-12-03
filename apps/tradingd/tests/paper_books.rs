//! A Paper account's books on their way to the database and back ([`tradingd::book`], `store::book`): one trade
//! through the stand-in IBKR of the engine's tests, with each fill's commission arriving after its fill, as IBKR
//! sends it (Doc 8, 8.7).
//!
//! The first test needs nothing. The second saves the same steps to a real SQL Server as the service's
//! `app_engine` role and makes the ledger again from the rows; it is ignored by a plain `cargo test`:
//!     TRADING_TEST_SQL_LOGIN=sa TRADING_TEST_SQL_PASSWORD=... cargo test -p tradingd --test paper_books -- --ignored
//! Nothing here can reach IBKR.

#[path = "../../../crates/engine/tests/standin/mod.rs"]
mod standin;

use chrono::{TimeZone, Utc};
use domain::{Currency, Paper};
use rust_decimal::Decimal;
use standin::desk::{World, aapl, at, d, enter};
use std::path::Path;
use store::book::{Env, Step};
use store::{Login, Settings};
use tradingd::book::{Books, rebuild_broker};

const VERSION: &str = "tradingd test";

/// The session, and the step the books took after each thing that happened:
/// 0 the account as it starts, 1 the bracket sent, 2 the entry filled, 3 its commission, 4 the take-profit filled
/// and the stop cancelled by IBKR, 5 that fill's commission.
async fn session(bot: u128) -> (World, Books, Vec<Step>) {
    let mut w = World::new(vec![(0, enter("99", Some("102")))]).await;
    w.ibkr.with(|b| b.hold_commissions = true);
    let mut books = Books::new(bot, at(-600), VERSION);
    let mut steps = Vec::new();
    let mut take = |w: &World, books: &mut Books| {
        steps.push(books.step_of(&w.desk, &[], w.desk.kept().to_string()));
    };
    take(&w, &mut books);
    w.minute("100").await;
    take(&w, &mut books);
    let [entry, target, _] = w.bracket();
    let qty = w.at_ibkr(entry).3;
    w.fill(entry, qty, None).await;
    take(&w, &mut books);
    w.ibkr.send_late_commissions();
    w.sync().await;
    take(&w, &mut books);
    w.minute("101").await;
    w.fill(target, qty, None).await;
    w.sync().await;
    take(&w, &mut books);
    w.ibkr.send_late_commissions();
    w.sync().await;
    take(&w, &mut books);
    w.finish(0);
    (w, books, steps)
}

#[tokio::test]
async fn a_paper_trades_steps_carry_ibkrs_ids_and_each_commission_when_it_comes() {
    let (w, mut books, steps) = session(0xB0).await;
    let [entry, target, stop] = w.bracket();
    let (e, t, s) = (w.intent(entry), w.intent(target), w.intent(stop));

    // 0. The account's first cash: IBKR's balance, as a BROKER_SYNC row.
    assert_eq!(steps[0].cash.len(), 1);
    assert_eq!(
        (
            steps[0].cash[0].entry_type,
            steps[0].cash[0].currency,
            steps[0].cash[0].amount
        ),
        ("BROKER_SYNC", "USD", d("100000"))
    );
    assert!(steps[0].state.is_some());

    // 1. The bracket: three orders under the ids they have at IBKR, the children naming their entry.
    let ids: Vec<(u128, Option<u128>, &str)> = steps[1]
        .intents
        .iter()
        .map(|i| (i.id, i.parent, i.purpose))
        .collect();
    assert_eq!(
        ids,
        [
            (e.as_u128(), None, "ENTRY"),
            (t.as_u128(), Some(e.as_u128()), "TARGET"),
            (s.as_u128(), Some(e.as_u128()), "STOP"),
        ]
    );
    assert_eq!(steps[1].risks.len(), 3);
    assert!(
        steps[1]
            .risks
            .iter()
            .all(|r| r.id == e.as_u128() || r.id == t.as_u128() || r.id == s.as_u128())
    );
    // The desk asked, and IBKR said it has each one.
    let said: Vec<(&str, &str)> = steps[1]
        .events
        .iter()
        .map(|v| (v.event_type, v.source))
        .collect();
    assert_eq!(
        said.iter()
            .filter(|x| **x == ("SUBMIT_REQUESTED", "SYSTEM"))
            .count(),
        3
    );
    assert_eq!(
        said.iter()
            .filter(|x| **x == ("ACKNOWLEDGED", "BROKER"))
            .count(),
        3
    );
    assert!(steps[1].executions.is_empty());

    // 2. The fill, known by IBKR's own id for it, with no commission yet.
    let exec = w
        .ibkr
        .with(|b| b.executions[0].execution.execution_id.clone());
    assert_eq!(steps[2].executions.len(), 1);
    let x = &steps[2].executions[0];
    assert_eq!(
        (x.exec_ref.as_str(), x.intent, x.side),
        (exec.as_str(), e.as_u128(), "BUY")
    );
    assert_eq!(x.commission, Decimal::ZERO);
    assert!(steps[2].commissions.is_empty());
    assert_eq!(
        steps[2]
            .cash
            .iter()
            .map(|c| c.entry_type)
            .collect::<Vec<_>>(),
        ["BUY"]
    );
    let held = steps[2].positions.as_ref().unwrap();
    assert_eq!(held.len(), 1);
    let cost_before = held[0].avg_cost;

    // 3. Its commission: a row for the execution saved already, the cash row, and the shares cost more.
    assert!(steps[3].executions.is_empty());
    assert_eq!(steps[3].commissions.len(), 1);
    assert_eq!(
        (
            steps[3].commissions[0].execution,
            steps[3].commissions[0].amount
        ),
        (x.id, d("1"))
    );
    assert_eq!(
        steps[3]
            .cash
            .iter()
            .map(|c| (c.entry_type, c.amount, c.execution))
            .collect::<Vec<_>>(),
        [("COMMISSION", d("-1"), Some(x.id))]
    );
    let held = steps[3].positions.as_ref().unwrap();
    assert!(
        held[0].avg_cost > cost_before,
        "{} then {}",
        cost_before,
        held[0].avg_cost
    );
    assert_eq!(steps[3].trades.len(), 1, "the trade's fees changed");

    // 4. The sale closes the trade; 5. its commission changes the closed trade's result by a dollar.
    let closed = |s: &Step| s.trades[0].closed.clone().unwrap();
    assert_eq!(steps[4].executions.len(), 1);
    assert_eq!(steps[4].positions.as_ref().unwrap().len(), 0);
    assert_eq!(steps[5].commissions.len(), 1);
    assert_eq!(steps[5].trades.len(), 1);
    assert_eq!(closed(&steps[4]).net - closed(&steps[5]).net, d("1"));
    assert_eq!(closed(&steps[5]).exit_reason, "TARGET");
    assert_eq!(steps[5].positions.as_ref().unwrap().len(), 0);

    // Nothing is handed over twice.
    let again = books.step_of(&w.desk, &[], w.desk.kept().to_string());
    assert!(again.is_empty(), "{again:?}");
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
        application_name: "tradingd-paper-books-tests".into(),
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

/// As SQL Server writes a DECIMAL(19,4).
fn four(x: Decimal) -> String {
    format!("{:.4}", x.round_dp(4))
}

fn guid(id: u128) -> String {
    uuid::Uuid::from_u128(id).to_string()
}

/// The ledger the rows make against the desk's own: every cash row, both balances, the position and the trade.
fn same_books(
    mine: &execution::ledger::Ledger<Paper>,
    desk: &execution::ledger::Ledger<Paper>,
    what: &str,
) {
    let rows = |l: &execution::ledger::Ledger<Paper>| {
        l.entries()
            .iter()
            .map(|e| (e.currency, e.amount, e.kind.db_name(), e.at))
            .collect::<Vec<_>>()
    };
    assert_eq!(rows(mine), rows(desk), "{what}: cash rows");
    assert_eq!(
        mine.cash(Currency::Usd),
        desk.cash(Currency::Usd),
        "{what}: USD"
    );
    let held = |l: &execution::ledger::Ledger<Paper>| {
        l.positions()
            .iter()
            .map(|(s, p)| (s.clone(), p.qty, p.avg_cost, p.acb_cad))
            .collect::<Vec<_>>()
    };
    assert_eq!(held(mine), held(desk), "{what}: positions");
    let trades = |l: &execution::ledger::Ledger<Paper>| {
        l.trades()
            .iter()
            .map(|t| {
                (
                    t.symbol.clone(),
                    t.executions.clone(),
                    t.fees_usd,
                    t.closed
                        .as_ref()
                        .map(|c| (c.reason, c.net_usd, c.trading_pnl_cad)),
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(trades(mine), trades(desk), "{what}: trades");
    mine.check().unwrap();
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn a_paper_accounts_books_are_saved_to_sql_server_and_made_again_from_it() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .subsec_nanos();
    let name = format!("TradingPaperBooks_{}_{nanos}", std::process::id());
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
    // The service's own connection: app_engine and nothing more.
    let mut c = store::connect(&settings(&name, login)).await.unwrap();

    // The Paper account as `tradingctl account add-paper` makes it, and a bot as a promotion would.
    let limits = risk::Limits::broker_defaults(Decimal::from(140_000));
    let account = store::accounts::create_paper(
        &mut admin,
        &store::accounts::NewPaper {
            name: "Paper",
            broker_code: "DU1234567",
            equity_cad: Decimal::from(140_000),
            limits: &limits,
            created_by: "test",
        },
    )
    .await
    .unwrap();
    let bot: u128 = 0x0000_0000_0000_0000_0003_0000_0000_0002;
    let (a, b) = (guid(account), guid(bot));
    batch(
        &mut admin,
        format!(
            "INSERT ref.Instrument (Symbol, PrimaryExchange, Currency, Name) VALUES ('AAPL', 'NASDAQ', 'USD', N'Apple Inc');
             INSERT trd.Bot (BotId, AccountId, Env, Name, Status) VALUES ('{b}', '{a}', 'PAPER', N'Paper momentum', 'RUNNING');"
        ),
    )
    .await;

    let (w, _, steps) = session(bot).await;
    let [entry, target, stop] = w.bracket();
    let one = |sql: &str| sql.replace("{a}", &a);

    // Every step is saved twice, as after a lost answer: nothing doubles.
    for (i, step) in steps.iter().enumerate() {
        store::book::save_in(&mut c, Env::Paper, account, bot, step)
            .await
            .unwrap_or_else(|e| panic!("step {i}: {e}"));
        store::book::save_in(&mut c, Env::Paper, account, bot, step)
            .await
            .unwrap_or_else(|e| panic!("step {i} again: {e}"));
        match i {
            1 => {
                // The three orders under IBKR's references, the children naming the entry, all working.
                assert_eq!(
                    text(
                        &mut admin,
                        &one("SELECT CONCAT(LOWER(CAST(i.IntentId AS CHAR(36))), ' ', i.Purpose, ' ',
                                 ISNULL(LOWER(CAST(i.ParentIntentId AS CHAR(36))), '-'), ' ', s.Status, ' ', i.Env)
                              FROM trd.OrderIntent i JOIN trd.OrderState s ON s.IntentId = i.IntentId
                              WHERE i.AccountId = '{a}' ORDER BY i.Seq")
                    )
                    .await,
                    [
                        format!("{} ENTRY - WORKING PAPER", w.intent(entry)),
                        format!("{} TARGET {} WORKING PAPER", w.intent(target), w.intent(entry)),
                        format!("{} STOP {} WORKING PAPER", w.intent(stop), w.intent(entry)),
                    ]
                );
                assert_eq!(
                    text(
                        &mut admin,
                        "SELECT CONCAT(Source, ' ', CAST(COUNT(*) AS VARCHAR(9))) FROM trd.OrderEvent
                         GROUP BY Source ORDER BY Source"
                    )
                    .await,
                    ["BROKER 3", "SYSTEM 3"]
                );
            }
            2 => {
                // The fill is IBKR's, under IBKR's id, and has no commission yet.
                let exec = w
                    .ibkr
                    .with(|b| b.executions[0].execution.execution_id.clone());
                assert_eq!(
                    text(
                        &mut admin,
                        "SELECT CONCAT(x.Source, ' ', x.ExecRef, ' ', ISNULL(x.SimModelVersion, '-'), ' ',
                             (SELECT CAST(COUNT(*) AS VARCHAR(9)) FROM trd.Commission k WHERE k.ExecutionId = x.ExecutionId))
                         FROM trd.Execution x"
                    )
                    .await,
                    [format!("BROKER {exec} - 0")]
                );
                let saved = store::book::load_in(&mut c, Env::Paper, account)
                    .await
                    .unwrap();
                let r = rebuild_broker::<Paper>(&saved, bot).unwrap();
                assert_eq!(r.ledger.executions()[0].commission, Decimal::ZERO);
                assert_eq!(r.ledger.entries().len(), 2);
            }
            3 => {
                assert_eq!(
                    text(
                        &mut admin,
                        "SELECT CONCAT(CAST(Amount AS VARCHAR(20)), ' ', Currency, ' ', Env) FROM trd.Commission"
                    )
                    .await,
                    ["1.0000 USD PAPER"]
                );
                // A start now makes the same ledger: the position at the cost its late commission gave it.
                let saved = store::book::load_in(&mut c, Env::Paper, account)
                    .await
                    .unwrap();
                assert_eq!(saved.cash.len(), 3);
                let r = rebuild_broker::<Paper>(&saved, bot).unwrap();
                let p = &r.ledger.positions()[&aapl()];
                let qty = Decimal::try_from(w.at_ibkr(entry).3).unwrap();
                assert_eq!(p.qty, qty);
                assert_eq!(p.avg_cost, (qty * d("100.06") + d("1")) / qty);
                assert_eq!(
                    r.kept,
                    steps[3].state.clone().or(steps[2].state.clone()).unwrap()
                );
            }
            4 => {
                // Closed, with the sale's commission still to come.
                assert_eq!(
                    text(
                        &mut admin,
                        "SELECT CONCAT(ExitReason, ' ', CAST(NetPnlNative AS VARCHAR(20))) FROM trd.Trade"
                    )
                    .await,
                    [format!(
                        "TARGET {}",
                        four(steps[4].trades[0].closed.as_ref().unwrap().net)
                    )]
                );
            }
            _ => {}
        }
    }

    // After the last step: the closed trade's result includes the commission that came after it closed, to the
    // cent of a cent, and its close time was written once.
    let closed = steps[5].trades[0].closed.clone().unwrap();
    assert_eq!(
        text(
            &mut admin,
            "SELECT CONCAT(CAST(NetPnlNative AS VARCHAR(20)), ' ', CAST(TradingPnlCad AS VARCHAR(20)), ' ',
                 CONVERT(VARCHAR(23), ClosedUtc, 126)) FROM trd.Trade"
        )
        .await,
        [format!(
            "{} {} {}",
            four(closed.net),
            four(closed.trading_pnl_cad),
            steps[4].trades[0]
                .closed
                .as_ref()
                .unwrap()
                .at
                .format("%Y-%m-%dT%H:%M:%S")
        )]
    );
    assert_eq!(
        text(
            &mut admin,
            "SELECT CAST(COUNT(*) AS VARCHAR(9)) FROM trd.Position"
        )
        .await,
        ["0"]
    );
    assert_eq!(
        text(
            &mut admin,
            &one("SELECT CAST(SUM(Amount) AS VARCHAR(30)) FROM trd.CashLedger WHERE AccountId = '{a}' AND Env = 'PAPER'")
        )
        .await,
        [four(w.ibkr.with(|b| b.usd))],
        "the books' USD is IBKR's"
    );
    assert_eq!(
        text(
            &mut admin,
            "SELECT CONCAT(i.Purpose, ' ', s.Status) FROM trd.OrderIntent i
             JOIN trd.OrderState s ON s.IntentId = i.IntentId ORDER BY i.Seq"
        )
        .await,
        ["ENTRY FILLED", "TARGET FILLED", "STOP CANCELLED"]
    );

    // A start: the rows make the desk's own ledger again, and the books carry on from it with nothing to save
    // but the notes for the start after.
    let saved = store::book::load_in(&mut c, Env::Paper, account)
        .await
        .unwrap();
    let r = rebuild_broker::<Paper>(&saved, bot).unwrap();
    same_books(&r.ledger, w.desk.ledger(), "after the close");
    let started = Utc.with_ymd_and_hms(2026, 12, 2, 13, 0, 0).unwrap();
    let mut next = Books::resumed_of(bot, started, VERSION, &w.desk, 0, &r);
    let step = next.step_of(&w.desk, &[], w.desk.kept().to_string());
    assert!(
        step.cash.is_empty()
            && step.executions.is_empty()
            && step.commissions.is_empty()
            && step.trades.is_empty(),
        "{step:?}"
    );
    // The Virtual reader doesn't see a Paper account's rows.
    let none = store::book::load(&mut c, account).await.unwrap();
    assert!(none.cash.is_empty() && none.state.is_none());

    drop(c);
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
