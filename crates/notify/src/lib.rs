//! Alerts (NOT-1; Doc 10, 10.9): what the dashboard lists and what goes on to Telegram.
//!
//! * A **condition** holds for a while and clears by itself: the database down, a Gateway session down, a stale
//!   backup. It shows on the dashboard while it holds. [`ops::alerts`] decides when Telegram hears about it: after
//!   the delay in Doc 10's table, again at each reminder, and once more when it clears, but only if Telegram heard
//!   about it, so a blip that heals in seconds never reaches your phone.
//! * An **event** happens once: a PIN lockout, a secret stored, `tradingctl user reset`. It shows until you
//!   acknowledge it, and goes to Telegram at once when its rule says so, without reminders.
//!
//! The [`Center`] keeps both in memory, so the list still works while the database is down (the moment it matters
//! most), and hands every change to one consumer, which saves it in `ops.AlertLog`, tells the open dashboards and,
//! from part 2 of B43, sends the Telegram messages.

pub mod heartbeat;
pub mod telegram;

use chrono::{DateTime, Utc};
use ops::Millis;
use ops::alerts::{Alerts, Notice, Rule, Severity, TelegramKind, rule_for};
use ops::health::Env;
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use tokio::time::Instant;
use uuid::Uuid;

/// How many alerts the history keeps. An active one is never dropped to make room.
pub const RECENT: usize = 100;

/// The categories that are events. Everything else is a condition.
/// `trading` is what the Virtual day and its engine tell you (B54), `summary` the day's after-close summary.
pub const EVENTS: [&str; 5] = [
    "security",
    "manual_order",
    "ai_budget",
    "trading",
    "summary",
];

/// The longest message kept, as `ops.AlertLog.Message` allows.
pub const MAX_MESSAGE: usize = 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Condition,
    Event,
}

/// The category of a key, its part before the first dot: `gateway` for `gateway.paper`.
pub fn category(key: &str) -> &str {
    key.split('.').next().unwrap_or(key)
}

/// Whether alerts with this key are events rather than conditions.
pub fn kind_of(key: &str) -> Kind {
    if EVENTS.contains(&category(key)) {
        Kind::Event
    } else {
        Kind::Condition
    }
}

/// One alert, as the dashboard shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Alert {
    pub id: Uuid,
    /// `gateway.paper`, `security.pin_locked`.
    pub key: String,
    pub severity: Severity,
    pub env: Option<Env>,
    pub message: String,
    pub kind: Kind,
    pub raised_utc: DateTime<Utc>,
    /// When a condition stopped holding. Not kept in the database: after a restart a condition that still holds is
    /// raised again.
    pub cleared_utc: Option<DateTime<Utc>>,
    pub acknowledged_utc: Option<DateTime<Utc>>,
    /// Raised before this service started, so whether it still holds is no longer known. Conditions only.
    pub earlier: bool,
}

impl Alert {
    pub fn category(&self) -> &str {
        category(&self.key)
    }

    /// On the dashboard's list of alerts that need you: a condition that holds, or an event not yet acknowledged.
    pub fn is_active(&self) -> bool {
        match self.kind {
            Kind::Condition => !self.earlier && self.cleared_utc.is_none(),
            Kind::Event => self.acknowledged_utc.is_none(),
        }
    }
}

/// What the consumer of [`Center::new`]'s receiver gets, in the order it happened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// A new alert: save it and show it.
    Raised(Alert),
    /// A condition stopped holding.
    Cleared(Alert),
    /// You acknowledged an alert.
    Acknowledged(Alert),
    /// Telegram should hear about this alert now.
    Telegram { alert: Alert, kind: TelegramKind },
}

struct Inner {
    machine: Alerts,
    /// The alerts behind the conditions that hold, by key.
    holding: BTreeMap<String, Uuid>,
    /// Newest first.
    recent: VecDeque<Alert>,
    tx: mpsc::UnboundedSender<Change>,
}

impl Inner {
    fn send(&self, c: Change) {
        // Nobody listening (a test that doesn't read, or the service stopping) is fine.
        let _ = self.tx.send(c);
    }

    fn find(&self, id: Uuid) -> Option<&Alert> {
        self.recent.iter().find(|a| a.id == id)
    }

    fn find_mut(&mut self, id: Uuid) -> Option<&mut Alert> {
        self.recent.iter_mut().find(|a| a.id == id)
    }

    fn push(&mut self, a: Alert) {
        self.recent.push_front(a);
        while self.recent.len() > RECENT {
            // The oldest that no longer needs you goes; with every one active, the list grows instead.
            match self.recent.iter().rposition(|a| !a.is_active()) {
                Some(i) => {
                    self.recent.remove(i);
                }
                None => break,
            }
        }
    }

    /// Turns the rule machine's notices into changes.
    fn telegram(&self, notices: Vec<Notice>, cleared: Option<&Alert>) {
        for n in notices {
            let Notice::Telegram { key, kind } = n else {
                continue;
            };
            let alert = match (self.holding.get(&key), cleared) {
                (Some(id), _) => self.find(*id).cloned(),
                (None, Some(c)) if c.key == key => Some(c.clone()),
                _ => None,
            };
            if let Some(alert) = alert {
                self.send(Change::Telegram { alert, kind });
            }
        }
    }
}

/// The service's alerts. Cloning it is cheap; every clone is the same list.
#[derive(Clone)]
pub struct Center {
    inner: Arc<Mutex<Inner>>,
    origin: Instant,
}

impl Center {
    /// An empty list, and the receiver of every change to it.
    pub fn new() -> (Center, mpsc::UnboundedReceiver<Change>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let c = Center {
            inner: Arc::new(Mutex::new(Inner {
                machine: Alerts::new(),
                holding: BTreeMap::new(),
                recent: VecDeque::new(),
                tx,
            })),
            origin: Instant::now(),
        };
        (c, rx)
    }

    /// Milliseconds on Tokio's clock since the list was made, so the tests can move time.
    fn now_ms(&self) -> Millis {
        u64::try_from(self.origin.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// Reports whether the condition behind `key` holds now, with what to tell you about it. Saying the same again
    /// changes nothing; a new message while it holds updates the text shown, without a new alert.
    pub fn condition(&self, key: &str, env: Option<Env>, holds: bool, message: &str) {
        debug_assert_eq!(kind_of(key), Kind::Condition, "{key} is an event");
        let now = self.now_ms();
        let rule = rule_for(key);
        let mut g = self.inner.lock().unwrap();
        let held = g.holding.get(key).copied();
        match (holds, held) {
            (true, None) => {
                let a = new_alert(key, rule, env, message, Kind::Condition);
                g.holding.insert(key.to_string(), a.id);
                g.push(a.clone());
                g.send(Change::Raised(a));
                let notices = g.machine.set(key, rule, true, now);
                g.telegram(notices, None);
            }
            (true, Some(id)) => {
                let text = clip(message);
                if let Some(a) = g.find_mut(id) {
                    a.message = text;
                }
            }
            (false, Some(id)) => {
                g.holding.remove(key);
                let cleared = g.find_mut(id).map(|a| {
                    a.cleared_utc = Some(Utc::now());
                    a.clone()
                });
                if let Some(a) = &cleared {
                    g.send(Change::Cleared(a.clone()));
                }
                let notices = g.machine.set(key, rule, false, now);
                g.telegram(notices, cleared.as_ref());
            }
            (false, None) => {}
        }
    }

    /// Something that happened once. It shows until you acknowledge it.
    pub fn event(&self, key: &str, env: Option<Env>, message: &str) -> Alert {
        debug_assert_eq!(kind_of(key), Kind::Event, "{key} is a condition");
        let rule = rule_for(key);
        let a = new_alert(key, rule, env, message, Kind::Event);
        let mut g = self.inner.lock().unwrap();
        g.push(a.clone());
        g.send(Change::Raised(a.clone()));
        if rule.telegram_after_ms.is_some() {
            g.send(Change::Telegram {
                alert: a.clone(),
                kind: TelegramKind::Raised,
            });
        }
        a
    }

    /// Sends what has become due: a condition that has now lasted long enough for Telegram, and reminders. Call it
    /// every few seconds.
    pub fn tick(&self) {
        let now = self.now_ms();
        let mut g = self.inner.lock().unwrap();
        let notices = g.machine.tick(now);
        g.telegram(notices, None);
    }

    /// You saw it. `None` for an alert that isn't on the list; acknowledging one twice changes nothing.
    pub fn acknowledge(&self, id: Uuid) -> Option<Alert> {
        let mut g = self.inner.lock().unwrap();
        let a = g.find_mut(id)?;
        if a.acknowledged_utc.is_some() {
            return Some(a.clone());
        }
        a.acknowledged_utc = Some(Utc::now());
        let a = a.clone();
        g.send(Change::Acknowledged(a.clone()));
        Some(a)
    }

    /// The alerts that need you, most serious first, then newest first.
    pub fn active(&self) -> Vec<Alert> {
        let g = self.inner.lock().unwrap();
        let mut v: Vec<Alert> = g.recent.iter().filter(|a| a.is_active()).cloned().collect();
        v.sort_by(|a, b| {
            rank(b.severity)
                .cmp(&rank(a.severity))
                .then(b.raised_utc.cmp(&a.raised_utc))
        });
        v
    }

    /// Every alert kept, newest first.
    pub fn recent(&self) -> Vec<Alert> {
        self.inner.lock().unwrap().recent.iter().cloned().collect()
    }

    /// The alerts from before this start, as the database kept them, newest first. Events not yet acknowledged
    /// still need you; conditions are marked earlier, because nobody knows whether they still hold. Anything
    /// already on the list is kept, and comes first.
    pub fn seed(&self, earlier: Vec<Alert>) {
        let mut g = self.inner.lock().unwrap();
        for mut a in earlier {
            if g.find(a.id).is_some() {
                continue;
            }
            a.kind = kind_of(&a.key);
            if a.kind == Kind::Condition {
                a.earlier = true;
            }
            g.recent.push_back(a);
        }
        while g.recent.len() > RECENT {
            match g.recent.iter().rposition(|a| !a.is_active()) {
                Some(i) => {
                    g.recent.remove(i);
                }
                None => break,
            }
        }
    }
}

fn new_alert(key: &str, rule: Rule, env: Option<Env>, message: &str, kind: Kind) -> Alert {
    Alert {
        id: Uuid::new_v4(),
        key: key.to_string(),
        severity: rule.severity,
        env,
        message: clip(message),
        kind,
        raised_utc: Utc::now(),
        cleared_utc: None,
        acknowledged_utc: None,
        earlier: false,
    }
}

fn rank(s: Severity) -> u8 {
    match s {
        Severity::Info => 0,
        Severity::Warning => 1,
        Severity::Critical => 2,
    }
}

/// At most [`MAX_MESSAGE`] characters, cut on a character boundary.
fn clip(message: &str) -> String {
    match message.char_indices().nth(MAX_MESSAGE) {
        Some((i, _)) => message[..i].to_string(),
        None => message.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn drain(rx: &mut mpsc::UnboundedReceiver<Change>) -> Vec<Change> {
        let mut v = Vec::new();
        while let Ok(c) = rx.try_recv() {
            v.push(c);
        }
        v
    }

    fn telegram(changes: &[Change]) -> Vec<(String, TelegramKind)> {
        changes
            .iter()
            .filter_map(|c| match c {
                Change::Telegram { alert, kind } => Some((alert.key.clone(), *kind)),
                _ => None,
            })
            .collect()
    }

    #[tokio::test(start_paused = true)]
    async fn a_database_outage_shows_at_once_and_reaches_telegram_after_a_minute() {
        let (c, mut rx) = Center::new();
        c.condition("database", None, true, "The database doesn't answer");
        let first = drain(&mut rx);
        assert!(
            matches!(&first[..], [Change::Raised(a)] if a.key == "database" && a.severity == Severity::Critical)
        );
        assert_eq!(c.active().len(), 1);

        tokio::time::advance(Duration::from_secs(59)).await;
        c.tick();
        assert!(telegram(&drain(&mut rx)).is_empty());
        tokio::time::advance(Duration::from_secs(1)).await;
        c.tick();
        assert_eq!(
            telegram(&drain(&mut rx)),
            vec![("database".into(), TelegramKind::Raised)]
        );

        // Every 15 minutes while it lasts.
        tokio::time::advance(Duration::from_secs(15 * 60)).await;
        c.tick();
        assert_eq!(
            telegram(&drain(&mut rx)),
            vec![("database".into(), TelegramKind::Reminder)]
        );

        c.condition("database", None, false, "");
        let cleared = drain(&mut rx);
        assert!(matches!(&cleared[0], Change::Cleared(a) if a.cleared_utc.is_some()));
        assert_eq!(
            telegram(&cleared),
            vec![("database".into(), TelegramKind::Resolved)]
        );
        assert!(c.active().is_empty());
        assert_eq!(c.recent().len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_blip_that_heals_in_seconds_never_reaches_telegram() {
        let (c, mut rx) = Center::new();
        c.condition("database", None, true, "down");
        tokio::time::advance(Duration::from_secs(20)).await;
        c.tick();
        c.condition("database", None, false, "");
        let all = drain(&mut rx);
        assert!(telegram(&all).is_empty(), "{all:?}");
        assert!(matches!(&all[..], [Change::Raised(_), Change::Cleared(_)]));
    }

    #[tokio::test(start_paused = true)]
    async fn saying_the_same_again_changes_nothing_and_a_new_message_updates_the_text() {
        let (c, mut rx) = Center::new();
        c.condition("gateway.paper", Some(Env::Paper), true, "down for 1 minute");
        drain(&mut rx);
        c.condition(
            "gateway.paper",
            Some(Env::Paper),
            true,
            "down for 2 minutes",
        );
        c.condition("gateway.live", Some(Env::Live), false, "");
        assert!(drain(&mut rx).is_empty());
        let a = c.active();
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].message, "down for 2 minutes");
        assert_eq!(a[0].env, Some(Env::Paper));
    }

    #[tokio::test(start_paused = true)]
    async fn a_security_event_goes_to_telegram_at_once_and_stays_until_acknowledged() {
        let (c, mut rx) = Center::new();
        let a = c.event("security.pin_locked", None, "5 wrong PINs");
        let changes = drain(&mut rx);
        assert_eq!(
            telegram(&changes),
            vec![("security.pin_locked".into(), TelegramKind::Raised)]
        );
        tokio::time::advance(Duration::from_secs(24 * 3600)).await;
        c.tick();
        assert!(drain(&mut rx).is_empty(), "no reminders");
        assert_eq!(c.active(), vec![a.clone()]);

        let acked = c.acknowledge(a.id).unwrap();
        assert!(acked.acknowledged_utc.is_some());
        assert!(matches!(&drain(&mut rx)[..], [Change::Acknowledged(x)] if x.id == a.id));
        assert!(c.active().is_empty());
        // Twice changes nothing, and an unknown id is None.
        assert_eq!(c.acknowledge(a.id), Some(acked));
        assert!(drain(&mut rx).is_empty());
        assert_eq!(c.acknowledge(Uuid::new_v4()), None);
    }

    #[tokio::test]
    async fn an_acknowledged_condition_still_shows_while_it_holds() {
        let (c, _rx) = Center::new();
        c.condition("reconcile.live", Some(Env::Live), true, "a difference");
        let id = c.active()[0].id;
        c.acknowledge(id).unwrap();
        assert_eq!(c.active().len(), 1);
    }

    #[tokio::test]
    async fn an_unknown_key_stays_on_the_dashboard() {
        let (c, mut rx) = Center::new();
        c.condition("account.virtual", Some(Env::Virtual), true, "no answer");
        let changes = drain(&mut rx);
        assert_eq!(changes.len(), 1);
        assert!(telegram(&changes).is_empty());
    }

    #[tokio::test]
    async fn the_list_puts_the_most_serious_first_then_the_newest() {
        let (c, _rx) = Center::new();
        c.event("ai_budget.half", None, "half the cap");
        c.event("security.secret", None, "a secret stored");
        c.condition("database", None, true, "down");
        c.event("security.pin_locked", None, "locked");
        let keys: Vec<String> = c.active().into_iter().map(|a| a.key).collect();
        assert_eq!(
            keys,
            [
                "database",
                "security.pin_locked",
                "security.secret",
                "ai_budget.half"
            ]
        );
    }

    #[tokio::test]
    async fn the_history_drops_the_oldest_that_no_longer_needs_you() {
        let (c, _rx) = Center::new();
        let first = c.event("security.secret", None, "the first");
        for i in 0..RECENT {
            let a = c.event("security.secret", None, &format!("event {i}"));
            c.acknowledge(a.id);
        }
        // The first is still unacknowledged, so it stays and an acknowledged one went instead.
        let recent = c.recent();
        assert_eq!(recent.len(), RECENT);
        assert!(recent.iter().any(|a| a.id == first.id));
        assert!(!recent.iter().any(|a| a.message == "event 0"));
    }

    #[tokio::test]
    async fn alerts_from_before_a_restart_keep_events_that_need_you_and_mark_conditions_earlier() {
        let (c, _rx) = Center::new();
        c.condition("database", None, true, "down now");
        let old = |key: &str, acked: bool| Alert {
            id: Uuid::new_v4(),
            key: key.into(),
            severity: Severity::Warning,
            env: None,
            message: format!("old {key}"),
            kind: Kind::Condition,
            raised_utc: Utc::now() - chrono::Duration::hours(2),
            cleared_utc: None,
            acknowledged_utc: acked.then(Utc::now),
            earlier: false,
        };
        c.seed(vec![
            old("security.pin_locked", false),
            old("gateway.paper", false),
            old("security.secret", true),
        ]);
        let active: Vec<String> = c.active().into_iter().map(|a| a.key).collect();
        assert_eq!(active, ["database", "security.pin_locked"]);
        let recent = c.recent();
        assert_eq!(recent.len(), 4);
        assert_eq!(recent[0].key, "database");
        let gw = recent.iter().find(|a| a.key == "gateway.paper").unwrap();
        assert!(gw.earlier && !gw.is_active());

        // The database answered a save before the history loaded, so the history holds an alert already on the
        // list: it stays once, as it is now.
        let now = c.event("security.pin_locked", None, "locked after the start");
        let mut saved = now.clone();
        saved.message = "as the database kept it".into();
        c.seed(vec![saved]);
        let same: Vec<Alert> = c.recent().into_iter().filter(|a| a.id == now.id).collect();
        assert_eq!(same, vec![now]);
    }

    #[tokio::test]
    async fn a_long_message_is_cut_on_a_character() {
        let long = "é".repeat(MAX_MESSAGE + 5);
        assert_eq!(clip(&long).chars().count(), MAX_MESSAGE);
        assert_eq!(clip("short"), "short");
        // As ops.AlertLog.Message takes it, whether the alert is new or its condition's text changed.
        let (c, _rx) = Center::new();
        c.event("security.secret", None, &long);
        c.condition("database", None, true, "down");
        c.condition("database", None, true, &long);
        assert!(
            c.recent()
                .iter()
                .all(|a| a.message.chars().count() == MAX_MESSAGE)
        );
    }

    #[test]
    fn categories_and_kinds() {
        assert_eq!(category("gateway.paper"), "gateway");
        assert_eq!(category("database"), "database");
        assert_eq!(kind_of("security.pin_locked"), Kind::Event);
        assert_eq!(kind_of("manual_order.AAPL"), Kind::Event);
        assert_eq!(kind_of("backup"), Kind::Condition);
    }
}
