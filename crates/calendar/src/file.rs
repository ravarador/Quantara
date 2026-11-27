//! Reading and checking a calendar file.

use crate::CalendarError;
use chrono::{Datelike, NaiveDate, NaiveTime, TimeDelta, Weekday};
use chrono_tz::Tz;
use serde::Deserialize;
use std::collections::BTreeMap;

/// The shortest session a file may hold. With the schedule's offsets capped at 2 hours before the close, the
/// entry cutoff and the hold-or-exit call always fall at least an hour after the open.
const MIN_SESSION: TimeDelta = TimeDelta::hours(3);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    calendar: String,
    version: String,
    time_zone: String,
    first_date: String,
    last_date: String,
    open: String,
    close: String,
    holidays: Vec<RawHoliday>,
    early_closes: Vec<RawEarlyClose>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawHoliday {
    date: String,
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawEarlyClose {
    date: String,
    close: String,
    name: String,
}

pub(crate) struct CalendarFile {
    pub code: String,
    pub version: String,
    pub tz: Tz,
    pub first: NaiveDate,
    pub last: NaiveDate,
    pub open: NaiveTime,
    pub close: NaiveTime,
    pub holidays: BTreeMap<NaiveDate, String>,
    pub early_closes: BTreeMap<NaiveDate, (NaiveTime, String)>,
}

fn bad(why: String) -> CalendarError {
    CalendarError::File(why)
}

/// A date written exactly as YYYY-MM-DD.
fn date(what: &str, text: &str) -> Result<NaiveDate, CalendarError> {
    NaiveDate::parse_from_str(text, "%Y-%m-%d")
        .ok()
        .filter(|d| d.format("%Y-%m-%d").to_string() == text)
        .ok_or_else(|| bad(format!("{what} {text:?} is not a date written YYYY-MM-DD")))
}

/// A time written exactly as HH:MM, on the 24-hour clock.
fn time(what: &str, text: &str) -> Result<NaiveTime, CalendarError> {
    NaiveTime::parse_from_str(text, "%H:%M")
        .ok()
        .filter(|t| t.format("%H:%M").to_string() == text)
        .ok_or_else(|| bad(format!("{what} {text:?} is not a time written HH:MM")))
}

impl CalendarFile {
    pub fn parse(text: &str) -> Result<CalendarFile, CalendarError> {
        let raw: Raw = toml::from_str(text).map_err(|e| bad(e.to_string()))?;

        // ref.TradingSession's CalendarCode is VARCHAR(8) and CalendarVersion VARCHAR(16).
        let code_ok = (1..=8).contains(&raw.calendar.len())
            && raw
                .calendar
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
        if !code_ok {
            return Err(bad(format!(
                "calendar {:?} must be 1 to 8 capital letters or digits",
                raw.calendar
            )));
        }
        let version_ok = (1..=16).contains(&raw.version.len())
            && raw.version.bytes().all(|b| b.is_ascii_graphic());
        if !version_ok {
            return Err(bad(format!(
                "version {:?} must be 1 to 16 characters, without spaces",
                raw.version
            )));
        }
        let tz: Tz = raw
            .time_zone
            .parse()
            .map_err(|_| bad(format!("time_zone {:?} is not a known zone", raw.time_zone)))?;
        let first = date("first_date", &raw.first_date)?;
        let last = date("last_date", &raw.last_date)?;
        if first > last {
            return Err(bad(format!("first_date {first} is after last_date {last}")));
        }
        let open = time("open", &raw.open)?;
        let close = time("close", &raw.close)?;
        if close - open < MIN_SESSION {
            return Err(bad(format!(
                "the session {open} to {close} is shorter than 3 hours"
            )));
        }

        let weekday_in_range = |what: &str, d: NaiveDate| -> Result<(), CalendarError> {
            if d < first || d > last {
                return Err(bad(format!("{what} {d} is outside {first} to {last}")));
            }
            if matches!(d.weekday(), Weekday::Sat | Weekday::Sun) {
                return Err(bad(format!(
                    "{what} {d} is a {}, when there is no session anyway",
                    d.weekday()
                )));
            }
            Ok(())
        };
        let named = |what: &str, d: NaiveDate, name: &str| -> Result<String, CalendarError> {
            let name = name.trim();
            if name.is_empty() {
                Err(bad(format!("{what} {d} has no name")))
            } else {
                Ok(name.to_string())
            }
        };

        let mut holidays = BTreeMap::new();
        for h in &raw.holidays {
            let d = date("holiday", &h.date)?;
            weekday_in_range("holiday", d)?;
            let name = named("holiday", d, &h.name)?;
            if holidays.insert(d, name).is_some() {
                return Err(bad(format!("holiday {d} is listed twice")));
            }
        }

        let mut early_closes = BTreeMap::new();
        for e in &raw.early_closes {
            let d = date("early close", &e.date)?;
            weekday_in_range("early close", d)?;
            if holidays.contains_key(&d) {
                return Err(bad(format!(
                    "{d} is listed as both a holiday and an early close"
                )));
            }
            let t = time("early close", &e.close)?;
            if t >= close {
                return Err(bad(format!(
                    "early close {d} at {t} is not before the regular close {close}"
                )));
            }
            if t - open < MIN_SESSION {
                return Err(bad(format!(
                    "early close {d} at {t} leaves a session shorter than 3 hours"
                )));
            }
            let name = named("early close", d, &e.name)?;
            if early_closes.insert(d, (t, name)).is_some() {
                return Err(bad(format!("early close {d} is listed twice")));
            }
        }

        Ok(CalendarFile {
            code: raw.calendar,
            version: raw.version,
            tz,
            first,
            last,
            open,
            close,
            holidays,
            early_closes,
        })
    }
}
