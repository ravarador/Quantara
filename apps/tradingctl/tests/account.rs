//! `tradingctl account add-virtual` and `add-paper`, run as the program itself. The first tests need no database: what is refused
//! before one is reached. The tests marked `needs SQL Server` make their own database with V001 (common/mod.rs) and
//! rely on the debug build's test login.

mod common;

use common::TestDb;
use rust_decimal::Decimal;
use std::process::{Command, Output};

fn tradingctl(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tradingctl"))
        .args(args)
        .output()
        .expect("run tradingctl")
}

fn out(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// The database's address for --db.
fn db_arg(db: &TestDb) -> String {
    let (host, port) = common::test_server();
    format!("{host}:{port}/{}", db.name)
}

#[test]
fn what_is_wrong_is_refused_before_any_database_is_reached() {
    // Port 9 on this PC: nothing listens there, so a command that got as far as connecting would say so instead.
    let db = "127.0.0.1:9/Trading";
    for (args, says) in [
        (
            vec!["account", "add-virtual", "--db", db],
            "needs --capital",
        ),
        (
            vec!["account", "add-virtual", "--capital", "abc", "--db", db],
            "must be an amount in CAD",
        ),
        (
            vec!["account", "add-virtual", "--capital", "0", "--db", db],
            "must be more than 0",
        ),
        (
            vec!["account", "add-virtual", "--capital", "-5", "--db", db],
            "must be more than 0",
        ),
        (
            vec![
                "account",
                "add-virtual",
                "--capital",
                "25000.001",
                "--db",
                db,
            ],
            "to the cent",
        ),
        (
            vec![
                "account",
                "add-virtual",
                "--capital",
                "20000000",
                "--db",
                db,
            ],
            "at most 10000000",
        ),
        (
            vec![
                "account",
                "add-virtual",
                "--capital",
                "25000",
                "--name",
                " ",
                "--db",
                db,
            ],
            "account name must be",
        ),
        (
            vec![
                "account",
                "add-virtual",
                "--capital",
                "25000",
                "--db",
                "localhost/Trading",
            ],
            "--db takes HOST:PORT/DATABASE",
        ),
        (
            vec![
                "account",
                "add-virtual",
                "--capital",
                "25000",
                "--db",
                "127.0.0.1:1433/x;y",
            ],
            "--db takes HOST:PORT/DATABASE",
        ),
        (
            vec!["account", "add-virtual", "--capital"],
            "--capital needs a value",
        ),
        (
            vec![
                "account",
                "add-virtual",
                "--capital",
                "25000",
                "--colour",
                "red",
            ],
            "unknown option",
        ),
        (vec!["account", "add-real"], "unknown account command"),
        (
            vec!["account", "add-live", "--db", db],
            "add-live needs --code",
        ),
        (
            vec!["account", "add-live", "--code", "U1234567", "--db", db],
            "add-live needs --equity",
        ),
        (
            vec![
                "account",
                "add-live",
                "--code",
                "DU1234567",
                "--equity",
                "25000",
                "--db",
                db,
            ],
            "use add-paper for it",
        ),
        (
            vec![
                "account", "add-live", "--code", "U12a", "--equity", "25000", "--db", db,
            ],
            "U and digits",
        ),
        (
            vec![
                "account", "add-live", "--code", "U1234567", "--equity", "-1", "--db", db,
            ],
            "--equity must be more than 0",
        ),
        (vec!["account", "add-paper", "--db", db], "needs --code"),
        (
            vec!["account", "add-paper", "--code", "DU1234567", "--db", db],
            "needs --equity",
        ),
        (
            vec![
                "account",
                "add-paper",
                "--code",
                "U1234567",
                "--equity",
                "100000",
                "--db",
                db,
            ],
            "never adds one",
        ),
        (
            vec![
                "account",
                "add-paper",
                "--code",
                "DU",
                "--equity",
                "100000",
                "--db",
                db,
            ],
            "DU and digits",
        ),
        (
            vec![
                "account",
                "add-paper",
                "--code",
                "DU12345678901234567",
                "--equity",
                "100000",
                "--db",
                db,
            ],
            "DU and digits",
        ),
        (
            vec![
                "account",
                "add-paper",
                "--code",
                "DU1234567",
                "--equity",
                "0",
                "--db",
                db,
            ],
            "--equity must be more than 0",
        ),
        (
            vec![
                "account",
                "add-paper",
                "--code",
                "DU1234567",
                "--equity",
                "100000",
                "--capital",
                "5",
            ],
            "unknown option",
        ),
        (
            vec!["account", "add-virtual", "--capital", "5", "--code", "DU1"],
            "unknown option",
        ),
    ] {
        let o = tradingctl(&args);
        let text = out(&o);
        assert!(!o.status.success(), "{args:?} succeeded: {text}");
        assert!(
            text.contains(says),
            "{args:?}: expected {says:?} in:\n{text}"
        );
        assert!(
            !text.contains("Database "),
            "{args:?} reached for a database:\n{text}"
        );
    }
}

#[test]
fn without_db_an_unreadable_config_says_to_use_db() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("no-such.toml");
    let o = tradingctl(&[
        "account",
        "add-virtual",
        "--capital",
        "25000",
        "--config",
        missing.to_str().unwrap(),
    ]);
    let text = out(&o);
    assert!(!o.status.success());
    assert!(
        text.contains("give the database with --db 127.0.0.1:1433/Trading instead"),
        "{text}"
    );
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn add_virtual_makes_the_account_its_bot_its_limits_and_an_audit_row_once() {
    let db = TestDb::create("account").await;
    let target = db_arg(&db);
    let o = tradingctl(&[
        "account",
        "add-virtual",
        "--capital",
        "25,000",
        "--bot",
        "Momentum",
        "--db",
        &target,
    ]);
    let text = out(&o);
    assert!(o.status.success(), "{text}");
    assert!(
        text.contains("Made the Virtual account \"Virtual\" with CAD 25000 of starting capital, its bot \"Momentum\""),
        "{text}"
    );

    let mut c = db.admin().await;
    let accounts = store::views::accounts(&mut c, "VIRTUAL").await.unwrap();
    assert_eq!(accounts.len(), 1);
    let a = &accounts[0];
    assert_eq!(
        (a.name.as_str(), a.base_currency.as_str(), a.status.as_str()),
        ("Virtual", "CAD", "ACTIVE")
    );
    assert_eq!(a.starting_capital, Some(Decimal::from(25_000)));
    assert_eq!(a.broker_account_code, None);
    assert!(
        text.contains(&format!("Account {}", uuid_text(a.account_id))),
        "{text}"
    );

    // The bot, as the smoke test and the scanner find it.
    let u = store::stocks::universe(&mut c, "VIRTUAL", None)
        .await
        .unwrap();
    assert_eq!(u.bots.len(), 1);
    assert_eq!(
        (u.bots[0].name.as_str(), u.bots[0].status.as_str()),
        ("Momentum", "CREATED")
    );

    // Doc 7, 7.2's Virtual defaults, in effect now.
    let snap = store::limits::snapshot(&mut c, "VIRTUAL").await.unwrap();
    assert_eq!(snap.sets.len(), 1);
    let set = &snap.sets[0];
    assert_eq!(set.account_id, a.account_id);
    assert_eq!(
        set.limits,
        risk::Limits::virtual_defaults(Decimal::from(25_000))
    );
    assert!(set.effective_from_utc <= snap.db_now);

    // The audit row, and the chain still whole.
    assert!(
        store::tables::latest_audit_seq(&mut c, "ACCOUNT_CREATED")
            .await
            .unwrap()
            .is_some()
    );
    let (first_bad, rows) = store::tables::verify_audit_chain(&mut c).await.unwrap();
    assert_eq!(first_bad, None);
    assert!(rows >= 1);

    // A second time is refused, and writes nothing.
    let again = tradingctl(&[
        "account",
        "add-virtual",
        "--capital",
        "50000",
        "--db",
        &target,
    ]);
    let text = out(&again);
    assert!(!again.status.success(), "{text}");
    assert!(text.contains("a Virtual account exists already"), "{text}");
    assert_eq!(
        store::views::accounts(&mut c, "VIRTUAL")
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store::limits::snapshot(&mut c, "VIRTUAL")
            .await
            .unwrap()
            .sets
            .len(),
        1
    );
    assert_eq!(
        store::stocks::universe(&mut c, "VIRTUAL", None)
            .await
            .unwrap()
            .bots
            .len(),
        1
    );
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn add_paper_makes_the_account_and_its_limits_but_no_bot_once_per_code() {
    let db = TestDb::create("accountpaper").await;
    let target = db_arg(&db);
    let o = tradingctl(&[
        "account",
        "add-paper",
        "--code",
        "du1234567",
        "--equity",
        "100,000",
        "--db",
        &target,
    ]);
    let text = out(&o);
    assert!(o.status.success(), "{text}");
    assert!(
        text.contains("Made the Paper account \"Paper\" for IBKR's DU1234567"),
        "{text}"
    );
    assert!(text.contains("It has no bot"), "{text}");

    let mut c = db.admin().await;
    let accounts = store::views::accounts(&mut c, "PAPER").await.unwrap();
    assert_eq!(accounts.len(), 1);
    let a = &accounts[0];
    assert_eq!((a.name.as_str(), a.status.as_str()), ("Paper", "ACTIVE"));
    assert_eq!(a.broker_account_code.as_deref(), Some("DU1234567"));
    assert_eq!(a.starting_capital, None);
    assert!(
        text.contains(&format!("Account {}", uuid_text(a.account_id))),
        "{text}"
    );
    // No bot: a Paper bot comes only from a promotion.
    let u = store::stocks::universe(&mut c, "PAPER", None)
        .await
        .unwrap();
    assert!(u.bots.is_empty());
    // Doc 7, 7.2's broker defaults, in effect now.
    let snap = store::limits::snapshot(&mut c, "PAPER").await.unwrap();
    assert_eq!(snap.sets.len(), 1);
    assert_eq!(snap.sets[0].account_id, a.account_id);
    assert_eq!(
        snap.sets[0].limits,
        risk::Limits::broker_defaults(Decimal::from(100_000))
    );
    assert!(
        store::tables::latest_audit_seq(&mut c, "ACCOUNT_CREATED")
            .await
            .unwrap()
            .is_some()
    );
    let (first_bad, _) = store::tables::verify_audit_chain(&mut c).await.unwrap();
    assert_eq!(first_bad, None);

    // The same code again is refused and writes nothing; another code is a second account.
    let again = tradingctl(&[
        "account",
        "add-paper",
        "--code",
        "DU1234567",
        "--equity",
        "50000",
        "--name",
        "Again",
        "--db",
        &target,
    ]);
    let text = out(&again);
    assert!(!again.status.success(), "{text}");
    assert!(text.contains("has that IBKR code already"), "{text}");
    assert_eq!(
        store::views::accounts(&mut c, "PAPER").await.unwrap().len(),
        1
    );
    assert_eq!(
        store::limits::snapshot(&mut c, "PAPER")
            .await
            .unwrap()
            .sets
            .len(),
        1
    );
    // A newer paper account's code, with a letter after DU, is a second account, and the database takes it.
    let lettered = tradingctl(&[
        "account",
        "add-paper",
        "--code",
        "DUR406999",
        "--equity",
        "100000",
        "--name",
        "Paper 2",
        "--db",
        &target,
    ]);
    let text = out(&lettered);
    assert!(lettered.status.success(), "{text}");
    assert!(
        text.contains("Made the Paper account \"Paper 2\" for IBKR's DUR406999"),
        "{text}"
    );
    let codes: Vec<_> = store::views::accounts(&mut c, "PAPER")
        .await
        .unwrap()
        .into_iter()
        .map(|a| a.broker_account_code)
        .collect();
    assert_eq!(codes.len(), 2);
    assert!(codes.contains(&Some("DUR406999".into())), "{codes:?}");
    // The Virtual account is untouched by any of it.
    assert!(
        store::views::accounts(&mut c, "VIRTUAL")
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn add_live_makes_the_live_account_with_the_paper_limits_and_no_bot() {
    let db = TestDb::create("accountlive").await;
    let target = db_arg(&db);
    let o = tradingctl(&[
        "account", "add-live", "--code", "u7654321", "--equity", "25,000", "--db", &target,
    ]);
    let text = out(&o);
    assert!(o.status.success(), "{text}");
    assert!(
        text.contains("Made the Live account \"Live\" for IBKR's U7654321"),
        "{text}"
    );
    let mut c = db.admin().await;
    let accounts = store::views::accounts(&mut c, "LIVE").await.unwrap();
    assert_eq!(accounts.len(), 1);
    let a = &accounts[0];
    assert_eq!(a.broker_account_code.as_deref(), Some("U7654321"));
    assert_eq!(a.starting_capital, None);
    let u = store::stocks::universe(&mut c, "LIVE", None).await.unwrap();
    assert!(u.bots.is_empty(), "a Live bot comes only from a promotion");
    let snap = store::limits::snapshot(&mut c, "LIVE").await.unwrap();
    assert_eq!(snap.sets.len(), 1);
    assert_eq!(
        snap.sets[0].limits,
        risk::Limits::broker_defaults(Decimal::from(25_000))
    );
    let (first_bad, _) = store::tables::verify_audit_chain(&mut c).await.unwrap();
    assert_eq!(first_bad, None);
    // The live code can't be taken again, and Paper is untouched.
    let again = tradingctl(&[
        "account", "add-live", "--code", "U7654321", "--equity", "25000", "--db", &target,
    ]);
    assert!(!again.status.success(), "{}", out(&again));
    assert!(
        store::views::accounts(&mut c, "PAPER")
            .await
            .unwrap()
            .is_empty()
    );
}

/// As SQL Server writes a UNIQUEIDENTIFIER.
fn uuid_text(id: u128) -> String {
    let h = format!("{id:032x}");
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}
