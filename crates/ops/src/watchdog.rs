//! A hung supervisor loop is invisible to Windows: the process still runs, so service recovery never fires.
//! The supervisor bumps a heartbeat every second; a plain OS thread (not a Tokio task, so a blocked runtime can't
//! stop it) checks that the heartbeat moves. After `limit` without a beat it calls `on_stall`, which in production
//! logs and calls `std::process::abort()`. The process then ends without reporting SERVICE_STOPPED, Windows service
//! recovery restarts it, and the startup sequence reconciles before anything trades again.

use crate::Millis;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

#[derive(Debug)]
pub struct Heartbeat {
    last: AtomicU64,
}

impl Heartbeat {
    pub fn new(now: Millis) -> Self {
        Self {
            last: AtomicU64::new(now),
        }
    }
    pub fn beat(&self, now: Millis) {
        self.last.fetch_max(now, Ordering::Release);
    }
    pub fn last(&self) -> Millis {
        self.last.load(Ordering::Acquire)
    }
}

/// How long the heartbeat has been silent, if that is longer than `limit_ms`.
pub fn stalled_for(last: Millis, now: Millis, limit_ms: u64) -> Option<u64> {
    let age = now.saturating_sub(last);
    (age > limit_ms).then_some(age)
}

/// Starts the watchdog thread. `stop` ends it cleanly at shutdown, so a normal stop never looks like a hang.
pub fn spawn<C, F>(
    beat: Arc<Heartbeat>,
    clock: C,
    limit: Duration,
    poll: Duration,
    stop: Arc<AtomicBool>,
    on_stall: F,
) -> JoinHandle<()>
where
    C: Fn() -> Millis + Send + 'static,
    F: FnOnce(u64) + Send + 'static,
{
    std::thread::Builder::new()
        .name("watchdog".into())
        .spawn(move || {
            let limit_ms = u64::try_from(limit.as_millis()).unwrap_or(u64::MAX);
            while !stop.load(Ordering::Relaxed) {
                // The clock first, then the beat: a loop that beats and then moves the clock on can't be caught
                // between the two and look silent for the whole step.
                let now = clock();
                if let Some(age) = stalled_for(beat.last(), now, limit_ms) {
                    on_stall(age);
                    return;
                }
                std::thread::sleep(poll);
            }
        })
        .expect("spawn the watchdog thread")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Instant;

    #[test]
    fn silence_up_to_the_limit_is_fine_and_one_ms_more_is_a_stall() {
        assert_eq!(stalled_for(1_000, 61_000, 60_000), None);
        assert_eq!(stalled_for(1_000, 61_001, 60_000), Some(60_001));
    }

    #[test]
    fn a_beat_never_moves_backwards() {
        let h = Heartbeat::new(5_000);
        h.beat(4_000);
        assert_eq!(h.last(), 5_000);
        h.beat(6_000);
        assert_eq!(h.last(), 6_000);
    }

    #[test]
    fn a_time_jump_backwards_is_not_a_stall() {
        assert_eq!(stalled_for(10_000, 9_000, 60_000), None);
    }

    fn clock_from(start: Instant) -> impl Fn() -> Millis + Send + 'static {
        move || start.elapsed().as_millis() as u64
    }

    #[test]
    fn a_real_thread_reports_a_loop_that_stops_beating() {
        let start = Instant::now();
        let beat = Arc::new(Heartbeat::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let h = spawn(
            beat.clone(),
            clock_from(start),
            Duration::from_millis(300),
            Duration::from_millis(20),
            stop,
            move |age| {
                tx.send(age).unwrap();
            },
        );
        // Beat for 500 ms, then go silent.
        while start.elapsed() < Duration::from_millis(500) {
            beat.beat(start.elapsed().as_millis() as u64);
            std::thread::sleep(Duration::from_millis(10));
        }
        let silent_from = start.elapsed();
        let age = rx
            .recv_timeout(Duration::from_secs(3))
            .expect("the watchdog must fire");
        let fired_after = start.elapsed() - silent_from;
        assert!(age > 300, "age {age}");
        assert!(
            fired_after < Duration::from_millis(1_000),
            "fired after {fired_after:?}"
        );
        h.join().unwrap();
    }

    #[test]
    fn a_real_thread_stays_quiet_while_the_loop_beats_and_stops_cleanly() {
        let start = Instant::now();
        let beat = Arc::new(Heartbeat::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel::<u64>();
        let h = spawn(
            beat.clone(),
            clock_from(start),
            Duration::from_millis(300),
            Duration::from_millis(20),
            stop.clone(),
            move |age| {
                tx.send(age).unwrap();
            },
        );
        while start.elapsed() < Duration::from_millis(1_200) {
            beat.beat(start.elapsed().as_millis() as u64);
            std::thread::sleep(Duration::from_millis(50));
        }
        stop.store(true, Ordering::Relaxed);
        h.join().unwrap();
        assert!(rx.try_recv().is_err(), "no stall while beating");
    }
}
