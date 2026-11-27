use chrono::{DateTime, Duration, Utc};
use domain::Clock;
use std::sync::Mutex;

/// A clock that reads whatever the test last set. Share it with `Arc`: `Arc<TestClock>` is a `Clock` too.
#[derive(Debug)]
pub struct TestClock {
    now: Mutex<DateTime<Utc>>,
}

impl TestClock {
    pub fn at(now: DateTime<Utc>) -> Self {
        TestClock {
            now: Mutex::new(now),
        }
    }

    /// Any time, backwards included: the "jump in the clock" cases need that (Doc 13, 13.5).
    pub fn set(&self, now: DateTime<Utc>) {
        *self.now.lock().unwrap() = now;
    }

    /// Moves forward. Panics on a negative step, which would be a mistake in the test.
    pub fn advance(&self, by: Duration) {
        assert!(
            by >= Duration::zero(),
            "TestClock::advance by {by}: use set to go back"
        );
        let mut now = self.now.lock().unwrap();
        *now += by;
    }

    /// Moves forward to `to`, as a replay does for each event. Panics if `to` is in the past.
    pub fn advance_to(&self, to: DateTime<Utc>) {
        let mut now = self.now.lock().unwrap();
        assert!(to >= *now, "TestClock::advance_to {to} is before {}", *now);
        *now = to;
    }
}

impl Clock for TestClock {
    fn now(&self) -> DateTime<Utc> {
        *self.now.lock().unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use std::sync::Arc;

    fn t(h: u32, m: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 27, h, m, 0).unwrap()
    }

    #[test]
    fn the_clock_reads_what_the_test_set() {
        let c = Arc::new(TestClock::at(t(14, 30)));
        let shared: Arc<dyn Clock> = c.clone();
        assert_eq!(shared.now(), t(14, 30));
        c.advance(Duration::minutes(15));
        assert_eq!(shared.now(), t(14, 45));
        c.advance_to(t(14, 45));
        c.advance_to(t(15, 0));
        assert_eq!(c.now(), t(15, 0));
        c.set(t(9, 0));
        assert_eq!(c.now(), t(9, 0), "set goes back");
    }

    #[test]
    #[should_panic(expected = "use set to go back")]
    fn advance_never_goes_back() {
        TestClock::at(t(14, 30)).advance(Duration::seconds(-1));
    }

    #[test]
    #[should_panic(expected = "is before")]
    fn advance_to_never_goes_back() {
        TestClock::at(t(14, 30)).advance_to(t(14, 29));
    }
}
