//! A calendar file is refused, with a reason, unless every part of it is right; each check on both sides.
use calendar::{Calendar, CalendarError, Schedule};

/// A small valid file: January 2026, one holiday and one early close.
const GOOD: &str = r#"
calendar = "XNYS"
version = "test-1"
time_zone = "America/New_York"
first_date = "2026-01-01"
last_date = "2026-01-31"
open = "09:30"
close = "16:00"
holidays = [{ date = "2026-01-19", name = "Martin Luther King, Jr. Day" }]
early_closes = [{ date = "2026-01-30", close = "13:00", name = "A test early close" }]
"#;

fn with(old: &str, new: &str) -> String {
    assert_eq!(GOOD.matches(old).count(), 1, "{old}");
    GOOD.replace(old, new)
}

fn refused(text: &str, why: &str) {
    match Calendar::parse(text) {
        Err(CalendarError::File(msg)) => assert!(msg.contains(why), "expected {why:?} in {msg:?}"),
        other => panic!("expected a refusal containing {why:?}, got {other:?}"),
    }
}

fn accepted(text: &str) {
    Calendar::parse(text).unwrap();
}

#[test]
fn the_small_file_loads() {
    let cal = Calendar::parse(GOOD).unwrap();
    assert_eq!(cal.rows().len(), 22);
    assert_eq!(cal.version(), "test-1");
}

#[test]
fn not_toml_or_an_unknown_key() {
    refused("calendar = ", "");
    refused(
        &with("open = \"09:30\"", "opens = \"09:30\""),
        "unknown field `opens`",
    );
    refused(
        &with(
            "holidays = [{ date = \"2026-01-19\", name",
            "holidays = [{ day = \"2026-01-19\", name",
        ),
        "unknown field `day`",
    );
}

#[test]
fn the_code_and_version_fit_the_database() {
    accepted(&with("calendar = \"XNYS\"", "calendar = \"ABCDEFG8\""));
    for code in ["", "xnys", "ABCDEFGH9", "XN YS"] {
        refused(
            &with("calendar = \"XNYS\"", &format!("calendar = \"{code}\"")),
            "1 to 8 capital letters",
        );
    }
    accepted(&with(
        "version = \"test-1\"",
        "version = \"0123456789abcdef\"",
    ));
    for v in ["", "0123456789abcdefg", "test 1"] {
        refused(
            &with("version = \"test-1\"", &format!("version = \"{v}\"")),
            "1 to 16 characters",
        );
    }
}

#[test]
fn the_time_zone_must_be_known() {
    refused(
        &with("America/New_York", "America/New_Yrok"),
        "not a known zone",
    );
    accepted(&with("America/New_York", "America/Toronto"));
}

#[test]
fn dates_and_times_are_written_exactly() {
    for bad in [
        "2026-1-01",
        "2026/01/01",
        "26-01-01",
        "2026-01-01 ",
        "2026-02-30",
    ] {
        refused(
            &with(
                "first_date = \"2026-01-01\"",
                &format!("first_date = \"{bad}\""),
            ),
            "written YYYY-MM-DD",
        );
    }
    for bad in ["9:30", "09:30:00", "24:00", "09.30"] {
        refused(
            &with("open = \"09:30\"", &format!("open = \"{bad}\"")),
            "written HH:MM",
        );
    }
    refused(
        &with("last_date = \"2026-01-31\"", "last_date = \"2025-12-31\""),
        "is after last_date",
    );
    accepted(&with(
        "last_date = \"2026-01-31\"",
        "last_date = \"2026-01-30\"",
    ));
}

#[test]
fn a_session_lasts_at_least_three_hours() {
    let early_ok = with(
        "close = \"13:00\", name = \"A test",
        "close = \"12:31\", name = \"A test",
    );
    refused(
        &early_ok.replace("close = \"16:00\"", "close = \"12:29\""),
        "shorter than 3 hours",
    );
    accepted(&with("early_closes = [{ date = \"2026-01-30\", close = \"13:00\", name = \"A test early close\" }]", "early_closes = []").replace("close = \"16:00\"", "close = \"12:30\""));
    refused(
        &with("close = \"13:00\", name", "close = \"12:29\", name"),
        "shorter than 3 hours",
    );
    accepted(&with("close = \"13:00\", name", "close = \"12:30\", name"));
}

#[test]
fn a_holiday_is_a_named_weekday_inside_the_range_listed_once() {
    refused(
        &with("date = \"2026-01-19\"", "date = \"2025-12-31\""),
        "outside 2026-01-01 to 2026-01-31",
    );
    refused(
        &with("date = \"2026-01-19\"", "date = \"2026-02-02\""),
        "outside",
    );
    accepted(&with("date = \"2026-01-19\"", "date = \"2026-01-01\""));
    accepted(
        &with(
            "date = \"2026-01-30\", close",
            "date = \"2026-01-29\", close",
        )
        .replace("2026-01-19", "2026-01-30"),
    );
    refused(
        &with("date = \"2026-01-19\"", "date = \"2026-01-17\""),
        "is a Sat",
    );
    refused(
        &with("date = \"2026-01-19\"", "date = \"2026-01-18\""),
        "is a Sun",
    );
    refused(
        &with("name = \"Martin Luther King, Jr. Day\"", "name = \"  \""),
        "has no name",
    );
    refused(
        &with(
            "holidays = [{ date = \"2026-01-19\", name = \"Martin Luther King, Jr. Day\" }]",
            "holidays = [{ date = \"2026-01-19\", name = \"a\" }, { date = \"2026-01-19\", name = \"b\" }]",
        ),
        "listed twice",
    );
}

#[test]
fn an_early_close_is_a_shorter_weekday_session_listed_once() {
    refused(
        &with(
            "date = \"2026-01-30\", close",
            "date = \"2026-01-19\", close",
        ),
        "both a holiday and an early close",
    );
    refused(
        &with(
            "date = \"2026-01-30\", close",
            "date = \"2026-01-31\", close",
        ),
        "is a Sat",
    );
    refused(
        &with(
            "date = \"2026-01-30\", close",
            "date = \"2026-02-02\", close",
        ),
        "outside",
    );
    refused(
        &with("close = \"13:00\", name", "close = \"16:00\", name"),
        "not before the regular close",
    );
    accepted(&with("close = \"13:00\", name", "close = \"15:59\", name"));
    refused(
        &with("name = \"A test early close\"", "name = \"\""),
        "has no name",
    );
    refused(
        &with(
            "early_closes = [{ date = \"2026-01-30\", close = \"13:00\", name = \"A test early close\" }]",
            "early_closes = [{ date = \"2026-01-30\", close = \"13:00\", name = \"a\" }, { date = \"2026-01-30\", close = \"14:00\", name = \"b\" }]",
        ),
        "listed twice",
    );
}

#[test]
fn a_session_time_inside_a_daylight_saving_change_is_refused() {
    // Egypt moves its clocks at midnight on a Friday, the last one in April: on 24 Apr 2026 there is no 00:30.
    let cairo = with("America/New_York", "Africa/Cairo")
        .replace("first_date = \"2026-01-01\"", "first_date = \"2026-04-20\"")
        .replace("last_date = \"2026-01-31\"", "last_date = \"2026-04-30\"")
        .replace("open = \"09:30\"", "open = \"00:30\"")
        .replace("holidays = [{ date = \"2026-01-19\", name = \"Martin Luther King, Jr. Day\" }]", "holidays = []")
        .replace("early_closes = [{ date = \"2026-01-30\", close = \"13:00\", name = \"A test early close\" }]", "early_closes = []");
    refused(
        &cairo,
        "2026-04-24 00:30:00 is not a single time in Africa/Cairo",
    );
    accepted(&cairo.replace("open = \"00:30\"", "open = \"01:30\""));
    // It moves them back at midnight on the last Thursday in October: on 29 Oct 2026, 23:30 happens twice.
    let autumn = cairo
        .replace("open = \"00:30\"", "open = \"09:30\"")
        .replace("close = \"16:00\"", "close = \"23:30\"")
        .replace("2026-04-20", "2026-10-26")
        .replace("2026-04-30", "2026-10-30");
    refused(
        &autumn,
        "2026-10-29 23:30:00 is not a single time in Africa/Cairo",
    );
    accepted(&autumn.replace("close = \"23:30\"", "close = \"22:30\""));
}

#[test]
fn the_schedule_takes_1_to_120_minutes_before_the_close() {
    let s = Schedule::default();
    assert_eq!(
        (s.entry_cutoff_minutes(), s.hold_or_exit_minutes()),
        (15, 30)
    );
    for (c, h) in [(1, 1), (120, 120), (15, 30)] {
        assert!(Schedule::new(c, h).is_ok(), "{c} {h}");
    }
    for (c, h, what) in [
        (0, 30, "entry cutoff"),
        (121, 30, "entry cutoff"),
        (15, 0, "hold-or-exit"),
        (15, 121, "hold-or-exit"),
    ] {
        let err = Schedule::new(c, h).unwrap_err();
        assert!(err.to_string().contains(what), "{err}");
    }
}

#[test]
fn a_custom_schedule_moves_its_times() {
    let cal = Calendar::nyse();
    let s = cal
        .day("2026-11-27".parse().unwrap())
        .unwrap()
        .session()
        .unwrap()
        .clone();
    let plan = s.plan(&Schedule::new(20, 45).unwrap());
    assert_eq!(
        plan.entry_cutoff,
        "2026-11-27T17:40:00Z"
            .parse::<chrono::DateTime<chrono::Utc>>()
            .unwrap()
    );
    assert_eq!(
        plan.hold_or_exit,
        "2026-11-27T17:15:00Z"
            .parse::<chrono::DateTime<chrono::Utc>>()
            .unwrap()
    );
}
