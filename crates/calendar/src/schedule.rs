//! The times the engine acts at on a trading day (Doc 5, 5.1). Times before the open are set from the open, and
//! the rest from the close, so they move with an early close: on 27 Nov 2026 the hold-or-exit call is at 12:30,
//! the entry cutoff at 12:45 and the after-close work at 13:05 (criterion 7).

use crate::Session;
use chrono::{DateTime, TimeDelta, Utc};
use std::fmt;

const MAX_BEFORE_CLOSE_MINUTES: u32 = 120;

/// The two times you can set (SES-2), as minutes before the close.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Schedule {
    entry_cutoff_minutes: u32,
    hold_or_exit_minutes: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduleError(pub String);

impl fmt::Display for ScheduleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ScheduleError {}

impl Default for Schedule {
    /// The entry cutoff 15 minutes before the close, and the hold-or-exit call 30 minutes before it (SES-2).
    fn default() -> Self {
        Schedule {
            entry_cutoff_minutes: 15,
            hold_or_exit_minutes: 30,
        }
    }
}

impl Schedule {
    /// Each from 1 to 120 minutes before the close.
    pub fn new(
        entry_cutoff_minutes: u32,
        hold_or_exit_minutes: u32,
    ) -> Result<Self, ScheduleError> {
        for (what, m) in [
            ("the entry cutoff", entry_cutoff_minutes),
            ("the hold-or-exit call", hold_or_exit_minutes),
        ] {
            if !(1..=MAX_BEFORE_CLOSE_MINUTES).contains(&m) {
                return Err(ScheduleError(format!(
                    "{what} must be 1 to {MAX_BEFORE_CLOSE_MINUTES} minutes before the close, not {m}"
                )));
            }
        }
        Ok(Schedule {
            entry_cutoff_minutes,
            hold_or_exit_minutes,
        })
    }

    pub fn entry_cutoff_minutes(&self) -> u32 {
        self.entry_cutoff_minutes
    }

    pub fn hold_or_exit_minutes(&self) -> u32 {
        self.hold_or_exit_minutes
    }

    pub fn plan(&self, s: &Session) -> DayPlan {
        let min = |m: u32| TimeDelta::minutes(i64::from(m));
        let hold_or_exit = s.close - min(self.hold_or_exit_minutes);
        let mut hourly_checks = Vec::new();
        let mut t = s.open + min(30);
        while t < hold_or_exit {
            hourly_checks.push(t);
            t += min(60);
        }
        DayPlan {
            scanner: s.open - min(60),
            approvals_from: s.open - min(45),
            morning_evaluation: s.open - min(30),
            open: s.open,
            first_bar_close: s.open + min(1),
            hourly_checks,
            hold_or_exit,
            entry_cutoff: s.close - min(self.entry_cutoff_minutes),
            close: s.close,
            after_close: s.close + min(5),
        }
    }
}

/// One session's times, in UTC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DayPlan {
    /// The scanner proposes candidates (8:30 ET).
    pub scanner: DateTime<Utc>,
    /// Your approvals, until the morning evaluation (8:45 ET).
    pub approvals_from: DateTime<Utc>,
    /// The AI's morning evaluation, and the check that every held position has a working stop (9:00 ET).
    pub morning_evaluation: DateTime<Utc>,
    pub open: DateTime<Utc>,
    /// Exits asked for at the morning evaluation go out once the first 1-minute bar has closed.
    pub first_bar_close: DateTime<Utc>,
    /// On the half hour after the open, then hourly, before the hold-or-exit call (10:00 to 15:00 ET on a full
    /// day). The AI is called only if something changed (Doc 6).
    pub hourly_checks: Vec<DateTime<Utc>>,
    pub hold_or_exit: DateTime<Utc>,
    /// No new entries from here; unfilled entry orders are cancelled.
    pub entry_cutoff: DateTime<Utc>,
    pub close: DateTime<Utc>,
    /// Reconciliation, the daily snapshot, the AI review and the summary.
    pub after_close: DateTime<Utc>,
}

impl DayPlan {
    /// From the open, up to but not including the entry cutoff.
    pub fn entries_allowed(&self, at: DateTime<Utc>) -> bool {
        self.open <= at && at < self.entry_cutoff
    }
}
