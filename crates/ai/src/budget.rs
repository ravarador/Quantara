//! The monthly spend cap (AI-6; Doc 6, 6.8). One cap for all environments: USD 30 a month by default, with alerts
//! at 50% and 80%. The month is the calendar month in New York time.
//!
//! Before each call the service asks for a [`Permit`] with the call's worst case (every input token at the
//! cache-write price and the whole `max_tokens` at the output price, from [`crate::cost::worst_case`]). It is
//! refused when this month's spend, plus the worst cases of the calls still running, plus this one, would pass the
//! cap: the call is SKIPPED_BUDGET. When the call ends, the permit is booked at the call's cost, or at its worst case
//! after a timeout, because it may still be billed. A permit that is never booked keeps its worst case for the
//! rest of the month, so the counter errs high.
//!
//! Above the second alert, when more than one environment runs, only the one with the most at stake (Live, else
//! Paper) keeps its hourly, event and review calls; the others keep the picks, morning and hold-or-exit calls, so testing
//! in Virtual can't use up the money for Live's 3:30 PM decision.
//!
//! Pure: the time is passed in.

use crate::Purpose;
use chrono::{DateTime, Datelike, TimeZone, Utc};
use chrono_tz::America::New_York;
use domain::Env;
use rust_decimal::Decimal;
use std::collections::BTreeMap;
use std::fmt;

/// `ai.BudgetPolicy`: the cap and its two alerts, in percent of the cap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BudgetPolicy {
    cap_usd: Decimal,
    alerts: [u32; 2],
}

impl Default for BudgetPolicy {
    /// USD 30 a month, alerts at 50% and 80%.
    fn default() -> Self {
        BudgetPolicy {
            cap_usd: Decimal::from(30),
            alerts: [50, 80],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyError(pub String);

impl fmt::Display for PolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PolicyError {}

impl BudgetPolicy {
    /// Refuses what the database refuses: a cap above 0 and at most USD 1,000, to the cent (`CK_Budget_Cap`), and
    /// alerts with 0 < first < second < 100 (`CK_Budget_Alerts`).
    pub fn new(cap_usd: Decimal, first_alert: u32, second_alert: u32) -> Result<Self, PolicyError> {
        if cap_usd <= Decimal::ZERO
            || cap_usd > Decimal::from(1000)
            || cap_usd.round_dp(2) != cap_usd
        {
            return Err(PolicyError(format!(
                "the cap is above USD 0 and at most USD 1,000, to the cent, not {cap_usd}"
            )));
        }
        if !(first_alert > 0 && first_alert < second_alert && second_alert < 100) {
            return Err(PolicyError(format!(
                "alerts at {first_alert}% and {second_alert}%: the first above 0, the second above the first and below 100"
            )));
        }
        Ok(BudgetPolicy {
            cap_usd,
            alerts: [first_alert, second_alert],
        })
    }

    pub fn cap_usd(&self) -> Decimal {
        self.cap_usd
    }

    pub fn alerts(&self) -> [u32; 2] {
        self.alerts
    }

    fn at_pct(&self, pct: u32) -> Decimal {
        self.cap_usd * Decimal::from(pct) / Decimal::ONE_HUNDRED
    }
}

/// The budget month a moment falls in: the calendar month in New York.
pub fn budget_month(at: DateTime<Utc>) -> (i32, u32) {
    let et = at.with_timezone(&New_York);
    (et.year(), et.month())
}

/// The budget month `at` falls in, as the UTC times it starts and ends: from midnight on the 1st in New York to
/// midnight on the next 1st, for summing `ai.[Call].CostUsd` by `StartedUtc`.
pub fn month_bounds(at: DateTime<Utc>) -> (DateTime<Utc>, DateTime<Utc>) {
    let (y, m) = budget_month(at);
    let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
    let midnight = |y: i32, m: u32| {
        New_York
            .with_ymd_and_hms(y, m, 1, 0, 0, 0)
            .earliest()
            .expect("midnight on the 1st exists in New York")
            .with_timezone(&Utc)
    };
    (midnight(y, m), midnight(ny, nm))
}

/// Live has the most at stake, then Paper, then Virtual.
fn stake(env: Env) -> u8 {
    match env {
        Env::Live => 2,
        Env::Paper => 1,
        Env::Virtual => 0,
    }
}

/// A call about to be made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallRequest {
    pub env: Env,
    pub purpose: Purpose,
    /// From [`crate::cost::worst_case`].
    pub worst_usd: Decimal,
}

/// Why a call is skipped. Both are `ai.[Call].Outcome` SKIPPED_BUDGET.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Skip {
    /// This month's spend and the calls still running, plus this call's worst case, would pass the cap. `first` is
    /// true for the first such skip of the month, which alerts you.
    Cap {
        committed_usd: Decimal,
        worst_usd: Decimal,
        cap_usd: Decimal,
        first: bool,
    },
    /// Past the second alert, `keeps` is the environment that keeps its hourly, event and review calls.
    Priority { env: Env, keeps: Env },
}

impl Skip {
    pub fn outcome(&self) -> &'static str {
        "SKIPPED_BUDGET"
    }
}

/// Leave to make one call. Booked once, by value; one never booked keeps its worst case for the month.
#[must_use = "book the permit when the call ends, or its worst case stays counted"]
#[derive(Debug, PartialEq, Eq)]
pub struct Permit {
    id: u64,
    month: (i32, u32),
    worst_usd: Decimal,
}

impl Permit {
    pub fn worst_usd(&self) -> Decimal {
        self.worst_usd
    }
}

/// Raised once a month each.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BudgetAlert {
    /// This month's spend reached `pct`% of the cap.
    Crossed {
        pct: u32,
        spent_usd: Decimal,
        cap_usd: Decimal,
    },
}

/// This month's AI spend against the cap.
#[derive(Debug, Clone)]
pub struct SpendCounter {
    policy: BudgetPolicy,
    month: (i32, u32),
    spent: Decimal,
    /// Worst cases of the permits not yet booked, with the month each was given in.
    in_flight: BTreeMap<u64, ((i32, u32), Decimal)>,
    next_id: u64,
    /// How many of the two alerts have been raised this month.
    alerted: usize,
    cap_alerted: bool,
}

impl SpendCounter {
    /// The counter at `now`, with what this month's calls have already cost (the sum of `ai.[Call].CostUsd`). Alerts
    /// already passed aren't raised again.
    pub fn new(policy: BudgetPolicy, now: DateTime<Utc>, spent_this_month: Decimal) -> Self {
        let mut c = SpendCounter {
            policy,
            month: budget_month(now),
            spent: spent_this_month.max(Decimal::ZERO),
            in_flight: BTreeMap::new(),
            next_id: 0,
            alerted: 0,
            cap_alerted: false,
        };
        c.alerted = c.passed();
        c
    }

    pub fn policy(&self) -> BudgetPolicy {
        self.policy
    }

    /// A new policy, raised only with the PIN (Doc 4). Alerts are counted again against the new cap, so raising it
    /// re-arms the alerts that are no longer passed.
    pub fn set_policy(&mut self, policy: BudgetPolicy) {
        self.policy = policy;
        self.alerted = self.passed();
        self.cap_alerted = false;
    }

    fn passed(&self) -> usize {
        self.policy
            .alerts
            .iter()
            .filter(|p| self.spent >= self.policy.at_pct(**p))
            .count()
    }

    /// Starts a new month when `now` is in one.
    fn roll(&mut self, now: DateTime<Utc>) {
        let month = budget_month(now);
        if month != self.month {
            self.month = month;
            self.spent = Decimal::ZERO;
            self.alerted = 0;
            self.cap_alerted = false;
            self.in_flight.retain(|_, (m, _)| *m >= month);
        }
    }

    /// What this month's calls have cost.
    pub fn spent_usd(&mut self, now: DateTime<Utc>) -> Decimal {
        self.roll(now);
        self.spent
    }

    /// This month's spend and the worst cases of this month's calls still running.
    pub fn committed_usd(&mut self, now: DateTime<Utc>) -> Decimal {
        self.roll(now);
        self.spent
            + self
                .in_flight
                .values()
                .filter(|(m, _)| *m == self.month)
                .map(|(_, w)| *w)
                .sum::<Decimal>()
    }

    /// Leave for one call, or why it is skipped. `running` is the environments running now.
    pub fn permit(
        &mut self,
        call: CallRequest,
        running: &[Env],
        now: DateTime<Utc>,
    ) -> Result<Permit, Skip> {
        let committed = self.committed_usd(now);
        let worst = call.worst_usd.max(Decimal::ZERO);
        let cap = self.policy.cap_usd;
        if committed + worst > cap {
            let first = !self.cap_alerted;
            self.cap_alerted = true;
            return Err(Skip::Cap {
                committed_usd: committed,
                worst_usd: worst,
                cap_usd: cap,
                first,
            });
        }
        let keeps = running
            .iter()
            .copied()
            .chain([call.env])
            .max_by_key(|e| stake(*e))
            .expect("at least the caller's environment");
        // Another environment with more at stake is running exactly when `keeps` isn't the caller's.
        let essential = matches!(
            call.purpose,
            Purpose::Morning | Purpose::HoldExit | Purpose::Picks
        );
        if !essential && call.env != keeps && committed >= self.policy.at_pct(self.policy.alerts[1])
        {
            return Err(Skip::Priority {
                env: call.env,
                keeps,
            });
        }
        self.next_id += 1;
        self.in_flight.insert(self.next_id, (self.month, worst));
        Ok(Permit {
            id: self.next_id,
            month: self.month,
            worst_usd: worst,
        })
    }

    /// Books a call that ended at `cost_usd`: from `usage`, refusals in full. A call begun in an earlier month
    /// counts in that month, not this one. Returns the alerts this call raised.
    pub fn book(
        &mut self,
        permit: Permit,
        cost_usd: Decimal,
        now: DateTime<Utc>,
    ) -> Vec<BudgetAlert> {
        self.roll(now);
        self.in_flight.remove(&permit.id);
        if permit.month != self.month {
            return Vec::new();
        }
        self.spent += cost_usd.max(Decimal::ZERO);
        let mut alerts = Vec::new();
        while self.alerted < 2 && self.spent >= self.policy.at_pct(self.policy.alerts[self.alerted])
        {
            alerts.push(BudgetAlert::Crossed {
                pct: self.policy.alerts[self.alerted],
                spent_usd: self.spent,
                cap_usd: self.policy.cap_usd,
            });
            self.alerted += 1;
        }
        alerts
    }

    /// Books a call that timed out at its worst case, because it may still be billed.
    pub fn book_worst(&mut self, permit: Permit, now: DateTime<Utc>) -> Vec<BudgetAlert> {
        let worst = permit.worst_usd;
        self.book(permit, worst, now)
    }
}
