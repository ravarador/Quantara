//! The built-in NYSE calendar: it matches NYSE's published list, its times follow US daylight saving, and on
//! built days there are no entries on a holiday and the times move on an early close (criterion 7).
use calendar::{Calendar, Day, Schedule, SessionType};
use chrono::{DateTime, Datelike, Days, NaiveDate, TimeDelta, TimeZone, Utc, Weekday};
use std::collections::BTreeSet;
use testkit::{DaySpec, SymbolSpec};

/// NYSE Group's "2026, 2027 and 2028 Holiday and Early Closings Calendar" (23 Dec 2025), typed in again here
/// so that a mistake in the file, or here, fails the test.
const NYSE_HOLIDAYS: &[&str] = &[
    "2026-01-01",
    "2026-01-19",
    "2026-02-16",
    "2026-04-03",
    "2026-05-25",
    "2026-06-19",
    "2026-07-03",
    "2026-09-07",
    "2026-11-26",
    "2026-12-25", //
    "2027-01-01",
    "2027-01-18",
    "2027-02-15",
    "2027-03-26",
    "2027-05-31",
    "2027-06-18",
    "2027-07-05",
    "2027-09-06",
    "2027-11-25",
    "2027-12-24", //
    "2028-01-17",
    "2028-02-21",
    "2028-04-14",
    "2028-05-29",
    "2028-06-19",
    "2028-07-04",
    "2028-09-04",
    "2028-11-23",
    "2028-12-25",
];
/// Every one at 1:00 PM.
const NYSE_EARLY_CLOSES: &[&str] = &[
    "2026-11-27",
    "2026-12-24",
    "2027-11-26",
    "2028-07-03",
    "2028-11-24",
];

fn d(s: &str) -> NaiveDate {
    s.parse().unwrap()
}

fn t(s: &str) -> DateTime<Utc> {
    s.parse().unwrap()
}

/// US daylight saving since 2007, worked out here rather than taken from the time-zone database: from the second
/// Sunday in March to the first Sunday in November.
fn on_daylight_time(date: NaiveDate) -> bool {
    let sunday = |month: u32, nth: u8| {
        NaiveDate::from_weekday_of_month_opt(date.year(), month, Weekday::Sun, nth).unwrap()
    };
    sunday(3, 2) <= date && date < sunday(11, 1)
}

/// A New York wall-clock time on a date, in UTC, by the rule above.
fn new_york(date: NaiveDate, h: u32, m: u32) -> DateTime<Utc> {
    let offset = if on_daylight_time(date) { 4 } else { 5 };
    Utc.from_utc_datetime(&date.and_hms_opt(h, m, 0).unwrap()) + TimeDelta::hours(offset)
}

#[test]
fn the_file_is_nyses_published_calendar() {
    let cal = Calendar::nyse();
    assert_eq!((cal.code(), cal.version()), ("XNYS", "2025-12-23"));
    assert_eq!(cal.time_zone(), chrono_tz::America::New_York);
    assert_eq!(
        (cal.first_date(), cal.last_date()),
        (d("2026-01-01"), d("2028-12-31"))
    );

    let holidays: BTreeSet<_> = NYSE_HOLIDAYS.iter().map(|s| d(s)).collect();
    let early: BTreeSet<_> = NYSE_EARLY_CLOSES.iter().map(|s| d(s)).collect();
    assert_eq!((holidays.len(), early.len()), (29, 5));
    let mut date = cal.first_date();
    let (mut regular, mut seen_holidays, mut seen_early) = (0, BTreeSet::new(), BTreeSet::new());
    while date <= cal.last_date() {
        match cal.day(date).unwrap() {
            Day::Weekend(_) => assert!(
                matches!(date.weekday(), Weekday::Sat | Weekday::Sun),
                "{date}"
            ),
            Day::Holiday { name, .. } => {
                assert!(!name.is_empty());
                seen_holidays.insert(date);
            }
            Day::Open(s) => {
                assert_eq!(s.date, date);
                assert_eq!(s.open, new_york(date, 9, 30), "{date}");
                if s.early_close.is_some() {
                    assert_eq!(s.close, new_york(date, 13, 0), "{date}");
                    seen_early.insert(date);
                } else {
                    assert_eq!(s.close, new_york(date, 16, 0), "{date}");
                    regular += 1;
                }
            }
        }
        date = date + Days::new(1);
    }
    assert_eq!(seen_holidays, holidays);
    assert_eq!(seen_early, early);
    // 782 weekdays from 2026 to 2028 (261, 261 and 260), less the 29 holidays and 5 early closes.
    assert_eq!(regular, 782 - 29 - 5);
}

#[test]
fn times_follow_daylight_saving() {
    let cal = Calendar::nyse();
    let open = |s: &str| cal.day(d(s)).unwrap().session().unwrap().open;
    // 2026: daylight time from Sunday 8 March to Sunday 1 November.
    assert_eq!(open("2026-03-06"), t("2026-03-06T14:30:00Z"));
    assert_eq!(open("2026-03-09"), t("2026-03-09T13:30:00Z"));
    assert_eq!(open("2026-10-30"), t("2026-10-30T13:30:00Z"));
    assert_eq!(open("2026-11-02"), t("2026-11-02T14:30:00Z"));
    // 2027: from 14 March to 7 November.
    assert_eq!(open("2027-03-12"), t("2027-03-12T14:30:00Z"));
    assert_eq!(open("2027-03-15"), t("2027-03-15T13:30:00Z"));
    assert_eq!(open("2027-11-05"), t("2027-11-05T13:30:00Z"));
    assert_eq!(open("2027-11-08"), t("2027-11-08T14:30:00Z"));
}

#[test]
fn the_exchange_date_is_new_yorks() {
    let cal = Calendar::nyse();
    // 27 Nov 2026 is on standard time, UTC-5.
    assert_eq!(
        cal.exchange_date(t("2026-11-27T04:59:59Z")),
        d("2026-11-26")
    );
    assert_eq!(
        cal.exchange_date(t("2026-11-27T05:00:00Z")),
        d("2026-11-27")
    );
    assert!(matches!(
        cal.day_at(t("2026-11-27T04:59:59Z")).unwrap(),
        Day::Holiday { .. }
    ));
    assert!(matches!(
        cal.day_at(t("2026-11-27T05:00:00Z")).unwrap(),
        Day::Open(_)
    ));
    // 1 Jul 2026 is on daylight time, UTC-4.
    assert_eq!(
        cal.exchange_date(t("2026-07-01T03:59:59Z")),
        d("2026-06-30")
    );
    assert_eq!(
        cal.exchange_date(t("2026-07-01T04:00:00Z")),
        d("2026-07-01")
    );
}

#[test]
fn every_2026_and_2027_holiday_has_no_entries_even_if_prices_arrive() {
    let cal = Calendar::nyse();
    let schedule = Schedule::default();
    let mut checked = 0;
    for h in NYSE_HOLIDAYS
        .iter()
        .map(|s| d(s))
        .filter(|d| d.year() <= 2027)
    {
        // A whole regular day of prices on the holiday, as a broken feed might send.
        let day = DaySpec {
            open: new_york(h, 9, 30),
            close: new_york(h, 16, 0),
            bar_seconds: 60,
            seed: 1,
            symbols: vec![SymbolSpec::new("SPY", 60_000)],
        }
        .build();
        assert_eq!(day.bars().count(), 390);
        for b in day.bars() {
            assert!(!cal.entries_allowed(b.start, &schedule), "{h} {}", b.start);
            assert!(!cal.entries_allowed(b.end(), &schedule), "{h} {}", b.end());
        }
        assert!(cal.day(h).unwrap().session().is_none());
        checked += 1;
    }
    assert_eq!(checked, 20);
}

#[test]
fn on_27_nov_2026_the_hold_or_exit_call_is_at_1230_and_the_cutoff_at_1245() {
    let cal = Calendar::nyse();
    let s = cal.day(d("2026-11-27")).unwrap().session().unwrap().clone();
    assert_eq!(s.session_type(), SessionType::EarlyClose);
    let plan = s.plan(&Schedule::default());
    // Standard time, UTC-5: 12:30, 12:45, 1:00 and 1:05 PM in New York.
    assert_eq!(plan.hold_or_exit, t("2026-11-27T17:30:00Z"));
    assert_eq!(plan.entry_cutoff, t("2026-11-27T17:45:00Z"));
    assert_eq!(plan.close, t("2026-11-27T18:00:00Z"));
    assert_eq!(plan.after_close, t("2026-11-27T18:05:00Z"));
    // The morning keeps its times.
    assert_eq!(
        (
            plan.scanner,
            plan.approvals_from,
            plan.morning_evaluation,
            plan.open,
            plan.first_bar_close
        ),
        (
            t("2026-11-27T13:30:00Z"),
            t("2026-11-27T13:45:00Z"),
            t("2026-11-27T14:00:00Z"),
            t("2026-11-27T14:30:00Z"),
            t("2026-11-27T14:31:00Z"),
        )
    );
    assert_eq!(
        plan.hourly_checks,
        [
            t("2026-11-27T15:00:00Z"),
            t("2026-11-27T16:00:00Z"),
            t("2026-11-27T17:00:00Z")
        ]
    );
}

#[test]
fn every_2026_and_2027_early_close_moves_the_times_on_a_built_day() {
    let cal = Calendar::nyse();
    let schedule = Schedule::default();
    let mut checked = 0;
    for e in NYSE_EARLY_CLOSES
        .iter()
        .map(|s| d(s))
        .filter(|d| d.year() <= 2027)
    {
        let s = cal.day(e).unwrap().session().unwrap().clone();
        let plan = s.plan(&schedule);
        assert_eq!(plan.hold_or_exit, new_york(e, 12, 30), "{e}");
        assert_eq!(plan.entry_cutoff, new_york(e, 12, 45), "{e}");
        assert_eq!(plan.after_close, new_york(e, 13, 5), "{e}");
        let day = DaySpec {
            open: s.open,
            close: s.close,
            bar_seconds: 60,
            seed: 2,
            symbols: vec![SymbolSpec::new("SPY", 60_000)],
        }
        .build();
        // A bot decides as each bar closes: from the 9:31 bar to the 12:44 one.
        assert_eq!(day.bars().count(), 210);
        let allowed: Vec<_> = day
            .bars()
            .filter(|b| cal.entries_allowed(b.end(), &schedule))
            .collect();
        assert_eq!(allowed.len(), 194, "{e}");
        assert_eq!(allowed.first().unwrap().end(), new_york(e, 9, 31));
        assert_eq!(allowed.last().unwrap().end(), new_york(e, 12, 44));
        checked += 1;
    }
    assert_eq!(checked, 3);
}

#[test]
fn a_regular_day_keeps_the_usual_times() {
    let cal = Calendar::nyse();
    let s = cal.day(d("2026-11-25")).unwrap().session().unwrap().clone();
    assert_eq!(s.session_type(), SessionType::Regular);
    let plan = s.plan(&Schedule::default());
    assert_eq!(plan.hold_or_exit, t("2026-11-25T20:30:00Z"));
    assert_eq!(plan.entry_cutoff, t("2026-11-25T20:45:00Z"));
    assert_eq!(plan.after_close, t("2026-11-25T21:05:00Z"));
    // 10:00 to 15:00 New York time; 15:30 is the hold-or-exit call itself.
    assert_eq!(plan.hourly_checks.len(), 6);
    assert_eq!(
        *plan.hourly_checks.last().unwrap(),
        t("2026-11-25T20:00:00Z")
    );
}

#[test]
fn entries_on_both_sides_of_the_open_and_the_cutoff() {
    let cal = Calendar::nyse();
    let sch = Schedule::default();
    let second = TimeDelta::seconds(1);
    let (open, cutoff) = (t("2026-11-25T14:30:00Z"), t("2026-11-25T20:45:00Z"));
    assert!(!cal.entries_allowed(open - second, &sch));
    assert!(cal.entries_allowed(open, &sch));
    assert!(cal.entries_allowed(cutoff - second, &sch));
    assert!(!cal.entries_allowed(cutoff, &sch));
    // A weekend, and a date the file doesn't cover.
    assert!(matches!(cal.day(d("2026-11-28")).unwrap(), Day::Weekend(_)));
    assert!(!cal.entries_allowed(t("2026-11-28T15:00:00Z"), &sch));
    assert!(!cal.entries_allowed(t("2029-01-02T15:00:00Z"), &sch));
    assert!(!cal.entries_allowed(t("2025-12-31T15:00:00Z"), &sch));
}

#[test]
fn outside_its_range_the_calendar_says_so() {
    let cal = Calendar::nyse();
    for date in ["2025-12-31", "2029-01-01"] {
        let err = cal.day(d(date)).unwrap_err();
        assert!(
            err.to_string().contains("covers 2026-01-01 to 2028-12-31"),
            "{err}"
        );
    }
    assert!(cal.day(d("2026-01-01")).is_ok());
    assert!(cal.day(d("2028-12-31")).is_ok());
}

#[test]
fn the_next_session_skips_weekends_and_holidays() {
    let cal = Calendar::nyse();
    let next = |s: &str| cal.next_session(d(s)).map(|s| s.date);
    assert_eq!(
        next("2026-11-24"),
        Ok(d("2026-11-25")),
        "an open day's next session is never that day"
    );
    assert_eq!(
        next("2026-11-25"),
        Ok(d("2026-11-27")),
        "Thanksgiving skipped"
    );
    assert_eq!(next("2026-11-27"), Ok(d("2026-11-30")), "a weekend skipped");
    assert_eq!(
        next("2026-12-31"),
        Ok(d("2027-01-04")),
        "New Year's Day and a weekend"
    );
    assert_eq!(
        next("2027-12-30"),
        Ok(d("2027-12-31")),
        "no New Year's holiday for 2028"
    );
    assert!(
        next("2028-12-29").is_err(),
        "the next session is past the file"
    );
}

#[test]
fn the_session_before_skips_weekends_and_holidays() {
    let cal = Calendar::nyse();
    let before = |s: &str| cal.previous_session(d(s)).map(|s| s.date);
    assert_eq!(before("2026-12-01"), Ok(d("2026-11-30")));
    assert_eq!(
        before("2026-11-30"),
        Ok(d("2026-11-27")),
        "a weekend skipped, and Friday's early close counts"
    );
    assert_eq!(
        before("2026-11-27"),
        Ok(d("2026-11-25")),
        "Thanksgiving skipped"
    );
    // A day without a session has one before it too.
    assert_eq!(before("2026-12-25"), Ok(d("2026-12-24")));
    assert_eq!(
        before("2027-01-04"),
        Ok(d("2026-12-31")),
        "a weekend and New Year's Day"
    );
    assert!(
        before("2026-01-02").is_err(),
        "the session before is ahead of the file"
    );
}

#[test]
fn the_rows_fit_ref_trading_session() {
    let cal = Calendar::nyse();
    let rows = cal.rows();
    assert_eq!(
        rows.len(),
        782,
        "a row for every weekday, none for weekends"
    );
    for r in &rows {
        assert_eq!(
            (r.calendar_code.as_str(), r.calendar_version.as_str()),
            ("XNYS", "2025-12-23")
        );
        // CK_TradingSession_Times.
        match r.session_type {
            SessionType::Holiday => assert_eq!((r.open_utc, r.close_utc), (None, None)),
            _ => assert!(r.open_utc.unwrap() < r.close_utc.unwrap()),
        }
    }
    let count = |k: SessionType| rows.iter().filter(|r| r.session_type == k).count();
    assert_eq!(
        (
            count(SessionType::Holiday),
            count(SessionType::EarlyClose),
            count(SessionType::Regular)
        ),
        (29, 5, 748)
    );
    assert_eq!(
        [
            SessionType::Regular,
            SessionType::EarlyClose,
            SessionType::Holiday
        ]
        .map(SessionType::as_db),
        ["REGULAR", "EARLY_CLOSE", "HOLIDAY"]
    );
}
