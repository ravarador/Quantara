//! The exchange calendar (Doc 5, 5.1; SES-1 and SES-2): which days have a session, when each opens and closes,
//! and the times the engine acts at, all computed in the exchange's time zone and given in UTC.
//!
//! The sessions come from a versioned file, [`XNYS`] for NYSE, which tradingd loads into `ref.TradingSession` and
//! cross-checks each morning against IBKR's trading hours. A date outside the file's range has no calendar: the
//! engine allows no entries on it, rather than guess.

pub mod earnings;
mod file;
mod schedule;

pub use schedule::{DayPlan, Schedule, ScheduleError};

use chrono::{DateTime, Datelike, Days, NaiveDate, NaiveTime, TimeZone, Utc, Weekday};
use chrono_tz::Tz;
use std::collections::BTreeMap;
use std::fmt;

/// NYSE's sessions for 2026 to 2028, from NYSE Group's published calendar.
pub const XNYS: &str = include_str!("../data/xnys.toml");

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CalendarError {
    /// The file is not a valid calendar. The text says what is wrong, and where.
    File(String),
    /// The date is outside the file's range.
    NoCalendar {
        date: NaiveDate,
        first: NaiveDate,
        last: NaiveDate,
    },
}

impl fmt::Display for CalendarError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CalendarError::File(why) => write!(f, "calendar file: {why}"),
            CalendarError::NoCalendar { date, first, last } => write!(
                f,
                "no calendar for {date}: the file covers {first} to {last}"
            ),
        }
    }
}

impl std::error::Error for CalendarError {}

/// `ref.TradingSession.SessionType` (`CK_TradingSession_Type`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SessionType {
    Regular,
    EarlyClose,
    Holiday,
}

impl SessionType {
    pub const fn as_db(self) -> &'static str {
        match self {
            SessionType::Regular => "REGULAR",
            SessionType::EarlyClose => "EARLY_CLOSE",
            SessionType::Holiday => "HOLIDAY",
        }
    }
}

/// One trading session, in UTC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    /// The exchange's own date.
    pub date: NaiveDate,
    pub open: DateTime<Utc>,
    pub close: DateTime<Utc>,
    /// The reason, on an early-close day.
    pub early_close: Option<String>,
}

impl Session {
    pub fn session_type(&self) -> SessionType {
        if self.early_close.is_some() {
            SessionType::EarlyClose
        } else {
            SessionType::Regular
        }
    }

    /// The day's decision times under `schedule`.
    pub fn plan(&self, schedule: &Schedule) -> DayPlan {
        schedule.plan(self)
    }
}

/// What a date is on the exchange.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Day {
    Weekend(NaiveDate),
    Holiday { date: NaiveDate, name: String },
    Open(Session),
}

impl Day {
    pub fn date(&self) -> NaiveDate {
        match self {
            Day::Weekend(date) | Day::Holiday { date, .. } => *date,
            Day::Open(s) => s.date,
        }
    }

    pub fn session(&self) -> Option<&Session> {
        match self {
            Day::Open(s) => Some(s),
            _ => None,
        }
    }
}

/// One row of `ref.TradingSession`. Weekends have no row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRow {
    pub calendar_code: String,
    pub trading_date: NaiveDate,
    pub session_type: SessionType,
    pub open_utc: Option<DateTime<Utc>>,
    pub close_utc: Option<DateTime<Utc>>,
    pub calendar_version: String,
}

/// A loaded, checked calendar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Calendar {
    code: String,
    version: String,
    tz: Tz,
    first: NaiveDate,
    last: NaiveDate,
    days: BTreeMap<NaiveDate, Day>,
}

impl Calendar {
    /// The built-in NYSE calendar. Its tests check that the file loads and matches NYSE's list.
    pub fn nyse() -> Calendar {
        Calendar::parse(XNYS).expect("the built-in NYSE calendar is valid")
    }

    /// Loads and checks a calendar file.
    pub fn parse(text: &str) -> Result<Calendar, CalendarError> {
        let f = file::CalendarFile::parse(text)?;
        let mut days = BTreeMap::new();
        let mut date = f.first;
        while date <= f.last {
            let day = if matches!(date.weekday(), Weekday::Sat | Weekday::Sun) {
                Day::Weekend(date)
            } else if let Some(name) = f.holidays.get(&date) {
                Day::Holiday {
                    date,
                    name: name.clone(),
                }
            } else {
                let early = f.early_closes.get(&date);
                let close = early.map_or(f.close, |(t, _)| *t);
                Day::Open(Session {
                    date,
                    open: utc(f.tz, date, f.open)?,
                    close: utc(f.tz, date, close)?,
                    early_close: early.map(|(_, name)| name.clone()),
                })
            };
            days.insert(date, day);
            date = date + Days::new(1);
        }
        Ok(Calendar {
            code: f.code,
            version: f.version,
            tz: f.tz,
            first: f.first,
            last: f.last,
            days,
        })
    }

    pub fn code(&self) -> &str {
        &self.code
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn time_zone(&self) -> Tz {
        self.tz
    }

    pub fn first_date(&self) -> NaiveDate {
        self.first
    }

    pub fn last_date(&self) -> NaiveDate {
        self.last
    }

    /// The exchange's date at an instant: 04:30 UTC on 27 Nov 2026 is still the 26th in New York.
    pub fn exchange_date(&self, at: DateTime<Utc>) -> NaiveDate {
        at.with_timezone(&self.tz).date_naive()
    }

    pub fn day(&self, date: NaiveDate) -> Result<&Day, CalendarError> {
        self.days.get(&date).ok_or(CalendarError::NoCalendar {
            date,
            first: self.first,
            last: self.last,
        })
    }

    /// The exchange day an instant falls on.
    pub fn day_at(&self, at: DateTime<Utc>) -> Result<&Day, CalendarError> {
        self.day(self.exchange_date(at))
    }

    /// The first session after `date`, for the weekend and holiday rules at the hold-or-exit call (Doc 5, 5.8).
    pub fn next_session(&self, date: NaiveDate) -> Result<&Session, CalendarError> {
        let mut d = date;
        loop {
            d = d
                .checked_add_days(Days::new(1))
                .ok_or(CalendarError::NoCalendar {
                    date: d,
                    first: self.first,
                    last: self.last,
                })?;
            if let Day::Open(s) = self.day(d)? {
                return Ok(s);
            }
        }
    }

    /// The last session before `date`: the one a day's daily bars must reach.
    pub fn previous_session(&self, date: NaiveDate) -> Result<&Session, CalendarError> {
        let mut d = date;
        loop {
            d = d
                .checked_sub_days(Days::new(1))
                .ok_or(CalendarError::NoCalendar {
                    date: d,
                    first: self.first,
                    last: self.last,
                })?;
            if let Day::Open(s) = self.day(d)? {
                return Ok(s);
            }
        }
    }

    /// Whether a new entry may be sent at `at` (SES-2, SES-3): only inside a session and before its entry cutoff.
    /// A date the calendar doesn't cover allows none.
    pub fn entries_allowed(&self, at: DateTime<Utc>, schedule: &Schedule) -> bool {
        match self.day_at(at) {
            Ok(Day::Open(s)) => s.plan(schedule).entries_allowed(at),
            _ => false,
        }
    }

    /// Every weekday as a `ref.TradingSession` row.
    pub fn rows(&self) -> Vec<SessionRow> {
        self.days
            .values()
            .filter_map(|day| {
                let (session_type, open_utc, close_utc) = match day {
                    Day::Weekend(_) => return None,
                    Day::Holiday { .. } => (SessionType::Holiday, None, None),
                    Day::Open(s) => (s.session_type(), Some(s.open), Some(s.close)),
                };
                Some(SessionRow {
                    calendar_code: self.code.clone(),
                    trading_date: day.date(),
                    session_type,
                    open_utc,
                    close_utc,
                    calendar_version: self.version.clone(),
                })
            })
            .collect()
    }
}

/// A local exchange time on a date, in UTC. Exchange hours never fall in a daylight-saving change, so a time that
/// doesn't exist, or exists twice, is a mistake in the file.
fn utc(tz: Tz, date: NaiveDate, time: NaiveTime) -> Result<DateTime<Utc>, CalendarError> {
    tz.from_local_datetime(&date.and_time(time))
        .single()
        .map(|t| t.with_timezone(&Utc))
        .ok_or_else(|| {
            CalendarError::File(format!(
                "{date} {time} is not a single time in {tz}: it falls in a daylight-saving change"
            ))
        })
}
