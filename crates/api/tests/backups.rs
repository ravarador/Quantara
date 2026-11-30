//! The backup alert from the copy's status file (Stage 5, B43 part 3; Doc 11, 11.10, and its check 9): the service
//! reads the file the scheduled copy writes, raises `backup.copy` when the copy has failed long enough or stopped
//! running, clears it once a copy works again, and shows what it read on the health page.
mod common;

use api::backups::{self, Backups};
use axum::http::StatusCode;
use chrono::{Duration as Minutes, Utc};
use common::*;
use std::path::Path;
use std::time::Duration;

const EVERY: Duration = Duration::from_millis(50);

fn write(path: &Path, minutes_ago: i64, ok: bool, errors: &[&str]) {
    let finished = Utc::now() - Minutes::minutes(minutes_ago);
    let text = serde_json::json!({
        "version": 1,
        "finishedUtc": finished,
        "ok": ok,
        "copied": if ok { 2 } else { 0 },
        "errors": errors,
    });
    std::fs::write(path, text.to_string()).unwrap();
}

fn alert(st: &api::Api<api::backend::MemoryBackend>) -> Option<String> {
    st.alerts
        .active()
        .into_iter()
        .find(|a| a.key == backups::ALERT_KEY)
        .map(|a| a.message)
}

/// Waits up to 3 s for `done`, reading every 20 ms.
async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..150 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out: {what}");
}

#[tokio::test]
async fn without_a_backup_section_nothing_is_watched() {
    let (st, _b) = setup();
    let app = app(&st);
    let cookie = signed_in(&app).await;
    // Returns at once: there is nothing to watch.
    tokio::time::timeout(Duration::from_secs(1), backups::run(st.clone()))
        .await
        .unwrap();
    let a = send(&app, browser("GET", "/api/v1/status", Some(&cookie), "")).await;
    assert_eq!(a.status, StatusCode::OK);
    assert!(a.json["backupCopy"].is_null(), "{}", a.json["backupCopy"]);
    assert!(alert(&st).is_none());
}

#[tokio::test]
async fn check_9_a_copy_that_keeps_failing_raises_the_backup_alert_and_a_good_copy_clears_it() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("backup-copy.json");
    write(&file, 1, true, &[]);
    let (st, _b) = setup();
    // The real 20 minutes for a file that is too old; a failure alerts after 1 s here instead of 10 minutes.
    let st = st.with_backups(Backups::watching(file.clone(), 20).timing(
        EVERY,
        Minutes::minutes(20),
        Minutes::seconds(1),
    ));
    let app = app(&st);
    let cookie = signed_in(&app).await;
    let task = tokio::spawn(backups::run(st.clone()));

    until("the first read", || {
        st.backups.view().unwrap().checked_utc.is_some()
    })
    .await;
    let a = send(&app, browser("GET", "/api/v1/status", Some(&cookie), "")).await;
    let v = &a.json["backupCopy"];
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["copied"], 2);
    assert!(v["finishedUtc"].is_string());
    assert!(v["problem"].is_null());
    assert!(alert(&st).is_none());

    // Check 9: the folder on the drive is renamed, so each copy fails. One failure isn't the alert yet.
    let errors = [
        r"E:\TradingBackup isn't there",
        "trading_full_20261130.bak not copied",
        "trading_log_20261130_0105.trn not copied",
        "trading_log_20261130_0110.trn not copied",
    ];
    write(&file, 0, false, &errors);
    tokio::time::sleep(EVERY * 4).await;
    assert!(alert(&st).is_none(), "not before the fail time");
    assert_eq!(st.backups.view().unwrap().ok, Some(false));
    // Still failing on the next copy, past the fail time: the alert, with the copy's own reasons.
    tokio::time::sleep(Duration::from_millis(900)).await;
    write(&file, 0, false, &errors);
    until("the alert", || alert(&st).is_some()).await;
    assert_eq!(
        alert(&st).unwrap(),
        r"The backup copy off the PC has failed for 0 min: E:\TradingBackup isn't there; trading_full_20261130.bak not copied; trading_log_20261130_0105.trn not copied (and 1 more)"
    );
    let rule = ops::alerts::rule_for(backups::ALERT_KEY);
    assert_eq!(rule.severity, ops::alerts::Severity::Warning);
    assert_eq!(rule.telegram_after_ms, Some(0), "on Telegram at once");
    assert_eq!(
        rule.remind_every_ms,
        Some(6 * 60 * 60 * 1000),
        "and again every 6 hours"
    );
    let a = send(&app, browser("GET", "/api/v1/status", Some(&cookie), "")).await;
    let v = &a.json["backupCopy"];
    assert_eq!(v["ok"], false);
    assert_eq!(v["errors"].as_array().unwrap().len(), 4);
    assert!(
        v["problem"]
            .as_str()
            .unwrap()
            .starts_with("The backup copy off the PC has failed")
    );

    // The folder's name is put back: the next copy works and the alert clears.
    write(&file, 0, true, &[]);
    until("the alert clears", || alert(&st).is_none()).await;
    assert_eq!(st.backups.view().unwrap().problem, None);
    task.abort();
}

#[tokio::test]
async fn a_copy_that_stopped_running_or_a_status_file_that_cant_be_read_raises_the_alert() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("backup-copy.json");
    // Last finished 25 minutes ago: the scheduled task isn't running.
    write(&file, 25, true, &[]);
    let (st, _b) = setup();
    let st = st.with_backups(Backups::watching(file.clone(), 20).timing(
        EVERY,
        Minutes::minutes(20),
        Minutes::minutes(10),
    ));
    let task = tokio::spawn(backups::run(st.clone()));
    until("the stale alert", || alert(&st).is_some()).await;
    assert_eq!(
        alert(&st).unwrap(),
        "The backup copy off the PC last finished 25 min ago: its scheduled task isn't running, which happens after a restart while nobody signed in"
    );
    write(&file, 0, true, &[]);
    until("the alert clears", || alert(&st).is_none()).await;
    task.abort();

    // No file at all: nothing for the stale time after the service starts, then the alert.
    let missing = dir.path().join("not-there.json");
    let (st, _b) = setup();
    let st = st.with_backups(Backups::watching(missing.clone(), 20).timing(
        EVERY,
        Minutes::seconds(1),
        Minutes::minutes(10),
    ));
    let task = tokio::spawn(backups::run(st.clone()));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(alert(&st).is_none(), "not before the stale time");
    until("the unreadable alert", || alert(&st).is_some()).await;
    let m = alert(&st).unwrap();
    assert!(
        m.starts_with(&format!(
            "The backup copy's status file can't be read, so nothing shows the backups reach their copy off the PC: {}: ",
            missing.display()
        )),
        "{m}"
    );
    // A file in a version this build doesn't know is the same.
    let v2 = serde_json::json!({
        "version": 2, "finishedUtc": Utc::now(), "ok": true, "copied": 2, "errors": [],
    });
    std::fs::write(&missing, v2.to_string()).unwrap();
    until("the version is refused", || {
        st.backups
            .view()
            .unwrap()
            .problem
            .is_some_and(|m| m.ends_with("it is version 2, and this service reads version 1"))
    })
    .await;
    assert!(alert(&st).is_some());
    write(&missing, 0, true, &[]);
    until("the alert clears", || alert(&st).is_none()).await;
    task.abort();
}

fn reading(log_minutes: Option<i32>) -> store::backups::Reading {
    use store::backups::{BackupAge, CertificateState, Kind};
    let age = |db: &str, kind, m| BackupAge {
        database: db.into(),
        kind,
        age_minutes: m,
    };
    store::backups::Reading {
        ages: vec![
            age("Trading", Kind::Full, Some(300)),
            age("master", Kind::Full, Some(300)),
            age("msdb", Kind::Full, Some(300)),
            age("Trading", Kind::Log, log_minutes),
        ],
        suspect_pages: 0,
        certificate: Some(CertificateState {
            expiry: "2036-12-31".into(),
            days_left: 3_684,
            exported: true,
        }),
    }
}

fn monitor_alert(st: &api::Api<api::backend::MemoryBackend>) -> Option<String> {
    st.alerts
        .active()
        .into_iter()
        .find(|a| a.key == backups::MONITOR_ALERT_KEY)
        .map(|a| a.message)
}

#[tokio::test]
async fn the_backup_monitor_raises_the_alert_when_the_log_backups_stop_and_clears_it_when_they_run_again()
 {
    let (st, b) = setup();
    b.0.lock().unwrap().backups = reading(Some(4));
    // A [backup] section with no copy off the PC yet: the monitor runs, and no copy is watched.
    let st = st.with_backups(
        Backups::default()
            .monitoring("Trading")
            .monitor_every(EVERY),
    );
    let app = app(&st);
    let cookie = signed_in(&app).await;
    let task = tokio::spawn(backups::run_monitor(st.clone()));
    tokio::time::timeout(Duration::from_secs(1), backups::run(st.clone()))
        .await
        .expect("no copy is watched");

    until("the first read", || {
        st.backups.monitor_view().unwrap().checked_utc.is_some()
    })
    .await;
    let a = send(&app, browser("GET", "/api/v1/status", Some(&cookie), "")).await;
    assert!(a.json["backupCopy"].is_null(), "{}", a.json["backupCopy"]);
    let v = &a.json["backupMonitor"];
    assert_eq!(v["fullMinutesAgo"], 300, "{v}");
    assert_eq!(v["logMinutesAgo"], 4);
    assert_eq!(v["certificateExpiry"], "2036-12-31");
    assert_eq!(v["problems"], serde_json::json!([]));
    assert!(monitor_alert(&st).is_none());

    // The log backup job stopped 50 minutes ago: the backup alert, as a warning on Telegram at once.
    b.0.lock().unwrap().backups = reading(Some(50));
    until("the alert", || monitor_alert(&st).is_some()).await;
    assert_eq!(
        monitor_alert(&st).unwrap(),
        "The backups on this PC need you: the newest log backup of Trading is 50 min old (over 35)"
    );
    let rule = ops::alerts::rule_for(backups::MONITOR_ALERT_KEY);
    assert_eq!(rule.severity, ops::alerts::Severity::Warning);
    assert_eq!(rule.telegram_after_ms, Some(0));

    // The database going away is the Database check's alert: this one stays as it was.
    b.0.lock().unwrap().down = Some(api::backend::BackendError::Unavailable("gone".into()));
    tokio::time::sleep(EVERY * 4).await;
    assert!(monitor_alert(&st).is_some());
    let v = st.backups.monitor_view().unwrap();
    assert_eq!(
        (v.log_minutes_ago, v.problems.len()),
        (Some(50), 1),
        "the last reading stands: {v:?}"
    );
    b.0.lock().unwrap().down = None;

    // A log backup runs again: the alert clears on its own.
    b.0.lock().unwrap().backups = reading(Some(2));
    until("the alert clears", || monitor_alert(&st).is_none()).await;
    let a = send(&app, browser("GET", "/api/v1/status", Some(&cookie), "")).await;
    assert_eq!(a.json["backupMonitor"]["logMinutesAgo"], 2);
    task.abort();
}
