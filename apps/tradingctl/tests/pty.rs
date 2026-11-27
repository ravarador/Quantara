//! The real program on a real terminal (Stage 5, B12): `user create`, `user reset` and `user set-pin` typed at a
//! pseudo-terminal by tests/pty_session.py, which waits for each prompt, and for each hidden one until the
//! terminal's echo is off, as a person would. The password and the PIN must never appear on the terminal.
//!
//! Linux only, because pseudo-terminals there can be read back; on Windows, B12's check is to look at the console
//! while typing. Needs python3 and SQL Server: see common/mod.rs.
#![cfg(unix)]

mod common;

use common::{TestDb, config, random_password, random_pin};
use ops::passwords;
use ops::secrets::Secret;
use serde_json::{Value, json};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// One step: the start of a prompt, what to type, and whether it must be typed with echo off.
fn step(prompt: &str, answer: &str, hidden: bool) -> Value {
    json!({ "prompt": prompt, "answer": answer, "hidden": hidden })
}

/// Runs `tradingctl user <which> --config <cfg>` on a new pseudo-terminal and types the steps. Checks that it
/// succeeded, that every prompt came, that echo was off for every hidden answer, and that no secret appeared.
/// Returns what the terminal showed.
fn at_terminal(which: &str, cfg: &Path, steps: Vec<Value>, secrets: &[&str]) -> String {
    let hidden = steps.iter().filter(|s| s["hidden"] == true).count();
    let spec = json!({
        "argv": [env!("CARGO_BIN_EXE_tradingctl"), "user", which, "--config", cfg.to_str().unwrap()],
        "steps": steps,
    });
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/pty_session.py");
    let mut child = Command::new("python3")
        .arg("-I")
        .arg(&script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run python3: this test needs it");
    // The answers go through a pipe, never a file or a command line.
    child
        .stdin
        .take()
        .unwrap()
        .write_all(spec.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "pty_session.py failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    let screen = r["transcript"].as_str().unwrap().to_string();
    for (i, s) in secrets.iter().enumerate() {
        assert!(
            !screen.contains(s),
            "user {which}: secret {i} appeared on the terminal (not printed here)"
        );
    }
    assert_eq!(
        r["missing"],
        Value::Null,
        "user {which}: a prompt never came:\n{screen}"
    );
    assert_eq!(
        r["echo_off"],
        json!(vec![true; hidden]),
        "user {which}: echo was on for a hidden answer:\n{screen}"
    );
    assert_eq!(r["status"], 0, "user {which} failed:\n{screen}");
    screen
}

const PASSWORD: &str = "New password, 12 to 128 characters (not shown as you type): ";
const PASSWORD_AGAIN: &str = "The same password again: ";
const PIN: &str = "New PIN, 6 to 12 digits (not shown as you type): ";
const PIN_AGAIN: &str = "The same PIN again: ";

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn at_a_terminal_the_password_and_pin_are_never_shown() {
    let db = TestDb::create("pty").await;
    let d = tempfile::tempdir().unwrap();
    let cfg = config(d.path(), &db.name);
    let (pw, pin) = (random_password(), random_pin(8));
    let (pw2, pin2, pin3) = (random_password(), random_pin(9), random_pin(10));
    let all = [
        pw.as_str(),
        pin.as_str(),
        pw2.as_str(),
        pin2.as_str(),
        pin3.as_str(),
    ];

    let screen = at_terminal(
        "create",
        &cfg,
        vec![
            step("Username (", "trader", false),
            step(PASSWORD, &pw, true),
            step(PASSWORD_AGAIN, &pw, true),
            step(PIN, &pin, true),
            step(PIN_AGAIN, &pin, true),
        ],
        &all,
    );
    let (host, port) = common::test_server();
    assert!(
        screen.contains(&format!("Database {host}:{port}/{}", db.name)),
        "{screen}"
    );
    assert!(
        screen.contains("starting with a letter): trader"),
        "the username is shown: {screen}"
    );
    assert!(screen.contains("Created the user trader."), "{screen}");

    // A PIN that breaks a rule is refused and asked for again, still with echo off.
    let screen = at_terminal(
        "reset",
        &cfg,
        vec![
            step(PASSWORD, &pw2, true),
            step(PASSWORD_AGAIN, &pw2, true),
            step(PIN, "777777", true),
            step(PIN, &pin2, true),
            step(PIN_AGAIN, &pin2, true),
        ],
        &all,
    );
    assert!(
        screen.contains("A new password and PIN for trader."),
        "{screen}"
    );
    assert!(
        screen.contains("The PIN can't be one digit repeated."),
        "{screen}"
    );
    assert!(
        screen.contains("Set a new password and PIN for trader"),
        "{screen}"
    );

    let screen = at_terminal(
        "set-pin",
        &cfg,
        vec![step(PIN, &pin3, true), step(PIN_AGAIN, &pin3, true)],
        &all,
    );
    assert!(screen.contains("Set a new PIN for trader"), "{screen}");

    let mut c = db.admin().await;
    let users = store::tables::users(&mut c).await.unwrap();
    assert_eq!(users.len(), 1);
    assert!(passwords::verify(
        &Secret::new(pw2),
        &users[0].password_hash
    ));
    assert!(passwords::verify(&Secret::new(pin3), &users[0].pin_hash));
    assert!(!passwords::verify(
        &Secret::new(pw),
        &users[0].password_hash
    ));
    assert!(!passwords::verify(&Secret::new(pin2), &users[0].pin_hash));
}
