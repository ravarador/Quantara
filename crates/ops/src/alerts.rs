//! When an alert reaches you. Every alert shows on the dashboard at once. Telegram gets it only when the condition
//! has lasted `telegram_after_ms` (a Gateway blip that heals in seconds stays off your phone), then a reminder every
//! `remind_every_ms` while it lasts, and one "resolved" message when it clears, but only if Telegram heard about it.

use crate::Millis;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Info,
    Warning,
    Critical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rule {
    pub severity: Severity,
    /// `None`: never sent to Telegram. `Some(0)`: sent at once.
    pub telegram_after_ms: Option<u64>,
    /// `None`: no reminders.
    pub remind_every_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    Dashboard { key: String, raised: bool },
    Telegram { key: String, kind: TelegramKind },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TelegramKind {
    Raised,
    Reminder,
    Resolved,
}

#[derive(Clone, Debug)]
struct Active {
    rule: Rule,
    since: Millis,
    telegram_at: Option<Millis>,
    last_sent: Option<Millis>,
}

#[derive(Clone, Debug, Default)]
pub struct Alerts {
    active: BTreeMap<String, Active>,
}

impl Alerts {
    pub fn new() -> Self {
        Self::default()
    }

    /// Report whether the condition behind `key` holds now. Repeating the same state changes nothing.
    pub fn set(&mut self, key: &str, rule: Rule, holds: bool, now: Millis) -> Vec<Notice> {
        let mut out = Vec::new();
        match (holds, self.active.contains_key(key)) {
            (true, false) => {
                self.active.insert(
                    key.to_string(),
                    Active {
                        rule,
                        since: now,
                        telegram_at: None,
                        last_sent: None,
                    },
                );
                out.push(Notice::Dashboard {
                    key: key.to_string(),
                    raised: true,
                });
                out.extend(self.due(key, now));
            }
            (false, true) => {
                let a = self.active.remove(key).expect("checked above");
                out.push(Notice::Dashboard {
                    key: key.to_string(),
                    raised: false,
                });
                if a.telegram_at.is_some() {
                    out.push(Notice::Telegram {
                        key: key.to_string(),
                        kind: TelegramKind::Resolved,
                    });
                }
            }
            _ => {}
        }
        out
    }

    /// Call every few seconds: sends what has become due.
    pub fn tick(&mut self, now: Millis) -> Vec<Notice> {
        let keys: Vec<String> = self.active.keys().cloned().collect();
        keys.iter().flat_map(|k| self.due(k, now)).collect()
    }

    fn due(&mut self, key: &str, now: Millis) -> Vec<Notice> {
        let a = self.active.get_mut(key).expect("active");
        let Some(after) = a.rule.telegram_after_ms else {
            return vec![];
        };
        match (a.telegram_at, a.last_sent) {
            (None, _) if now.saturating_sub(a.since) >= after => {
                a.telegram_at = Some(now);
                a.last_sent = Some(now);
                vec![Notice::Telegram {
                    key: key.to_string(),
                    kind: TelegramKind::Raised,
                }]
            }
            (Some(_), Some(last)) => match a.rule.remind_every_ms {
                Some(every) if now.saturating_sub(last) >= every => {
                    a.last_sent = Some(now);
                    vec![Notice::Telegram {
                        key: key.to_string(),
                        kind: TelegramKind::Reminder,
                    }]
                }
                _ => vec![],
            },
            _ => vec![],
        }
    }

    pub fn is_active(&self, key: &str) -> bool {
        self.active.contains_key(key)
    }
}

/// The rules in Doc 10, 10.9.
pub fn rule_for(key: &str) -> Rule {
    const MIN: u64 = 60_000;
    let r = |severity, after: Option<u64>, every: Option<u64>| Rule {
        severity,
        telegram_after_ms: after,
        remind_every_ms: every,
    };
    match key.split('.').next().unwrap_or("") {
        "stop_missing" => r(Severity::Critical, Some(0), Some(10 * MIN)),
        "login_needed" | "reconcile" | "audit" | "clock" => {
            r(Severity::Critical, Some(0), Some(30 * MIN))
        }
        "manual_order" => r(Severity::Warning, Some(0), None),
        "gateway" => r(Severity::Critical, Some(5 * MIN), Some(30 * MIN)),
        "database" => r(Severity::Critical, Some(MIN), Some(15 * MIN)),
        "feed" => r(Severity::Warning, Some(2 * MIN), Some(30 * MIN)),
        "disk_low" | "backup" => r(Severity::Warning, Some(0), Some(6 * 60 * MIN)),
        "ai_budget" => r(Severity::Info, Some(0), None),
        // The Virtual day's own news (B54): what went wrong in the engine or the morning jobs, and the summary
        // after the close (Doc 5, 5.1: "Telegram summary").
        "trading" => r(Severity::Warning, Some(0), None),
        "summary" => r(Severity::Info, Some(0), None),
        "security" => r(Severity::Warning, Some(0), None),
        _ => r(Severity::Warning, None, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn telegram(n: &[Notice]) -> Vec<TelegramKind> {
        n.iter()
            .filter_map(|x| match x {
                Notice::Telegram { kind, .. } => Some(*kind),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_gateway_blip_never_reaches_telegram() {
        let mut a = Alerts::new();
        let rule = rule_for("gateway.paper");
        let raised = a.set("gateway.paper", rule, true, 0);
        assert_eq!(
            raised,
            vec![Notice::Dashboard {
                key: "gateway.paper".into(),
                raised: true
            }]
        );
        assert!(telegram(&a.tick(240_000)).is_empty());
        let cleared = a.set("gateway.paper", rule, false, 250_000);
        assert_eq!(
            cleared,
            vec![Notice::Dashboard {
                key: "gateway.paper".into(),
                raised: false
            }]
        );
    }

    #[test]
    fn a_long_gateway_outage_reaches_telegram_after_5_minutes_then_every_30() {
        let mut a = Alerts::new();
        let rule = rule_for("gateway.paper");
        a.set("gateway.paper", rule, true, 0);
        assert!(telegram(&a.tick(299_999)).is_empty());
        assert_eq!(telegram(&a.tick(300_000)), vec![TelegramKind::Raised]);
        assert!(telegram(&a.tick(300_000 + 1_799_999)).is_empty());
        assert_eq!(
            telegram(&a.tick(300_000 + 1_800_000)),
            vec![TelegramKind::Reminder]
        );
        assert_eq!(
            telegram(&a.set("gateway.paper", rule, false, 2_200_000)),
            vec![TelegramKind::Resolved]
        );
    }

    #[test]
    fn a_missing_stop_goes_to_telegram_at_once() {
        let mut a = Alerts::new();
        let n = a.set("stop_missing.AAPL", rule_for("stop_missing.AAPL"), true, 42);
        assert_eq!(telegram(&n), vec![TelegramKind::Raised]);
    }

    #[test]
    fn repeating_the_same_state_sends_nothing() {
        let mut a = Alerts::new();
        let rule = rule_for("reconcile.live");
        a.set("reconcile.live", rule, true, 0);
        assert!(a.set("reconcile.live", rule, true, 10).is_empty());
        a.set("reconcile.live", rule, false, 20);
        assert!(a.set("reconcile.live", rule, false, 30).is_empty());
    }

    #[test]
    fn security_events_reach_telegram_at_once_without_reminders() {
        let mut a = Alerts::new();
        let rule = rule_for("security.pin_locked");
        assert_eq!(rule.severity, Severity::Warning);
        let n = a.set("security.pin_locked", rule, true, 7);
        assert_eq!(telegram(&n), vec![TelegramKind::Raised]);
        assert!(telegram(&a.tick(7 + 24 * 3_600_000)).is_empty());
    }

    #[test]
    fn unknown_keys_stay_on_the_dashboard() {
        assert_eq!(rule_for("something.new").telegram_after_ms, None);
    }
}
