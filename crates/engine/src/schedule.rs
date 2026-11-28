//! What the engine does when on a trading day (Doc 5, 5.1), as a list of events in time order on the injected clock.
//!
//! Every event has a time it is due and a time after which it no longer makes sense. When the engine starts late, or
//! the PC slept, an event whose time has passed runs at once if it still makes sense, and is skipped, and logged, if
//! not: the morning evaluation still runs at 10:15, an hourly check from 11:00 doesn't run at 12:05, and the entry
//! cutoff always runs, because it cancels unfilled entries. Holidays have no events at all.

use calendar::DayPlan;
use chrono::{DateTime, NaiveDate, Utc};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DayEvent {
    /// 8:30: the scanner proposes candidates; standing approvals carry over.
    Scanner,
    /// 8:45: your approvals for today, until the morning evaluation.
    Approvals,
    /// 9:00: the AI's morning evaluation, and the check that every held position has a working stop.
    Morning,
    /// 9:30.
    Open,
    /// 9:31: exits asked for at 9:00 go out, away from the opening auction.
    FirstBarClose,
    /// From 10:00 hourly: the AI is called only if something changed.
    Hourly(usize),
    /// 15:30 on a full day: hold or exit every open position (5.8).
    HoldOrExit,
    /// 15:45: no new entries; unfilled entry orders are cancelled.
    Cutoff,
    Close,
    /// 16:05: reconciliation, the daily snapshot, the AI's review and the summary.
    AfterClose,
}

impl DayEvent {
    pub fn code(self) -> String {
        match self {
            DayEvent::Scanner => "SCANNER".into(),
            DayEvent::Approvals => "APPROVALS".into(),
            DayEvent::Morning => "MORNING".into(),
            DayEvent::Open => "OPEN".into(),
            DayEvent::FirstBarClose => "FIRST_BAR".into(),
            DayEvent::Hourly(n) => format!("HOURLY_{}", n + 1),
            DayEvent::HoldOrExit => "HOLD_OR_EXIT".into(),
            DayEvent::Cutoff => "CUTOFF".into(),
            DayEvent::Close => "CLOSE".into(),
            DayEvent::AfterClose => "AFTER_CLOSE".into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Due {
    /// Run it now; `late` when its time had already passed by more than a minute.
    Run {
        event: DayEvent,
        at: DateTime<Utc>,
        late: bool,
    },
    /// Its time and its window have both passed.
    Skipped { event: DayEvent, at: DateTime<Utc> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Item {
    event: DayEvent,
    at: DateTime<Utc>,
    until: DateTime<Utc>,
}

/// One session's events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaySchedule {
    date: NaiveDate,
    plan: DayPlan,
    items: Vec<Item>,
    next: usize,
}

impl DaySchedule {
    /// `next_scanner` is when the next session's scanner runs, which ends this session's after-close window.
    pub fn new(date: NaiveDate, plan: &DayPlan, next_scanner: DateTime<Utc>) -> DaySchedule {
        let p = plan;
        let mut items = vec![
            Item {
                event: DayEvent::Scanner,
                at: p.scanner,
                until: p.hold_or_exit,
            },
            Item {
                event: DayEvent::Approvals,
                at: p.approvals_from,
                until: p.hold_or_exit,
            },
            Item {
                event: DayEvent::Morning,
                at: p.morning_evaluation,
                until: p.hold_or_exit,
            },
            Item {
                event: DayEvent::Open,
                at: p.open,
                until: p.close,
            },
            Item {
                event: DayEvent::FirstBarClose,
                at: p.first_bar_close,
                until: p.close,
            },
        ];
        for (n, &at) in p.hourly_checks.iter().enumerate() {
            let until = p
                .hourly_checks
                .get(n + 1)
                .copied()
                .unwrap_or(p.hold_or_exit);
            items.push(Item {
                event: DayEvent::Hourly(n),
                at,
                until,
            });
        }
        items.extend([
            Item {
                event: DayEvent::HoldOrExit,
                at: p.hold_or_exit,
                until: p.close,
            },
            Item {
                event: DayEvent::Cutoff,
                at: p.entry_cutoff,
                until: next_scanner,
            },
            Item {
                event: DayEvent::Close,
                at: p.close,
                until: next_scanner,
            },
            Item {
                event: DayEvent::AfterClose,
                at: p.after_close,
                until: next_scanner,
            },
        ]);
        // Each is due at or after the one before it, which the calendar's plan guarantees; keep the order stable.
        items.sort_by_key(|i| i.at);
        DaySchedule {
            date,
            plan: plan.clone(),
            items,
            next: 0,
        }
    }

    pub fn date(&self) -> NaiveDate {
        self.date
    }

    pub fn plan(&self) -> &DayPlan {
        &self.plan
    }

    /// When the next event is due, if any is left.
    pub fn next_at(&self) -> Option<DateTime<Utc>> {
        self.items.get(self.next).map(|i| i.at)
    }

    pub fn is_done(&self) -> bool {
        self.next >= self.items.len()
    }

    /// Every event due by `now`, in order, each once.
    pub fn due(&mut self, now: DateTime<Utc>) -> Vec<Due> {
        let mut out = Vec::new();
        while let Some(i) = self.items.get(self.next) {
            if i.at > now {
                break;
            }
            out.push(if now < i.until {
                Due::Run {
                    event: i.event,
                    at: i.at,
                    late: now - i.at > chrono::TimeDelta::minutes(1),
                }
            } else {
                Due::Skipped {
                    event: i.event,
                    at: i.at,
                }
            });
            self.next += 1;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use calendar::{Calendar, Schedule};
    use chrono::TimeZone;

    fn day(y: i32, m: u32, d: u32) -> DaySchedule {
        let cal = Calendar::nyse();
        let date = NaiveDate::from_ymd_opt(y, m, d).unwrap();
        let s = cal.day(date).unwrap().session().unwrap().clone();
        let next = cal.next_session(date).unwrap().clone();
        let plan = s.plan(&Schedule::default());
        let next_plan = next.plan(&Schedule::default());
        DaySchedule::new(date, &plan, next_plan.scanner)
    }

    fn et(y: i32, m: u32, d: u32, h: u32, min: u32) -> DateTime<Utc> {
        chrono_tz::America::New_York
            .with_ymd_and_hms(y, m, d, h, min, 0)
            .unwrap()
            .with_timezone(&Utc)
    }

    fn ran(d: &[Due]) -> Vec<String> {
        d.iter()
            .map(|x| match x {
                Due::Run { event, late, .. } => {
                    format!("{}{}", event.code(), if *late { " late" } else { "" })
                }
                Due::Skipped { event, .. } => format!("skip {}", event.code()),
            })
            .collect()
    }

    #[test]
    fn a_full_day_in_order_at_the_doc_5_times() {
        let mut s = day(2026, 12, 1);
        let mut seen = Vec::new();
        let mut t = et(2026, 12, 1, 8, 0);
        while !s.is_done() {
            t = s.next_at().unwrap();
            let d = s.due(t);
            assert!(!d.is_empty());
            for x in d {
                let Due::Run { event, at, late } = x else {
                    panic!("{x:?}")
                };
                assert!(!late);
                let ny = at.with_timezone(&chrono_tz::America::New_York);
                seen.push(format!("{} {}", ny.format("%H:%M"), event.code()));
            }
        }
        assert!(t > et(2026, 12, 1, 16, 0));
        assert_eq!(
            seen,
            [
                "08:30 SCANNER",
                "08:45 APPROVALS",
                "09:00 MORNING",
                "09:30 OPEN",
                "09:31 FIRST_BAR",
                "10:00 HOURLY_1",
                "11:00 HOURLY_2",
                "12:00 HOURLY_3",
                "13:00 HOURLY_4",
                "14:00 HOURLY_5",
                "15:00 HOURLY_6",
                "15:30 HOLD_OR_EXIT",
                "15:45 CUTOFF",
                "16:00 CLOSE",
                "16:05 AFTER_CLOSE",
            ]
        );
    }

    #[test]
    fn the_early_close_moves_the_afternoon() {
        let mut s = day(2026, 11, 27);
        let all = s.due(et(2026, 11, 27, 8, 30));
        assert_eq!(ran(&all), ["SCANNER"]);
        let mut rest = Vec::new();
        while let Some(t) = s.next_at() {
            for x in s.due(t) {
                if let Due::Run { event, at, .. } = x {
                    let ny = at.with_timezone(&chrono_tz::America::New_York);
                    rest.push(format!("{} {}", ny.format("%H:%M"), event.code()));
                }
            }
        }
        assert_eq!(
            rest,
            [
                "08:45 APPROVALS",
                "09:00 MORNING",
                "09:30 OPEN",
                "09:31 FIRST_BAR",
                "10:00 HOURLY_1",
                "11:00 HOURLY_2",
                "12:00 HOURLY_3",
                "12:30 HOLD_OR_EXIT",
                "12:45 CUTOFF",
                "13:00 CLOSE",
                "13:05 AFTER_CLOSE",
            ]
        );
    }

    #[test]
    fn a_late_start_runs_what_still_makes_sense_and_skips_the_rest() {
        let mut s = day(2026, 12, 1);
        let d = s.due(et(2026, 12, 1, 12, 5));
        assert_eq!(
            ran(&d),
            [
                "SCANNER late",
                "APPROVALS late",
                "MORNING late",
                "OPEN late",
                "FIRST_BAR late",
                "skip HOURLY_1",
                "skip HOURLY_2",
                "HOURLY_3 late",
            ]
        );
        assert!(s.due(et(2026, 12, 1, 12, 5)).is_empty(), "each runs once");

        // After the close only the cutoff, the close and the after-close work are left to do.
        let mut s = day(2026, 12, 1);
        let d = s.due(et(2026, 12, 1, 17, 0));
        let r = ran(&d);
        assert_eq!(&r[..3], ["skip SCANNER", "skip APPROVALS", "skip MORNING"]);
        assert_eq!(
            &r[r.len() - 3..],
            ["CUTOFF late", "CLOSE late", "AFTER_CLOSE late"]
        );
        assert!(r.contains(&"skip HOLD_OR_EXIT".to_string()));

        // By the next session's scanner the day is over.
        let mut s = day(2026, 12, 1);
        let d = s.due(et(2026, 12, 2, 8, 30));
        assert!(d.iter().all(|x| matches!(x, Due::Skipped { .. })), "{d:?}");
    }

    #[test]
    fn exactly_on_time_is_not_late_and_a_minute_more_is_not_either() {
        let mut s = day(2026, 12, 1);
        let d = s.due(et(2026, 12, 1, 8, 31));
        assert_eq!(ran(&d), ["SCANNER"]);
        let d = s.due(et(2026, 12, 1, 8, 46) + chrono::TimeDelta::seconds(1));
        assert_eq!(ran(&d), ["APPROVALS late"]);
    }
}
