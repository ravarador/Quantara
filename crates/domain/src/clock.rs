//! The clock every part of the platform reads instead of the system's (Doc 2), so tests and replays decide what
//! time it is and run the same way every time.

use chrono::{DateTime, Utc};
use std::sync::Arc;

pub trait Clock: Send + Sync + 'static {
    fn now(&self) -> DateTime<Utc>;
}

/// So one clock can be shared, as the tests' clock is between the test and the code it drives.
impl<C: Clock + ?Sized> Clock for Arc<C> {
    fn now(&self) -> DateTime<Utc> {
        (**self).now()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    struct Fixed(DateTime<Utc>);
    impl Clock for Fixed {
        fn now(&self) -> DateTime<Utc> {
            self.0
        }
    }

    #[test]
    fn a_shared_clock_reads_the_clock_it_shares() {
        let t = Utc.with_ymd_and_hms(2026, 11, 27, 14, 30, 0).unwrap();
        let shared: Arc<dyn Clock> = Arc::new(Fixed(t));
        assert_eq!(shared.now(), t);
        assert_eq!(Arc::new(Fixed(t)).now(), t);
    }
}
