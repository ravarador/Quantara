//! The backup alert from the copy's status file (Doc 11, 11.10; Doc 10, 10.9).
//!
//! The scheduled copy task (Doc 11, 11.9) copies the backups off the PC every 5 minutes and writes a small status
//! file, `{"version":1,"finishedUtc":"…","ok":true,"copied":2,"errors":[]}`. tradingd reads it every minute and raises
//! the `backup` alert (a warning, on Telegram at once, again every 6 hours) when the file is more than 20 minutes old
//! or has said `"ok":false` for 10 minutes. That catches an unplugged drive, a full disk, a renamed folder (Doc 11's
//! check 9) and a PC that restarted while nobody signed in. It clears once a copy succeeds again.
//!
//! The service watches the file only when tradingd.toml has a `[backup]` section, which the backups' setup adds
//! (Stage 5's B46): before there are backups, there is nothing to alert about.

use crate::backend::Backend;
use crate::server::Api;
use crate::types::BackupCopyView;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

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

/// The status file to watch, if any, and what tradingd last read in it.
#[derive(Clone, Default)]
pub struct Backups {
    watch: Option<Arc<CopyWatch>>,
    view: Arc<Mutex<Option<BackupCopyView>>>,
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
            view: Arc::default(),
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
}
