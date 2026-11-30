//! The backup alert from the copy's status file (Doc 11, 11.10; Doc 10, 10.9).
//!
//! The scheduled copy task (Doc 11, 11.9) copies the backups off the PC every 5 minutes and writes a small status
//! file, `{"version":1,"finishedUtc":"…","ok":true,"copied":2,"errors":[]}`. tradingd reads it every minute and raises
//! the `backup` alert (a warning, on Telegram at once, again every 6 hours) when the file is more than 20 minutes old
//! or has said `"ok":false` for 10 minutes. That catches an unplugged drive, a full disk, a renamed folder (Doc 11's
//! check 9) and a PC that restarted while nobody signed in. It clears once a copy succeeds again.
//!
//! The service watches the file only when tradingd.toml's `[backup]` section names it: before there is a copy off
//! the PC, there is nothing to alert about, and the health page says nothing copies the backups off it.
//!
//! The backup monitor (Doc 10, 10.8) is the other half: with a `[backup]` section, every 15 minutes it runs three
//! small queries with only the rights backup_monitor.sql grants the service, and raises the same `backup` alert
//! (`backup.jobs`) when the newest log backup is over 35 minutes old, a full backup of the trading database, master
//! or msdb is over 26 hours old, a suspect page is recorded, or the certificate is missing, was never exported or
//! expires within 180 days. That catches backups that quietly stopped, which a log job alone still reports as a
//! success (T006b).

use crate::backend::Backend;
use crate::server::Api;
use crate::types::{BackupCopyView, BackupMonitorView};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use store::backups::{Kind, Reading};

/// The alert: `backup`'s rule in Doc 10, 10.9, for the copy's part of it.
pub const ALERT_KEY: &str = "backup.copy";
/// How long the file may say `"ok":false` before the alert.
pub const FAIL_MINUTES: i64 = 10;
/// How old the file may be, unless tradingd.toml says otherwise.
pub const STALE_MINUTES: u32 = 20;
/// How often the file is read.
pub const EVERY: Duration = Duration::from_secs(60);
/// The most of the copy's own errors an alert repeats.
pub const MAX_ERRORS_SHOWN: usize = 3;

/// What to watch, from tradingd.toml's `[backup]` section.
#[derive(Debug, Clone)]
pub struct CopyWatch {
    pub status: PathBuf,
    pub stale: chrono::Duration,
    pub fail_after: chrono::Duration,
    pub every: Duration,
}

/// The monitor's alert: `backup`'s rule in Doc 10, 10.9, for the backups on the PC.
pub const MONITOR_ALERT_KEY: &str = "backup.jobs";
/// How often the monitor reads msdb.
pub const MONITOR_EVERY: Duration = Duration::from_secs(15 * 60);
/// The oldest the newest log backup may be: two missed 15-minute runs, and a little.
pub const LOG_MAX_MINUTES: i32 = 35;
/// The oldest the newest full backup may be: one missed daily run, and a little.
pub const FULL_MAX_MINUTES: i32 = 26 * 60;
/// How long before the certificate expires the monitor warns.
pub const CERTIFICATE_WARN_DAYS: i32 = 180;

/// The database whose backups the monitor reads, and how often.
#[derive(Debug, Clone)]
pub struct MonitorWatch {
    pub database: String,
    pub every: Duration,
}

/// The status file to watch, if any, and what tradingd last read in it; and the same for the backup monitor.
#[derive(Clone, Default)]
pub struct Backups {
    watch: Option<Arc<CopyWatch>>,
    view: Arc<Mutex<Option<BackupCopyView>>>,
    monitor: Option<Arc<MonitorWatch>>,
    monitor_view: Arc<Mutex<Option<BackupMonitorView>>>,
}

impl Backups {
    /// Watches `status`, which may be `stale_minutes` old before the alert.
    pub fn watching(status: PathBuf, stale_minutes: u32) -> Backups {
        Backups {
            watch: Some(Arc::new(CopyWatch {
                status,
                stale: chrono::Duration::minutes(i64::from(stale_minutes)),
                fail_after: chrono::Duration::minutes(FAIL_MINUTES),
                every: EVERY,
            })),
            ..Backups::default()
        }
    }

    /// Shorter times, for the tests.
    pub fn timing(
        mut self,
        every: Duration,
        stale: chrono::Duration,
        fail_after: chrono::Duration,
    ) -> Backups {
        if let Some(w) = &self.watch {
            self.watch = Some(Arc::new(CopyWatch {
                status: w.status.clone(),
                stale,
                fail_after,
                every,
            }));
        }
        self
    }

    /// Also runs the backup monitor on `database`'s backups, every 15 minutes.
    pub fn monitoring(mut self, database: &str) -> Backups {
        self.monitor = Some(Arc::new(MonitorWatch {
            database: database.to_string(),
            every: MONITOR_EVERY,
        }));
        self
    }

    /// A shorter monitor interval, for the tests.
    pub fn monitor_every(mut self, every: Duration) -> Backups {
        if let Some(m) = &self.monitor {
            self.monitor = Some(Arc::new(MonitorWatch {
                database: m.database.clone(),
                every,
            }));
        }
        self
    }

    /// What the health page shows of the monitor: `None` while it doesn't run.
    pub fn monitor_view(&self) -> Option<BackupMonitorView> {
        self.monitor.as_ref()?;
        Some(
            self.monitor_view
                .lock()
                .unwrap()
                .clone()
                .unwrap_or_default(),
        )
    }

    /// What the health page shows: `None` while nothing is watched.
    pub fn view(&self) -> Option<BackupCopyView> {
        self.watch.as_ref()?;
        Some(self.view.lock().unwrap().clone().unwrap_or(BackupCopyView {
            finished_utc: None,
            ok: None,
            copied: None,
            errors: Vec::new(),
            problem: None,
            checked_utc: None,
        }))
    }
}

/// The status file, as the copy writes it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CopyStatus {
    pub version: u32,
    pub finished_utc: DateTime<Utc>,
    pub ok: bool,
    pub copied: u32,
    pub errors: Vec<String>,
}

/// Reads the file's text. A version this build doesn't know is refused rather than guessed at.
pub fn parse(text: &str) -> Result<CopyStatus, String> {
    let s: CopyStatus = serde_json::from_str(text)
        .map_err(|e| format!("it isn't a status file this service can read ({e})"))?;
    if s.version != 1 {
        return Err(format!(
            "it is version {}, and this service reads version 1",
            s.version
        ));
    }
    Ok(s)
}

fn minutes(d: chrono::Duration) -> i64 {
    d.num_minutes().max(0)
}

/// Judges each read of the file in turn: a pure rule, so the tests can give it any time.
#[derive(Debug)]
pub struct Judge {
    started: DateTime<Utc>,
    /// When the copy first said it failed, in the run of failures it is in now.
    failing_since: Option<DateTime<Utc>>,
}

impl Judge {
    /// A judge for a service that started at `started`, which gives a missing file that long before the alert.
    pub fn new(started: DateTime<Utc>) -> Judge {
        Judge {
            started,
            failing_since: None,
        }
    }

    pub fn judge(
        &mut self,
        read: Result<CopyStatus, String>,
        now: DateTime<Utc>,
        w: &CopyWatch,
    ) -> BackupCopyView {
        match read {
            Err(e) => {
                let problem = (now - self.started > w.stale).then(|| {
                    format!(
                        "The backup copy's status file can't be read, so nothing shows the backups reach their copy off the PC: {}: {e}",
                        w.status.display()
                    )
                });
                BackupCopyView {
                    finished_utc: None,
                    ok: None,
                    copied: None,
                    errors: Vec::new(),
                    problem,
                    checked_utc: Some(now),
                }
            }
            Ok(s) => {
                if s.ok {
                    self.failing_since = None;
                } else if self.failing_since.is_none() {
                    self.failing_since = Some(s.finished_utc);
                }
                let age = now - s.finished_utc;
                let problem = match self.failing_since {
                    Some(since) if now - since >= w.fail_after => {
                        let shown: Vec<&str> = s
                            .errors
                            .iter()
                            .take(MAX_ERRORS_SHOWN)
                            .map(String::as_str)
                            .collect();
                        let more = s.errors.len().saturating_sub(MAX_ERRORS_SHOWN);
                        Some(format!(
                            "The backup copy off the PC has failed for {} min: {}{}",
                            minutes(now - since),
                            if shown.is_empty() {
                                "it gave no reason".to_string()
                            } else {
                                shown.join("; ")
                            },
                            if more > 0 {
                                format!(" (and {more} more)")
                            } else {
                                String::new()
                            }
                        ))
                    }
                    _ if age > w.stale => Some(format!(
                        "The backup copy off the PC last finished {} min ago: its scheduled task isn't running, which happens after a restart while nobody signed in",
                        minutes(age)
                    )),
                    _ => None,
                };
                BackupCopyView {
                    finished_utc: Some(s.finished_utc),
                    ok: Some(s.ok),
                    copied: Some(s.copied),
                    errors: s.errors,
                    problem,
                    checked_utc: Some(now),
                }
            }
        }
    }
}

/// Judges one reading of the monitor's queries for `database`: a pure rule, so the tests can give it any reading.
pub fn judge_monitor(
    read: Result<Reading, String>,
    database: &str,
    now: DateTime<Utc>,
) -> BackupMonitorView {
    let r = match read {
        Ok(r) => r,
        Err(e) => {
            return BackupMonitorView {
                problems: vec![format!(
                    "the backup history can't be read, so nothing shows the backups run: {e}"
                )],
                checked_utc: Some(now),
                ..BackupMonitorView::default()
            };
        }
    };
    let age = |db: &str, kind: Kind| {
        r.ages
            .iter()
            .find(|a| a.database.eq_ignore_ascii_case(db) && a.kind == kind)
            .and_then(|a| a.age_minutes)
    };
    let mut problems = Vec::new();
    let full = age(database, Kind::Full);
    let log = age(database, Kind::Log);
    // Before the first log backup, the full backup the log chain starts from counts: the log job runs within 15
    // minutes of it.
    match log.or(full) {
        Some(m) if m <= LOG_MAX_MINUTES => {}
        Some(m) => problems.push(format!(
            "the newest log backup of {database} is {m} min old (over {LOG_MAX_MINUTES})"
        )),
        None => problems.push(format!("no backup of {database} is recorded")),
    }
    for db in [database, "master", "msdb"] {
        match age(db, Kind::Full) {
            Some(m) if m <= FULL_MAX_MINUTES => {}
            Some(m) => problems.push(format!(
                "the newest full backup of {db} is {} h old (over {})",
                m / 60,
                FULL_MAX_MINUTES / 60
            )),
            None => problems.push(format!("no full backup of {db} is recorded")),
        }
    }
    if r.suspect_pages > 0 {
        problems.push(format!(
            "{} suspect page(s) are recorded in msdb: run DBCC CHECKDB and see Doc 10, 10.7",
            r.suspect_pages
        ));
    }
    match &r.certificate {
        None => problems.push(
            "the backup certificate TradingBackupCert is missing, or the service can't see it (backup_monitor.sql)".into(),
        ),
        Some(c) => {
            if !c.exported {
                problems.push(
                    "the backup certificate's private key was never exported: run tradingctl backup init-key".into(),
                );
            }
            if c.days_left < CERTIFICATE_WARN_DAYS {
                problems.push(format!(
                    "the backup certificate expires in {} days, on {}: plan a new one for new backups and keep the old one (Doc 10, 10.8)",
                    c.days_left.max(0),
                    c.expiry
                ));
            }
        }
    }
    BackupMonitorView {
        full_minutes_ago: full,
        log_minutes_ago: log,
        certificate_expiry: r.certificate.as_ref().map(|c| c.expiry.clone()),
        problems,
        checked_utc: Some(now),
    }
}

/// The alert's text for the monitor's problems.
pub fn monitor_message(v: &BackupMonitorView) -> String {
    format!("The backups on this PC need you: {}", v.problems.join("; "))
}

/// The backup monitor: runs until the service stops, and returns at once when it isn't set up.
pub async fn run_monitor<B: Backend>(st: Api<B>) {
    let Some(w) = st.backups.monitor.clone() else {
        return;
    };
    let mut held = false;
    loop {
        let read = match st.backend.backup_reading(&w.database).await {
            Ok(r) => Ok(r),
            // A database that's down is the Database check's alert, not this one: try again next time.
            Err(crate::backend::BackendError::Unavailable(_)) => {
                tokio::time::sleep(w.every).await;
                continue;
            }
            Err(e) => Err(e.to_string()),
        };
        let v = judge_monitor(read, &w.database, Utc::now());
        let holds = !v.problems.is_empty();
        let message = monitor_message(&v);
        if holds != held {
            if holds {
                tracing::warn!(event = "BACKUP_MONITOR_ALERT", detail = %message, "the backups need you");
            } else {
                tracing::info!(event = "BACKUP_MONITOR_OK", "the backups run again");
            }
            held = holds;
        }
        st.alerts.condition(
            MONITOR_ALERT_KEY,
            None,
            holds,
            if holds { &message } else { "" },
        );
        *st.backups.monitor_view.lock().unwrap() = Some(v);
        tokio::time::sleep(w.every).await;
    }
}

/// The service's watch on the status file: runs until the service stops, and returns at once when nothing is
/// watched.
pub async fn run<B: Backend>(st: Api<B>) {
    let Some(w) = st.backups.watch.clone() else {
        return;
    };
    let mut judge = Judge::new(Utc::now());
    let mut held = false;
    loop {
        let read = match tokio::fs::read_to_string(&w.status).await {
            Ok(t) => parse(&t),
            Err(e) => Err(e.to_string()),
        };
        let v = judge.judge(read, Utc::now(), &w);
        let holds = v.problem.is_some();
        if holds != held {
            if holds {
                tracing::warn!(event = "BACKUP_COPY_ALERT", detail = %v.problem.clone().unwrap_or_default(), "the backup copy needs you");
            } else {
                tracing::info!(event = "BACKUP_COPY_OK", "the backup copy works again");
            }
            held = holds;
        }
        st.alerts
            .condition(ALERT_KEY, None, holds, v.problem.as_deref().unwrap_or(""));
        *st.backups.view.lock().unwrap() = Some(v);
        tokio::time::sleep(w.every).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn watch() -> CopyWatch {
        CopyWatch {
            status: PathBuf::from(r"C:\ProgramData\Trading\status\backup-copy.json"),
            stale: chrono::Duration::minutes(20),
            fail_after: chrono::Duration::minutes(FAIL_MINUTES),
            every: EVERY,
        }
    }

    fn at(m: i64) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 30, 1, 0, 0).unwrap() + chrono::Duration::minutes(m)
    }

    fn file(finished: i64, ok: bool, errors: &[&str]) -> Result<CopyStatus, String> {
        Ok(CopyStatus {
            version: 1,
            finished_utc: at(finished),
            ok,
            copied: 2,
            errors: errors.iter().map(|e| e.to_string()).collect(),
        })
    }

    #[test]
    fn the_file_as_the_copy_writes_it_is_read_and_another_version_isn_t() {
        let s = parse("{\"version\":1,\"finishedUtc\":\"2026-11-26T17:31:00.000Z\",\"ok\":false,\"copied\":0,\"errors\":[\"E:\\\\TradingBackup: The system cannot find the path specified. (os error 3)\"]}\n").unwrap();
        assert_eq!(
            s.finished_utc,
            Utc.with_ymd_and_hms(2026, 11, 26, 17, 31, 0).unwrap()
        );
        assert!(!s.ok);
        assert_eq!(
            s.errors,
            [r"E:\TradingBackup: The system cannot find the path specified. (os error 3)"]
        );
        assert!(parse("{\"version\":2,\"finishedUtc\":\"2026-11-26T17:31:00Z\",\"ok\":true,\"copied\":0,\"errors\":[]}").unwrap_err().contains("version 2"));
        assert!(parse("not json").is_err());
    }

    #[test]
    fn a_copy_failing_for_10_minutes_raises_the_alert_and_one_that_works_again_clears_it() {
        // Doc 11's check 9: the destination renamed for 25 minutes, the copy running every 5.
        let w = watch();
        let mut j = Judge::new(at(-60));
        assert_eq!(j.judge(file(0, true, &[]), at(1), &w).problem, None);
        let gone = r"E:\TradingBackup: The system cannot find the path specified. (os error 3)";
        assert_eq!(j.judge(file(5, false, &[gone]), at(6), &w).problem, None);
        assert_eq!(
            j.judge(file(10, false, &[gone]), at(14), &w).problem,
            None,
            "9 minutes"
        );
        let v = j.judge(file(15, false, &[gone]), at(15), &w);
        assert_eq!(
            v.problem.as_deref(),
            Some(format!("The backup copy off the PC has failed for 10 min: {gone}").as_str())
        );
        assert_eq!((v.ok, v.copied, v.errors.len()), (Some(false), Some(2), 1));
        assert!(
            j.judge(file(30, false, &[gone]), at(31), &w)
                .problem
                .unwrap()
                .contains("26 min")
        );
        // Renamed back: the next copy works.
        assert_eq!(j.judge(file(35, true, &[]), at(36), &w).problem, None);
        // A new failure counts from its own start.
        assert_eq!(j.judge(file(40, false, &[gone]), at(49), &w).problem, None);
    }

    #[test]
    fn a_file_over_20_minutes_old_raises_the_alert() {
        let w = watch();
        let mut j = Judge::new(at(-60));
        assert_eq!(
            j.judge(file(0, true, &[]), at(20), &w).problem,
            None,
            "20 minutes is the limit"
        );
        let p = j.judge(file(0, true, &[]), at(21), &w).problem.unwrap();
        assert!(
            p.starts_with("The backup copy off the PC last finished 21 min ago"),
            "{p}"
        );
    }

    #[test]
    fn a_missing_or_unreadable_file_waits_20_minutes_from_the_start_then_alerts() {
        let w = watch();
        let mut j = Judge::new(at(0));
        let missing = || {
            Err::<CopyStatus, _>(
                "The system cannot find the file specified. (os error 2)".to_string(),
            )
        };
        assert_eq!(j.judge(missing(), at(20), &w).problem, None);
        let p = j.judge(missing(), at(21), &w).problem.unwrap();
        assert!(
            p.contains(
                r"C:\ProgramData\Trading\status\backup-copy.json: The system cannot find the file"
            ),
            "{p}"
        );
        assert!(
            j.judge(parse("{"), at(22), &w)
                .problem
                .unwrap()
                .contains("isn't a status file")
        );
    }

    #[test]
    fn many_errors_are_cut_to_three_and_counted() {
        let w = watch();
        let mut j = Judge::new(at(-60));
        let errs = ["a", "b", "c", "d", "e"];
        j.judge(file(0, false, &errs), at(1), &w);
        let p = j.judge(file(10, false, &errs), at(10), &w).problem.unwrap();
        assert!(p.ends_with(": a; b; c (and 2 more)"), "{p}");
    }

    #[test]
    fn nothing_watched_shows_nothing() {
        assert_eq!(Backups::default().view(), None);
        let v = Backups::watching(PathBuf::from("x.json"), 20)
            .view()
            .unwrap();
        assert_eq!((v.checked_utc, v.problem), (None, None));
    }

    /// A reading as the monitor's queries give it on a PC whose backups run: full backups a few hours old, the log
    /// backup a few minutes, and the certificate exported.
    pub(crate) fn healthy() -> Reading {
        use store::backups::{BackupAge, CertificateState};
        let age = |db: &str, kind, m| BackupAge {
            database: db.into(),
            kind,
            age_minutes: m,
        };
        Reading {
            ages: vec![
                age("Trading", Kind::Full, Some(7 * 60)),
                age("master", Kind::Full, Some(7 * 60)),
                age("msdb", Kind::Full, Some(7 * 60)),
                age("Trading", Kind::Log, Some(4)),
            ],
            suspect_pages: 0,
            certificate: Some(CertificateState {
                expiry: "2036-12-31".into(),
                days_left: 3_684,
                exported: true,
            }),
        }
    }

    fn set_age(r: &mut Reading, db: &str, kind: Kind, m: Option<i32>) {
        r.ages
            .iter_mut()
            .find(|a| a.database == db && a.kind == kind)
            .unwrap()
            .age_minutes = m;
    }

    #[test]
    fn the_monitor_is_quiet_while_the_backups_run_and_names_each_thing_that_stopped() {
        let v = judge_monitor(Ok(healthy()), "Trading", at(0));
        assert_eq!(v.problems, Vec::<String>::new());
        assert_eq!(
            (v.full_minutes_ago, v.log_minutes_ago),
            (Some(420), Some(4))
        );
        assert_eq!(v.certificate_expiry.as_deref(), Some("2036-12-31"));
        assert_eq!(v.checked_utc, Some(at(0)));

        // At the limits nothing is wrong yet; one minute past, each is named.
        let mut r = healthy();
        set_age(&mut r, "Trading", Kind::Log, Some(35));
        set_age(&mut r, "msdb", Kind::Full, Some(26 * 60));
        assert!(
            judge_monitor(Ok(r.clone()), "Trading", at(0))
                .problems
                .is_empty()
        );
        set_age(&mut r, "Trading", Kind::Log, Some(36));
        set_age(&mut r, "msdb", Kind::Full, Some(26 * 60 + 1));
        set_age(&mut r, "master", Kind::Full, None);
        r.suspect_pages = 2;
        let v = judge_monitor(Ok(r), "Trading", at(0));
        assert_eq!(
            v.problems,
            [
                "the newest log backup of Trading is 36 min old (over 35)",
                "no full backup of master is recorded",
                "the newest full backup of msdb is 26 h old (over 26)",
                "2 suspect page(s) are recorded in msdb: run DBCC CHECKDB and see Doc 10, 10.7",
            ]
        );
        assert_eq!(
            monitor_message(&v),
            "The backups on this PC need you: the newest log backup of Trading is 36 min old (over 35); no full backup \
             of master is recorded; the newest full backup of msdb is 26 h old (over 26); 2 suspect page(s) are \
             recorded in msdb: run DBCC CHECKDB and see Doc 10, 10.7"
        );
    }

    #[test]
    fn before_the_first_log_backup_the_full_backup_counts_and_nothing_at_all_is_named() {
        let mut r = healthy();
        set_age(&mut r, "Trading", Kind::Log, None);
        set_age(&mut r, "Trading", Kind::Full, Some(10));
        assert!(
            judge_monitor(Ok(r.clone()), "Trading", at(0))
                .problems
                .is_empty()
        );
        set_age(&mut r, "Trading", Kind::Full, Some(40));
        assert_eq!(
            judge_monitor(Ok(r.clone()), "Trading", at(0)).problems,
            ["the newest log backup of Trading is 40 min old (over 35)"]
        );
        set_age(&mut r, "Trading", Kind::Full, None);
        assert_eq!(
            judge_monitor(Ok(r), "Trading", at(0)).problems,
            [
                "no backup of Trading is recorded",
                "no full backup of Trading is recorded"
            ]
        );
    }

    #[test]
    fn the_certificate_missing_never_exported_or_near_its_expiry_is_named() {
        let mut r = healthy();
        r.certificate = None;
        assert_eq!(
            judge_monitor(Ok(r.clone()), "Trading", at(0)).problems,
            [
                "the backup certificate TradingBackupCert is missing, or the service can't see it (backup_monitor.sql)"
            ]
        );
        r.certificate = healthy().certificate.map(|mut c| {
            c.exported = false;
            c.days_left = 180;
            c
        });
        assert_eq!(
            judge_monitor(Ok(r.clone()), "Trading", at(0)).problems,
            [
                "the backup certificate's private key was never exported: run tradingctl backup init-key"
            ]
        );
        if let Some(c) = r.certificate.as_mut() {
            c.exported = true;
            c.days_left = 179;
            c.expiry = "2036-12-31".into();
        }
        assert_eq!(
            judge_monitor(Ok(r), "Trading", at(0)).problems,
            [
                "the backup certificate expires in 179 days, on 2036-12-31: plan a new one for new backups and keep the old one (Doc 10, 10.8)"
            ]
        );
    }

    #[test]
    fn a_history_that_can_t_be_read_is_named_and_the_monitor_shows_only_when_set_up() {
        let v = judge_monitor(
            Err("database error: SELECT permission was denied".into()),
            "Trading",
            at(0),
        );
        assert_eq!(
            v.problems,
            [
                "the backup history can't be read, so nothing shows the backups run: database error: SELECT permission was denied"
            ]
        );
        assert_eq!(Backups::default().monitor_view(), None);
        assert_eq!(
            Backups::default().monitoring("Trading").monitor_view(),
            Some(BackupMonitorView::default())
        );
        assert_eq!(
            Backups::default().monitoring("Trading").view(),
            None,
            "no copy watched"
        );
    }
}
