//! Sessions, the sign-in limit and the request rate limit (Doc 4, 4.2 and 4.8; Doc 10, 10.2). All in memory: a
//! restart ends every session, and you sign in again. Times come from Tokio's clock, so tests can move it on.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::Instant;

/// The session cookie (Doc 4, 4.2).
pub const COOKIE: &str = "tsid";
/// A session ends 12 hours after sign-in (SEC-1)...
pub const SESSION_MAX: Duration = Duration::from_secs(12 * 3600);
/// ...or after 2 hours without a request.
pub const SESSION_IDLE: Duration = Duration::from_secs(2 * 3600);

/// Sign-ins allowed in a minute before they are slowed (Doc 4, 4.8).
pub const SIGN_INS_PER_WINDOW: usize = 5;
pub const SIGN_IN_WINDOW: Duration = Duration::from_secs(60);
/// The first wait once sign-ins are slowed; each further slow-down doubles it, up to [`SIGN_IN_MAX_WAIT`].
pub const SIGN_IN_FIRST_WAIT: Duration = Duration::from_secs(60);
pub const SIGN_IN_MAX_WAIT: Duration = Duration::from_secs(30 * 60);

/// Five wrong PINs lock PIN actions for 15 minutes (Doc 4, 4.3).
pub const PIN_LOCK_AFTER: i32 = 5;
pub const PIN_LOCK_MINUTES: i32 = 15;

/// Everything else: 20 requests a second, with bursts of 50 (Doc 4, 4.8).
pub const REQUESTS_PER_SECOND: u64 = 20;
pub const REQUEST_BURST: u64 = 50;

struct Session {
    username: String,
    started: Instant,
    seen: Instant,
}

/// The signed-in sessions, by cookie value. [`Sessions::changes`] ticks whenever sessions end, so an open WebSocket
/// can check that its own is still there.
pub struct Sessions {
    all: Mutex<HashMap<String, Session>>,
    ended: watch::Sender<u64>,
}

impl Default for Sessions {
    fn default() -> Self {
        Sessions {
            all: Mutex::new(HashMap::new()),
            ended: watch::channel(0).0,
        }
    }
}

/// 244 random bits from two version 4 UUIDs, as hex (Doc 4, 4.2).
fn new_session_id() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

fn live(s: &Session, now: Instant) -> bool {
    now.duration_since(s.started) < SESSION_MAX && now.duration_since(s.seen) < SESSION_IDLE
}

impl Sessions {
    /// A new session for `username`; returns its cookie value. Ended sessions are cleared out on the way.
    pub fn create(&self, username: &str) -> String {
        let now = Instant::now();
        let id = new_session_id();
        let mut all = self.all.lock().unwrap();
        all.retain(|_, s| live(s, now));
        all.insert(
            id.clone(),
            Session {
                username: username.into(),
                started: now,
                seen: now,
            },
        );
        id
    }

    /// The username for a live session, counting this request as activity. An expired session is ended here.
    pub fn touch(&self, id: &str) -> Option<String> {
        self.lookup(id, true)
    }

    /// The same without counting as activity: a WebSocket's own pings don't keep a session alive.
    pub fn peek(&self, id: &str) -> Option<String> {
        self.lookup(id, false)
    }

    fn lookup(&self, id: &str, activity: bool) -> Option<String> {
        let now = Instant::now();
        let mut all = self.all.lock().unwrap();
        match all.get_mut(id) {
            Some(s) if live(s, now) => {
                if activity {
                    s.seen = now;
                }
                Some(s.username.clone())
            }
            Some(_) => {
                all.remove(id);
                drop(all);
                self.ended.send_modify(|n| *n += 1);
                None
            }
            None => None,
        }
    }

    pub fn end(&self, id: &str) {
        let removed = self.all.lock().unwrap().remove(id).is_some();
        if removed {
            self.ended.send_modify(|n| *n += 1);
        }
    }

    /// Ends every session but `keep`, as after a password change.
    pub fn end_others(&self, keep: &str) {
        self.all.lock().unwrap().retain(|id, _| id == keep);
        self.ended.send_modify(|n| *n += 1);
    }

    /// Ends every session, as after `tradingctl user reset` (Doc 10, 10.2).
    pub fn end_all(&self) {
        self.all.lock().unwrap().clear();
        self.ended.send_modify(|n| *n += 1);
    }

    pub fn count(&self) -> usize {
        let now = Instant::now();
        self.all
            .lock()
            .unwrap()
            .values()
            .filter(|s| live(s, now))
            .count()
    }

    pub fn changes(&self) -> watch::Receiver<u64> {
        self.ended.subscribe()
    }
}

/// Wrong sign-ins: 5 in a minute, then a wait that doubles with each further slow-down, up to 30 minutes. A right
/// password clears it. A slowed sign-in is refused before the password is even checked.
#[derive(Default)]
pub struct SignInLimit {
    recent: VecDeque<Instant>,
    slowdowns: u32,
    blocked_until: Option<Instant>,
}

impl SignInLimit {
    /// `Err(wait)` while sign-ins are slowed.
    pub fn check(&self, now: Instant) -> Result<(), Duration> {
        match self.blocked_until {
            Some(t) if t > now => Err(t - now),
            _ => Ok(()),
        }
    }

    /// Counts a wrong sign-in. True when it starts a slow-down, which is a security event (Doc 10, 10.2).
    pub fn failed(&mut self, now: Instant) -> bool {
        while self
            .recent
            .front()
            .is_some_and(|t| now.duration_since(*t) >= SIGN_IN_WINDOW)
        {
            self.recent.pop_front();
        }
        self.recent.push_back(now);
        if self.recent.len() < SIGN_INS_PER_WINDOW {
            return false;
        }
        let wait = SIGN_IN_FIRST_WAIT
            .saturating_mul(2u32.saturating_pow(self.slowdowns))
            .min(SIGN_IN_MAX_WAIT);
        self.slowdowns = self.slowdowns.saturating_add(1);
        self.blocked_until = Some(now + wait);
        self.recent.clear();
        true
    }

    pub fn succeeded(&mut self) {
        *self = SignInLimit::default();
    }
}

/// A token bucket in thousandths of a request.
pub struct RateLimit {
    state: Mutex<(u64, Instant)>,
}

impl Default for RateLimit {
    fn default() -> Self {
        RateLimit {
            state: Mutex::new((REQUEST_BURST * 1000, Instant::now())),
        }
    }
}

impl RateLimit {
    /// True when the request may go ahead.
    pub fn allow(&self) -> bool {
        let now = Instant::now();
        let mut s = self.state.lock().unwrap();
        let elapsed_ms = u64::try_from(now.duration_since(s.1).as_millis()).unwrap_or(u64::MAX);
        let refill = elapsed_ms.saturating_mul(REQUESTS_PER_SECOND);
        s.0 = s.0.saturating_add(refill).min(REQUEST_BURST * 1000);
        s.1 = now;
        if s.0 >= 1000 {
            s.0 -= 1000;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_session_ends_after_12_hours_however_busy() {
        let s = Sessions::default();
        let id = s.create("ravni");
        for _ in 0..11 {
            tokio::time::advance(Duration::from_secs(3600)).await;
            assert_eq!(s.touch(&id).as_deref(), Some("ravni"));
        }
        tokio::time::advance(Duration::from_secs(3599)).await;
        assert!(s.touch(&id).is_some(), "11:59:59 after sign-in");
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(s.touch(&id).is_none(), "12 hours after sign-in");
        assert_eq!(s.count(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_session_ends_after_2_idle_hours_and_peeking_isnt_activity() {
        let s = Sessions::default();
        let id = s.create("ravni");
        tokio::time::advance(Duration::from_secs(7199)).await;
        assert!(s.peek(&id).is_some());
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(s.peek(&id).is_none(), "the peek didn't keep it alive");
        let id = s.create("ravni");
        tokio::time::advance(Duration::from_secs(7199)).await;
        assert!(s.touch(&id).is_some());
        tokio::time::advance(Duration::from_secs(7199)).await;
        assert!(s.touch(&id).is_some(), "a request is activity");
    }

    #[tokio::test]
    async fn ending_sessions_ticks_the_watch() {
        let s = Sessions::default();
        let mut w = s.changes();
        let (a, b) = (s.create("ravni"), s.create("ravni"));
        assert_ne!(a, b);
        assert_eq!(a.len(), 64);
        s.end_others(&a);
        assert!(w.has_changed().unwrap());
        w.mark_unchanged();
        assert!(s.touch(&a).is_some() && s.touch(&b).is_none());
        s.end_all();
        assert!(w.has_changed().unwrap() && s.touch(&a).is_none());
    }

    #[test]
    fn five_wrong_sign_ins_in_a_minute_slow_down_and_each_slow_down_doubles() {
        let t0 = Instant::now();
        let mut l = SignInLimit::default();
        for i in 0..4 {
            assert!(!l.failed(t0 + Duration::from_secs(i * 10)));
        }
        assert!(l.check(t0 + Duration::from_secs(40)).is_ok());
        // Four wrong ones spread over more than a minute never slow down.
        assert!(!l.failed(t0 + Duration::from_secs(61)));
        assert!(
            l.failed(t0 + Duration::from_secs(62)),
            "the fifth inside a minute"
        );
        let at = t0 + Duration::from_secs(62);
        assert_eq!(l.check(at), Err(Duration::from_secs(60)));
        assert!(l.check(at + Duration::from_secs(60)).is_ok());
        let at = at + Duration::from_secs(60);
        for i in 0..4 {
            assert!(!l.failed(at + Duration::from_secs(i)));
        }
        assert!(l.failed(at + Duration::from_secs(4)));
        assert_eq!(
            l.check(at + Duration::from_secs(4)),
            Err(Duration::from_secs(120))
        );
        l.succeeded();
        assert!(l.check(at + Duration::from_secs(5)).is_ok());
    }

    #[test]
    fn the_wait_stops_growing_at_30_minutes() {
        let mut t = Instant::now();
        let mut l = SignInLimit::default();
        let mut waits = Vec::new();
        for _ in 0..8 {
            for _ in 0..5 {
                l.failed(t);
            }
            let w = l.check(t).unwrap_err();
            waits.push(w.as_secs() / 60);
            t += w;
        }
        assert_eq!(waits, [1, 2, 4, 8, 16, 30, 30, 30]);
    }

    #[tokio::test(start_paused = true)]
    async fn requests_are_limited_to_20_a_second_with_bursts_of_50() {
        let r = RateLimit::default();
        assert_eq!((0..60).filter(|_| r.allow()).count(), 50);
        tokio::time::advance(Duration::from_millis(500)).await;
        assert_eq!((0..60).filter(|_| r.allow()).count(), 10);
        tokio::time::advance(Duration::from_secs(10)).await;
        assert_eq!(
            (0..60).filter(|_| r.allow()).count(),
            50,
            "the burst refills, no further"
        );
    }
}
