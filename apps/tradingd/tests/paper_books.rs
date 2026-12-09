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
use domain::AccountId;
use domain::{Currency, Paper};
use engine::engine::Checked;
use engine::reconciler::{Outcome, Round, Why};
use rust_decimal::Decimal;
use standin::desk::{Resume, World, aapl, at, d, enter, open_orders};
use standin::{Ibkr, dec};
use std::path::Path;
use store::book::{Env, Step};
use store::broker_order::{self, Before, SaveError, Session};
use store::{Login, Settings};
use tradingd::book::{Books, rebuild_broker};
use tradingd::book::{SqlJournal, open_order};
use tradingd::broker_log::{RunLog, order_id_saver, shadow_rows};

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

/// A database of its own with a Paper account and its bot, and the service's connections to it.
struct Db {
    name: String,
    master: store::Client,
    admin: store::Client,
    /// The service's own connection: app_engine and nothing more.
    c: store::Client,
    pool: store::Pool,
    /// How the service connects.
    engine: Settings,
    account: u128,
    bot: u128,
}

impl Db {
    async fn new() -> Db {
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
        let c = store::connect(&settings(&name, login.clone()))
            .await
            .unwrap();
        let engine = settings(&name, login);
        let pool = store::pool(engine.clone(), 2);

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

        Db {
            name,
            master: m,
            admin,
            c,
            pool,
            engine,
            account,
            bot,
        }
    }

    async fn drop_it(self) {
        let Db {
            name,
            mut master,
            admin,
            c,
            pool,
            ..
        } = self;
        drop((c, admin, pool));
        batch(
            &mut master,
            format!(
                "ALTER DATABASE [{name}] SET SINGLE_USER WITH ROLLBACK IMMEDIATE; DROP DATABASE [{name}];"
            ),
        )
        .await;
        if let Login::Sql { .. } = admin_login() {
            batch(&mut master, format!("DROP LOGIN [{name}_engine];")).await;
        }
    }
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn a_paper_accounts_books_are_saved_to_sql_server_and_made_again_from_it() {
    let mut db = Db::new().await;
    let (account, bot) = (db.account, db.bot);
    let a = guid(account);
    let (admin, c) = (&mut db.admin, &mut db.c);

    let (w, _, steps) = session(bot).await;
    let [entry, target, stop] = w.bracket();
    let one = |sql: &str| sql.replace("{a}", &a);

    // Every step is saved twice, as after a lost answer: nothing doubles.
    for (i, step) in steps.iter().enumerate() {
        store::book::save_in(c, Env::Paper, account, bot, step)
            .await
            .unwrap_or_else(|e| panic!("step {i}: {e}"));
        store::book::save_in(c, Env::Paper, account, bot, step)
            .await
            .unwrap_or_else(|e| panic!("step {i} again: {e}"));
        match i {
            1 => {
                // The three orders under IBKR's references, the children naming the entry, all working.
                assert_eq!(
                    text(
                        admin,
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
                        admin,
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
                        admin,
                        "SELECT CONCAT(x.Source, ' ', x.ExecRef, ' ', ISNULL(x.SimModelVersion, '-'), ' ',
                             (SELECT CAST(COUNT(*) AS VARCHAR(9)) FROM trd.Commission k WHERE k.ExecutionId = x.ExecutionId))
                         FROM trd.Execution x"
                    )
                    .await,
                    [format!("BROKER {exec} - 0")]
                );
                let saved = store::book::load_in(c, Env::Paper, account).await.unwrap();
                let r = rebuild_broker::<Paper>(&saved, bot).unwrap();
                assert_eq!(r.ledger.executions()[0].commission, Decimal::ZERO);
                assert_eq!(r.ledger.entries().len(), 2);
            }
            3 => {
                assert_eq!(
                    text(
                        admin,
                        "SELECT CONCAT(CAST(Amount AS VARCHAR(20)), ' ', Currency, ' ', Env) FROM trd.Commission"
                    )
                    .await,
                    ["1.0000 USD PAPER"]
                );
                // A start now makes the same ledger: the position at the cost its late commission gave it.
                let saved = store::book::load_in(c, Env::Paper, account).await.unwrap();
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
                        admin,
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
            admin,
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
            admin,
            "SELECT CAST(COUNT(*) AS VARCHAR(9)) FROM trd.Position"
        )
        .await,
        ["0"]
    );
    assert_eq!(
        text(
            admin,
            &one("SELECT CAST(SUM(Amount) AS VARCHAR(30)) FROM trd.CashLedger WHERE AccountId = '{a}' AND Env = 'PAPER'")
        )
        .await,
        [four(w.ibkr.with(|b| b.usd))],
        "the books' USD is IBKR's"
    );
    assert_eq!(
        text(
            admin,
            "SELECT CONCAT(i.Purpose, ' ', s.Status) FROM trd.OrderIntent i
             JOIN trd.OrderState s ON s.IntentId = i.IntentId ORDER BY i.Seq"
        )
        .await,
        ["ENTRY FILLED", "TARGET FILLED", "STOP CANCELLED"]
    );

    // A start: the rows make the desk's own ledger again, and the books carry on from it with nothing to save
    // but the notes for the start after.
    let saved = store::book::load_in(c, Env::Paper, account).await.unwrap();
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
    let none = store::book::load(c, account).await.unwrap();
    assert!(none.cash.is_empty() && none.state.is_none());

    db.drop_it().await;
}

/// What a start reads back from the database, as the desk takes it.
async fn read_back(
    db: &mut Db,
    now: chrono::DateTime<Utc>,
) -> (Resume, tradingd::book::Rebuilt<Paper>) {
    let saved = store::book::load_in(&mut db.c, Env::Paper, db.account)
        .await
        .unwrap();
    let rebuilt = rebuild_broker::<Paper>(&saved, db.bot).unwrap();
    let open = store::book::open_orders(&mut db.c, Env::Paper, db.account)
        .await
        .unwrap()
        .iter()
        // The stand-in desk's own account id, as its orders carry it.
        .map(|r| open_order(r, AccountId::<Paper>::from_u128(1), db.bot).unwrap())
        .collect();
    (
        Resume {
            ledger: rebuilt.ledger.clone(),
            kept: serde_json::from_str(&rebuilt.kept).unwrap(),
            open,
            now,
        },
        rebuilt,
    )
}

fn journal(db: &Db) -> SqlJournal {
    SqlJournal {
        pool: db.pool.clone(),
        env: Env::Paper,
        account: db.account,
        bot: db.bot,
        engine_version: VERSION.into(),
    }
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn a_restart_mid_trade_carries_on_from_sql_server_with_the_orders_ibkr_still_has() {
    let mut db = Db::new().await;
    let (account, bot) = (db.account, db.bot);
    let j = journal(&db);
    let mut w = World::on(Ibkr::new(), vec![(0, enter("99", Some("102")))], |v| {
        v.with_journal(j)
    })
    .await;
    w.ibkr.with(|b| b.hold_commissions = true);
    let mut books = Books::new(bot, at(-600), VERSION);
    macro_rules! save {
        ($w:expr, $books:expr) => {{
            let step = $books.step_of(&$w.desk, &[], $w.desk.kept().to_string());
            store::book::save_in(&mut db.c, Env::Paper, account, bot, &step)
                .await
                .unwrap();
            step
        }};
    }
    save!(w, books);

    // The bracket is in the database before its step is saved: written down before IBKR saw it, with no event.
    w.minute("100").await;
    let written = store::book::open_orders(&mut db.c, Env::Paper, account)
        .await
        .unwrap();
    assert_eq!(
        written
            .iter()
            .map(|r| (r.purpose.as_str(), r.status.clone(), r.parent.is_some()))
            .collect::<Vec<_>>(),
        [
            ("ENTRY", None, false),
            ("TARGET", None, true),
            ("STOP", None, true)
        ]
    );
    // The step that follows finds them there and adds their events only.
    save!(w, books);
    assert_eq!(
        text(
            &mut db.admin,
            "SELECT CONCAT(CAST((SELECT COUNT(*) FROM trd.OrderIntent) AS VARCHAR(9)), ' ',
                 CAST((SELECT COUNT(*) FROM trd.RiskDecision) AS VARCHAR(9)), ' ',
                 CAST((SELECT COUNT(*) FROM trd.OrderEvent) AS VARCHAR(9)))"
        )
        .await,
        ["3 3 6"]
    );

    // The entry fills; its commission hasn't come when the service stops.
    let [entry, target, stop] = w.bracket();
    let qty = w.at_ibkr(entry).3;
    w.fill(entry, qty, None).await;
    save!(w, books);
    // What the database holds as open is what the desk itself would say, order for order.
    let from_sql = store::book::open_orders(&mut db.c, Env::Paper, account)
        .await
        .unwrap();
    let from_desk = open_orders(w.desk.booked());
    assert_eq!(
        from_sql
            .iter()
            .map(|r| (
                r.id,
                r.parent,
                r.status.as_deref() == Some("WORKING"),
                r.filled
            ))
            .collect::<Vec<_>>(),
        from_desk
            .iter()
            .map(|o| (
                o.intent.id.as_u128(),
                o.parent.map(|p| p.as_u128()),
                o.acked,
                o.filled
            ))
            .collect::<Vec<_>>()
    );
    assert_eq!(from_sql.len(), 2, "the take-profit and the stop");
    let before = w.desk.ledger().clone();
    let calls = w.ibkr.with(|b| b.place_calls);

    // The service starts again, from the database alone.
    let later = at(5);
    let (resume, rebuilt) = read_back(&mut db, later).await;
    same_books(&resume.ledger, &before, "at the restart");
    let j = journal(&db);
    let mut w = w.restarted_on(vec![], resume, |v| v.with_journal(j)).await;
    let mut books = Books::resumed_of(bot, later, VERSION, &w.desk, 0, &rebuilt);
    assert_eq!(
        w.ibkr.with(|b| b.place_calls),
        calls,
        "nothing is sent again"
    );
    assert_eq!(w.desk.open_intents().len(), 2);

    // The commission the old run never saw comes now: it is saved for the fill the old run saved.
    w.ibkr.send_late_commissions();
    w.sync().await;
    let step = save!(w, books);
    assert_eq!(step.commissions.len(), 1, "{step:?}");
    assert!(step.executions.is_empty());
    assert_eq!(
        text(
            &mut db.admin,
            "SELECT CONCAT(x.ExecRef, ' ', CAST(k.Amount AS VARCHAR(20))) FROM trd.Execution x
             JOIN trd.Commission k ON k.ExecutionId = x.ExecutionId"
        )
        .await,
        [format!(
            "{} 1.0000",
            w.ibkr
                .with(|b| b.executions[0].execution.execution_id.clone())
        )]
    );
    let (round, failed) = w.check(engine::reconciler::Why::Startup).await;
    assert_eq!(
        (round.actions.clone(), failed),
        (vec![], Vec::<String>::new()),
        "{round:?}"
    );

    // The take-profit sells, IBKR cancels the stop, and the new run's books close the old run's trade.
    w.fill(target, qty, None).await;
    w.ibkr.send_late_commissions();
    w.sync().await;
    save!(w, books);
    w.finish(0);
    assert_eq!(
        text(
            &mut db.admin,
            "SELECT CONCAT(i.Purpose, ' ', s.Status) FROM trd.OrderIntent i
             JOIN trd.OrderState s ON s.IntentId = i.IntentId ORDER BY i.Seq"
        )
        .await,
        ["ENTRY FILLED", "TARGET FILLED", "STOP CANCELLED"]
    );
    assert_eq!(
        text(
            &mut db.admin,
            "SELECT CONCAT(CAST(COUNT(*) AS VARCHAR(9)), ' ', MAX(ExitReason), ' ',
                 CAST(MAX(NetPnlNative) AS VARCHAR(20))) FROM trd.Trade"
        )
        .await,
        [format!(
            "1 TARGET {}",
            four(w.desk.ledger().trades()[0].closed.as_ref().unwrap().net_usd)
        )]
    );
    assert_eq!(
        text(
            &mut db.admin,
            "SELECT CAST(SUM(Amount) AS VARCHAR(30)) FROM trd.CashLedger WHERE Env = 'PAPER'"
        )
        .await,
        [four(w.ibkr.with(|b| b.usd))]
    );
    let _ = stop;
    // And a start after that makes the same books once more, with nothing open.
    let (resume, _) = read_back(&mut db, at(10)).await;
    same_books(&resume.ledger, w.desk.ledger(), "after the close");
    assert!(resume.open.is_empty());
    drop(w);
    db.drop_it().await;
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn an_order_written_down_whose_run_died_before_its_first_event_is_known_at_the_restart() {
    let mut db = Db::new().await;
    let (account, bot) = (db.account, db.bot);
    let j = journal(&db);
    let mut w = World::on(Ibkr::new(), vec![(0, enter("99", Some("102")))], |v| {
        v.with_journal(j)
    })
    .await;
    let mut books = Books::new(bot, at(-600), VERSION);
    let step = books.step_of(&w.desk, &[], w.desk.kept().to_string());
    store::book::save_in(&mut db.c, Env::Paper, account, bot, &step)
        .await
        .unwrap();
    // The bracket goes to IBKR, and the service dies before the step with its events is saved.
    w.minute("100").await;
    assert_eq!(w.ibkr.with(|b| b.orders.len()), 3);
    let (resume, rebuilt) = read_back(&mut db, at(5)).await;
    assert_eq!(resume.open.len(), 3);
    assert!(resume.open.iter().all(|o| !o.acked));
    let mut w = w.restarted(vec![], resume).await;
    let mut books = Books::resumed_of(bot, at(5), VERSION, &w.desk, 0, &rebuilt);
    w.sync().await;
    // Nothing was kept about what the entry's position would be, so the desk cancels it, and IBKR cancels the
    // two children with it. All three are known orders: none is a stranger's, and none is left open.
    assert_eq!(
        w.ibkr
            .with(|b| b.orders.values().filter(|o| o.live()).count()),
        0
    );
    assert!(
        w.desk.open_intents().is_empty(),
        "{:?}",
        w.desk.open_intents()
    );
    let (round, failed) = w.check(engine::reconciler::Why::Startup).await;
    assert_eq!(failed, Vec::<String>::new());
    assert_eq!(round.outcome, engine::reconciler::Outcome::Ok, "{round:?}");
    assert!(w.desk.blocks(&aapl()).is_empty());
    let step = books.step_of(&w.desk, &[], w.desk.kept().to_string());
    store::book::save_in(&mut db.c, Env::Paper, account, bot, &step)
        .await
        .unwrap();
    assert_eq!(
        text(
            &mut db.admin,
            "SELECT CONCAT(i.Purpose, ' ', s.Status) FROM trd.OrderIntent i
             JOIN trd.OrderState s ON s.IntentId = i.IntentId ORDER BY i.Seq"
        )
        .await,
        ["ENTRY CANCELLED", "TARGET CANCELLED", "STOP CANCELLED"]
    );
    assert!(
        store::book::open_orders(&mut db.c, Env::Paper, account)
            .await
            .unwrap()
            .is_empty()
    );
    w.finish(1);
    drop(w);
    db.drop_it().await;
}

// ---- Beside the books: IBKR's order numbers, the checks and the simulator's rows (part 3c) -----------------------

fn ibkr_session() -> Session {
    Session {
        env: Env::Paper,
        account_code: standin::support::PAPER_ACCOUNT.into(),
        client_id: 11,
    }
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn ibkrs_order_numbers_are_saved_before_the_orders_leave_and_a_start_goes_on_after_them() {
    let mut db = Db::new().await;
    let s = ibkr_session();
    assert_eq!(
        broker_order::before(&mut db.c, &s).await.unwrap(),
        Before::default()
    );
    let saver = order_id_saver(db.engine.clone(), s.clone());
    let j = journal(&db);
    let mut w = World::on_with(
        Ibkr::new(),
        vec![(0, enter("99", Some("102")))],
        |v| v.with_journal(j),
        |o| o.save_order_id = saver,
    )
    .await;
    w.minute("100").await;
    let [entry, target, stop] = w.bracket();
    let pairs: Vec<(u128, i32)> = [entry, target, stop]
        .iter()
        .map(|id| (w.intent(*id).as_u128(), *id))
        .collect();
    assert_eq!(
        text(
            &mut db.admin,
            "SELECT CONCAT(LOWER(CAST(IntentId AS CHAR(36))), ' ', Env, ' ', BrokerAccountCode, ' ',
                 CAST(ClientId AS VARCHAR(9)), ' ', CAST(BrokerOrderId AS VARCHAR(9)))
             FROM trd.BrokerOrder ORDER BY Seq"
        )
        .await,
        pairs
            .iter()
            .map(|(i, id)| format!("{} PAPER DU4200002 11 {id}", guid(*i)))
            .collect::<Vec<_>>()
    );
    let before = broker_order::before(&mut db.c, &s).await.unwrap();
    assert_eq!(
        before,
        Before {
            last: Some(stop.max(target).max(entry)),
            open: pairs.iter().map(|p| p.0).collect(),
        }
    );
    // Another client id of the same account counts its own numbers.
    let other = Session {
        client_id: 12,
        ..s.clone()
    };
    assert_eq!(
        broker_order::before(&mut db.c, &other).await.unwrap().last,
        None
    );

    // The same pair again, after an answer that was lost, changes nothing.
    broker_order::save(&mut db.c, &s, pairs[0].0, pairs[0].1)
        .await
        .unwrap();
    assert_eq!(
        text(
            &mut db.admin,
            "SELECT CAST(COUNT(*) AS VARCHAR(9)) FROM trd.BrokerOrder"
        )
        .await,
        ["3"]
    );

    // The entry fills and its step is saved: an ended order is no longer one that may still leave.
    let mut books = Books::new(db.bot, at(-600), VERSION);
    let qty = w.at_ibkr(entry).3;
    w.fill(entry, qty, None).await;
    let step = books.step_of(&w.desk, &[], w.desk.kept().to_string());
    store::book::save_in(&mut db.c, Env::Paper, db.account, db.bot, &step)
        .await
        .unwrap();
    let before = broker_order::before(&mut db.c, &s).await.unwrap();
    assert_eq!(before.open, [pairs[1].0, pairs[2].0]);

    // IBKR forgets its orders overnight and counts from 1 again. The start goes on after the saved numbers: the
    // protection it puts back for the shares gets new ones.
    let (mut resume, _) = read_back(&mut db, at(5)).await;
    resume.open.clear();
    let kept = w.ibkr.with(|b| {
        let n = b.orders.len();
        b.orders.clear();
        n
    });
    assert_eq!(kept, 3);
    let saver = order_id_saver(db.engine.clone(), s.clone());
    let j = journal(&db);
    let last = before.last;
    let mut w = w
        .restarted_with(
            vec![],
            resume,
            |v| v.with_journal(j),
            |o| {
                o.save_order_id = saver;
                o.last_saved_order_id = last;
            },
        )
        .await;
    w.sync().await;
    let new: Vec<i32> = w.ibkr.with(|b| b.orders.keys().copied().collect());
    assert_eq!(new.first(), Some(&(last.unwrap() + 1)), "{:?}", w.notes);
    assert_eq!(
        text(
            &mut db.admin,
            "SELECT CONCAT(CAST(COUNT(*) AS VARCHAR(9)), ' ', CAST(MAX(BrokerOrderId) AS VARCHAR(9)))
             FROM trd.BrokerOrder"
        )
        .await,
        [format!("{} {}", 3 + new.len(), new.last().unwrap())]
    );
    drop(w);
    db.drop_it().await;
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn an_order_whose_number_cant_be_saved_is_not_sent() {
    let db = Db::new().await;
    // The writer's database is away.
    let mut away = db.engine.clone();
    away.database = format!("{}_gone", db.name);
    let saver = order_id_saver(away, ibkr_session());
    let j = journal(&db);
    let mut w = World::on_with(
        Ibkr::new(),
        vec![(0, enter("99", Some("102")))],
        |v| v.with_journal(j),
        |o| o.save_order_id = saver,
    )
    .await;
    w.minute("100").await;
    assert_eq!(w.ibkr.with(|b| (b.orders.len(), b.place_calls)), (0, 0));
    assert_eq!(w.held(), Decimal::ZERO);
    assert!(
        w.notes
            .iter()
            .any(|n| format!("{n:?}").contains("database")),
        "{:?}",
        w.notes
    );

    // The orders were written down and have no number. Each takes one number and keeps it, and no two share one.
    let mut db = db;
    let s = ibkr_session();
    let ids: Vec<u128> = store::book::open_orders(&mut db.c, Env::Paper, db.account)
        .await
        .unwrap()
        .iter()
        .map(|r| r.id)
        .collect();
    assert_eq!(ids.len(), 3);
    broker_order::save(&mut db.c, &s, ids[0], 41).await.unwrap();
    broker_order::save(&mut db.c, &s, ids[0], 41).await.unwrap();
    assert!(matches!(
        broker_order::save(&mut db.c, &s, ids[0], 42).await,
        Err(SaveError::Taken)
    ));
    assert!(matches!(
        broker_order::save(&mut db.c, &s, ids[1], 41).await,
        Err(SaveError::Taken)
    ));
    // The same number under another client id is another number.
    let other = Session {
        client_id: 12,
        ..s.clone()
    };
    broker_order::save(&mut db.c, &other, ids[1], 41)
        .await
        .unwrap();
    // An intent that was never written down has no row to point at.
    assert!(matches!(
        broker_order::save(&mut db.c, &s, 77, 43).await,
        Err(SaveError::Store(_))
    ));
    assert_eq!(
        text(
            &mut db.admin,
            "SELECT CONCAT(CAST(ClientId AS VARCHAR(9)), ' ', CAST(BrokerOrderId AS VARCHAR(9)))
             FROM trd.BrokerOrder ORDER BY Seq"
        )
        .await,
        ["11 41", "12 41"]
    );
    drop(w);
    db.drop_it().await;
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn every_check_is_saved_and_a_difference_once_until_it_is_resolved() {
    let mut db = Db::new().await;
    let j = journal(&db);
    let mut w = World::on(Ibkr::new(), vec![], |v| v.with_journal(j)).await;
    let started = Utc.with_ymd_and_hms(2026, 3, 2, 14, 0, 0).unwrap();
    let open = store::recon::open_diffs(&mut db.c, db.account, "PAPER")
        .await
        .unwrap();
    let mut log = RunLog::new(db.account, Env::Paper, started, &open);
    let mut n = 0;
    let mut checked = |round: Round| {
        n += 1;
        Checked { at: at(n), round }
    };

    // A clean check, then IBKR's cash is 1,000 USD short at two checks running: a difference.
    let clean = checked(w.check(Why::Startup).await.0);
    assert_eq!(clean.round.outcome, Outcome::Ok, "{clean:?}");
    w.ibkr.with(|b| b.usd -= Decimal::from(1_000));
    let first = checked(w.check(Why::Periodic).await.0);
    let second = checked(w.check(Why::Periodic).await.0);
    let third = checked(w.check(Why::Close).await.0);
    assert_eq!(
        (
            second.round.differences.len(),
            third.round.differences.len()
        ),
        (1, 1),
        "{first:?} {second:?}"
    );
    let rows = log.rows(&[clean, first.clone(), second.clone(), third.clone()]);
    for r in &rows {
        store::recon::save_run(&mut db.c, r).await.unwrap();
        // Saved again after a lost answer: nothing changes.
        store::recon::save_run(&mut db.c, r).await.unwrap();
    }
    let runs = "SELECT CONCAT(TriggerType, ' ', Result, ' ', CAST(DiffCount AS VARCHAR(9)), ' ',
                    CONVERT(VARCHAR(19), StartedUtc, 120))
                FROM trd.ReconciliationRun ORDER BY StartedUtc";
    let stamp = |m: i64| at(m).format("%Y-%m-%d %H:%M:%S").to_string();
    let new_with_first = first.round.differences.len();
    assert_eq!(
        text(&mut db.admin, runs).await,
        [
            format!("STARTUP OK 0 {}", stamp(1)),
            format!(
                "PERIODIC {} {new_with_first} {}",
                first.round.outcome.db_name(),
                stamp(2)
            ),
            format!("PERIODIC MISMATCH {} {}", 1 - new_with_first, stamp(3)),
            format!("EOD MISMATCH 0 {}", stamp(4)),
        ]
    );
    let open = store::recon::open_diffs(&mut db.c, db.account, "PAPER")
        .await
        .unwrap();
    let d = &second.round.differences[0];
    assert_eq!(
        open.iter()
            .map(|o| (o.kind.as_str(), &o.symbol, &o.expected, &o.actual))
            .collect::<Vec<_>>(),
        [("CASH", &None, &d.expected, &d.actual)]
    );

    // A start after a stop reads what is open: the difference the next check finds again isn't written twice.
    let mut log = RunLog::new(
        db.account,
        Env::Paper,
        started + chrono::TimeDelta::hours(1),
        &open,
    );
    let again = checked(w.check(Why::Startup).await.0);
    assert_eq!(again.round.differences.len(), 1);
    let rows = log.rows(std::slice::from_ref(&again));
    assert!(rows[0].diffs.is_empty(), "{rows:?}");
    store::recon::save_run(&mut db.c, &rows[0]).await.unwrap();

    // You resolve it, and it is told so. If the next check still finds it, it is a new difference.
    batch(
        &mut db.admin,
        "UPDATE trd.ReconciliationDiff SET Resolution = N'looked at it', ResolvedUtc = SYSUTCDATETIME();"
            .into(),
    )
    .await;
    let open = store::recon::open_diffs(&mut db.c, db.account, "PAPER")
        .await
        .unwrap();
    assert!(open.is_empty());
    log.seed(&open);
    let after = checked(w.check(Why::Manual).await.0);
    let rows = log.rows(std::slice::from_ref(&after));
    assert_eq!(rows[0].diffs.len(), 1, "{rows:?}");
    store::recon::save_run(&mut db.c, &rows[0]).await.unwrap();
    assert_eq!(
        text(
            &mut db.admin,
            "SELECT CONCAT(CAST(COUNT(*) AS VARCHAR(9)), ' ', CAST(COUNT(ResolvedUtc) AS VARCHAR(9)), ' ',
                 CAST((SELECT COUNT(*) FROM trd.ReconciliationRun) AS VARCHAR(9)))
             FROM trd.ReconciliationDiff"
        )
        .await,
        ["2 1 6"]
    );
    drop(w);
    db.drop_it().await;
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn the_simulators_rows_are_saved_beside_what_ibkr_did() {
    let mut db = Db::new().await;
    let (account, bot) = (db.account, db.bot);
    let j = journal(&db);
    let exit = domain::Signal::Exit { reason: "done" };
    let mut w = World::on(
        Ibkr::new(),
        vec![(0, enter("99", Some("102"))), (2, exit)],
        |v| v.with_journal(j),
    )
    .await;
    let mut books = Books::new(bot, at(-600), VERSION);
    // Simulator settings you saved, with only the TAF changed, so the predictions are as before and the version
    // is theirs.
    let mut model = sim::model::Model::default();
    model.reg.taf_per_share = d("0.000195");
    engine::venue::Venue::set_model(w.desk.venue_mut(), &model);
    w.minute("100").await;
    let [entry, target, stop] = w.bracket();
    let qty = w.at_ibkr(entry).3;
    w.fill(entry, qty, None).await;
    w.quote(d("99.99"), d("100.01"), 6).await;
    let epoch = w.desk.epoch();
    let due = w.desk.venue_mut().take_shadow();
    assert_eq!(due.len(), 1);
    let first = shadow_rows(Env::Paper, epoch, &due);
    // The order's own rows are saved with its step, before the comparison row that points at it.
    let step = books.step_of(&w.desk, &[], w.desk.kept().to_string());
    store::book::save_in(&mut db.c, Env::Paper, account, bot, &step)
        .await
        .unwrap();
    for r in &first {
        store::shadow::save(&mut db.c, r).await.unwrap();
        store::shadow::save(&mut db.c, r).await.unwrap();
    }

    w.minute("100").await;
    w.minute("100.50").await;
    w.quote(d("100.49"), d("100.51"), 1).await;
    w.fill(target, w.at_ibkr(target).3, Some(100.0)).await;
    let rest = shadow_rows(Env::Paper, epoch, &w.desk.venue_mut().take_all_shadow());
    assert_eq!(rest.len(), 2);
    for r in &rest {
        store::shadow::save(&mut db.c, r).await.unwrap();
    }

    let read = store::shadow::compared(&mut db.c, "PAPER", at(-600), at(600))
        .await
        .unwrap();
    assert_eq!(read.len(), 3);
    let of = |order: i32| {
        let intent = w.intent(order).as_u128();
        let saved = first
            .iter()
            .chain(&rest)
            .find(|r| r.intent == intent)
            .expect("a row for the order");
        let read = read.iter().find(|r| r.intent == intent).expect("read back");
        assert_eq!(
            (&read.version, &read.predicted, &read.actual),
            (&saved.version, &saved.predicted, &saved.actual)
        );
        assert_eq!(read.version, model.version());
        read.clone()
    };
    let bought = of(entry);
    assert!(bought.buy);
    let actual = bought.actual.expect("IBKR filled it");
    assert_eq!((actual.qty, actual.avg_price), (dec(qty), d("100.06")));
    // IBKR's fill came in the minute the order was sent, on the wall clock the desk's times count from.
    assert_eq!(actual.first_fill_utc, at(1));
    let (predicted, basis) = bought.predicted.expect("the simulator filled it");
    assert_eq!((predicted.qty, basis.as_str()), (dec(qty), "Marketable"));
    let sold = of(target);
    assert_eq!(sold.actual.map(|a| a.avg_price), Some(d("100")));
    assert_eq!(of(stop).actual, None);
    assert_eq!(
        text(
            &mut db.admin,
            "SELECT CONCAT(CAST(COUNT(*) AS VARCHAR(9)), ' ', MIN(Env), ' ', MAX(Env)) FROM trd.SimShadow"
        )
        .await,
        ["3 PAPER PAPER"]
    );
    drop(w);
    db.drop_it().await;
}

// ---- The Paper day's own store (part 4b) -----------------------------------------------------------------------------

/// The Paper day's side of the database, as the service makes it: what a start reads and what the day saves,
/// each in Paper's rows and none in Virtual's.
#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn the_paper_day_reads_and_writes_sql_server_as_the_service() {
    use tradingd::day::{AuditRow, Reads};
    use tradingd::paper::PaperStore;
    use tradingd::paper_sql::SqlPaperStore;

    let mut db = Db::new().await;
    let (account, bot) = (db.account, db.bot);
    let (a, b) = (guid(account), guid(bot));
    let now = Utc.with_ymd_and_hms(2026, 3, 2, 14, 0, 0).unwrap();
    let store_for =
        |code: &str| SqlPaperStore::new(db.pool.clone(), db.engine.clone(), code.into(), 11);
    let store = store_for("DU1234567");

    // Virtual's simulator settings, which the Paper day's shadow simulator uses too: read through the Paper store.
    let mut model = sim::model::Model::default();
    model.params.arrival_ms = 120;
    assert_eq!(
        tradingd::day::Reads::sim_model(&store).await.unwrap(),
        sim::model::Model::default()
    );
    store::simulator::save(&mut db.admin, "ravni", &model)
        .await
        .unwrap();
    assert_eq!(
        tradingd::day::Reads::sim_model(&store).await.unwrap(),
        model
    );

    // A second Paper account without a bot, and a code no account has: neither has anything to run.
    let limits = risk::Limits::broker_defaults(Decimal::from(140_000));
    store::accounts::create_paper(
        &mut db.admin,
        &store::accounts::NewPaper {
            name: "Paper two",
            broker_code: "DU7654321",
            equity_cad: Decimal::from(140_000),
            limits: &limits,
            created_by: "test",
        },
    )
    .await
    .unwrap();
    assert!(store_for("DU7654321").setup(now).await.unwrap().is_none());
    assert!(store_for("DU0000001").setup(now).await.unwrap().is_none());

    // The account with its bot: its own limits, and no capital of its own.
    let setup = store
        .setup(now)
        .await
        .unwrap()
        .expect("the account has a bot");
    assert_eq!((setup.account_id, setup.bot_id), (account, bot));
    assert_eq!(setup.starting_cad, Decimal::ZERO);
    assert_eq!(setup.limits, limits);
    assert_eq!(setup.spent_this_month_usd, Decimal::ZERO);
    assert_eq!(
        Reads::limits(&store, account).await.unwrap(),
        Some(limits.clone())
    );

    // Its approvals are Paper's: a Virtual bot's approval of the same stock isn't read.
    let virt = store::accounts::create_virtual(
        &mut db.admin,
        &store::accounts::NewVirtual {
            name: "Virtual",
            starting_cad: Decimal::from(100_000),
            bot_name: "Virtual bot",
            limits: &risk::Limits::virtual_defaults(Decimal::from(100_000)),
            created_by: "test",
        },
    )
    .await
    .unwrap();
    batch(
        &mut db.admin,
        format!(
            "INSERT ref.Instrument (Symbol, PrimaryExchange, Currency, Name) VALUES ('MSFT', 'NASDAQ', 'USD', N'Microsoft');
             INSERT trd.UniverseEntry (BotId, Env, InstrumentId, Scope, TradingDate, CanMonitor, CanTrade, RevokedUtc)
             SELECT '{}', 'VIRTUAL', InstrumentId, 'STANDING', NULL, 1, 1, NULL FROM ref.Instrument WHERE Symbol = 'MSFT';
             INSERT trd.UniverseEntry (BotId, Env, InstrumentId, Scope, TradingDate, CanMonitor, CanTrade, RevokedUtc)
             SELECT '{b}', 'PAPER', InstrumentId, 'STANDING', NULL, 1, 1, NULL FROM ref.Instrument WHERE Symbol = 'AAPL';",
            guid(virt.bot_id)
        ),
    )
    .await;
    let day = chrono::NaiveDate::from_ymd_opt(2026, 3, 2).unwrap();
    let watched = Reads::universe(&store, bot, day).await.unwrap();
    assert_eq!(
        watched
            .iter()
            .map(|w| w.approval.symbol.to_string())
            .collect::<Vec<_>>(),
        ["AAPL"]
    );

    // A start with nothing saved yet.
    let empty = store.load(account).await.unwrap();
    assert!(empty.saved.cash.is_empty() && empty.open.is_empty() && empty.diffs.is_empty());
    assert_eq!(empty.numbers, Before::default());

    // A trade's steps up to the entry's fill, saved by the day; the bracket's exits are still at IBKR.
    let (w, _, steps) = session(bot).await;
    let [entry, target, stop] = w.bracket();
    for step in &steps[..3] {
        store.save_book(account, bot, step).await.unwrap();
        store.save_book(account, bot, step).await.unwrap();
    }
    // The order numbers, saved through the hook the adapter calls before an order leaves.
    let save = store.order_ids();
    for id in [entry, target, stop] {
        save(w.intent(id), id).unwrap();
        save(w.intent(id), id).unwrap();
    }
    assert!(
        save(w.intent(entry), 999).is_err(),
        "an intent keeps its number"
    );
    // A check that found a difference, and one order's comparison row.
    let run = store::recon::RunRow {
        run_id: 0x51,
        account_id: account,
        env: "PAPER".into(),
        trigger: "PERIODIC".into(),
        started_utc: now,
        finished_utc: now + chrono::TimeDelta::seconds(1),
        result: "MISMATCH".into(),
        diffs: vec![store::recon::DiffRow {
            diff_id: 0x52,
            kind: "CASH".into(),
            symbol: None,
            expected: "100000 USD".into(),
            actual: "99000 USD".into(),
        }],
    };
    store.save_run(&run).await.unwrap();
    store.save_run(&run).await.unwrap();
    let shadow = store::shadow::ShadowRow {
        intent: w.intent(entry).as_u128(),
        env: "PAPER".into(),
        version: "sim test".into(),
        predicted: None,
        actual: None,
        ended_utc: now,
    };
    store.save_shadow(&shadow).await.unwrap();
    store.save_shadow(&shadow).await.unwrap();

    // What the next start reads: the books, the two exits not ended, the numbers and the open difference.
    let loaded = store.load(account).await.unwrap();
    assert_eq!(
        loaded.saved,
        store::book::load_in(&mut db.c, Env::Paper, account)
            .await
            .unwrap()
    );
    let rebuilt = rebuild_broker::<Paper>(&loaded.saved, bot).unwrap();
    assert_eq!(
        rebuilt.ledger.position(&aapl()).unwrap().qty,
        dec(w.at_ibkr(entry).3)
    );
    let open: Vec<(u128, &str)> = loaded
        .open
        .iter()
        .map(|o| (o.id, o.purpose.as_str()))
        .collect();
    assert_eq!(
        open,
        [
            (w.intent(target).as_u128(), "TARGET"),
            (w.intent(stop).as_u128(), "STOP")
        ]
    );
    assert_eq!(loaded.numbers.last, Some(stop.max(target).max(entry)));
    assert_eq!(
        loaded.numbers.open,
        [w.intent(target).as_u128(), w.intent(stop).as_u128()]
    );
    assert_eq!(loaded.diffs.len(), 1);
    assert_eq!(
        (loaded.diffs[0].diff_id, loaded.diffs[0].kind.as_str()),
        (0x52, "CASH")
    );
    assert!(loaded.yours.is_empty());
    // What the reconciliation screen changes is read again without the books: shares marked as yours, as the
    // service marks them, and the differences still open once one is resolved.
    assert!(
        store::recon::mark_holding(
            &mut db.c,
            account,
            "PAPER",
            "AAPL",
            dec(12.0),
            None,
            "ravni"
        )
        .await
        .unwrap()
    );
    assert!(
        store::recon::mark_holding(&mut db.c, account, "PAPER", "MSFT", dec(3.0), None, "ravni")
            .await
            .unwrap()
    );
    assert!(
        store::recon::mark_holding(&mut db.c, account, "PAPER", "MSFT", dec(0.0), None, "ravni")
            .await
            .unwrap()
    );
    let marked = store.marked(account).await.unwrap();
    assert_eq!(
        marked.yours,
        std::collections::BTreeMap::from([("AAPL".to_string(), dec(12.0))])
    );
    assert_eq!(marked.diffs, loaded.diffs);
    assert_eq!(store.load(account).await.unwrap().yours, marked.yours);
    assert!(
        store::recon::resolve(&mut db.c, "PAPER", 0x52, "seen", "ravni")
            .await
            .unwrap()
    );
    let marked = store.marked(account).await.unwrap();
    assert!(marked.diffs.is_empty());
    assert_eq!(marked.yours.len(), 1);
    // The other account's start reads none of it.
    let other = store_for("DU7654321").load(account + 1).await.unwrap();
    assert!(other.saved.cash.is_empty() && other.open.is_empty() && other.numbers.last.is_none());
    assert!(other.yours.is_empty() && other.diffs.is_empty());

    // The journal writes an order down in Paper's rows before it is sent.
    let mut journal = store.journal(account, bot);
    assert_eq!(
        (journal.env, journal.account, journal.bot),
        (Env::Paper, account, bot)
    );
    engine::venue::Journal::<Paper>::commit(&mut journal, &[])
        .await
        .unwrap();

    // The engine's audit row, an AI call saved twice, an event and the bot's state.
    let audit = |actor: &'static str| AuditRow {
        actor,
        action: if actor == "SYSTEM" {
            "BROKER_SYNC"
        } else {
            "START"
        }
        .into(),
        env: Some("PAPER"),
        entity: Some(("Account".into(), account)),
        details_json: "{\"usd\":\"100000\"}".into(),
    };
    store.save_audit(&audit("SYSTEM")).await.unwrap();
    // A row the database refuses for itself is told apart from a database that is away: it isn't tried again.
    assert!(matches!(
        store.save_audit(&audit("NOBODY")).await,
        Err(tradingd::day::BookError::Refused(_))
    ));
    let call = store::ai::CallRow {
        call_id: 0xCA11,
        bot_id: bot,
        env: "PAPER".into(),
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
        cost_usd: d("0.25"),
        http_status: Some(200),
        stop_reason: Some("end_turn".into()),
        provider_request_id: Some("req_011CTestRequestId0001".into()),
        outcome: "OK".into(),
        request_json: Some("{\"model\":\"claude-opus-5-5\"}".into()),
        response_json: Some("{\"id\":\"msg_01\"}".into()),
        started_utc: now,
        finished_utc: Some(now + chrono::TimeDelta::seconds(30)),
    };
    store.save_call(&call).await.unwrap();
    store.save_call(&call).await.unwrap();
    store
        .record_event("PAPER_DAY_STARTED", "{\"account\":\"x\"}")
        .await
        .unwrap();
    store.bot_status(bot, "SUSPENDED").await.unwrap();
    let one = |sql: &str| sql.replace("{a}", &a).replace("{b}", &b);
    assert_eq!(
        text(
            &mut db.admin,
            &one("SELECT CONCAT(Action, ' ', Env, ' ', Actor) FROM ops.AuditLog WHERE Action = 'BROKER_SYNC'")
        )
        .await,
        ["BROKER_SYNC PAPER SYSTEM"]
    );
    assert_eq!(
        text(
            &mut db.admin,
            &one(
                "SELECT CONCAT(Env, ' ', Purpose, ' ', CAST(COUNT(*) AS VARCHAR(9))) FROM ai.[Call]
                  WHERE BotId = '{b}' GROUP BY Env, Purpose"
            )
        )
        .await,
        ["PAPER MORNING 1"]
    );
    assert_eq!(
        text(
            &mut db.admin,
            "SELECT CONCAT(EventType, ' ', Env) FROM ops.SystemEvent WHERE EventType = 'PAPER_DAY_STARTED'"
        )
        .await,
        ["PAPER_DAY_STARTED PAPER"]
    );
    assert_eq!(
        text(
            &mut db.admin,
            &one("SELECT Status FROM trd.Bot WHERE BotId = '{b}'")
        )
        .await,
        ["SUSPENDED"]
    );
    assert_eq!(
        text(
            &mut db.admin,
            &one("SELECT CONCAT(r.Result, ' ', CAST(COUNT(d.DiffId) AS VARCHAR(9))) FROM trd.ReconciliationRun r
                  LEFT JOIN trd.ReconciliationDiff d ON d.RunId = r.RunId WHERE r.AccountId = '{a}' GROUP BY r.Result")
        )
        .await,
        ["MISMATCH 1"]
    );
    // This month's AI spend, as the next setup reads it: both bots' calls count against the one cap.
    let again = store
        .setup(now + chrono::TimeDelta::minutes(5))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(again.spent_this_month_usd, d("0.25"));
    drop(store);
    db.drop_it().await;
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn the_cash_plans_conversion_is_saved_to_sql_server_and_made_again_from_it() {
    let mut db = Db::new().await;
    let (account, bot) = (db.account, db.bot);
    let a = guid(account);
    let mut w = World::new(vec![]).await;
    let mut books = Books::new(bot, at(-600), VERSION);
    let first = books.step_of(&w.desk, &[], w.desk.kept().to_string());
    w.minute("100").await;
    // The morning's conversion, its commission charged in CAD.
    w.desk
        .book_conversion(execution::ledger::BrokerConversion {
            usd: d("25000"),
            cad: d("35003.75"),
            fee: d("2.80"),
            fee_currency: Currency::Cad,
            at: w.now,
        })
        .unwrap();
    let second = books.step_of(&w.desk, &[], w.desk.kept().to_string());
    assert_eq!(second.conversions.len(), 1);
    for step in [&first, &second, &second] {
        store::book::save_in(&mut db.c, Env::Paper, account, bot, step)
            .await
            .unwrap();
    }
    let one = |sql: &str| sql.replace("{a}", &a);
    assert_eq!(
        text(
            &mut db.admin,
            &one("SELECT CONCAT(Env, ' ', FromCurrency, ' ', ToCurrency, ' ', CAST(FromAmount AS VARCHAR(20)), ' ',
                     CAST(ToAmount AS VARCHAR(20)), ' ', CAST(Rate AS VARCHAR(20)), ' ', RateSource, ' ',
                     CAST(FeeAmount AS VARCHAR(20)), ' ', FeeCurrency, ' ', Reason, ' ', ISNULL(LOWER(CAST(IntentId AS VARCHAR(36))), '-'))
                  FROM trd.FxConversion WHERE AccountId = '{a}'")
        )
        .await,
        ["PAPER CAD USD 35003.7500 25000.0000 0.71420919 BROKER_FILL 2.8000 CAD BROKER -"]
    );
    assert_eq!(
        text(
            &mut db.admin,
            &one(
                "SELECT CONCAT(EntryType, ' ', Currency, ' ', CAST(Amount AS VARCHAR(20)))
                  FROM trd.CashLedger WHERE AccountId = '{a}' AND Env = 'PAPER' ORDER BY Seq"
            )
        )
        .await,
        [
            "BROKER_SYNC USD 100000.0000",
            "BROKER_SYNC CAD 35006.5500",
            "FX_CONVERT CAD -35003.7500",
            "FX_CONVERT USD 25000.0000",
            "FX_FEE CAD -2.8000",
        ]
    );
    // A start makes the same books from the rows.
    let saved = store::book::load_in(&mut db.c, Env::Paper, account)
        .await
        .unwrap();
    let r = rebuild_broker::<Paper>(&saved, bot).unwrap();
    same_books(&r.ledger, w.desk.ledger(), "after the conversion");
    assert_eq!(r.ledger.conversions(), w.desk.ledger().conversions());
    assert_eq!(r.ledger.cash(Currency::Cad), d("0"));
    r.ledger.check().unwrap();
    db.drop_it().await;
}

// ---- The Live day's rows (Stage 5, B80) -------------------------------------------------------------------------

/// A Live account's books go to SQL Server as Paper's do, in Live's rows, and the Live day's store reads its own
/// account, its starts and nothing of Paper's.
#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn a_live_accounts_books_and_starts_are_saved_in_lives_rows() {
    use tradingd::paper::PaperStore;
    use tradingd::paper_sql::SqlPaperStore;

    let mut db = Db::new().await;
    let limits = risk::Limits::broker_defaults(Decimal::from(25_000));
    let live = store::accounts::create_live(
        &mut db.admin,
        &store::accounts::NewPaper {
            name: "Live",
            broker_code: "U7654321",
            equity_cad: Decimal::from(25_000),
            limits: &limits,
            created_by: "test",
        },
    )
    .await
    .unwrap();
    let live_bot: u128 = 0x1B07;
    let store = SqlPaperStore::live(db.pool.clone(), db.engine.clone(), "U7654321".into(), 21);
    let now = Utc.with_ymd_and_hms(2026, 3, 2, 14, 0, 0).unwrap();
    // No bot yet: a Live bot comes from a promotion.
    assert!(store.setup(now).await.unwrap().is_none());
    batch(
        &mut db.admin,
        format!(
            // A Live bot is always promoted from Paper's.
            "INSERT trd.Bot (BotId, AccountId, Env, Name, Status, PromotedFromBotId, PromotedFromEnv)
             VALUES ('{}', '{}', 'LIVE', N'Live momentum', 'CREATED', '{}', 'PAPER');",
            guid(live_bot),
            guid(live),
            guid(db.bot)
        ),
    )
    .await;
    let setup = store.setup(now).await.unwrap().expect("the Live bot");
    assert_eq!((setup.account_id, setup.bot_id), (live, live_bot));
    assert_eq!(setup.limits, limits);
    // The Paper account's code isn't Live's, and Paper's store doesn't see the Live account.
    let wrong = SqlPaperStore::live(db.pool.clone(), db.engine.clone(), "DU1234567".into(), 21);
    assert!(wrong.setup(now).await.unwrap().is_none());
    let paper = SqlPaperStore::new(db.pool.clone(), db.engine.clone(), "U7654321".into(), 11);
    assert!(paper.setup(now).await.unwrap().is_none());

    // A traded session's steps, saved in Live's rows, make the same books again.
    let (w, _, steps) = session(live_bot).await;
    for (i, step) in steps.iter().enumerate() {
        store
            .save_book(live, live_bot, step)
            .await
            .unwrap_or_else(|e| panic!("step {i}: {e:?}"));
    }
    let loaded = store.load(live).await.unwrap();
    let rebuilt = rebuild_broker::<domain::Live>(&loaded.saved, live_bot).unwrap();
    assert_eq!(
        rebuilt.ledger.cash(Currency::Usd),
        w.desk.ledger().cash(Currency::Usd)
    );
    assert_eq!(
        rebuilt.ledger.trades().len(),
        w.desk.ledger().trades().len()
    );
    rebuilt.ledger.check().unwrap();
    assert_eq!(
        text(
            &mut db.admin,
            "SELECT DISTINCT CONCAT(Env, ' ', Source) FROM trd.Execution"
        )
        .await,
        ["LIVE BROKER"]
    );
    assert!(
        store::book::load_in(&mut db.c, Env::Paper, db.account)
            .await
            .unwrap()
            .cash
            .is_empty(),
        "nothing in Paper's rows"
    );

    // The day's starts, for the sessions behind the account: its own only.
    assert!(store.day_starts(live).await.unwrap().is_empty());
    let details =
        serde_json::json!({ "account": tradingd_uuid(live), "bot": tradingd_uuid(live_bot) })
            .to_string();
    store
        .record_event("LIVE_DAY_STARTED", &details)
        .await
        .unwrap();
    paper
        .record_event("PAPER_DAY_STARTED", &details)
        .await
        .unwrap();
    let starts = store.day_starts(live).await.unwrap();
    assert_eq!(starts.len(), 1);
    assert!(
        (Utc::now() - starts[0]).num_minutes().abs() < 5,
        "{starts:?}"
    );
    assert!(store.day_starts(db.account).await.unwrap().is_empty());
    db.drop_it().await;
}

/// As tradingd writes an id into an event's details.
fn tradingd_uuid(id: u128) -> String {
    uuid::Uuid::from_u128(id).to_string()
}

#[derive(Clone, Default)]
struct Logs(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Logs {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Logs {
    type Writer = Logs;
    fn make_writer(&'a self) -> Logs {
        self.clone()
    }
}

/// The log alone tells the trade: each risk check, each order, each fill, and the round trip opening and closing,
/// once each however often the books save the trade again (a late commission saves it twice more here).
#[tokio::test]
async fn the_log_tells_each_order_fill_and_trade_once() {
    let logs = Logs::default();
    let guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .json()
            .with_max_level(tracing::Level::INFO)
            .with_writer(logs.clone())
            .finish(),
    );
    let (_w, _books, steps) = session(7).await;
    drop(guard);
    assert!(steps.iter().filter(|s| !s.trades.is_empty()).count() > 2);
    let text = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    let lines: Vec<serde_json::Value> = text
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap()["fields"].clone())
        .filter(|f| {
            matches!(
                f["event"].as_str(),
                Some("RISK_DECISION" | "ORDER_SENT" | "FILL" | "TRADE_OPENED" | "TRADE_CLOSED")
            )
        })
        .collect();
    let told: Vec<String> = lines
        .iter()
        .map(|f| {
            let s = |k: &str| f[k].as_str().unwrap_or("").to_string();
            match f["event"].as_str().unwrap() {
                "RISK_DECISION" => format!("RISK {} {} {}", s("kind"), s("outcome"), s("symbol")),
                "ORDER_SENT" => format!("ORDER {} {} {}", s("purpose"), s("side"), s("order_type")),
                "FILL" => format!("FILL {} {}", s("side"), s("symbol")),
                other => format!("{other} {}", s("symbol")),
            }
        })
        .collect();
    assert_eq!(
        told,
        [
            "RISK ENTRY APPROVE AAPL",
            "ORDER ENTRY BUY LMT",
            "RISK EXIT APPROVE AAPL",
            "ORDER TARGET SELL LMT",
            "RISK EXIT APPROVE AAPL",
            "ORDER STOP SELL STP",
            "FILL BUY AAPL",
            "TRADE_OPENED AAPL",
            "FILL SELL AAPL",
            "TRADE_CLOSED AAPL",
        ]
    );
    assert!(lines.iter().all(|f| f["env"] == "PAPER"), "{lines:?}");
    let closed = lines.last().unwrap();
    assert_eq!(closed["exit_reason"], "TARGET");
    assert!(closed["net_cad"].as_str().is_some_and(|n| !n.is_empty()));
}
