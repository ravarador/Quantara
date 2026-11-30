//! Keeps historical-data requests, real-time bar subscriptions included, inside IBKR's pacing.
//!
//! IBKR's rules for bars of 30 seconds or less (TWS API, "Historical Data Limitations", read
//! 26 Nov 2026), which IBKR says apply to all clients and cannot be changed:
//! - no identical request within 15 seconds;
//! - no six or more requests for the same contract, exchange and tick type within 2 seconds;
//! - no more than 60 requests within any ten-minute period;
//! - a BID_ASK request counts twice.
//!
//! IBKR's 5-second bars page says real-time bars are "subject to the same pacing as any
//! historical data request", so they count as small-bar requests here. Every limit has a
//! one-second safety margin.
//!
//! For bars of 1 minute or more IBKR has lifted these limits but still slows clients that send
//! too much, without saying how much, and allows at most 50 historical requests open at once.
//! The budget spaces those requests [`LARGE_SPACING_MS`] apart; the caller keeps at most
//! [`MAX_OPEN_LARGE`] open with a semaphore.

use std::collections::VecDeque;

pub const MARGIN_MS: i64 = 1_000;
pub const WINDOW_MS: i64 = 600_000 + MARGIN_MS;
pub const IDENTICAL_MS: i64 = 15_000 + MARGIN_MS;
pub const BURST_MS: i64 = 2_000 + MARGIN_MS;
pub const MAX_WEIGHT_IN_WINDOW: u32 = 60;
/// Five are allowed; the sixth within the burst period is the violation.
pub const MAX_IN_BURST: usize = 5;
/// Two requests a second for bars of 1 minute or more. IBKR gives no number; this is ours.
pub const LARGE_SPACING_MS: i64 = 500;
/// IBKR allows 50 open historical requests; the adapter keeps at most 10.
pub const MAX_OPEN_LARGE: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum What {
    Trades,
    Midpoint,
    Bid,
    Ask,
    BidAsk,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Size {
    /// A real-time bar subscription, or historical bars of 30 seconds or less: hard limits.
    Small,
    /// Historical bars of 1 minute or more: spaced only.
    Large,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Request {
    pub contract_id: i32,
    pub exchange: String,
    pub what: What,
    /// Everything else that makes two requests identical: end time, duration, bar size and
    /// RTH flag, or "realtime" for a real-time bar subscription.
    pub params: String,
    pub size: Size,
}

impl Request {
    pub fn weight(&self) -> u32 {
        if self.what == What::BidAsk { 2 } else { 1 }
    }

    fn same_series(&self, o: &Request) -> bool {
        self.contract_id == o.contract_id && self.exchange == o.exchange && self.what == o.what
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rule {
    Identical,
    Burst,
    Window,
    Spacing,
}

/// The earliest time a request may go, and the rule that holds it back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wait {
    pub until_ms: i64,
    pub rule: Rule,
}

/// One budget per IB Gateway login: IBKR applies these limits to all its clients together.
#[derive(Debug, Default)]
pub struct HistoryBudget {
    /// Small-bar requests still inside the ten-minute window.
    sent: VecDeque<(i64, Request)>,
    last_large: Option<i64>,
}

impl HistoryBudget {
    pub fn new() -> Self {
        Self::default()
    }

    /// `Ok` if `r` may be sent at `now_ms`, otherwise the latest of the waits that apply.
    /// After waiting, check again: a wait computed now can be lengthened by requests sent meanwhile.
    pub fn check(&self, now_ms: i64, r: &Request) -> Result<(), Wait> {
        if r.size == Size::Large {
            return match self.last_large {
                Some(t) if now_ms - t < LARGE_SPACING_MS => Err(Wait {
                    until_ms: t + LARGE_SPACING_MS,
                    rule: Rule::Spacing,
                }),
                _ => Ok(()),
            };
        }

        let mut wait: Option<Wait> = None;
        let mut hold = |w: Wait| {
            if wait.is_none_or(|x| w.until_ms > x.until_ms) {
                wait = Some(w);
            }
        };

        if let Some(t) = self
            .sent
            .iter()
            .filter(|(t, q)| q == r && now_ms - t < IDENTICAL_MS)
            .map(|(t, _)| *t)
            .max()
        {
            hold(Wait {
                until_ms: t + IDENTICAL_MS,
                rule: Rule::Identical,
            });
        }

        let burst: Vec<i64> = self
            .sent
            .iter()
            .filter(|(t, q)| q.same_series(r) && now_ms - t < BURST_MS)
            .map(|(t, _)| *t)
            .collect();
        if burst.len() >= MAX_IN_BURST {
            // Wait until only four remain in the burst period.
            hold(Wait {
                until_ms: burst[burst.len() - MAX_IN_BURST] + BURST_MS,
                rule: Rule::Burst,
            });
        }

        let window: Vec<(i64, u32)> = self
            .sent
            .iter()
            .filter(|(t, _)| now_ms - t < WINDOW_MS)
            .map(|(t, q)| (*t, q.weight()))
            .collect();
        let used: u32 = window.iter().map(|(_, w)| w).sum();
        if used + r.weight() > MAX_WEIGHT_IN_WINDOW {
            let mut excess = used + r.weight() - MAX_WEIGHT_IN_WINDOW;
            for (t, w) in &window {
                if *w >= excess {
                    hold(Wait {
                        until_ms: t + WINDOW_MS,
                        rule: Rule::Window,
                    });
                    break;
                }
                excess -= w;
            }
        }

        match wait {
            Some(w) => Err(w),
            None => Ok(()),
        }
    }

    /// Records a request that was sent at `now_ms`. Times must not go backwards.
    pub fn record(&mut self, now_ms: i64, r: Request) {
        if r.size == Size::Large {
            self.last_large = Some(now_ms);
            return;
        }
        while self
            .sent
            .front()
            .is_some_and(|(t, _)| now_ms - t >= WINDOW_MS)
        {
            self.sent.pop_front();
        }
        self.sent.push_back((now_ms, r));
    }

    /// Checks and, if allowed, records.
    pub fn try_send(&mut self, now_ms: i64, r: Request) -> Result<(), Wait> {
        self.check(now_ms, &r)?;
        self.record(now_ms, r);
        Ok(())
    }

    /// Small-bar requests still counted in the ten-minute window at `now_ms`, by weight.
    pub fn used(&self, now_ms: i64) -> u32 {
        self.sent
            .iter()
            .filter(|(t, _)| now_ms - t < WINDOW_MS)
            .map(|(_, q)| q.weight())
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(contract_id: i32, what: What, params: &str) -> Request {
        Request {
            contract_id,
            exchange: "SMART".into(),
            what,
            params: params.into(),
            size: Size::Small,
        }
    }

    fn large(contract_id: i32, params: &str) -> Request {
        Request {
            size: Size::Large,
            ..req(contract_id, What::Trades, params)
        }
    }

    #[test]
    fn sixty_fit_and_the_sixty_first_waits_for_the_first_to_leave() {
        let mut b = HistoryBudget::new();
        for i in 0..60 {
            b.try_send(i * 1_000, req(i as i32, What::Trades, "1800 S, 5 secs"))
                .unwrap();
        }
        let r = req(99, What::Trades, "1800 S, 5 secs");
        let w = b.check(60_000, &r).unwrap_err();
        assert_eq!(
            w,
            Wait {
                until_ms: WINDOW_MS,
                rule: Rule::Window
            }
        );
        assert!(b.check(WINDOW_MS - 1, &r).is_err());
        assert!(b.check(WINDOW_MS, &r).is_ok());
    }

    #[test]
    fn bid_ask_counts_twice() {
        let mut b = HistoryBudget::new();
        for i in 0..30 {
            b.try_send(i * 1_000, req(i as i32, What::BidAsk, "1800 S, 5 secs"))
                .unwrap();
        }
        assert_eq!(b.used(30_000), 60);
        let w = b.check(30_000, &req(77, What::Trades, "x")).unwrap_err();
        assert_eq!(w.rule, Rule::Window);
        assert_eq!(w.until_ms, WINDOW_MS);
    }

    #[test]
    fn an_identical_request_waits_fifteen_seconds_plus_the_margin() {
        let mut b = HistoryBudget::new();
        let r = req(1, What::Trades, "20261201 16:00:00 UTC, 1800 S, 5 secs");
        b.try_send(0, r.clone()).unwrap();
        assert_eq!(
            b.check(IDENTICAL_MS - 1, &r),
            Err(Wait {
                until_ms: IDENTICAL_MS,
                rule: Rule::Identical
            })
        );
        assert!(b.check(IDENTICAL_MS, &r).is_ok());
        assert!(
            b.check(1, &req(1, What::Trades, "another end time"))
                .is_ok()
        );
    }

    #[test]
    fn the_limits_are_ibkrs_plus_one_second() {
        assert_eq!(
            (IDENTICAL_MS, BURST_MS, WINDOW_MS),
            (16_000, 3_000, 601_000)
        );
        assert_eq!((MAX_IN_BURST, MAX_WEIGHT_IN_WINDOW), (5, 60));
    }

    #[test]
    fn the_sixth_request_for_one_series_waits() {
        let mut b = HistoryBudget::new();
        for i in 0..5 {
            b.try_send(i, req(1, What::Trades, &format!("end {i}")))
                .unwrap();
        }
        let sixth = req(1, What::Trades, "end 5");
        assert_eq!(
            b.check(5, &sixth),
            Err(Wait {
                until_ms: BURST_MS,
                rule: Rule::Burst
            })
        );
        assert!(b.check(BURST_MS, &sixth).is_ok());
        assert!(
            b.check(5, &req(1, What::Midpoint, "end 5")).is_ok(),
            "another tick type is another series"
        );
        assert!(b.check(5, &req(2, What::Trades, "end 5")).is_ok());
    }

    #[test]
    fn real_time_bars_for_the_universe_leave_little_room_for_a_resubscribe() {
        // 45 stocks plus SPY and QQQ on IBKR's 5-second bars.
        let mut b = HistoryBudget::new();
        for i in 0..47 {
            b.try_send(i * 100, req(i as i32, What::Trades, "realtime"))
                .unwrap();
        }
        // A reconnect two minutes later must resubscribe all 47: only 13 fit.
        let mut again = 0;
        for i in 0..47 {
            if b.try_send(120_000 + i * 100, req(i as i32, What::Trades, "realtime"))
                .is_ok()
            {
                again += 1;
            }
        }
        assert_eq!(again, 13);
        let w = b
            .check(130_000, &req(46, What::Trades, "realtime"))
            .unwrap_err();
        assert_eq!((w.rule, w.until_ms), (Rule::Window, WINDOW_MS));
        // One-minute backfills are not held by that window, only spaced.
        assert!(b.try_send(130_000, large(1, "1 min backfill")).is_ok());
        assert_eq!(
            b.check(130_100, &large(2, "1 min backfill")),
            Err(Wait {
                until_ms: 130_000 + LARGE_SPACING_MS,
                rule: Rule::Spacing
            })
        );
        assert!(b.check(130_000 + LARGE_SPACING_MS, &large(2, "x")).is_ok());
        assert_eq!(b.used(130_000), 60);
    }
}
