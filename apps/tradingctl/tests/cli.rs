//! Runs the tradingctl program itself. The tests that need SQL Server are ignored by a plain `cargo test`; see
//! crates/store/tests/sqlserver.rs for how to point them at a server. They rely on the debug build's test login.

mod common;

use common::config;
use std::path::Path;
use std::process::{Command, Output};

fn tradingctl(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tradingctl"))
        .args(args)
        .output()
        .expect("run tradingctl")
}

fn text(o: &Output) -> (String, String) {
    (
        String::from_utf8_lossy(&o.stdout).into_owned(),
        String::from_utf8_lossy(&o.stderr).into_owned(),
    )
}

async fn admin_sql(statements: &str) {
    let mut m = store::connect(&common::settings("master")).await.unwrap();
    m.simple_query(statements)
        .await
        .unwrap()
        .into_results()
        .await
        .unwrap();
}

#[test]
fn version_names_the_build() {
    let o = tradingctl(&["--version"]);
    assert!(o.status.success());
    let commit = option_env!("TRADING_COMMIT").unwrap_or("dev");
    assert_eq!(
        text(&o).0.trim(),
        format!(
            "tradingctl {} (commit {commit}, features: none)",
            env!("CARGO_PKG_VERSION")
        )
    );
}

#[test]
fn unknown_commands_and_options_are_refused_with_the_usage() {
    for args in [
        &["frobnicate"][..],
        &["migrate", "--force"],
        &[],
        &["user"],
        &["user", "delete"],
        &["user", "create", "--db-dir", "db"],
    ] {
        let o = tradingctl(args);
        assert!(!o.status.success(), "{args:?}");
        let (_, err) = text(&o);
        assert!(err.contains("Usage:"), "{args:?}: {err}");
    }
}

#[test]
fn the_user_commands_need_a_console_and_check_that_first() {
    // Command::output gives the program no input at all, as a pipe or a scheduled task would.
    let d = tempfile::tempdir().unwrap();
    let missing = d.path().join("nope.toml");
    for which in ["create", "reset", "set-pin"] {
        let o = tradingctl(&["user", which, "--config", missing.to_str().unwrap()]);
        assert!(!o.status.success(), "{which}");
        let (out, err) = text(&o);
        assert_eq!(out, "", "{which}");
        assert_eq!(
            err.trim(),
            "tradingctl: the user commands need a console window: they ask for the password and the PIN there, \
             and never read them from a file or a pipe",
            "{which}"
        );
    }
}

#[test]
fn a_missing_or_bad_config_says_which_file() {
    let d = tempfile::tempdir().unwrap();
    let missing = d.path().join("nope.toml");
    let o = tradingctl(&["migrate", "--config", missing.to_str().unwrap()]);
    assert!(!o.status.success());
    assert!(text(&o).1.contains("nope.toml"), "{}", text(&o).1);
    let bad = d.path().join("bad.toml");
    std::fs::write(&bad, "[database]\nhost = \"127.0.0.1\"\n").unwrap();
    let o = tradingctl(&["migrate", "--config", bad.to_str().unwrap()]);
    assert!(
        text(&o).1.contains("bad.toml is not valid"),
        "{}",
        text(&o).1
    );
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn migrate_applies_v001_once_and_refuses_an_edited_file() {
    let name = format!("TradingCtlTest_{}", std::process::id());
    admin_sql(&format!(
        "CREATE DATABASE [{name}] COLLATE Latin1_General_100_CI_AS_SC; ALTER DATABASE [{name}] SET RECOVERY FULL;
         ALTER DATABASE [{name}] SET READ_COMMITTED_SNAPSHOT ON WITH ROLLBACK IMMEDIATE;"
    ))
    .await;
    let d = tempfile::tempdir().unwrap();
    let cfg = config(d.path(), &name);
    let db = d.path().join("db");
    std::fs::create_dir(&db).unwrap();
    let repo_db = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../db");
    for f in ["00__create_database.sql", "V001__baseline.sql"] {
        std::fs::copy(repo_db.join(f), db.join(f)).unwrap();
    }
    let args = [
        "migrate",
        "--config",
        cfg.to_str().unwrap(),
        "--db-dir",
        db.to_str().unwrap(),
    ];

    let o = tradingctl(&args);
    let (out, err) = text(&o);
    assert!(o.status.success(), "{out}{err}");
    let (host, port) = common::test_server();
    assert!(
        out.contains(&format!("Database {host}:{port}/{name}")),
        "{out}"
    );
    assert!(out.contains("V001 baseline: applied, 68 batches"), "{out}");
    assert!(out.contains("1 applied, 0 already applied"), "{out}");

    let o = tradingctl(&args);
    assert!(o.status.success());
    assert!(
        text(&o)
            .0
            .contains("Nothing to apply: 1 migration(s) already applied"),
        "{}",
        text(&o).0
    );

    let v001 = db.join("V001__baseline.sql");
    let mut t = std::fs::read_to_string(&v001).unwrap();
    t.push_str("\n-- an edit after it was applied\n");
    std::fs::write(&v001, t).unwrap();
    let o = tradingctl(&args);
    assert!(!o.status.success());
    assert!(
        text(&o).1.contains("V001 was changed after it was applied"),
        "{}",
        text(&o).1
    );

    admin_sql(&format!(
        "ALTER DATABASE [{name}] SET SINGLE_USER WITH ROLLBACK IMMEDIATE; DROP DATABASE [{name}];"
    ))
    .await;
}

#[test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
fn migrate_on_a_database_that_doesnt_exist_says_how_to_create_it() {
    let d = tempfile::tempdir().unwrap();
    let cfg = config(d.path(), "NoSuchTradingDb");
    let o = tradingctl(&[
        "migrate",
        "--config",
        cfg.to_str().unwrap(),
        "--db-dir",
        d.path().to_str().unwrap(),
    ]);
    assert!(!o.status.success());
    assert!(
        text(&o).1.contains("doesn't exist yet") && text(&o).1.contains("00__create_database.sql"),
        "{}",
        text(&o).1
    );
}
