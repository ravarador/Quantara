//! Live arming (ENV-5; Doc 4, 4.3; Doc 1, criterion 9): Live opens positions only while you have armed it, with your
//! PIN and `ARM LIVE` typed out. Arming lasts until the next 5:00 PM in New York or until the service stops,
//! whichever comes first.
//!
//! The state lives in memory only and starts disarmed: nothing reads an arming back from the database or a file, so
//! a restart, a crash or a Windows restart always leaves Live disarmed. The audit log keeps every arming and
//! disarming, and is never read to decide whether Live is armed.
//!
//! Disarmed Live still protects and exits what it holds: only new entries need arming.

use chrono::{DateTime, Duration, NaiveTime, TimeZone, Utc};
use chrono_tz::America::New_York;

/// What you type, exactly, to arm Live.
pub const CONFIRM: &str = "ARM LIVE";

/// When arming ends each day, New York time (Doc 4, 4.3).
pub const DISARM_AT_NEW_YORK: NaiveTime = match NaiveTime::from_hms_opt(17, 0, 0) {
    Some(t) => t,
    None => panic!("17:00 is a time"),
};

/// Whether `typed` is the confirmation. It must be `ARM LIVE` exactly: capitals, one space, nothing else.
pub fn confirmed(typed: &str) -> bool {
    typed == CONFIRM
}

/// The first 5:00 PM in New York after `now`. Arming at 5:00 PM exactly, or later, lasts until the next day's.
pub fn disarm_at(now: DateTime<Utc>) -> DateTime<Utc> {
    let local = now.with_timezone(&New_York).date_naive();
    for day in 0..3 {
        let date = local + Duration::days(day);
        // 5:00 PM is never in a daylight-saving gap or overlap in New York (those are at 2:00 AM).
        if let Some(at) = New_York
            .from_local_datetime(&date.and_time(DISARM_AT_NEW_YORK))
            .single()
        {
            let at = at.with_timezone(&Utc);
            if at > now {
                return at;
            }
        }
    }
    unreachable!("a 5:00 PM in New York within three days of any time")
}

/// One arming: who armed Live, when, and when it ends by itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Armed {
    pub by: String,
    pub since_utc: DateTime<Utc>,
    pub until_utc: DateTime<Utc>,
}

/// Why Live is no longer armed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Disarm {
    /// You disarmed it.
    User,
    /// 5:00 PM in New York came.
    FivePm,
}

impl Disarm {
    pub const fn words(self) -> &'static str {
        match self {
            Disarm::User => "disarmed from the dashboard",
            Disarm::FivePm => "5:00 PM in New York",
        }
    }
}

/// Live's arming. [`Arming::default`] is disarmed, and nothing else makes one: the service starts with it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Arming {
    armed: Option<Armed>,
}

impl Arming {
    /// Disarmed: how every start begins.
    pub const fn disarmed() -> Arming {
        Arming { armed: None }
    }

    /// Arms Live from `now` until the next 5:00 PM in New York. Arming again moves nothing but who and since.
    pub fn arm(&mut self, by: &str, now: DateTime<Utc>) -> &Armed {
        self.armed.insert(Armed {
            by: by.to_string(),
            since_utc: now,
            until_utc: disarm_at(now),
        })
    }

    /// Disarms; true when it was armed.
    pub fn disarm(&mut self) -> bool {
        self.armed.take().is_some()
    }

    /// The arming in force at `now`: none once its 5:00 PM has come, even before anything disarmed it.
    pub fn armed(&self, now: DateTime<Utc>) -> Option<&Armed> {
        self.armed.as_ref().filter(|a| now < a.until_utc)
    }

    pub fn is_armed(&self, now: DateTime<Utc>) -> bool {
        self.armed(now).is_some()
    }

    /// An arming whose 5:00 PM has come and that nothing has disarmed yet.
    pub fn expired(&self, now: DateTime<Utc>) -> Option<&Armed> {
        self.armed.as_ref().filter(|a| now >= a.until_utc)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ny(y: i32, m: u32, d: u32, h: u32, min: u32) -> DateTime<Utc> {
        New_York
            .with_ymd_and_hms(y, m, d, h, min, 0)
            .single()
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn only_arm_live_exactly_confirms() {
        assert!(confirmed("ARM LIVE"));
        for no in [
            "",
            "arm live",
            "Arm Live",
            "ARM  LIVE",
            " ARM LIVE",
            "ARM LIVE ",
            "ARMLIVE",
            "ARM LIVE!",
            "ARM",
        ] {
            assert!(!confirmed(no), "{no:?}");
        }
    }

    #[test]
    fn arming_ends_at_the_next_five_pm_in_new_york() {
        // Winter (EST, UTC-5) and summer (EDT, UTC-4).
        assert_eq!(disarm_at(ny(2026, 11, 30, 9, 15)), ny(2026, 11, 30, 17, 0));
        assert_eq!(
            disarm_at(ny(2026, 11, 30, 9, 15)),
            "2026-11-30T22:00:00Z".parse::<DateTime<Utc>>().unwrap()
        );
        assert_eq!(
            disarm_at(ny(2026, 7, 15, 9, 15)),
            "2026-07-15T21:00:00Z".parse::<DateTime<Utc>>().unwrap()
        );
        // A minute before, at, and after 5:00 PM.
        assert_eq!(disarm_at(ny(2026, 11, 30, 16, 59)), ny(2026, 11, 30, 17, 0));
        assert_eq!(disarm_at(ny(2026, 11, 30, 17, 0)), ny(2026, 12, 1, 17, 0));
        assert_eq!(disarm_at(ny(2026, 11, 30, 17, 1)), ny(2026, 12, 1, 17, 0));
        // After midnight UTC but before midnight in New York: still that New York day's next 5:00 PM.
        assert_eq!(disarm_at(ny(2026, 11, 30, 20, 30)), ny(2026, 12, 1, 17, 0));
        // Across the clock changes: 8 Mar 2026 (spring forward) and 1 Nov 2026 (fall back).
        assert_eq!(disarm_at(ny(2026, 3, 7, 18, 0)), ny(2026, 3, 8, 17, 0));
        assert_eq!(
            disarm_at(ny(2026, 3, 7, 18, 0)),
            "2026-03-08T21:00:00Z".parse::<DateTime<Utc>>().unwrap()
        );
        assert_eq!(
            disarm_at(ny(2026, 10, 31, 18, 0)),
            "2026-11-01T22:00:00Z".parse::<DateTime<Utc>>().unwrap()
        );
        // A Friday evening lasts until Saturday's 5:00 PM: no order goes on a weekend anyway.
        assert_eq!(disarm_at(ny(2026, 12, 4, 18, 0)), ny(2026, 12, 5, 17, 0));
    }

    #[test]
    fn every_start_is_disarmed_and_arming_lasts_until_five_pm() {
        let a = Arming::default();
        assert_eq!(a, Arming::disarmed());
        let now = ny(2026, 11, 30, 9, 0);
        assert!(!a.is_armed(now));

        let mut a = Arming::default();
        let armed = a.arm("ravni", now).clone();
        assert_eq!(armed.until_utc, ny(2026, 11, 30, 17, 0));
        assert_eq!((armed.by.as_str(), armed.since_utc), ("ravni", now));
        assert!(a.is_armed(now));
        assert!(a.is_armed(ny(2026, 11, 30, 16, 59)));
        assert!(a.expired(ny(2026, 11, 30, 16, 59)).is_none());
        // At 5:00 PM it is no longer armed, before anything disarms it.
        assert!(!a.is_armed(ny(2026, 11, 30, 17, 0)));
        assert_eq!(a.expired(ny(2026, 11, 30, 17, 0)), Some(&armed));

        assert!(a.disarm());
        assert!(!a.disarm(), "disarming twice says it wasn't armed");
        assert!(!a.is_armed(now));
        assert!(a.expired(ny(2026, 11, 30, 18, 0)).is_none());
    }
}
