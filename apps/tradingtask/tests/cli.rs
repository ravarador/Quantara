//! tradingtask's command line: `--version` names the build, and `copy` and `prune` are backupfiles' commands, as the
//! scheduled tasks run them (Doc 11, 11.9).

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use std::time::{Duration, SystemTime};

fn tradingtask(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tradingtask"))
        .args(args)
        .output()
        .unwrap()
}

fn write(dir: &Path, name: &str, bytes: &[u8], age: Duration) {
    let p = dir.join(name);
    fs::write(&p, bytes).unwrap();
    let f = fs::File::options().write(true).open(&p).unwrap();
    f.set_modified(SystemTime::now() - age).unwrap();
}

const OLD: Duration = Duration::from_secs(600);

#[test]
fn version_names_the_build() {
    let out = tradingtask(&["--version"]);
    assert!(out.status.success());
    assert!(out.stderr.is_empty());
    let commit = option_env!("TRADING_COMMIT").unwrap_or("dev");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!(
            "tradingtask {} (commit {commit}, features: none)\n",
            env!("CARGO_PKG_VERSION")
        )
    );
}

#[test]
fn anything_else_is_a_usage_error_that_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "Trading_LOG_20200101_000000000Z.trn",
        b"log",
        OLD,
    );
    let d = dir.path().to_str().unwrap();
    for args in [
        &[][..],
        &["--version", "--verbose"],
        &["-V"],
        &["version"],
        &["copy", d],
        &["prune", d],
        &["prune", d, "--keep-days", "0"],
        &["delete", d],
    ] {
        let out = tradingtask(args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        let err = String::from_utf8(out.stderr).unwrap();
        assert!(
            err.ends_with("  tradingtask --version\n"),
            "{args:?}: {err}"
        );
    }
    assert!(
        dir.path()
            .join("Trading_LOG_20200101_000000000Z.trn")
            .exists()
    );
}

#[test]
fn the_task_program_runs_the_same_commands_and_appends_to_its_log() {
    let exe = env!("CARGO_BIN_EXE_tradingtask");
    let (src, dst) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    write(
        src.path(),
        "Trading_LOG_20200101_000000000Z.trn",
        b"log",
        OLD,
    );
    let log = src.path().join("task.log");
    let status = src.path().join("copy-status.json");

    let out = Command::new(exe)
        .args([
            "copy",
            src.path().to_str().unwrap(),
            dst.path().to_str().unwrap(),
            "--status",
        ])
        .arg(&status)
        .arg("--log")
        .arg(&log)
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = Command::new(exe)
        .args([
            "prune",
            dst.path().to_str().unwrap(),
            "--keep-days",
            "1",
            "--log",
        ])
        .arg(&log)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));

    let text = fs::read_to_string(&log).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines[0],
        "copied Trading_LOG_20200101_000000000Z.trn (3 bytes)"
    );
    assert!(
        lines[1].ends_with(" copy finished: 1 copied, 0 errors"),
        "{text}"
    );
    assert_eq!(lines[2], "deleted Trading_LOG_20200101_000000000Z.trn");
    assert!(
        lines[3].ends_with(" prune finished: 1 deleted, 0 errors"),
        "{text}"
    );
    assert_eq!(lines.len(), 4);
    assert!(
        !dst.path()
            .join("Trading_LOG_20200101_000000000Z.trn")
            .exists()
    );

    let out = Command::new(exe)
        .args([
            "copy",
            src.path().to_str().unwrap(),
            dst.path().join("gone").to_str().unwrap(),
            "--log",
        ])
        .arg(&log)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let text = fs::read_to_string(&log).unwrap();
    assert!(text.lines().last().unwrap().starts_with("error "), "{text}");
    assert_eq!(text.lines().count(), 6);
}
