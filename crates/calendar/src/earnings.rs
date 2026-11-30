//! Earnings dates against the exchange calendar (Doc 5, 5.8; Doc 7's hard exits; Doc 8, 8.11): which dates are in
//! force for a stock, whether a release comes before the next session's open, and how many trading days away the
//! next one is. Pure: the dates come from `ref.EarningsEvent`, the sessions from [`Calendar`].
//!
//! * **Your dates win.** A date you entered (source `MANUAL`) replaces the feed's dates within
//!   [`MANUAL_COVERS_DAYS`] of it, so correcting a date the feed has wrong takes one entry.
//! * **Unknown timing is the worst case.** Alpha Vantage gives no time of day, so a release today or on the next
//!   trading day with timing UNKNOWN is taken as coming before the next session ends (8.11).
//! * **No date is not "no earnings".** With no known date from today on, the answer is `None`, and the stock is
//!   flagged on the dashboard instead (Doc 5, 5.8).

use crate::{Calendar, Day};
use chrono::{Days, NaiveDate};

/// A date you entered stands for the whole quarter: the feed's dates this many days either side of it are dropped.
pub const MANUAL_COVERS_DAYS: i64 = 45;

/// `ref.EarningsEvent.Timing` (`CK_Earnings_Timing`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Timing {
    /// BMO: before the market opens.
    BeforeOpen,
    /// AMC: after the market closes.
    AfterClose,
    Unknown,
}

impl Timing {
    pub const fn db_name(self) -> &'static str {
        match self {
            Timing::BeforeOpen => "BMO",
            Timing::AfterClose => "AMC",
            Timing::Unknown => "UNKNOWN",
        }
    }

    pub fn from_db(s: &str) -> Option<Timing> {
        match s {
            "BMO" => Some(Timing::BeforeOpen),
            "AMC" => Some(Timing::AfterClose),
            "UNKNOWN" => Some(Timing::Unknown),
            _ => None,
        }
    }
}

/// Where a date came from (`ref.EarningsEvent.Source`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Source {
    /// Alpha Vantage's EARNINGS_CALENDAR, fetched at 8:00 ET.
    AlphaVantage,
    /// Entered by you in Settings.
    Manual,
}

impl Source {
    pub const fn db_name(self) -> &'static str {
        match self {
            Source::AlphaVantage => "ALPHAVANTAGE",
            Source::Manual => "MANUAL",
        }
    }

    pub fn from_db(s: &str) -> Option<Source> {
        match s {
            "ALPHAVANTAGE" => Some(Source::AlphaVantage),
            "MANUAL" => Some(Source::Manual),
            _ => None,
        }
    }
}

/// One stock's release on one exchange date.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Release {
    pub date: NaiveDate,
    pub timing: Timing,
    pub source: Source,
}

/// One stock's dates in force, oldest first: every manual date, and the feed's dates that no manual date covers.
pub fn in_force(releases: &[Release]) -> Vec<Release> {
    let manual: Vec<NaiveDate> = releases
        .iter()
        .filter(|r| r.source == Source::Manual)
        .map(|r| r.date)
        .collect();
    let mut out: Vec<Release> = releases
        .iter()
        .filter(|r| {
            r.source == Source::Manual
                || !manual
                    .iter()
                    .any(|m| (r.date - *m).num_days().abs() <= MANUAL_COVERS_DAYS)
        })
        .copied()
        .collect();
    out.sort();
    out.dedup_by_key(|r| r.date);
    out
}

/// The next release in force on or after `today`, if any is known.
pub fn next_release(releases: &[Release], today: NaiveDate) -> Option<Release> {
    in_force(releases).into_iter().find(|r| r.date >= today)
}

/// Whether a release comes after today's close or before the next session's open: what the 3:30 hold-or-exit rule
/// and R07's after-3:30 entries ask (Doc 7). `today` is a session's date. A release today before the open has
/// already happened; one on a non-trading day before the next session comes before its open; unknown timing today
/// or on the next session counts as before it. `None` when no date from today on is known, or the calendar can't say
/// which day the next session is.
pub fn before_next_open(cal: &Calendar, today: NaiveDate, releases: &[Release]) -> Option<bool> {
    next_release(releases, today)?;
    let next_session = cal.next_session(today).ok()?.date;
    let hit = in_force(releases)
        .into_iter()
        .filter(|r| r.date >= today && r.date <= next_session)
        .any(|r| {
            if r.date == today {
                matches!(r.timing, Timing::AfterClose | Timing::Unknown)
            } else if r.date == next_session {
                matches!(r.timing, Timing::BeforeOpen | Timing::Unknown)
            } else {
                // A weekend or holiday release lands before the next open.
                true
            }
        });
    Some(hit)
}

/// Trading days from `today` to the next release in force: 0 when it is today, 1 on the next session, and so on.
/// A release on a non-trading day counts as the next session's. `None` when no date is known or the calendar
/// doesn't reach it (the AI is told -1, Doc 6).
pub fn trading_days_to(cal: &Calendar, today: NaiveDate, releases: &[Release]) -> Option<u32> {
    let next = next_release(releases, today)?;
    let mut days = 0u32;
    let mut d = today;
    while d < next.date {
        d = d.checked_add_days(Days::new(1))?;
        match cal.day(d).ok()? {
            Day::Open(_) => days += 1,
            Day::Weekend(_) | Day::Holiday { .. } => {
                if d == next.date {
                    // On a closed day: the next session is when it counts.
                    days += 1;
                }
            }
        }
    }
    Some(days)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(s: &str) -> NaiveDate {
        s.parse().unwrap()
    }

    fn feed(d: &str, t: Timing) -> Release {
        Release {
            date: date(d),
            timing: t,
            source: Source::AlphaVantage,
        }
    }

    fn mine(d: &str, t: Timing) -> Release {
        Release {
            date: date(d),
            timing: t,
            source: Source::Manual,
        }
    }

    #[test]
    fn your_date_replaces_the_feed_s_for_that_quarter() {
        let r = [
            feed("2026-12-10", Timing::Unknown),
            mine("2026-12-08", Timing::AfterClose),
            feed("2027-03-10", Timing::Unknown),
        ];
        let f = in_force(&r);
        assert_eq!(
            f,
            vec![
                mine("2026-12-08", Timing::AfterClose),
                feed("2027-03-10", Timing::Unknown)
            ]
        );
        // 45 days either side, and no further.
        let edge = [
            mine("2026-12-01", Timing::BeforeOpen),
            feed("2027-01-15", Timing::Unknown),
        ];
        assert_eq!(in_force(&edge).len(), 2 - 1);
        let past = [
            mine("2026-12-01", Timing::BeforeOpen),
            feed("2027-01-16", Timing::Unknown),
        ];
        assert_eq!(in_force(&past).len(), 2);
    }

    #[test]
    fn the_next_release_is_today_or_later() {
        let r = [
            feed("2026-11-20", Timing::Unknown),
            feed("2026-12-03", Timing::Unknown),
        ];
        assert_eq!(
            next_release(&r, date("2026-12-01")).unwrap().date,
            date("2026-12-03")
        );
        assert_eq!(
            next_release(&r, date("2026-12-03")).unwrap().date,
            date("2026-12-03")
        );
        assert!(next_release(&r, date("2026-12-04")).is_none());
        assert!(next_release(&[], date("2026-12-04")).is_none());
    }

    #[test]
    fn before_the_next_open_follows_the_timing() {
        let cal = Calendar::nyse();
        // Tuesday 1 December 2026; the next session is Wednesday the 2nd.
        let tue = date("2026-12-01");
        let case = |r: Release| before_next_open(&cal, tue, &[r]);
        assert_eq!(
            case(feed("2026-12-01", Timing::AfterClose)),
            Some(true),
            "tonight"
        );
        assert_eq!(
            case(feed("2026-12-01", Timing::Unknown)),
            Some(true),
            "today, unknown: worst case"
        );
        assert_eq!(
            case(feed("2026-12-01", Timing::BeforeOpen)),
            Some(false),
            "this morning: already out"
        );
        assert_eq!(
            case(feed("2026-12-02", Timing::BeforeOpen)),
            Some(true),
            "tomorrow morning"
        );
        assert_eq!(
            case(feed("2026-12-02", Timing::Unknown)),
            Some(true),
            "tomorrow, unknown: worst case"
        );
        assert_eq!(
            case(feed("2026-12-02", Timing::AfterClose)),
            Some(false),
            "tomorrow night"
        );
        assert_eq!(
            case(feed("2026-12-03", Timing::Unknown)),
            Some(false),
            "two sessions away"
        );
        assert_eq!(
            case(feed("2026-11-30", Timing::AfterClose)),
            None,
            "only a past date"
        );
        assert_eq!(before_next_open(&cal, tue, &[]), None, "no date");
    }

    #[test]
    fn over_a_weekend_the_next_session_is_monday() {
        let cal = Calendar::nyse();
        // Friday 4 December 2026; the next session is Monday the 7th.
        let fri = date("2026-12-04");
        let case = |r: Release| before_next_open(&cal, fri, &[r]);
        assert_eq!(
            case(feed("2026-12-05", Timing::Unknown)),
            Some(true),
            "Saturday"
        );
        assert_eq!(
            case(feed("2026-12-07", Timing::BeforeOpen)),
            Some(true),
            "Monday morning"
        );
        assert_eq!(
            case(feed("2026-12-07", Timing::AfterClose)),
            Some(false),
            "Monday night"
        );
        assert_eq!(case(feed("2026-12-08", Timing::Unknown)), Some(false));
    }

    #[test]
    fn your_correction_moves_the_rule() {
        let cal = Calendar::nyse();
        let tue = date("2026-12-01");
        // The feed says tomorrow; you say next week, after the close.
        let r = [
            feed("2026-12-02", Timing::Unknown),
            mine("2026-12-08", Timing::AfterClose),
        ];
        assert_eq!(before_next_open(&cal, tue, &r), Some(false));
        assert_eq!(trading_days_to(&cal, tue, &r), Some(5));
    }

    #[test]
    fn trading_days_count_sessions_only() {
        let cal = Calendar::nyse();
        let fri = date("2026-12-04");
        let to = |d: &str| trading_days_to(&cal, fri, &[feed(d, Timing::Unknown)]);
        assert_eq!(to("2026-12-04"), Some(0));
        assert_eq!(to("2026-12-05"), Some(1), "a Saturday release is Monday's");
        assert_eq!(to("2026-12-07"), Some(1));
        assert_eq!(to("2026-12-08"), Some(2));
        // Christmas Day is a holiday: Thursday 24 December to Monday 28 December is one session.
        assert_eq!(
            trading_days_to(
                &cal,
                date("2026-12-24"),
                &[feed("2026-12-28", Timing::Unknown)]
            ),
            Some(1)
        );
        assert_eq!(trading_days_to(&cal, fri, &[]), None);
        assert_eq!(to("2040-01-02"), None, "past the calendar's end");
    }

    #[test]
    fn database_names_round_trip() {
        for t in [Timing::BeforeOpen, Timing::AfterClose, Timing::Unknown] {
            assert_eq!(Timing::from_db(t.db_name()), Some(t));
        }
        for s in [Source::AlphaVantage, Source::Manual] {
            assert_eq!(Source::from_db(s.db_name()), Some(s));
        }
        assert_eq!(Timing::from_db("bmo"), None);
        assert_eq!(Source::from_db("MANUAL_WITHDRAWN"), None);
    }
}
