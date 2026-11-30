//! `tradingctl backup copy` and `tradingctl backup prune`, the commands Doc 11 runs by hand (checks 8 and 11), from
//! backupfiles: what they report, the status file, and the exit codes.

use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, SystemTime};

fn write(dir: &Path, name: &str, bytes: &[u8], age: Duration) {
    let p = dir.join(name);
    fs::write(&p, bytes).unwrap();
    let f = fs::File::options().write(true).open(&p).unwrap();
    f.set_modified(SystemTime::now() - age).unwrap();
}

const OLD: Duration = Duration::from_secs(600);

#[test]
fn the_command_line_reports_writes_the_status_file_and_sets_exit_codes() {
    let exe = env!("CARGO_BIN_EXE_tradingctl");
    let (src, dst) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    // This test runs against the real clock, so the backup is named years in the past.
    write(
        src.path(),
        "Trading_LOG_20200101_000000000Z.trn",
        b"log",
        OLD,
    );
    let status = src.path().join("copy-status.json");

    let out = Command::new(exe)
        .args([
            "backup",
            "copy",
            src.path().to_str().unwrap(),
            dst.path().to_str().unwrap(),
            "--status",
        ])
        .arg(&status)
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout)
            .contains("copied Trading_LOG_20200101_000000000Z.trn (3 bytes)")
    );
    let v: serde_json::Value = serde_json::from_slice(&fs::read(&status).unwrap()).unwrap();
    assert_eq!(
        (v["ok"].as_bool(), v["copied"].as_u64()),
        (Some(true), Some(1))
    );

    // A backup SQL Server is still writing waits for the next run.
    write(
        src.path(),
        "Trading_LOG_20200101_001500000Z.trn",
        b"new",
        Duration::ZERO,
    );
    let out = Command::new(exe)
        .args([
            "backup",
            "copy",
            src.path().to_str().unwrap(),
            dst.path().to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(
        !dst.path()
            .join("Trading_LOG_20200101_001500000Z.trn")
            .exists()
    );

    // A status file that can't be written fails the run, so the scheduled task shows it.
    let nowhere = src.path().join("no-such-folder").join("status.json");
    let out = Command::new(exe)
        .args([
            "backup",
            "copy",
            src.path().to_str().unwrap(),
            dst.path().to_str().unwrap(),
            "--status",
        ])
        .arg(&nowhere)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("status file"));

    let gone = dst.path().join("unplugged");
    let out = Command::new(exe)
        .args([
            "backup",
            "copy",
            src.path().to_str().unwrap(),
            gone.to_str().unwrap(),
            "--status",
        ])
        .arg(&status)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let v: serde_json::Value = serde_json::from_slice(&fs::read(&status).unwrap()).unwrap();
    assert_eq!(v["ok"], false);

    let out = Command::new(exe)
        .args([
            "backup",
            "prune",
            dst.path().to_str().unwrap(),
            "--keep-days",
            "1",
            "--dry-run",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(
        String::from_utf8_lossy(&out.stdout)
            .contains("would delete Trading_LOG_20200101_000000000Z.trn")
    );
    assert!(
        dst.path()
            .join("Trading_LOG_20200101_000000000Z.trn")
            .exists()
    );

    for bad in [
        vec!["prune", "x"],
        vec!["prune", "x", "--keep-days", "0"],
        vec!["copy", "a"],
        vec!["copy", "a", "b", "--delete"],
        vec!["copy", "a", "b", "--delete", "x"],
        vec!["prune", "x", "--keep-days", "-3"],
        vec!["prune", "x", "--keep-days", "3", "--force", "y"],
        vec!["prune"],
    ] {
        let out = Command::new(exe).arg("backup").args(&bad).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{bad:?}");
    }

    let out = Command::new(exe)
        .args([
            "backup",
            "prune",
            gone.to_str().unwrap(),
            "--keep-days",
            "35",
        ])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(1),
        "an unplugged drive is a failed run"
    );

    // A log that can't be written fails the run too.
    let out = Command::new(exe)
        .args([
            "backup",
            "prune",
            dst.path().to_str().unwrap(),
            "--keep-days",
            "35",
            "--log",
        ])
        .arg(src.path().join("no-such-folder").join("task.log"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("log file"));
}
