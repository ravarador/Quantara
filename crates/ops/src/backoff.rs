//! Reconnect delays for the Gateway, the database and Telegram: exponential with full jitter, between `min_ms` and
//! `cap_ms`. The attempt count resets only after a connection has stayed up for `stable_ms`, so a link that drops
//! every few seconds keeps backing off instead of hammering the other side.

use crate::Millis;

#[derive(Clone, Debug)]
pub struct Backoff {
    base_ms: u64,
    cap_ms: u64,
    min_ms: u64,
    stable_ms: u64,
    attempt: u32,
    connected_at: Option<Millis>,
}

impl Backoff {
    /// The Gateway uses `Backoff::new(1_000, 30_000, 250, 60_000)`.
    pub fn new(base_ms: u64, cap_ms: u64, min_ms: u64, stable_ms: u64) -> Self {
        assert!(min_ms <= cap_ms && base_ms > 0, "min must not exceed cap");
        Self {
            base_ms,
            cap_ms,
            min_ms,
            stable_ms,
            attempt: 0,
            connected_at: None,
        }
    }

    /// The upper bound for the next delay: base times 2 to the attempt, capped.
    pub fn ceiling_ms(&self) -> u64 {
        let factor = 1u64.checked_shl(self.attempt).unwrap_or(u64::MAX);
        self.base_ms.saturating_mul(factor).min(self.cap_ms)
    }

    /// The next delay. `uniform(n)` must return a value in `0..=n`.
    pub fn next_delay(&mut self, uniform: &mut impl FnMut(u64) -> u64) -> u64 {
        let ceiling = self.ceiling_ms();
        self.attempt = self.attempt.saturating_add(1);
        uniform(ceiling)
            .min(ceiling)
            .clamp(self.min_ms, self.cap_ms)
    }

    pub fn connected(&mut self, now: Millis) {
        self.connected_at = Some(now);
    }

    pub fn disconnected(&mut self, now: Millis) {
        if let Some(t) = self.connected_at.take()
            && now.saturating_sub(t) >= self.stable_ms
        {
            self.attempt = 0;
        }
    }

    pub fn attempt(&self) -> u32 {
        self.attempt
    }
}

/// SplitMix64, so the jitter needs no extra crate. Seed it from the clock in production and with a constant in tests.
#[derive(Clone, Debug)]
pub struct Jitter(u64);

impl Jitter {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    /// A value in `0..=n`.
    pub fn uniform(&mut self, n: u64) -> u64 {
        if n == u64::MAX {
            self.next_u64()
        } else {
            self.next_u64() % (n + 1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ceilings_double_up_to_the_cap() {
        let mut b = Backoff::new(1_000, 30_000, 250, 60_000);
        let mut top = |n: u64| n; // always the ceiling
        let got: Vec<u64> = (0..7).map(|_| b.next_delay(&mut top)).collect();
        assert_eq!(
            got,
            vec![1_000, 2_000, 4_000, 8_000, 16_000, 30_000, 30_000]
        );
    }

    #[test]
    fn the_floor_applies_when_the_jitter_draws_zero() {
        let mut b = Backoff::new(1_000, 30_000, 250, 60_000);
        assert_eq!(b.next_delay(&mut |_| 0), 250);
    }

    #[test]
    fn a_short_connection_keeps_backing_off_and_a_stable_one_resets() {
        let mut b = Backoff::new(1_000, 30_000, 250, 60_000);
        let mut top = |n: u64| n;
        for _ in 0..4 {
            b.next_delay(&mut top);
        }
        b.connected(0);
        b.disconnected(5_000); // dropped after 5 s
        assert_eq!(b.next_delay(&mut top), 16_000);
        b.connected(100_000);
        b.disconnected(160_000); // stayed up 60 s
        assert_eq!(b.next_delay(&mut top), 1_000);
    }

    #[test]
    fn thousands_of_attempts_never_overflow() {
        let mut b = Backoff::new(1_000, 30_000, 250, 60_000);
        let mut j = Jitter::new(7);
        for _ in 0..10_000 {
            let d = b.next_delay(&mut |n| j.uniform(n));
            assert!((250..=30_000).contains(&d));
        }
        assert_eq!(b.ceiling_ms(), 30_000);
    }
}
