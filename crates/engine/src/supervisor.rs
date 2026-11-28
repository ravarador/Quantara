//! The supervisor's heartbeat and its watchdog (Doc 10, 10.6): the loop that drives the engine beats every time
//! round, and a plain thread aborts the process after 60 seconds without a beat, so a hung loop becomes a restart
//! that reconciles before anything trades. A normal shutdown stops the watchdog first, so the time a shutdown
//! takes is never mistaken for a hang.

use ops::Millis;
use ops::watchdog::{self, Heartbeat};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

/// Silence longer than this is a hang.
pub const WATCHDOG_LIMIT: Duration = Duration::from_secs(60);
/// How often the watchdog looks.
pub const WATCHDOG_POLL: Duration = Duration::from_secs(1);

pub struct Supervisor {
    beat: Arc<Heartbeat>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Supervisor {
    /// Starts the watchdog on `clock`, a monotonic clock in milliseconds. `on_stall` gets the silence in
    /// milliseconds; in the service it logs and aborts.
    pub fn start<C, F>(clock: C, limit: Duration, poll: Duration, on_stall: F) -> Supervisor
    where
        C: Fn() -> Millis + Send + 'static,
        F: FnOnce(u64) + Send + 'static,
    {
        let beat = Arc::new(Heartbeat::new(clock()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = watchdog::spawn(beat.clone(), clock, limit, poll, stop.clone(), on_stall);
        Supervisor {
            beat,
            stop,
            thread: Some(thread),
        }
    }

    /// The loop went round.
    pub fn beat(&self, now: Millis) {
        self.beat.beat(now);
    }

    fn stop_watchdog(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            t.join().ok();
        }
    }

    /// A normal shutdown: the watchdog stops first, then `finish` runs, however long it takes.
    pub fn shutdown<R>(mut self, finish: impl FnOnce() -> R) -> R {
        self.stop_watchdog();
        finish()
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        self.stop_watchdog();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;
    use std::sync::mpsc;

    /// A clock the test moves by hand.
    fn fake() -> (Arc<AtomicU64>, impl Fn() -> Millis + Send + 'static) {
        let t = Arc::new(AtomicU64::new(1_000));
        let c = t.clone();
        (t, move || c.load(Ordering::SeqCst))
    }

    /// Long enough for a watchdog polling every millisecond to have looked many times.
    fn settle() {
        std::thread::sleep(Duration::from_millis(50));
    }

    #[test]
    fn sixty_seconds_of_silence_is_fine_and_one_more_millisecond_is_a_hang() {
        let (t, clock) = fake();
        let (tx, rx) = mpsc::channel();
        let s = Supervisor::start(
            clock,
            WATCHDOG_LIMIT,
            Duration::from_millis(1),
            move |age| {
                tx.send(age).unwrap();
            },
        );
        // Beats keep it quiet, however much time passes.
        for i in 1..=10 {
            t.store(1_000 + i * 59_000, Ordering::SeqCst);
            s.beat(1_000 + i * 59_000);
            settle();
        }
        assert!(rx.try_recv().is_err());
        let last = 1_000 + 10 * 59_000;
        t.store(last + 60_000, Ordering::SeqCst);
        settle();
        assert!(
            rx.try_recv().is_err(),
            "exactly 60 s of silence is not a hang"
        );
        t.store(last + 60_001, Ordering::SeqCst);
        let age = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the watchdog fires");
        assert_eq!(age, 60_001);
        drop(s);
    }

    #[test]
    fn a_normal_shutdown_stops_the_watchdog_before_it_can_fire() {
        let (t, clock) = fake();
        let (tx, rx) = mpsc::channel();
        let s = Supervisor::start(
            clock,
            WATCHDOG_LIMIT,
            Duration::from_millis(1),
            move |age| {
                tx.send(age).unwrap();
            },
        );
        s.beat(1_000);
        let done = s.shutdown(|| {
            // The shutdown takes two minutes of silence: closing files, a last reconciliation.
            t.store(1_000 + 120_000, Ordering::SeqCst);
            settle();
            "done"
        });
        assert_eq!(done, "done");
        assert!(rx.try_recv().is_err(), "a shutdown is not a hang");
    }
}
