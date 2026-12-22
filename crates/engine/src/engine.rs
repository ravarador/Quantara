//! One Virtual account's trading days (Doc 5): the schedule's events in order, the health gates and triggers,
//! the AI's calls under the spend cap, the hold-or-exit decision, the reconciliation, the daily snapshot and the
//! audit rows, around the account's [`Desk`].
//!
//! The engine owns no clock and no network. Its caller passes the wall-clock time and a monotonic time with every
//! call, reports the health checks it measures (database, market data, clock, disk), and supplies the AI as an
//! [`Advisor`]. So a test can run five trading days in a second, and fail any check at any moment.
//!
//! What it checks and reports itself: the account's actor (the desk, in-process) and the reconciliation, every
//! 5 minutes and after the close. Triggers from the health checks apply once the bot has first been ready, so a
//! start with checks not yet reported waits in Starting instead of latching triggers that need you.

use crate::bot::{Bot, Command, State, Trigger};
use crate::cashplan;
use crate::desk::{Context, Desk, Held, Note};
use crate::monitor::{Monitor, check_name, why_text};
use crate::picks::{self, Candidates, Picked, Verdict};
use crate::prompt;
use crate::reconciler::{Books, Facts, Outcome, Reconciler, Round, Timetable, Why};
use crate::regime::Market;
use crate::runner;
use crate::schedule::{DayEvent, DaySchedule, Due};
use crate::snapshot::{self, Snapshot};
use crate::universe::{
    ActionKind, Approval, CorporateAction, looks_like_missed_split, watched_and_traded,
};
use crate::venue::{SimVenue, Venue};
use ai::budget::{BudgetAlert, BudgetPolicy, CallRequest, Skip, SpendCounter};
use ai::catalogue::Catalogue;
use ai::client::Exchange;
use ai::cost::{Ttl, prices_for, unknown_model_prices, worst_case};
use ai::json::Json;
use ai::request::{CallSettings, body_with, request_hash, system_prompt};
use ai::validate::{
    Decision, Rejection, Review, corrective_message, validate, validate_picks, validate_review,
};
use ai::{Purpose as AiPurpose, schema};
use broker_ibkr::fx::FxOrder;
use calendar::earnings::Release;
use calendar::{Calendar, Schedule as Times, Session};
use chrono::{DateTime, NaiveDate, Utc};
use domain::{AccountId, BotId, Env, EnvKind, Horizon, Purpose, Symbol, Virtual};
use execution::ledger::{ExitReason, Ledger, RateSource};
use ops::Millis;
use ops::audit::{Actor, Chain, Event};
use ops::health::{Check, Env as HealthEnv, Gate, Status};
use risk::Limits;
use rust_decimal::Decimal;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;

/// The shape of [`Engine::kept`]; a start refuses any other.
const KEPT_VERSION: u64 = 1;
/// How often the engine reconciles the account during the day (Doc 10, 10.5: every 5 minutes and after events).
pub const RECONCILE_EVERY_MS: Millis = 300_000;
/// How old the rate and prices kept for the next start get before they are kept again.
pub const VALUES_EVERY: chrono::TimeDelta = chrono::TimeDelta::minutes(15);
/// Tokens the API adds to a request beyond its body's own, such as the instructions it builds from the output
/// schema; an allowance, checked against `count_tokens` by the smoke test.
pub const REQUEST_OVERHEAD_TOKENS: u64 = 1_000;

/// The input tokens a request body can come to, at most: one for each byte of its text (a byte-level tokenizer
/// never makes more), plus [`REQUEST_OVERHEAD_TOKENS`]. A third of a token a character was too few: the morning
/// request's CSV of numbers came to a token for every 1.9 bytes on the PC (B53's smoke test).
pub fn input_tokens_at_most(body: &Json) -> u64 {
    body.to_text().len() as u64 + REQUEST_OVERHEAD_TOKENS
}
/// The least time between two event calls: an approval after the morning call asks the AI again at once, but no
/// more often than this (Doc 5, 5.1: "a rate-limited re-evaluation"). Later approvals wait for the next one, or for
/// the hourly check.
pub const EVENT_GAP_SECS: i64 = 15 * 60;

/// The longest a start keeps the picks and morning calls waiting for what they tell Claude.
const START_WAIT_MS: Millis = 120_000;

/// One call to the AI: what the request carries.
#[derive(Debug, Clone)]
pub struct Call {
    pub purpose: AiPurpose,
    pub session: NaiveDate,
    pub system: String,
    /// The day's facts, as JSON text.
    pub user: String,
    pub schema: serde_json::Value,
    /// On the one corrective retry: what was wrong with the first answer.
    pub correction: Option<String>,
    /// The Messages API body these make with the engine's [`CallSettings`], keys in order, as it is sent.
    pub body: Json,
    /// What the spend counter holds for this call until it is booked.
    pub worst_usd: Decimal,
}

/// The model's answer text and what the call cost.
#[derive(Debug, Clone)]
pub struct Answer {
    pub text: String,
    pub cost_usd: Decimal,
    /// The HTTP exchange, when the answer came from the API.
    pub exchange: Option<Exchange>,
}

impl Answer {
    pub fn new(text: impl Into<String>, cost_usd: Decimal) -> Answer {
        Answer {
            text: text.into(),
            cost_usd,
            exchange: None,
        }
    }
}

/// A call that gave no answer to check.
#[derive(Debug, Clone)]
pub struct Failure {
    /// `ai.[Call].Outcome`: REFUSAL, INVALID_SCHEMA (cut off at max_tokens, or no usable text), TIMEOUT or
    /// HTTP_ERROR.
    pub outcome: &'static str,
    /// What it cost; None when it may be billed and nobody knows how much, which books the worst case.
    pub cost_usd: Option<Decimal>,
    pub message: String,
    pub exchange: Option<Box<Exchange>>,
}

impl Failure {
    /// No answer in time: booked at the call's worst case.
    pub fn timeout(message: impl Into<String>) -> Failure {
        Failure {
            outcome: "TIMEOUT",
            cost_usd: None,
            message: message.into(),
            exchange: None,
        }
    }
}

impl From<String> for Failure {
    /// An error with nothing known about it: a timeout, booked at the worst case, so the counter errs high.
    fn from(message: String) -> Failure {
        Failure::timeout(message)
    }
}

impl From<&str> for Failure {
    fn from(message: &str) -> Failure {
        Failure::timeout(message)
    }
}

/// The AI, as the engine sees it. A closure is one, for tests and for replaying recorded answers; [`crate::claude`]
/// is the Messages API.
pub trait Advisor: Send {
    fn ask(&mut self, call: &Call) -> impl Future<Output = Result<Answer, Failure>> + Send;
}

impl<F> Advisor for F
where
    F: FnMut(&Call) -> Result<Answer, Failure> + Send,
{
    fn ask(&mut self, call: &Call) -> impl Future<Output = Result<Answer, Failure>> + Send {
        std::future::ready(self(call))
    }
}

/// One `ai.[Call]` row, as the engine knows it. The service writes it (`store::ai`).
#[derive(Debug, Clone, PartialEq)]
pub struct CallRecord {
    pub purpose: AiPurpose,
    /// When the call started (`StartedUtc`).
    pub at: DateTime<Utc>,
    /// When it ended (`FinishedUtc`); None for a call that was skipped.
    pub finished: Option<DateTime<Utc>>,
    /// 1, or 2 for the corrective retry.
    pub attempt: u8,
    /// `ai.[Call].Outcome`: OK, INVALID_SCHEMA, INVALID_ENVELOPE, REFUSAL, TIMEOUT, HTTP_ERROR or SKIPPED_BUDGET.
    pub outcome: &'static str,
    pub cost_usd: Decimal,
    /// Why the call was made (`TriggerNote`), such as "moved more than 1R: AAPL".
    pub trigger: String,
    pub model_requested: String,
    pub effort: String,
    /// SHA-256 of the body as sent, or as it would have been for a skipped call (`RequestHash`).
    pub request_hash: [u8; 32],
    /// The body as sent; None for a skipped call (`RequestJson`).
    pub request_json: Option<String>,
    /// The tokens, status, stop reason, model, request id and answer, when the API was reached.
    pub exchange: Option<Exchange>,
    /// What went wrong, for the log: the skip, the HTTP error or the timeout.
    pub note: Option<String>,
    /// The market as the message told it (`ai.RegimeSnapshot`); None for the daily review, which has none.
    pub market: Option<Box<Market>>,
}

/// What a call tells the AI: the message, and the market as it stood when the message was written.
struct Told {
    text: String,
    market: Option<Box<Market>>,
}

#[derive(Debug, Clone)]
pub struct Settings<E: EnvKind = Virtual> {
    pub account: AccountId<E>,
    pub bot: BotId,
    pub starting_cad: Decimal,
    pub limits: Limits,
    pub times: Times,
    pub budget: BudgetPolicy,
    pub call: CallSettings,
    /// AI spend already booked this month, from `ai.[Call]`.
    pub spent_this_month_usd: Decimal,
    /// The strategy versions the AI may choose from ([`Catalogue::offered`]).
    pub strategies: Catalogue,
}

/// What the after-close work found for one session.
#[derive(Debug, Clone, PartialEq)]
pub struct DayReport {
    pub session: NaiveDate,
    pub differences: Vec<String>,
    pub snapshot: Snapshot,
    pub review: Option<Review>,
    /// The audit anchor the summary carries: the latest row and the first 16 hex digits of its hash.
    pub anchor: (u64, String),
    pub summary: String,
}

struct Today {
    session: Session,
    schedule: DaySchedule,
    /// The session before this one.
    last_session: Option<NaiveDate>,
    break_after: bool,
    /// Exits the morning call asked for, which go after the first bar closes (Doc 5, 5.1).
    exits_after_first_bar: Vec<Symbol>,
    /// Each held stock's price at the last AI call, for the hourly check's 1R test.
    marks: BTreeMap<Symbol, Decimal>,
    /// The morning call has run, and the hold-or-exit decision hasn't: an approval now makes an event call.
    morning_done: bool,
    hold_exit_done: bool,
    /// The approvals time has come: Claude's picks may be asked for, once (V004).
    picks_open: bool,
    /// When the morning call was due, while it waits for what a start brings in ([`Engine::wait_for_prices`]).
    morning_waits: Option<DateTime<Utc>>,
    /// The first bar has closed: an exit the morning call asks for from now on goes at once.
    first_bar_closed: bool,
}

/// A start whose approvals, history and prices are still coming in.
#[derive(Debug, Clone, Copy)]
struct Starting {
    /// On the monotonic clock: the calls wait no longer than this.
    until: Millis,
    /// The approvals and their history have been read.
    read: bool,
}

pub struct Engine<A: Advisor, V: Venue = SimVenue> {
    settings: Settings<V::Env>,
    calendar: Calendar,
    desk: Desk<V>,
    bot: Bot,
    monitor: Monitor,
    audit: Chain,
    next_audit_id: u128,
    advisor: A,
    spend: SpendCounter,
    catalogue: Catalogue,
    system: String,
    /// The approvals in force (`trd.UniverseEntry`), standing and for a day.
    approvals: Vec<Approval>,
    /// Stocks approved since the last morning, hourly or event call.
    approved_since_last_call: BTreeSet<Symbol>,
    /// Approved stocks whose strength came in since then. After a late start the morning call goes out before the
    /// wide search is done, and shows none.
    ranked_since_last_call: BTreeSet<Symbol>,
    /// When the last event call started.
    last_event_call: Option<DateTime<Utc>>,
    /// Each stock's earnings dates as `ref.EarningsEvent` keeps them (Doc 8, 8.11).
    earnings: BTreeMap<Symbol, Vec<Release>>,
    /// The corporate actions you entered (Doc 9, 9.7).
    actions: Vec<CorporateAction>,
    /// Dividends whose ex-date has passed with shares held: the pay date and the USD to credit then.
    dividends_due: BTreeMap<u128, (NaiveDate, Decimal)>,
    /// Corporate actions already handled, so a second open on the same day handles none twice.
    actions_done: BTreeSet<u128>,
    today: Option<Today>,
    last_session: Option<NaiveDate>,
    snapshots: Vec<Snapshot>,
    reports: Vec<DayReport>,
    calls: Vec<CallRecord>,
    /// The scanner's suggestions Claude may judge and the Settings for it, as the service last read them (V004).
    candidates: Candidates,
    /// The day the picks call was last tried: one try a day, whatever came of it.
    picks_tried: Option<NaiveDate>,
    /// Each checked picks answer, for the service to keep and apply.
    picked: Vec<Picked>,
    alerts: Vec<String>,
    journal: Vec<Note>,
    next_decision: u128,
    now: DateTime<Utc>,
    mono: Millis,
    last_reconcile: Option<Millis>,
    /// At a broker: when the next check with IBKR is due, what carries over between checks, each check's result
    /// since they were last taken, and the shares you marked as yours.
    timetable: Timetable,
    reconciler: Reconciler,
    rounds: Vec<Checked>,
    yours: BTreeMap<Symbol, Decimal>,
    /// You chose "take IBKR's figure" for the account's cash: who, until the next check does it.
    take_cash: Option<String>,
    halted: bool,
    /// The service's halts, read at every entry, so a halt closes entries even while a step is still running.
    halt_line: Option<tokio::sync::watch::Receiver<ops::halts::HaltSet>>,
    ready_once: bool,
    /// What the monitor holds raised, each with the checks behind it, as of the last look.
    held_by: Vec<String>,
    entries_were_open: Option<bool>,
    usd_cad: (Decimal, Decimal),
    /// When the rate was last given, for the cash plan's limit.
    fx_at: Option<DateTime<Utc>>,
    /// What the account was valued at lately, for the next start.
    values: Option<Values>,
    values_at: Option<DateTime<Utc>>,
    /// The session's entries that sizing or the risk check refused.
    refused: Refused,
    /// You were told that the market's direction is unknown, and it still is.
    market_unknown: bool,
    /// The service has just started this engine: what its calls tell Claude is still coming in.
    starting: Option<Starting>,
    /// The cash plan (Doc 8, 8.10): the Settings amount, this morning's order, and IBKR's balances as the last
    /// check read them.
    cash_plan_usd: Decimal,
    morning: cashplan::Morning,
    last_cash: Option<crate::cash::BrokerCash>,
    /// A new drawdown period started today, when you resolved the drawdown limit (Doc 7): its starting peak, before
    /// today's flows. The next snapshot carries it on.
    peak_base: Option<Decimal>,
    /// The simulator's settings (Doc 9, 9.10) waiting for the next session's open, so a session's fills are all of
    /// one version. The desk has the ones in force.
    next_sim: Option<sim::model::Model>,
}

/// USD.CAD, mid and ask, and each held stock's price: what a start values the account at until prices come in.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Values {
    usd_cad: (Decimal, Decimal),
    marks: BTreeMap<Symbol, Decimal>,
}

impl Values {
    fn to_kept(&self) -> serde_json::Value {
        let marks: serde_json::Map<String, serde_json::Value> = self
            .marks
            .iter()
            .map(|(s, p)| (s.to_string(), json!(p.to_string())))
            .collect();
        json!({
            "usd_cad": [self.usd_cad.0.to_string(), self.usd_cad.1.to_string()],
            "marks": marks,
        })
    }

    /// Notes from before the values were kept have none, and one that can't be read is as good as none.
    fn from_kept(v: &serde_json::Value) -> Option<Values> {
        let dec = |x: &serde_json::Value| x.as_str()?.parse::<Decimal>().ok();
        let rate = |i: usize| dec(v.get("usd_cad")?.get(i)?).filter(|r| *r > Decimal::ZERO);
        Some(Values {
            usd_cad: (rate(0)?, rate(1)?),
            marks: v
                .get("marks")?
                .as_object()?
                .iter()
                .filter_map(|(s, p)| Some((Symbol::new(s).ok()?, dec(p)?)))
                .collect(),
        })
    }
}

/// How many of a session's entries were refused, and how many of those for what they cost.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Refused {
    session: Option<NaiveDate>,
    entries: u32,
    costs: u32,
}

impl Refused {
    /// Sizing's refusal of a trade whose costs are too large a share of its planned profit (Doc 5, 5.6).
    const COSTS: &'static str = "S03_COSTS_TOO_HIGH";

    fn add(&mut self, session: NaiveDate, rule: &str) {
        if self.session != Some(session) {
            *self = Refused {
                session: Some(session),
                ..Refused::default()
            };
        }
        self.entries += 1;
        self.costs += u32::from(rule == Self::COSTS);
    }

    /// For the day's summary, such as ", 3 entries refused (2 for costs)": nothing when none was.
    fn words(&self, session: NaiveDate) -> String {
        match self.entries {
            0 => String::new(),
            _ if self.session != Some(session) => String::new(),
            n => format!(
                ", {n} {} refused ({} for costs)",
                if n == 1 { "entry" } else { "entries" },
                self.costs
            ),
        }
    }
}

/// A Virtual account's books and the engine's own notes, read back and checked, ready for [`Engine::restore`].
pub struct Restored {
    desk: Desk,
    notes: Notes,
}

impl Restored {
    /// `ledger` is the account's books as the database has them, and `kept` what [`Engine::kept`] gave with the
    /// last step that was saved. An error when the two don't fit, or the notes are of another version: nothing
    /// is half taken back.
    pub async fn read(
        settings: &Settings,
        now: DateTime<Utc>,
        ledger: Ledger<Virtual>,
        kept: &str,
    ) -> Result<Restored, String> {
        let kept = kept_json(kept)?;
        if let Err(problems) = ledger.check() {
            return Err(problems.join("; "));
        }
        let notes = Notes::read(&kept)?;
        // Last: it places the positions' orders again.
        let desk = Desk::restore(
            settings.account,
            settings.bot,
            settings.limits.clone(),
            ledger,
            now,
            kept.get("desk").ok_or("the kept state has no desk")?,
        )
        .await?;
        Ok(Restored { desk, notes })
    }
}

/// What the engine itself knows beside the desk and the books ([`Engine::kept`]).
struct Notes {
    last_session: Option<NaiveDate>,
    peak_base: Option<Decimal>,
    next_decision: u128,
    snapshot: Option<Snapshot>,
    actions_done: BTreeSet<u128>,
    dividends_due: BTreeMap<u128, (NaiveDate, Decimal)>,
    values: Option<Values>,
    refused: Refused,
}

impl Notes {
    fn read(kept: &serde_json::Value) -> Result<Notes, String> {
        let opt_text = |k: &str| kept.get(k).and_then(|x| x.as_str());
        let last_session = match opt_text("last_session") {
            Some(d) => Some(
                d.parse()
                    .map_err(|x| format!("the kept state's last session: {x}"))?,
            ),
            None => None,
        };
        let peak_base = match opt_text("peak_base") {
            Some(d) => Some(
                d.parse()
                    .map_err(|x| format!("the kept state's peak: {x}"))?,
            ),
            None => None,
        };
        let next_decision = opt_text("next_decision")
            .and_then(|d| d.parse().ok())
            .ok_or("the kept state has no decision count")?;
        let snapshot = match kept.get("snapshot").filter(|x| !x.is_null()) {
            Some(snap) => {
                let mut s = snapshot::from_kept(snap)?;
                // The books' times come back from the database rounded to the millisecond, so a row written
                // in the snapshot's own step can read as up to half of one later. It is still before it.
                s.taken_at += chrono::TimeDelta::milliseconds(1);
                Some(s)
            }
            None => None,
        };
        let mut actions_done = BTreeSet::new();
        for id in kept
            .get("actions_done")
            .and_then(|a| a.as_array())
            .ok_or("the kept state has no list of corporate actions")?
        {
            let id = id.as_str().and_then(|x| x.parse().ok());
            actions_done.insert(id.ok_or("a corporate action's id")?);
        }
        let mut dividends_due = BTreeMap::new();
        for (id, due) in kept
            .get("dividends_due")
            .and_then(|a| a.as_object())
            .ok_or("the kept state has no list of dividends")?
        {
            let date = due
                .get(0)
                .and_then(|x| x.as_str())
                .and_then(|x| x.parse().ok());
            let usd = due
                .get(1)
                .and_then(|x| x.as_str())
                .and_then(|x| x.parse().ok());
            match (id.parse(), date, usd) {
                (Ok(id), Some(date), Some(usd)) => {
                    dividends_due.insert(id, (date, usd));
                }
                _ => return Err("a dividend that is due".into()),
            }
        }
        let count = |i: usize| {
            kept.get("refused")
                .and_then(|r| r.get(i))
                .and_then(|n| n.as_u64())
                .and_then(|n| u32::try_from(n).ok())
                .unwrap_or(0)
        };
        Ok(Notes {
            last_session,
            peak_base,
            next_decision,
            snapshot,
            actions_done,
            dividends_due,
            values: kept.get("values").and_then(Values::from_kept),
            refused: Refused {
                session: kept
                    .get("refused")
                    .and_then(|r| r.get(0))
                    .and_then(|d| d.as_str())
                    .and_then(|d| d.parse().ok()),
                entries: count(1),
                costs: count(2),
            },
        })
    }
}

/// The kept state as JSON, refused when it is of another version.
fn kept_json(kept: &str) -> Result<serde_json::Value, String> {
    let kept: serde_json::Value =
        serde_json::from_str(kept).map_err(|e| format!("the kept state: {e}"))?;
    if kept.get("v").and_then(|v| v.as_u64()) != Some(KEPT_VERSION) {
        return Err("the kept state is of another version".into());
    }
    Ok(kept)
}

fn sym_strings(s: &BTreeSet<Symbol>) -> Vec<String> {
    s.iter().map(|x| x.as_str().to_string()).collect()
}

fn exit_reason_for(rule: &str) -> ExitReason {
    match rule {
        "MAX_HOLDING_DAYS" => ExitReason::MaxHold,
        "END_OF_DAY_FLATTEN" => ExitReason::Cutoff,
        _ => ExitReason::Risk,
    }
}

impl<A: Advisor> Engine<A, SimVenue> {
    /// A new engine for a new Virtual account: its starting capital deposited, the bot started and checked, and
    /// waiting in Starting until every check an entry needs is fresh and up.
    pub fn new(
        settings: Settings,
        advisor: A,
        now: DateTime<Utc>,
        mono: Millis,
    ) -> Result<Engine<A>, String> {
        let desk = Desk::new(
            settings.account,
            settings.bot,
            settings.limits.clone(),
            settings.starting_cad,
            now,
        )
        .map_err(|e| e.to_string())?;
        Engine::on(settings, advisor, now, mono, desk)
    }

    /// The engine of a Virtual account taken back at a start (Stage 5, B54 part 2), from what [`Restored::read`]
    /// made of its books. Cash, positions, the journal and the last daily snapshot are as they were, and each
    /// position has its target and stop placed again. What isn't taken back: an entry that was still working,
    /// each strategy's own memory of the session's bars, and the worst and best prices an open trade had seen.
    pub fn restore(
        settings: Settings,
        advisor: A,
        now: DateTime<Utc>,
        mono: Millis,
        restored: Restored,
    ) -> Result<Engine<A>, String> {
        let mut e = Engine::on(settings, advisor, now, mono, restored.desk)?;
        e.take_notes(restored.notes);
        e.after_desk();
        Ok(e)
    }
}

/// One check of a broker account with its broker, and when it ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    pub at: DateTime<Utc>,
    pub round: Round,
}

impl<A: Advisor, V: Venue> Engine<A, V> {
    /// The health board's name for this engine's environment.
    pub const HENV: HealthEnv = match V::ENV {
        Env::Virtual => HealthEnv::Virtual,
        Env::Paper => HealthEnv::Paper,
        Env::Live => HealthEnv::Live,
    };

    fn take_notes(&mut self, n: Notes) {
        self.last_session = n.last_session;
        self.peak_base = n.peak_base;
        self.next_decision = n.next_decision;
        self.snapshots.extend(n.snapshot);
        self.actions_done = n.actions_done;
        self.dividends_due = n.dividends_due;
        self.refused = n.refused;
        // The account is worth what the run before this one last said, until prices come in. Notes from
        // before the values were kept have the last fill's or conversion's rate instead.
        let values = n.values.or_else(|| {
            let ledger = self.desk.ledger();
            let fill = ledger.executions().last().map(|x| (x.at, x.usd_cad));
            let fx = ledger.conversions().last().map(|c| (c.at, c.rate));
            let (_, rate) = fill.into_iter().chain(fx).max_by_key(|(at, _)| *at)?;
            Some(Values {
                usd_cad: (rate, rate),
                marks: BTreeMap::new(),
            })
        });
        if let Some(v) = &values {
            self.usd_cad = v.usd_cad;
            self.desk.set_fx(v.usd_cad.0, v.usd_cad.1);
            for (s, p) in &v.marks {
                self.desk.value_at(s, *p);
            }
        }
        self.values = values;
    }

    /// The daily balances put right at this start: each day's equity as it was saved and as it is now. The rows
    /// themselves are the service's to save.
    pub fn balances_corrected(&mut self, days: &[(NaiveDate, Decimal, Decimal)]) {
        let (Some(first), Some((last, was, is))) = (days.first(), days.last()) else {
            return;
        };
        let four = |x: &Decimal| x.round_dp(4).to_string();
        let changes: serde_json::Map<String, serde_json::Value> = days
            .iter()
            .map(|(d, was, is)| (d.to_string(), json!({ "from": four(was), "to": four(is) })))
            .collect();
        let e = Event::new(Actor::System, "BALANCES_CORRECTED")
            .env(Self::HENV)
            .details(&json!({
                "why": "saved again after the close without the exchange rate or the closing prices",
                "equity_cad": changes,
            }));
        self.record(e);
        let which = match days.len() {
            1 => format!("the balance of {last} was"),
            n => format!("{n} daily balances from {} to {last} were", first.0),
        };
        self.alerts.push(format!(
            "Balances: {which} saved wrong, without the USD.CAD rate or the closing prices, when the service started \
             again after the close. That is put right now: {last} is CAD {:.2}, not {:.2}. The audit log has each \
             day's figure before and after.",
            is.round_dp(2),
            was.round_dp(2),
        ));
    }

    /// Keeps the rate and the held stocks' prices for the next start.
    fn keep_values(&mut self) {
        self.values = Some(Values {
            usd_cad: self.usd_cad,
            marks: self.desk.ledger().held_marks(),
        });
        self.values_at = Some(self.now);
    }

    /// An engine for a broker account taken back at a start (the Paper desk stage). `desk` is a new desk on the
    /// account's books as the database has them, `kept` what [`Engine::kept`] gave with the last step that was
    /// saved, and `open` every order the books hold as not ended ([`Desk::restore_broker`]). Nothing is placed
    /// again, and nothing is half taken back: an error leaves no engine.
    ///
    /// The bot starts as on any start, and spends nothing until its first check with the broker has run.
    pub async fn take_back(
        settings: Settings<V::Env>,
        advisor: A,
        now: DateTime<Utc>,
        mono: Millis,
        desk: Desk<V>,
        kept: &str,
        open: Vec<crate::desk::OpenOrder<V::Env>>,
    ) -> Result<Engine<A, V>, String> {
        let kept = kept_json(kept)?;
        if let Err(problems) = desk.ledger().check() {
            return Err(problems.join("; "));
        }
        let notes = Notes::read(&kept)?;
        let desk = desk
            .restore_broker(kept.get("desk").ok_or("the kept state has no desk")?, open)
            .await?;
        let mut e = Engine::on(settings, advisor, now, mono, desk)?;
        e.take_notes(notes);
        e.after_desk();
        Ok(e)
    }

    /// What the engine knows that the account's books don't hold, for [`Engine::restore`]. It changes only when a
    /// position, a stop, the day's entries or the daily snapshot does, and every [`VALUES_EVERY`] with the rate and
    /// prices, so it is saved with the step that changed it.
    pub fn kept(&self) -> String {
        let dividends: serde_json::Map<String, serde_json::Value> = self
            .dividends_due
            .iter()
            .map(|(id, (date, usd))| (id.to_string(), json!([date.to_string(), usd.to_string()])))
            .collect();
        json!({
            "v": KEPT_VERSION,
            "desk": self.desk.kept(),
            "last_session": self.last_session.map(|d| d.to_string()),
            "peak_base": self.peak_base.map(|d| d.to_string()),
            "next_decision": self.next_decision.to_string(),
            "snapshot": self.snapshots.last().map(snapshot::to_kept),
            "actions_done": self.actions_done.iter().map(|a| a.to_string()).collect::<Vec<_>>(),
            "dividends_due": dividends,
            "values": self.values.as_ref().map(Values::to_kept),
            "refused": [self.refused.session.map(|d| d.to_string()), self.refused.entries, self.refused.costs],
        })
        .to_string()
    }

    /// An engine for the account `desk` trades: the bot started and checked, and waiting in Starting until every
    /// check an entry needs is fresh and up.
    pub fn on(
        settings: Settings<V::Env>,
        advisor: A,
        now: DateTime<Utc>,
        mono: Millis,
        desk: Desk<V>,
    ) -> Result<Engine<A, V>, String> {
        let catalogue = settings.strategies.clone();
        let system = system_prompt(&catalogue);
        let spend = SpendCounter::new(settings.budget, now, settings.spent_this_month_usd);
        let mut e = Engine {
            settings,
            calendar: Calendar::nyse(),
            desk,
            bot: Bot::new(),
            monitor: Monitor::new(),
            audit: Chain::new(),
            next_audit_id: 0,
            advisor,
            spend,
            catalogue,
            system,
            approvals: Vec::new(),
            approved_since_last_call: BTreeSet::new(),
            ranked_since_last_call: BTreeSet::new(),
            last_event_call: None,
            earnings: BTreeMap::new(),
            actions: Vec::new(),
            dividends_due: BTreeMap::new(),
            actions_done: BTreeSet::new(),
            today: None,
            last_session: None,
            snapshots: Vec::new(),
            reports: Vec::new(),
            calls: Vec::new(),
            candidates: Candidates::default(),
            picks_tried: None,
            picked: Vec::new(),
            alerts: Vec::new(),
            journal: Vec::new(),
            next_decision: 0,
            now,
            mono,
            last_reconcile: None,
            timetable: Timetable::new(),
            reconciler: Reconciler::new(),
            rounds: Vec::new(),
            yours: BTreeMap::new(),
            take_cash: None,
            halted: false,
            halt_line: None,
            ready_once: false,
            held_by: Vec::new(),
            entries_were_open: None,
            usd_cad: (Decimal::ONE, Decimal::ONE),
            fx_at: None,
            values: None,
            values_at: None,
            refused: Refused::default(),
            market_unknown: false,
            starting: None,
            cash_plan_usd: Decimal::ZERO,
            morning: cashplan::Morning::default(),
            last_cash: None,
            peak_base: None,
            next_sim: None,
        };
        e.record(Event::new(Actor::System, "START"));
        e.bot.apply(Command::Start).map_err(|r| r.to_string())?;
        let checks = e.desk.ledger().check();
        let c = if checks.is_ok() {
            Command::ChecksPassed
        } else {
            Command::ChecksFailed
        };
        e.bot.apply(c).map_err(|r| r.to_string())?;
        if let Err(problems) = checks {
            return Err(problems.join("; "));
        }
        Ok(e)
    }

    // ------------------------------------------------------------------ what the engine shows

    pub fn bot(&self) -> &Bot {
        &self.bot
    }

    /// What one of the engine's own checks last found, and when on the monotonic clock: the account's actor
    /// (Doc 10, 10.5) and the reconciliation, for the health page.
    pub fn health_of(&self, check: Check) -> Option<(Status, Millis)> {
        self.monitor.last(check)
    }

    /// Why the bot takes no entries, for the log: each trigger it holds, with the failing checks where a check
    /// raised it. Empty while none is held.
    pub fn held_by(&self) -> Vec<String> {
        self.bot
            .triggers()
            .iter()
            .map(|t| {
                let code = t.code();
                self.held_by
                    .iter()
                    .find(|h| h.split(" (").next() == Some(code))
                    .cloned()
                    .unwrap_or_else(|| match (t, self.account_status()) {
                        (Trigger::ActorFault, Status::Down(m)) => format!("{code} ({m})"),
                        _ => code.to_string(),
                    })
            })
            .collect()
    }

    pub fn desk(&self) -> &Desk<V> {
        &self.desk
    }

    pub fn audit(&self) -> &Chain {
        &self.audit
    }

    pub fn snapshots(&self) -> &[Snapshot] {
        &self.snapshots
    }

    pub fn reports(&self) -> &[DayReport] {
        &self.reports
    }

    pub fn calls(&self) -> &[CallRecord] {
        &self.calls
    }

    /// Each checked picks answer so far, oldest first: the service keeps the verdicts and approves the picks.
    pub fn picked(&self) -> &[Picked] {
        &self.picked
    }

    /// The day's suggestions Claude may judge, and whether the environment's Settings let it (V004).
    pub fn set_candidates(&mut self, c: Candidates) {
        self.candidates = c;
    }

    pub fn alerts(&self) -> &[String] {
        &self.alerts
    }

    /// Everything the desk did, in order.
    pub fn journal(&self) -> &[Note] {
        &self.journal
    }

    pub fn monitor(&self) -> &Monitor {
        &self.monitor
    }

    /// The stocks watched today: an approval in force monitors them.
    pub fn approved(&self) -> BTreeSet<Symbol> {
        watched_and_traded(&self.approvals, self.trading_day()).0
    }

    /// The stocks traded today: an approval in force lets the bot trade them. Every other stock is never entered.
    pub fn tradeable(&self) -> BTreeSet<Symbol> {
        watched_and_traded(&self.approvals, self.trading_day()).1
    }

    /// The session the engine works on, else New York's date now.
    fn trading_day(&self) -> NaiveDate {
        self.today
            .as_ref()
            .map(|t| t.session.date)
            .unwrap_or_else(|| self.calendar.exchange_date(self.now))
    }

    /// Whether the stock reports before the next session's open; `None` when no date is known (Doc 5, 5.8).
    pub fn earnings_before_next_open(&self, s: &Symbol) -> Option<bool> {
        let r = self.earnings.get(s)?;
        calendar::earnings::before_next_open(&self.calendar, self.trading_day(), r)
    }

    /// Trading days to the stock's next earnings, -1 when none is known (Doc 6's earn_days).
    pub fn earn_days(&self, s: &Symbol) -> i64 {
        self.earnings
            .get(s)
            .and_then(|r| {
                calendar::earnings::trading_days_to(&self.calendar, self.trading_day(), r)
            })
            .map_or(-1, i64::from)
    }

    /// The times of the session the engine is working on, None on a day with no session.
    pub fn day_plan(&self) -> Option<&calendar::DayPlan> {
        self.today.as_ref().map(|t| t.schedule.plan())
    }

    // ------------------------------------------------------------------ what the caller tells it

    /// Every call brings the time. The account's actor runs inside the engine, so it answers its ping (Doc 10,
    /// 10.5) at every call: healthy unless it has faulted and you haven't resolved it.
    fn clock(&mut self, now: DateTime<Utc>, mono: Millis) {
        self.now = self.now.max(now);
        self.mono = self.mono.max(mono);
        let status = self.account_status();
        self.monitor
            .report(Check::Account(Self::HENV), status, self.mono);
    }

    /// A health check's report (Doc 10, 10.5).
    pub fn report(&mut self, check: Check, status: Status, mono: Millis) {
        self.mono = self.mono.max(mono);
        self.monitor.report(check, status, mono);
    }

    pub fn report_disk(&mut self, free_pct: Decimal, mono: Millis) {
        self.mono = self.mono.max(mono);
        self.monitor.report_disk(free_pct, mono);
    }

    pub fn report_skew(&mut self, skew_ms: u64, mono: Millis) {
        self.mono = self.mono.max(mono);
        self.monitor.report_skew(skew_ms, mono);
    }

    /// Earlier sessions for a stock, from the market data store: daily bars, oldest first, and each session's
    /// 1-minute volumes.
    pub fn seed_history(
        &mut self,
        s: &Symbol,
        daily: Vec<domain::Bar>,
        volumes: Vec<Vec<Decimal>>,
    ) {
        self.desk.seed_history(s, daily, volumes);
    }

    /// Live's arming (ENV-5), which the desk reads at every entry. A Live engine without it never enters.
    pub fn set_arming(&mut self, arming: tokio::sync::watch::Receiver<ops::arming::Arming>) {
        self.desk.set_arming(arming);
    }

    /// Where `day`'s wide search ranked each stock's six-month gain, in percent, 100 the strongest
    /// ([`Desk::set_strengths`]).
    pub fn set_strengths(&mut self, day: NaiveDate, strengths: BTreeMap<Symbol, Decimal>) {
        if day == self.trading_day() {
            self.ranked_since_last_call = self.approved();
            self.ranked_since_last_call
                .retain(|s| strengths.contains_key(s));
        }
        self.desk.set_strengths(day, strengths);
    }

    /// How many Live sessions are behind the account, for the first sessions' cap (Stage 5, B80). Said in the
    /// audit chain when the cap holds.
    pub fn set_sessions_behind(&mut self, sessions: u32, now: DateTime<Utc>) {
        self.now = self.now.max(now);
        let was = self.desk.first_sessions();
        self.desk.set_first_sessions(sessions);
        if self.desk.first_sessions() && !was {
            let l = self.desk.limits_in_force();
            let e = Event::new(Actor::System, "FIRST_SESSIONS_CAP")
                .env(Self::HENV)
                .details(&json!({
                    "sessions_behind": sessions,
                    "of": crate::desk::FIRST_SESSIONS,
                    "max_open_positions": l.max_open_positions,
                    "max_trades_per_day": l.max_trades_per_day,
                }));
            self.record(e);
        }
    }

    /// The limits in effect from now on: a change you made in Settings, once its time has come (Doc 7, 7.7). The
    /// change is in the audit chain, with what it was before.
    pub fn set_limits(&mut self, limits: Limits, now: DateTime<Utc>) {
        if limits == self.settings.limits {
            return;
        }
        self.now = self.now.max(now);
        let e = Event::new(Actor::User, "LIMITS_IN_EFFECT")
            .env(Self::HENV)
            .details(&json!({
                "before": format!("{:?}", self.settings.limits),
                "after": format!("{limits:?}"),
            }));
        self.settings.limits = limits.clone();
        self.desk.set_limits(limits);
        self.record(e);
    }

    /// The simulator's settings as they stand in Settings (Doc 9, 9.10). Outside a session, or before this run has
    /// booked anything, they apply at once; otherwise from the next session's open, so a session's fills are of one
    /// version. The same settings again change nothing.
    pub fn set_sim_model(&mut self, m: sim::model::Model) {
        if m == *self.desk.model() {
            // The settings in force saved again: the ones waiting are dropped, and the audit says so.
            if let Some(w) = self.next_sim.take() {
                let e = Event::new(Actor::User, "SIM_MODEL_WAIT_DROPPED")
                    .env(Self::HENV)
                    .details(&json!({ "version": w.version(), "in_force": self.sim_version() }));
                self.record(e);
            }
            return;
        }
        if self.next_sim.as_ref() == Some(&m) {
            return;
        }
        // Outside a session the settings split none, and nor do they before this run has booked anything (a start
        // takes the settings saved now): they are used at once. Otherwise they wait for the next open.
        let in_session = self
            .calendar
            .day(self.calendar.exchange_date(self.now))
            .ok()
            .and_then(|d| d.session())
            .is_some_and(|s| s.open <= self.now && self.now < s.close);
        if !in_session || self.desk.booked().is_empty() {
            self.next_sim = None;
            let when = if in_session {
                "nothing booked yet in this run"
            } else {
                "outside a session"
            };
            self.use_sim_model(m, when);
            return;
        }
        let e = Event::new(Actor::User, "SIM_MODEL_WAITING")
            .env(Self::HENV)
            .details(&json!({ "version": m.version(), "in_force": self.sim_version() }));
        self.record(e);
        self.next_sim = Some(m);
    }

    fn use_sim_model(&mut self, m: sim::model::Model, when: &str) {
        let e = Event::new(Actor::System, "SIM_MODEL_IN_FORCE")
            .env(Self::HENV)
            .details(&json!({ "version": m.version(), "was": self.sim_version(), "when": when }));
        self.desk.set_model(m);
        self.record(e);
    }

    /// The simulator's settings in force: Virtual's fills, or a broker account's shadow predictions.
    pub fn sim_model(&self) -> &sim::model::Model {
        self.desk.model()
    }

    /// Their version, for `trd.Execution.SimModelVersion` and `trd.SimShadow`.
    pub fn sim_version(&self) -> String {
        self.sim_model().version()
    }

    /// Today's USD.CAD: the mid for valuing USD, and the ask the automatic conversion pays.
    pub fn set_fx(&mut self, mid: Decimal, ask: Decimal) {
        self.usd_cad = (mid, ask);
        self.fx_at = Some(self.now);
        self.desk.set_fx(mid, ask);
    }

    // ------------------------------------------------------------------ the cash plan (Doc 5, 5.11; Doc 8, 8.10)

    /// The Settings amount: the USD the account should hold before the open. Zero turns the cash plan off.
    pub fn set_cash_plan(&mut self, usd: Decimal) {
        self.cash_plan_usd = usd.max(Decimal::ZERO);
    }

    pub fn cash_plan(&self) -> Decimal {
        self.cash_plan_usd
    }

    /// Whether the books hold a conversion the cash plan booked on this session's date.
    fn converted_on(&self, session: NaiveDate) -> bool {
        self.desk.ledger().conversions().iter().any(|c| {
            c.source == RateSource::BrokerFill && self.calendar.exchange_date(c.at) == session
        })
    }

    /// One step of the cash plan, at a broker: sends the morning's conversion when USD is needed, follows it
    /// (one re-price after 60 seconds, a cancel after 5 minutes or at 9:00), and books it when it has ended.
    async fn cash_plan_step(&mut self) {
        if !V::BROKER {
            return;
        }
        let date = self.calendar.exchange_date(self.now);
        let Some(open) = self
            .calendar
            .day(date)
            .ok()
            .and_then(|d| d.session().map(|s| s.open))
        else {
            return;
        };
        self.morning.for_session(date);
        if self.morning.settled {
            return;
        }
        let w = cashplan::window(open);
        let reference = cashplan::reference(date);
        match self.desk.venue().fx_order(&reference) {
            None => self.fx_send(date, &reference, w).await,
            Some(o) if !o.ended() => self.fx_follow(&reference, &o, w).await,
            Some(o) => self.fx_settle(date, &reference, o).await,
        }
    }

    /// The USD.CAD ask, if it is fresh enough to make a limit from.
    fn fx_ask(&self) -> Option<Decimal> {
        let ask = self.usd_cad.1;
        (ask > Decimal::ZERO
            && self
                .fx_at
                .is_some_and(|t| self.now - t <= cashplan::MAX_QUOTE_AGE))
        .then_some(ask)
    }

    /// No order yet today: sends one if the plan needs USD and everything it is sized from is known.
    async fn fx_send(&mut self, date: NaiveDate, reference: &str, w: cashplan::Window) {
        let amount = self.cash_plan_usd;
        if amount <= Decimal::ZERO || self.now < w.from {
            return;
        }
        if self.converted_on(date) {
            self.morning.settled = true;
            return;
        }
        // A try that failed is not made again at every tick.
        if !self.morning.read_due(self.now) {
            return;
        }
        let late = self.now > w.last_start;
        let now_ms = self.now.timestamp_millis();
        let cash = self
            .last_cash
            .filter(|c| (0..=cashplan::MAX_CASH_AGE_MS).contains(&(now_ms - c.at_ms)));
        let Some(cash) = cash else {
            // Nothing to size from. In the window a check with IBKR is asked for; after it, whether USD was
            // needed can't be known, so nothing is said.
            if late {
                self.morning.settled = true;
            } else {
                self.morning.read_at = Some(self.now);
                self.timetable.ask();
            }
            return;
        };
        let held = self.desk.ledger().cash(domain::Currency::Usd).min(cash.usd);
        let gap = (amount - held).min(amount).floor();
        if gap < cashplan::MIN_GAP_USD {
            return;
        }
        // USD is needed. What stands in the way, if anything.
        let triggers: Vec<&str> = self.bot.triggers().iter().map(|t| t.code()).collect();
        let ask = self.fx_ask();
        let blocked = if self.halted() {
            Some("the account is halted".to_string())
        } else if !triggers.is_empty() {
            Some(format!("the bot is held by {}", triggers.join(", ")))
        } else if cash.cad.is_none() {
            Some("IBKR reported no CAD balance".to_string())
        } else if ask.is_none() {
            Some("there is no USD.CAD quote under 60 seconds old".to_string())
        } else {
            None
        };
        if late {
            let why = blocked
                .or_else(|| self.morning.why.take())
                .unwrap_or_else(|| "the service wasn't ready before 8:55".to_string());
            // Said between 8:55 and the open only: a start later in the day doesn't bring the morning up again.
            if self.now < w.open && self.morning.first("late") {
                self.alerts.push(format!(
                    "Cash plan: the account holds USD {} and Settings asks for USD {}, but no USD.CAD order \
                     went this morning: {why}. Entries spend only the USD there is.",
                    held.round_dp(2).normalize(),
                    amount.normalize()
                ));
                let e = Event::new(Actor::System, "FX_ORDER_NOT_SENT")
                    .env(Self::HENV)
                    .details(&json!({ "reference": reference, "why": why, "usd_held": held.to_string() }));
                self.record(e);
            }
            self.morning.settled = true;
            return;
        }
        if let Some(why) = blocked {
            self.morning.why = Some(why);
            return;
        }
        let (Some(ask), Some(cad)) = (ask, cash.cad) else {
            return;
        };
        let tick = match self.morning.tick {
            Some(t) => t,
            None => match self.desk.venue_mut().fx_tick().await {
                Ok(t) => {
                    self.morning.tick = Some(t);
                    t
                }
                Err(e) => {
                    self.morning.read_at = Some(self.now);
                    self.morning.why = Some(format!("IBKR didn't give USD.CAD's tick ({e})"));
                    return;
                }
            },
        };
        let Some(limit) = broker_ibkr::fx::limit_from_ask(ask, tick) else {
            return;
        };
        let usd = match cashplan::size(amount, held, cad, limit) {
            cashplan::Size::Buy(usd) => usd,
            cashplan::Size::NoCad { gap, affordable } => {
                if self.morning.first("no cad") {
                    self.alerts.push(format!(
                        "Cash plan: the account is USD {gap} short of the USD {} in Settings, and the CAD {} at \
                         IBKR pays for only USD {affordable}, so no USD.CAD order went.",
                        amount.normalize(),
                        cad.round_dp(2).normalize()
                    ));
                }
                self.morning.settled = true;
                return;
            }
            cashplan::Size::Off | cashplan::Size::Enough => return,
        };
        match self
            .desk
            .venue_mut()
            .fx_submit(reference, usd, limit, tick)
            .await
        {
            Ok(()) => {
                self.morning.since = Some(self.now);
                self.morning.read_at = Some(self.now);
                self.morning.why = None;
                self.desk.cash_in_flight();
                let e = Event::new(Actor::System, "FX_ORDER_SENT")
                    .env(Self::HENV)
                    .details(&json!({
                        "reference": reference,
                        "usd": usd.to_string(),
                        "limit_cad_per_usd": limit.to_string(),
                        "ask": ask.to_string(),
                        "tick": tick.to_string(),
                        "usd_held": held.to_string(),
                        "cad_at_ibkr": cad.to_string(),
                        "settings_usd": amount.to_string(),
                    }));
                self.record(e);
            }
            Err(e) => {
                self.morning.read_at = Some(self.now);
                self.morning.why = Some(format!("IBKR's adapter didn't send it ({e})"));
            }
        }
    }

    /// The order is working: one re-price after 60 seconds, a cancel after 5 minutes or at 9:00.
    async fn fx_follow(&mut self, reference: &str, o: &FxOrder, w: cashplan::Window) {
        self.desk.cash_in_flight();
        let since = match self.morning.since {
            Some(t) => t,
            None => {
                // Found working after a restart: whether it was re-priced can't be known, so it isn't again.
                self.morning.since = Some(self.now);
                self.morning.repriced = true;
                self.now
            }
        };
        let due = self.morning.read_due(self.now);
        if self.morning.cancel_asked || o.cancel_asked {
            // Cancelled when IBKR says so.
            if due {
                self.morning.read_at = Some(self.now);
                let _ = self.desk.venue_mut().fx_refresh().await;
            }
            return;
        }
        if self.now >= w.end || self.now - since >= cashplan::CANCEL_AFTER {
            if !due && self.morning.cancel_failed {
                return;
            }
            self.morning.read_at = Some(self.now);
            match self.desk.venue_mut().fx_cancel(reference).await {
                Ok(()) => {
                    self.morning.cancel_asked = true;
                    let (filled, ordered) = (o.filled_usd(), o.usd.unwrap_or_default());
                    self.alerts.push(format!(
                        "Cash plan: the USD.CAD order didn't fill in time and was cancelled. USD {} of USD {} \
                         was bought at up to {} CAD. Entries spend only the USD there is.",
                        filled.normalize(),
                        ordered.normalize(),
                        o.limit.unwrap_or_default().normalize()
                    ));
                    let e = Event::new(Actor::System, "FX_ORDER_CANCELLED")
                        .env(Self::HENV)
                        .details(&json!({
                            "reference": reference,
                            "usd": ordered.to_string(),
                            "filled_usd": filled.to_string(),
                        }));
                    self.record(e);
                }
                Err(e) => {
                    self.morning.cancel_failed = true;
                    if self.morning.first("cancel failed") {
                        self.alerts.push(format!(
                            "Cash plan: the USD.CAD order should be cancelled and the cancel didn't go ({e}). It \
                             is tried again; the order is a Day order and ends by itself at IBKR."
                        ));
                    }
                }
            }
            return;
        }
        if !self.morning.repriced && self.now - since >= cashplan::REPRICE_AFTER {
            // Once, whether or not the price moved.
            self.morning.repriced = true;
            let limit = match (self.fx_ask(), self.morning.tick) {
                (Some(ask), Some(tick)) => {
                    broker_ibkr::fx::limit_from_ask(ask, tick).map(|l| (l, tick))
                }
                _ => None,
            };
            if let Some((limit, tick)) = limit
                && Some(limit) != o.limit
            {
                match self
                    .desk
                    .venue_mut()
                    .fx_reprice(reference, limit, tick)
                    .await
                {
                    Ok(()) => {
                        let e = Event::new(Actor::System, "FX_ORDER_REPRICED")
                            .env(Self::HENV)
                            .details(&json!({
                                "reference": reference,
                                "from": o.limit.map(|l| l.to_string()),
                                "to": limit.to_string(),
                            }));
                        self.record(e);
                    }
                    Err(e) => self.alerts.push(format!(
                        "Cash plan: the USD.CAD order's new price didn't go ({e}). It stays at its first price."
                    )),
                }
            }
            return;
        }
        if due {
            self.morning.read_at = Some(self.now);
            let _ = self.desk.venue_mut().fx_refresh().await;
        }
    }

    /// The order has ended: what it bought is booked, once, with its commission.
    async fn fx_settle(&mut self, date: NaiveDate, reference: &str, mut o: FxOrder) {
        if self.converted_on(date) {
            self.morning.settled = true;
            return;
        }
        let ended_at = match self.morning.ended_at {
            Some(t) => t,
            None => {
                // The lists once more, so no fill the stream lost is left out.
                self.morning.ended_at = Some(self.now);
                self.morning.read_at = Some(self.now);
                let _ = self.desk.venue_mut().fx_refresh().await;
                o = self.desk.venue().fx_order(reference).unwrap_or(o);
                self.now
            }
        };
        let usd = o.filled_usd();
        if usd <= Decimal::ZERO {
            self.morning.settled = true;
            // A cancel said so already.
            if !self.morning.cancel_asked {
                self.alerts.push(format!(
                    "Cash plan: the USD.CAD order ended with nothing bought{}. Entries spend only the USD there is.",
                    o.rejected
                        .as_ref()
                        .map(|r| format!(" (IBKR: {r})"))
                        .unwrap_or_default()
                ));
            }
            let e = Event::new(Actor::System, "FX_ORDER_ENDED")
                .env(Self::HENV)
                .details(
                    &json!({ "reference": reference, "filled_usd": "0", "rejected": o.rejected }),
                );
            self.record(e);
            return;
        }
        self.desk.cash_in_flight();
        if !o.commissions_in() && self.now - ended_at < cashplan::COMMISSION_WAIT {
            if self.morning.read_due(self.now) {
                self.morning.read_at = Some(self.now);
                let _ = self.desk.venue_mut().fx_refresh().await;
            }
            return;
        }
        let cad = o.paid_cad();
        let (fee, fee_currency, estimated) = cashplan::commission(&o);
        self.morning.settled = true;
        match self.desk.book_conversion(execution::ledger::BrokerConversion {
            usd,
            cad,
            fee,
            fee_currency,
            at: self.now,
        }) {
            Ok(_) => {
                let rate = (cad / usd).round_dp(5);
                self.alerts.push(format!(
                    "Cash plan: bought USD {} for CAD {:.2} ({} CAD for one USD), commission {} {:.2}{}.",
                    usd.normalize(),
                    cad.round_dp(2),
                    rate.normalize(),
                    fee_currency.as_str(),
                    fee.round_dp(2),
                    if estimated {
                        " (estimated: IBKR hasn't reported it)"
                    } else {
                        ""
                    }
                ));
                let e = Event::new(Actor::System, "FX_CONVERTED")
                    .env(Self::HENV)
                    .details(&json!({
                        "reference": reference,
                        "usd": usd.to_string(),
                        "cad": cad.to_string(),
                        "cad_per_usd": rate.to_string(),
                        "commission": fee.to_string(),
                        "commission_currency": fee_currency.as_str(),
                        "commission_estimated": estimated,
                        "fills": o.fills.len(),
                    }));
                self.record(e);
            }
            Err(e) => self.alerts.push(format!(
                "Cash plan: USD {} was bought at IBKR and couldn't be booked ({e}). The account's check will \
                 show the cash difference; \"take IBKR's figure\" on the Reconciliation page books it.",
                usd.normalize()
            )),
        }
    }

    /// Your standing approval of stocks to watch and trade (Doc 5, 5.1). It carries over from day to day.
    pub fn approve(&mut self, symbols: &[Symbol], now: DateTime<Utc>) {
        let mut all = self.approvals.clone();
        for s in symbols {
            if !all
                .iter()
                .any(|a| &a.symbol == s && a.day.is_none() && a.can_trade)
            {
                all.push(Approval::standing(s.clone()));
            }
        }
        self.set_universe(all, now);
    }

    /// Every approval in force, as `trd.UniverseEntry` holds them after you approve, change or revoke one (UNI-3,
    /// UNI-4). A stock that is no longer traded gets no new entries; its open position is still managed to its exit.
    pub fn set_universe(&mut self, approvals: Vec<Approval>, now: DateTime<Utc>) {
        self.now = self.now.max(now);
        let day = self.trading_day();
        let (was_watched, was_traded) = watched_and_traded(&self.approvals, day);
        let (watched, traded) = watched_and_traded(&approvals, day);
        self.approvals = approvals;
        for s in watched.union(&was_watched) {
            let (before, after) = (
                (was_watched.contains(s), was_traded.contains(s)),
                (watched.contains(s), traded.contains(s)),
            );
            if before == after {
                continue;
            }
            let action = match (before.0, after.0) {
                (false, true) => "APPROVE_STOCK",
                (true, false) => "REVOKE_STOCK",
                _ => "CHANGE_STOCK",
            };
            if after.0 && !before.0 {
                self.approved_since_last_call.insert(s.clone());
            }
            let e = Event::new(Actor::User, action).env(Self::HENV).details(
                &json!({ "symbol": s.as_str(), "canMonitor": after.0, "canTrade": after.1 }),
            );
            self.record(e);
        }
    }

    /// A stock's earnings dates, as `ref.EarningsEvent` keeps them: the feed's and yours (Doc 8, 8.11).
    pub fn set_earnings(&mut self, s: &Symbol, releases: Vec<Release>) {
        self.earnings.insert(s.clone(), releases);
    }

    /// The corporate actions you entered (Doc 9, 9.7).
    pub fn set_corporate_actions(&mut self, actions: Vec<CorporateAction>) {
        self.actions = actions;
    }

    /// You checked a held stock's gap at the open (Doc 9, 9.7): its entries start again.
    pub fn confirm_gap(&mut self, s: &Symbol, now: DateTime<Utc>) -> bool {
        self.now = self.now.max(now);
        let cleared = self.desk.clear_block(s, crate::desk::Block::Gap);
        if cleared {
            let e = Event::new(Actor::User, "GAP_CONFIRMED")
                .env(Self::HENV)
                .details(&json!({ "symbol": s.as_str() }));
            self.record(e);
        }
        cleared
    }

    /// Reads the service's halts from now on: while one covers Virtual, no entry goes, from the moment it applies.
    /// [`Engine::halt`] still has to run, to cancel the entries working and write the rows; the driver does that.
    pub fn follow_halts(&mut self, line: tokio::sync::watch::Receiver<ops::halts::HaltSet>) {
        self.halt_line = Some(line);
    }

    /// Whether the engine is halted: by [`Engine::halt`], or by a halt on the line it follows.
    pub fn halted(&self) -> bool {
        self.halted || self.line_halted()
    }

    fn line_halted(&self) -> bool {
        self.halt_line
            .as_ref()
            .is_some_and(|l| l.borrow().halted(Self::HENV))
    }

    /// The emergency stop (RISK-4): no entries, working entries cancelled, stops and exits carry on.
    pub async fn halt(&mut self, actor: Actor, now: DateTime<Utc>, mono: Millis) {
        self.clock(now, mono);
        self.halted = true;
        self.bot.raise(Trigger::Halt);
        let cancelled = self.desk.halt().await;
        let e = Event::new(actor, "HALT")
            .env(Self::HENV)
            .details(&json!({ "entries_cancelled": cancelled.len() }));
        self.record(e);
        self.after_desk();
        self.entries_audit();
    }

    /// You resolve a trigger that needs you (Doc 5, 5.3). The bot comes back Paused; [`Engine::resume`] runs it.
    /// An account fault is resolved only after a clean reconciliation.
    pub async fn resolve(
        &mut self,
        t: Trigger,
        now: DateTime<Utc>,
        mono: Millis,
    ) -> Result<(), String> {
        self.clock(now, mono);
        if t.clears_by_itself() {
            return Err(format!("{} clears by itself", t.code()));
        }
        if !self.bot.triggers().contains(&t) {
            return Err(format!("{} is not raised", t.code()));
        }
        if matches!(t, Trigger::ActorFault | Trigger::ReconMismatch) {
            let differences = self.reconcile().await;
            if !differences.is_empty() {
                return Err(format!(
                    "the reconciliation still differs: {}",
                    differences.join("; ")
                ));
            }
            self.monitor
                .report(Check::Account(Self::HENV), Status::Healthy, self.mono);
        }
        if t == Trigger::Halt {
            self.halted = false;
            self.desk.resume();
        }
        self.bot.resolve(t);
        let e = Event::new(Actor::User, "TRIGGER_RESOLVED")
            .env(Self::HENV)
            .details(&json!({ "trigger": t.code() }));
        self.record(e);
        if t == Trigger::Drawdown {
            // A new drawdown period from today's trading equity, or the limit would block again at once (Doc 7).
            let f = self.figures();
            self.peak_base = Some(f.trading_equity_cad - f.flows_cad);
            let e = Event::new(Actor::User, "DRAWDOWN_PERIOD_RESET")
                .env(Self::HENV)
                .details(&json!({
                    "trading_equity_cad": f.trading_equity_cad.round_dp(2).to_string(),
                    "previous_peak_cad": f.high_water_mark_cad.round_dp(2).to_string(),
                }));
            self.record(e);
        }
        self.entries_audit();
        Ok(())
    }

    /// A hold cleared from the dashboard's panel (Doc 5, 5.3): the trigger is resolved and the bot runs again,
    /// unless another trigger still holds it. Only the triggers with no screen of their own are taken here. A
    /// refusal, such as an account fault whose reconciliation still differs, is audited and told to you, and
    /// nothing changes.
    pub async fn clear_hold(
        &mut self,
        t: Trigger,
        by: &str,
        now: DateTime<Utc>,
        mono: Millis,
    ) -> Result<(), String> {
        let done = if t.cleared_on_dashboard() {
            self.resolve(t, now, mono).await
        } else {
            Err(format!("{} isn't cleared from the hold panel", t.code()))
        };
        match done {
            Ok(()) => {
                if self.bot.state() == State::Paused {
                    let _ = self.resume(now);
                }
                Ok(())
            }
            Err(why) => {
                let e = Event::new(Actor::User, "HOLD_CLEAR_REFUSED")
                    .env(Self::HENV)
                    .details(&json!({ "trigger": t.code(), "by": by, "why": why }));
                self.record(e);
                self.alerts
                    .push(format!("{} couldn't be cleared: {why}", t.code()));
                Err(why)
            }
        }
    }

    /// Paused to Running.
    pub fn resume(&mut self, now: DateTime<Utc>) -> Result<(), String> {
        self.now = self.now.max(now);
        self.bot.apply(Command::Resume).map_err(|r| r.to_string())?;
        self.record(Event::new(Actor::User, "RESUME").env(Self::HENV));
        self.entries_audit();
        Ok(())
    }

    /// A normal stop: positions keep their stops and targets at the simulator (Doc 5, 5.2).
    pub fn shutdown(&mut self, now: DateTime<Utc>) {
        self.now = self.now.max(now);
        if self.bot.apply(Command::Stop).is_ok() {
            self.record(Event::new(Actor::System, "STOP"));
        }
    }

    // ------------------------------------------------------------------ time and market data

    /// The clock moves on: due events run, the account is reconciled when it is time, and the triggers follow
    /// the checks.
    pub async fn tick(&mut self, now: DateTime<Utc>, mono: Millis) {
        self.clock(now, mono);
        self.ensure_today();
        if V::BROKER {
            // What IBKR has said since the last look, then the check with IBKR when one is due.
            self.desk.pump().await;
            self.after_desk();
            // A stop IBKR hasn't confirmed within 10 seconds of its fill (ORD-5).
            let cx = self.context();
            self.desk.watch_stops(&cx).await;
            self.after_desk();
            for f in self.desk.venue_mut().take_faults() {
                self.alerts.push(format!(
                    "The shadow simulator couldn't follow an order: {f}"
                ));
            }
            self.broker_check().await;
            self.cash_plan_step().await;
        }
        // Every 5 minutes, and at once while a trigger waits for a clean reconciliation after an outage.
        let waiting = [
            Trigger::Database,
            Trigger::Gateway,
            Trigger::Unchecked,
            Trigger::TimeJump,
        ]
        .iter()
        .any(|t| self.bot.triggers().contains(t));
        if !V::BROKER
            && (waiting
                || self
                    .last_reconcile
                    .is_none_or(|t| self.mono.saturating_sub(t) >= RECONCILE_EVERY_MS))
        {
            self.reconcile_and_report(false).await;
        }
        self.health().await;
        let due = match self.today.as_mut() {
            Some(t) => t.schedule.due(self.now),
            None => Vec::new(),
        };
        for d in due {
            match d {
                Due::Run { event, at, late } => {
                    if late {
                        self.alerts.push(format!(
                            "{} ran late: due at {at}, run at {}",
                            event.code(),
                            self.now
                        ));
                    }
                    if event == DayEvent::Morning && self.starting() {
                        // The stops are checked at once all the same; Claude is asked below.
                        self.desk.check_stops().await;
                        self.after_desk();
                        if let Some(t) = self.today.as_mut() {
                            t.morning_waits = Some(at);
                        }
                    } else {
                        self.run(event, at).await;
                    }
                }
                Due::Skipped { event, at } => {
                    self.alerts.push(format!(
                        "{} due at {at} was skipped: too late to run",
                        event.code()
                    ));
                }
            }
            self.health().await;
        }
        self.pick().await;
        self.waiting_morning().await;
        self.event_call().await;
        self.limits_check();
        self.entries_audit();
        if self.fx_at.is_some() && self.values_at.is_none_or(|t| self.now - t >= VALUES_EVERY) {
            self.keep_values();
        }
    }

    /// A closed 1-minute bar.
    pub async fn bar(&mut self, bar: &domain::Bar, now: DateTime<Utc>, mono: Millis) {
        self.clock(now, mono);
        if self.today.is_none() {
            return;
        }
        self.health().await;
        self.missed_split(bar);
        let cx = self.context();
        self.desk.bar(bar, &cx).await;
        self.after_desk();
        self.limits_check();
        self.entries_audit();
    }

    pub async fn quote(&mut self, q: &domain::Quote, now: DateTime<Utc>, mono: Millis) {
        self.clock(now, mono);
        if self.today.is_none() {
            return;
        }
        let cx = self.context();
        self.desk.quote(q, &cx).await;
        self.after_desk();
    }

    /// One stock's prices went stale: its entries stop until two fresh bars in a row (Doc 5, 5.3).
    pub fn stale(&mut self, s: &Symbol) {
        self.desk.mark_stale(s);
    }

    // ------------------------------------------------------------------ the day

    fn ensure_today(&mut self) {
        let date = self.calendar.exchange_date(self.now);
        if self.today.as_ref().is_some_and(|t| t.session.date >= date) {
            return;
        }
        if self.today.as_ref().is_some_and(|t| !t.schedule.is_done()) {
            // Yesterday's after-close window runs until today's scanner.
            return;
        }
        let Ok(day) = self.calendar.day(date) else {
            self.today = None;
            return;
        };
        let Some(session) = day.session().cloned() else {
            self.today = None;
            return;
        };
        let Ok(next) = self.calendar.next_session(date).cloned() else {
            self.today = None;
            return;
        };
        let plan = session.plan(&self.settings.times);
        let next_plan = next.plan(&self.settings.times);
        let break_after = (next.date - date).num_days() > 1;
        self.today = Some(Today {
            schedule: DaySchedule::new(date, &plan, next_plan.scanner),
            last_session: self.calendar.previous_session(date).ok().map(|s| s.date),
            session,
            break_after,
            exits_after_first_bar: Vec::new(),
            marks: BTreeMap::new(),
            morning_done: false,
            hold_exit_done: false,
            picks_open: false,
            morning_waits: None,
            first_bar_closed: false,
        });
    }

    async fn run(&mut self, event: DayEvent, at: DateTime<Utc>) {
        match event {
            DayEvent::Scanner => {}
            DayEvent::Approvals => {
                if let Some(t) = self.today.as_mut() {
                    t.picks_open = true;
                }
                self.pick().await;
            }
            DayEvent::Morning => {
                // A list that came late is judged first, so its picks wait only for the database.
                if let Some(t) = self.today.as_mut() {
                    t.picks_open = true;
                }
                self.pick().await;
                self.morning().await;
                if let Some(t) = self.today.as_mut() {
                    t.morning_done = true;
                }
                if self.today.as_ref().is_some_and(|t| t.first_bar_closed) {
                    self.morning_exits().await;
                }
            }
            DayEvent::Open => self.open(at).await,
            DayEvent::FirstBarClose => {
                if let Some(t) = self.today.as_mut() {
                    t.first_bar_closed = true;
                }
                self.morning_exits().await;
            }
            DayEvent::Hourly(_) => self.hourly().await,
            DayEvent::HoldOrExit => {
                if let Some(t) = self.today.as_mut() {
                    t.hold_exit_done = true;
                }
                self.hold_or_exit().await;
            }
            DayEvent::Cutoff => {
                self.desk.cancel_entries().await;
                self.after_desk();
            }
            DayEvent::Close => {
                self.desk.close(at).await;
                self.after_desk();
            }
            DayEvent::AfterClose => self.after_close().await,
        }
    }

    /// Sends the exits the morning call asked for.
    async fn morning_exits(&mut self) {
        let exits = self
            .today
            .as_mut()
            .map(|t| std::mem::take(&mut t.exits_after_first_bar))
            .unwrap_or_default();
        let cx = self.context();
        for s in exits {
            self.desk
                .start_exit(&s, ExitReason::AiExit, Purpose::Exit, &cx)
                .await;
        }
        self.after_desk();
    }

    /// The service has started this engine, and gives it the approvals, their history and the prices next. The
    /// picks and morning calls that fall due before those are in wait for them, for [`START_WAIT_MS`] at most:
    /// asked at once, Claude would judge shares it is shown no price of, and be asked again a moment later.
    pub fn wait_for_prices(&mut self) {
        self.starting = Some(Starting {
            until: self.mono + START_WAIT_MS,
            read: false,
        });
    }

    /// The approvals and the history of each of their stocks have been read, as far as there is any.
    pub fn history_read(&mut self) {
        if let Some(s) = &mut self.starting {
            s.read = true;
        }
    }

    /// Whether a call would still be made without what the start brings in: the history, a price of today for each
    /// stock it tells of, and the market's direction.
    fn starting(&mut self) -> bool {
        let Some(s) = self.starting else {
            return false;
        };
        if self.mono < s.until {
            let cx = self.context();
            let mut told = self
                .approved()
                .into_iter()
                .chain(self.desk.held().into_keys());
            if !s.read
                || told.any(|s| self.desk.facts(&s, &cx).live().is_none())
                || self.desk.market_now(&cx).missing.is_some()
            {
                return true;
            }
        }
        self.starting = None;
        false
    }

    /// Makes the morning call that waited for the start, unless the hold-or-exit decision came first.
    async fn waiting_morning(&mut self) {
        let Some(at) = self.today.as_ref().and_then(|t| t.morning_waits) else {
            return;
        };
        if self.starting() {
            return;
        }
        let Some(t) = self.today.as_mut() else {
            return;
        };
        t.morning_waits = None;
        if !t.hold_exit_done {
            self.run(DayEvent::Morning, at).await;
        }
    }

    /// A held stock's first bar of the session (Doc 9, 9.7): more than 30% from its last close with no corporate
    /// action recorded looks like a split nobody entered. Its stop still works; its entries wait for you.
    fn missed_split(&mut self, bar: &domain::Bar) {
        let s = &bar.symbol;
        if self.desk.traded_today(s) || self.desk.ledger().position(s).is_none() {
            return;
        }
        let Some(last) = self.desk.last_close(s) else {
            return;
        };
        let day = self.trading_day();
        if looks_like_missed_split(&self.actions, s, day, last, bar.open)
            && self.desk.block(s, crate::desk::Block::Gap)
        {
            self.alerts.push(format!(
                "{} opened at {} from a last close of {}, more than 30% away, and no split or dividend is recorded \
                 for today. If it split, enter the split; its entries wait until you confirm.",
                s.as_str(),
                bar.open,
                last
            ));
            let e = Event::new(Actor::System, "MISSED_SPLIT_SUSPECTED")
                .env(Self::HENV)
                .details(&json!({ "symbol": s.as_str(), "open": bar.open.to_string(), "lastClose": last.to_string() }));
            self.record(e);
        }
    }

    /// Before the open (Doc 9, 9.7): a dividend's ex-date notes the shares held at the close before it, and its pay
    /// date credits them.
    fn dividends(&mut self, date: NaiveDate, at: DateTime<Utc>) {
        let actions = self.actions.clone();
        for a in &actions {
            if let ActionKind::Dividend {
                cash_per_share,
                pay_date,
            } = a.kind
                && a.ex_date <= date
                && !self.actions_done.contains(&a.id)
            {
                self.actions_done.insert(a.id);
                // Only an ex-date seen at this open counts: an older one's shares are no longer known.
                let qty = if a.ex_date == date {
                    self.desk.ledger().position(&a.symbol).map(|p| p.qty)
                } else {
                    None
                };
                if let Some(q) = qty.filter(|q| *q > Decimal::ZERO) {
                    let amount = (q * cash_per_share)
                        .round_dp_with_strategy(2, rust_decimal::RoundingStrategy::ToZero);
                    self.dividends_due.insert(a.id, (pay_date, amount));
                }
            }
        }
        let due: Vec<(u128, Decimal)> = self
            .dividends_due
            .iter()
            .filter(|(_, (pay, _))| *pay <= date)
            .map(|(id, (_, amount))| (*id, *amount))
            .collect();
        for (id, amount) in due {
            self.dividends_due.remove(&id);
            match self.desk.record_dividend(id, amount, at) {
                Ok(()) => {
                    let symbol = actions
                        .iter()
                        .find(|a| a.id == id)
                        .map(|a| a.symbol.as_str().to_string());
                    let e = Event::new(Actor::System, "DIVIDEND_CREDITED")
                        .env(Self::HENV)
                        .details(&json!({ "symbol": symbol, "usd": amount.to_string() }));
                    self.record(e);
                }
                Err(e) => self.alerts.push(format!("a dividend wasn't credited: {e}")),
            }
        }
    }

    async fn open(&mut self, at: DateTime<Utc>) {
        let Some(date) = self.today.as_ref().map(|t| t.session.date) else {
            return;
        };
        if let Some(m) = self.next_sim.take() {
            self.use_sim_model(m, "the session opened");
        }
        self.dividends(date, at);
        self.desk.open(at, date).await;
        // The daily loss limit lifts on the next trading day, never the same day.
        if self.last_session.is_some_and(|d| d < date)
            && self.bot.triggers().contains(&Trigger::DailyLoss)
        {
            self.bot.clear(Trigger::DailyLoss);
            let e = Event::new(Actor::System, "TRIGGER_CLEARED")
                .env(Self::HENV)
                .details(&json!({ "trigger": "DAILY_LOSS" }));
            self.record(e);
        }
        self.last_session = Some(date);
        self.after_desk();
    }

    /// Claude's picks from the scanner's list (V004): once a day, from the approvals time until the hold-or-exit
    /// decision, when the environment's Settings turn it on and suggestions still wait. The verdicts go to the
    /// service, which keeps them and approves the picks; nothing is approved here.
    async fn pick(&mut self) {
        let Some(t) = self.today.as_ref() else {
            return;
        };
        let day = t.session.date;
        let c = &self.candidates;
        if !t.picks_open
            || t.hold_exit_done
            || !c.enabled
            || c.judged
            || c.day != Some(day)
            || c.list.is_empty()
            || self.picks_tried == Some(day)
            || self.starting()
        {
            return;
        }
        self.picks_tried = Some(day);
        let list = self.candidates.list.clone();
        let max = self.candidates.max_picks.max(1) as usize;
        let symbols: Vec<String> = list.iter().map(|c| c.symbol.as_str().to_string()).collect();
        let held: Vec<String> = self
            .desk
            .held()
            .keys()
            .map(|s| s.as_str().to_string())
            .collect();
        let approved = sym_strings(&self.approved());
        let market = self.market_for_prompt();
        let limits = self.desk.limits_in_force();
        let cx = self.context();
        let room = self.desk.rooms(&cx);
        let stocks: Vec<prompt::StockFacts> = list
            .iter()
            .map(|c| {
                let facts = self.desk.facts(&c.symbol, &cx);
                let known = prompt::StockFacts {
                    daily: &c.daily,
                    quote: facts.quote,
                    strength: facts.strength,
                    ..prompt::StockFacts::default()
                };
                prompt::StockFacts {
                    symbol: c.symbol.as_str(),
                    earn_days: self.earn_days(&c.symbol),
                    room: room(&known),
                    current: ai::catalogue::NO_TRADE.to_string(),
                    ..known
                }
            })
            .collect();
        let mut user = prompt::user_message(&prompt::Facts {
            purpose: AiPurpose::Picks.db_name(),
            now: self.now,
            environment: V::ENV.as_str(),
            max_positions: limits.max_open_positions,
            open_positions: u32::try_from(held.len()).unwrap_or(u32::MAX),
            entries_left_today: limits
                .max_trades_per_day
                .saturating_sub(self.desk.entries_today()),
            max_holding_days: limits.max_holding_days,
            max_overnight_exposure_pct: limits.max_overnight_exposure_pct,
            market: &market,
            stocks,
            positions: Vec::new(),
            closed: self.closed_for_prompt(),
        });
        user.push_str(&picks::task(&list, &approved, &held, max as u32));
        let told = Told {
            text: user,
            market: Some(Box::new(market)),
        };
        let schema = schema::picks_schema(&symbols);
        let trigger = format!("Claude's picks: {} candidates, at most {max}", list.len());
        let mut fix = None;
        let mut answer = None;
        for attempt in 1..=2u8 {
            if attempt == 2 && fix.is_none() {
                break;
            }
            let Some(text) = self
                .ask_with(
                    AiPurpose::Picks,
                    &told,
                    &schema,
                    fix.take(),
                    attempt,
                    trigger.clone(),
                )
                .await
            else {
                break;
            };
            match validate_picks(&text, &symbols, max) {
                Ok(p) => {
                    answer = Some(p);
                    break;
                }
                Err(r) => {
                    self.outcome(attempt, r.outcome());
                    fix = Some(correction(&r));
                }
            }
        }
        let Some(p) = answer else {
            self.alerts.push(format!(
                "ai: Claude's picks weren't made today, so the scanner's {} suggestions wait for your approval",
                list.len()
            ));
            return;
        };
        let find = |symbol: &str| list.iter().find(|c| c.symbol.as_str() == symbol);
        let mut verdicts = Vec::new();
        for (i, (symbol, reason)) in p.picked.iter().enumerate() {
            if let Some(c) = find(symbol) {
                verdicts.push(Verdict {
                    suggestion_id: c.suggestion_id,
                    symbol: c.symbol.clone(),
                    pick: true,
                    rank: Some(i as i32 + 1),
                    reason: reason.clone(),
                });
            }
        }
        for (symbol, reason) in &p.passed {
            if let Some(c) = find(symbol) {
                verdicts.push(Verdict {
                    suggestion_id: c.suggestion_id,
                    symbol: c.symbol.clone(),
                    pick: false,
                    rank: None,
                    reason: reason.clone(),
                });
            }
        }
        let e = Event::new(Actor::Ai, "PICKS")
            .env(Self::HENV)
            .details(&json!({
                "session": day.to_string(),
                "candidates": list.len(),
                "maxPicks": max,
                "picked": p.picked.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(),
                "summary": p.summary,
            }));
        self.record(e);
        self.picked.push(Picked {
            day,
            summary: p.summary,
            verdicts,
        });
    }

    async fn morning(&mut self) {
        // Every position must have a working stop (ORD-5).
        self.desk.check_stops().await;
        self.after_desk();
        self.warn_of_short_holds();
        let universe = sym_strings(&self.approved());
        let held: Vec<String> = self
            .desk
            .held()
            .keys()
            .map(|s| s.as_str().to_string())
            .collect();
        let trigger = format!(
            "the morning evaluation: {} approved, {} held",
            universe.len(),
            held.len()
        );
        if let Some((d, id)) = self
            .consult(AiPurpose::Morning, &universe, &held, trigger)
            .await
        {
            self.apply_assignments(&d, id);
            let exits: Vec<Symbol> = d
                .positions
                .iter()
                .filter(|p| p.exit)
                .filter_map(|p| Symbol::new(&p.symbol).ok())
                .collect();
            self.audit_positions(&d, id, "MORNING");
            if let Some(t) = self.today.as_mut() {
                t.exits_after_first_bar = exits;
            }
        }
        self.mark_ai_prices();
    }

    /// Says each morning which strategies on offer the account's longest hold rules out. They can't buy at all, and
    /// only the owner raises a limit.
    fn warn_of_short_holds(&mut self) {
        let most = self.settings.limits.max_holding_days;
        for s in self.catalogue.specs() {
            let Some(least) = s.param("max_days").map(|p| p.range.min) else {
                continue;
            };
            if least > Decimal::from(most) {
                self.alerts.push(format!(
                    "{} can't buy: it holds for {} days or more, and this account's limit is {most}. Raise \"Max holding days\" in Settings to let it trade.",
                    s.model_code,
                    least.normalize()
                ));
            }
        }
    }

    /// The hourly check calls the AI only when it is needed (Doc 6): a position moved more than 1R since the last
    /// call, or something came in since then ([`Engine::news`]).
    async fn hourly(&mut self) {
        if self
            .today
            .as_ref()
            .is_some_and(|t| t.morning_waits.is_some())
        {
            return;
        }
        let held = self.desk.held();
        let cx = self.context();
        let moved: Vec<&str> = held
            .iter()
            // A position the AI doesn't decide on gives it nothing to do.
            .filter(|(_, h)| !h.own_exits)
            .filter(|(s, h)| {
                let then = self.today.as_ref().and_then(|t| t.marks.get(*s)).copied();
                let now = self.desk.facts(s, &cx).price();
                let one_r = (h.one_r).abs();
                matches!((then, now), (Some(a), Some(b)) if one_r > Decimal::ZERO && (b - a).abs() > one_r)
            })
            .map(|(s, _)| s.as_str())
            .collect();
        let mut why = Vec::new();
        if !moved.is_empty() {
            why.push(format!("moved more than 1R: {}", moved.join(", ")));
        }
        why.extend(self.news("since the last call"));
        if !why.is_empty() {
            self.reevaluate(AiPurpose::Hourly, why.join("; ")).await;
        }
    }

    /// What came in that no morning, hourly or event call has shown yet: approvals, and approved stocks' strengths.
    fn news(&self, since: &str) -> Vec<String> {
        [
            ("approved", &self.approved_since_last_call),
            ("ranked by strength", &self.ranked_since_last_call),
        ]
        .into_iter()
        .filter(|(_, stocks)| !stocks.is_empty())
        .map(|(what, stocks)| format!("{what} {since}: {}", sym_strings(stocks).join(", ")))
        .collect()
    }

    /// An approval after the morning call asks the AI again at once (EVENT, Doc 5, 5.1), and so do the strengths of
    /// approved stocks that come in after it: at most once in [`EVENT_GAP_SECS`] and only until the hold-or-exit
    /// decision. What comes inside the gap waits for the next event call or the hourly check, whichever comes first.
    async fn event_call(&mut self) {
        let news = self.news("after the morning call");
        if news.is_empty() {
            return;
        }
        let Some(t) = self.today.as_ref() else {
            return;
        };
        if !t.morning_done || t.hold_exit_done {
            return;
        }
        if self
            .last_event_call
            .is_some_and(|at| (self.now - at).num_seconds() < EVENT_GAP_SECS)
        {
            return;
        }
        self.last_event_call = Some(self.now);
        self.reevaluate(AiPurpose::Event, news.join("; ")).await;
    }

    /// The hourly and event calls: changes to the assignments, and exits, applied as they come.
    async fn reevaluate(&mut self, purpose: AiPurpose, trigger: String) {
        let universe = sym_strings(&self.approved());
        let held: Vec<String> = self
            .desk
            .held()
            .keys()
            .map(|s| s.as_str().to_string())
            .collect();
        if let Some((d, id)) = self.consult(purpose, &universe, &held, trigger).await {
            self.apply_assignments(&d, id);
            self.audit_positions(&d, id, purpose.db_name());
            let cx = self.context();
            for p in d.positions.iter().filter(|p| p.exit) {
                if let Ok(s) = Symbol::new(&p.symbol) {
                    self.desk
                        .start_exit(&s, ExitReason::AiExit, Purpose::Exit, &cx)
                        .await;
                }
            }
            self.after_desk();
        }
        self.mark_ai_prices();
    }

    fn mark_ai_prices(&mut self) {
        let cx = self.context();
        let marks: BTreeMap<Symbol, Decimal> = self
            .desk
            .held()
            .keys()
            .filter_map(|s| self.desk.facts(s, &cx).price().map(|p| (s.clone(), p)))
            .collect();
        if let Some(t) = self.today.as_mut() {
            t.marks = marks;
        }
    }

    /// 5.8: the hard rules first, then the AI for what is left, its defaults when it has no valid answer, and
    /// the overnight cap last.
    async fn hold_or_exit(&mut self) {
        let held = self.desk.held();
        if held.is_empty() {
            return;
        }
        let break_after = self.today.as_ref().is_some_and(|t| t.break_after);
        let limits = self.settings.limits.clone();
        let next_session = self
            .calendar
            .next_session(self.trading_day())
            .ok()
            .map(|n| n.date);
        let mut exits: Vec<(Symbol, ExitReason, String, Actor)> = Vec::new();
        let mut asked: Vec<(Symbol, Held)> = Vec::new();
        for (s, h) in &held {
            // A split before the next open: the position is closed today, so its stop and size never cross it
            // (the ledger doesn't adjust a position for a split yet).
            let split_next = self.actions.iter().any(|a| {
                &a.symbol == s
                    && matches!(a.kind, ActionKind::Split { .. })
                    && Some(a.ex_date) == next_session
            });
            if split_next {
                exits.push((
                    s.clone(),
                    ExitReason::Risk,
                    "SPLIT_BEFORE_NEXT_OPEN".to_string(),
                    Actor::System,
                ));
                continue;
            }
            let hard = risk::hard_exit_reasons(
                h.sessions,
                &limits,
                break_after,
                self.earnings_before_next_open(s),
                h.horizon == Horizon::Intraday,
            );
            match hard.first() {
                Some(rule) => exits.push((
                    s.clone(),
                    exit_reason_for(rule),
                    (*rule).to_string(),
                    Actor::System,
                )),
                None => asked.push((s.clone(), h.clone())),
            }
        }
        let mut ranks: BTreeMap<Symbol, u32> = BTreeMap::new();
        let names: Vec<String> = asked.iter().map(|(s, _)| s.as_str().to_string()).collect();
        // A strategy that does all its own selling holds, and goes before the positions the AI ranks.
        let (own, asked): (Vec<_>, Vec<_>) = asked.into_iter().partition(|(_, h)| h.own_exits);
        for (s, _) in &own {
            ranks.insert(s.clone(), 0);
            let e = Event::new(Actor::System, "HOLD_OR_EXIT")
                .env(Self::HENV)
                .details(&json!({ "symbol": s.as_str(), "action": "HOLD", "rule": "OWN_EXITS" }));
            self.record(e);
        }
        if !asked.is_empty() {
            let trigger = format!("the hold-or-exit decision: {} to decide", asked.len());
            match self
                .consult(AiPurpose::HoldExit, &[], &names, trigger)
                .await
            {
                Some((d, id)) => {
                    self.audit_positions(&d, id, "HOLD_EXIT");
                    for p in &d.positions {
                        let Ok(s) = Symbol::new(&p.symbol) else {
                            continue;
                        };
                        if p.exit {
                            exits.push((s, ExitReason::AiExit, "AI_EXIT".into(), Actor::Ai));
                        } else {
                            ranks.insert(s, p.hold_rank.map_or(u32::MAX, |r| r as u32));
                        }
                    }
                }
                None => {
                    // No valid answer: the defaults. Intraday positions exit (the hard rule above), multi-day hold.
                    for (i, (s, _)) in asked.iter().enumerate() {
                        ranks.insert(s.clone(), i as u32 + 1);
                        let e = Event::new(Actor::System, "HOLD_OR_EXIT")
                            .env(Self::HENV)
                            .details(&json!({
                                "symbol": s.as_str(),
                                "action": "HOLD",
                                "rule": "NO_VALID_ANSWER",
                            }));
                        self.record(e);
                    }
                }
            }
        }
        let r = self.usd_cad.0;
        let cands: Vec<risk::HoldCandidate> = ranks
            .iter()
            .filter_map(|(s, rank)| {
                let qty = self.desk.ledger().position(s)?.qty;
                let price = self.desk.last_close(s)?;
                Some(risk::HoldCandidate {
                    symbol: s.as_str().to_string(),
                    rank: *rank,
                    value_cad: qty * price * r,
                })
            })
            .collect();
        let equity = self.desk.ledger().equity_cad(r);
        let (_, over) = risk::overnight_plan(&cands, equity, limits.max_overnight_exposure_pct);
        for s in over {
            if let Ok(s) = Symbol::new(&s) {
                exits.push((s, ExitReason::Risk, "OVERNIGHT_CAP".into(), Actor::System));
            }
        }
        let cx = self.context();
        for (s, reason, rule, actor) in exits {
            // The AI's own calls have their rows already.
            if actor == Actor::System {
                let e = Event::new(actor, "HOLD_OR_EXIT")
                    .env(Self::HENV)
                    .details(&json!({ "symbol": s.as_str(), "action": "EXIT", "rule": rule }));
                self.record(e);
            }
            self.desk.start_exit(&s, reason, Purpose::Exit, &cx).await;
        }
        self.after_desk();
    }

    async fn after_close(&mut self) {
        let Some(date) = self.today.as_ref().map(|t| t.session.date) else {
            return;
        };
        // The run before this one did it already: its balance, review and summary stand.
        if self.snapshots.last().is_some_and(|s| s.as_of >= date) {
            return;
        }
        // A broker account's check after the close is the one with IBKR, which reports and is kept on its own:
        // the books adding up must not report the account reconciled over a difference with IBKR.
        let differences = if V::BROKER {
            self.reconcile().await
        } else {
            self.reconcile_and_report(true).await
        };
        let prev = self.snapshots.last();
        let mut snap = snapshot::take(
            self.desk.ledger(),
            prev,
            date,
            self.now,
            self.usd_cad.0,
            RateSource::IbkrQuote,
        );
        if let Some(base) = self.peak_base.take() {
            snap = snapshot::with_peak_from(snap, base);
        }
        self.snapshots.push(snap.clone());
        self.keep_values();
        let review = self.review().await;
        let (seq, hash) = self.audit.anchor().unwrap_or((0, String::new()));
        let summary = format!(
            "{date}: equity CAD {} (trading {}, FX {}), {} open, {} closed today{}, drawdown {}%. Audit row {seq}, {hash}.",
            snap.equity_cad.round_dp(2),
            snap.trading_pnl_cad.round_dp(2),
            snap.fx_pnl_cad.round_dp(2),
            snap.open_positions,
            snap.trades_closed,
            self.refused.words(date),
            snap.drawdown_pct,
        );
        let e = Event::new(Actor::System, "SUMMARY")
            .env(Self::HENV)
            .details(&json!({
                "session": date.to_string(),
                "equity_cad": snap.equity_cad.round_dp(4).to_string(),
                "audit_seq": seq,
                "audit_hash": hash,
            }));
        self.record(e);
        self.reports.push(DayReport {
            session: date,
            differences,
            snapshot: snap,
            review,
            anchor: (seq, hash),
            summary,
        });
    }

    async fn review(&mut self) -> Option<Review> {
        let told = Told {
            text: json!({
                "purpose": "DAILY_REVIEW",
                "session": self.today.as_ref().map(|t| t.session.date.to_string()),
                "trades_closed": self.desk.ledger().trades().iter().filter(|t| t.closed.is_some()).count(),
            })
            .to_string(),
            market: None,
        };
        let schema = schema::review_schema(&self.catalogue);
        let mut fix = None;
        for attempt in 1..=2u8 {
            if attempt == 2 && fix.is_none() {
                break;
            }
            let text = self
                .ask_with(
                    AiPurpose::DailyReview,
                    &told,
                    &schema,
                    fix.take(),
                    attempt,
                    "the review of the day".to_string(),
                )
                .await?;
            match validate_review(&text, &self.catalogue) {
                Ok(r) => return Some(r),
                Err(r) => {
                    self.outcome(attempt, r.outcome());
                    fix = Some(correction(&r));
                }
            }
        }
        None
    }

    // ------------------------------------------------------------------ the AI

    /// The call's worst case: [`input_tokens_at_most`] in and every output token allowed out.
    fn worst_usd(&self, body: &Json) -> Decimal {
        let s = &self.settings.call;
        let prices = prices_for(&s.model).unwrap_or_else(unknown_model_prices);
        let tokens = input_tokens_at_most(body);
        worst_case(
            &prices,
            tokens,
            u64::from(s.max_tokens),
            s.cache_ttl.unwrap_or(Ttl::FiveMinutes),
        )
    }

    /// One call under the spend cap. Its record is added here and its outcome set by the caller once the answer
    /// is checked.
    async fn ask_with(
        &mut self,
        purpose: AiPurpose,
        told: &Told,
        schema: &Json,
        correction: Option<String>,
        attempt: u8,
        trigger: String,
    ) -> Option<String> {
        let session = self
            .today
            .as_ref()
            .map_or(self.now.date_naive(), |t| t.session.date);
        let body = body_with(
            &self.settings.call,
            &self.system,
            &told.text,
            correction.as_deref(),
            schema,
        );
        let worst_usd = self.worst_usd(&body);
        let call = Call {
            purpose,
            session,
            system: self.system.clone(),
            user: told.text.clone(),
            schema: schema.to_value(),
            correction,
            body,
            worst_usd,
        };
        let started = self.now;
        let mut record = CallRecord {
            purpose,
            at: started,
            finished: None,
            attempt,
            outcome: "OK",
            cost_usd: Decimal::ZERO,
            trigger: trigger.chars().take(200).collect(),
            model_requested: self.settings.call.model.clone(),
            effort: self.settings.call.effort.clone(),
            request_hash: request_hash(&call.body),
            request_json: None,
            exchange: None,
            note: None,
            market: told.market.clone(),
        };
        let request = CallRequest {
            env: V::ENV,
            purpose,
            worst_usd,
        };
        let permit = match self.spend.permit(request, &[V::ENV], self.now) {
            Ok(p) => p,
            Err(skip) => {
                if let Skip::Cap {
                    first: true,
                    cap_usd,
                    ..
                } = &skip
                {
                    self.alerts.push(format!(
                        "ai_budget: the monthly cap of USD {cap_usd} is reached; AI calls stop"
                    ));
                }
                record.outcome = skip.outcome();
                record.note = Some(match &skip {
                    Skip::Cap {
                        committed_usd,
                        worst_usd,
                        cap_usd,
                        ..
                    } => format!(
                        "USD {committed_usd} spent or running this month, plus this call's worst case of USD {worst_usd}, would pass the cap of USD {cap_usd}"
                    ),
                    Skip::Priority { env, keeps } => format!(
                        "past the second alert, {} keeps its hourly, event and review calls, not {}",
                        keeps.as_str(),
                        env.as_str()
                    ),
                });
                self.calls.push(record);
                return None;
            }
        };
        record.request_json = Some(call.body.to_text());
        let answer = self.advisor.ask(&call).await;
        let (text, alerts) = match answer {
            Ok(a) => {
                let alerts = self.spend.book(permit, a.cost_usd, self.now);
                record.cost_usd = a.cost_usd;
                record.exchange = a.exchange;
                (Some(a.text), alerts)
            }
            Err(f) => {
                let alerts = match f.cost_usd {
                    Some(c) => {
                        record.cost_usd = c;
                        self.spend.book(permit, c, self.now)
                    }
                    None => {
                        record.cost_usd = permit.worst_usd();
                        self.spend.book_worst(permit, self.now)
                    }
                };
                self.alerts.push(format!(
                    "ai: the {} call failed ({}): {}",
                    purpose.db_name(),
                    f.outcome,
                    f.message
                ));
                record.outcome = f.outcome;
                record.exchange = f.exchange.map(|x| *x);
                record.note = Some(f.message);
                (None, alerts)
            }
        };
        for BudgetAlert::Crossed {
            pct,
            spent_usd,
            cap_usd,
        } in alerts
        {
            self.alerts.push(format!(
                "ai_budget: {pct}% of the cap, USD {spent_usd} of {cap_usd}"
            ));
        }
        record.finished = Some(self.now);
        self.calls.push(record);
        text
    }

    fn outcome(&mut self, attempt: u8, outcome: &'static str) {
        if let Some(c) = self.calls.iter_mut().rev().find(|c| c.attempt == attempt) {
            c.outcome = outcome;
        }
    }

    /// The closed trades, for a message's results block.
    fn closed_for_prompt(&self) -> Vec<prompt::ClosedTrade> {
        self.desk
            .ledger()
            .trades()
            .iter()
            .filter_map(|t| {
                let c = t.closed.as_ref()?;
                let code = t.context.strategy.as_deref()?;
                // Books from before there was a second version of anything name none.
                let version = t.context.strategy_version.unwrap_or(1);
                Some(prompt::ClosedTrade {
                    strategy: format!("{code}_V{version}"),
                    closed_at: c.at,
                    net_usd: c.net_usd,
                    cost_usd: t.bought_usd,
                })
            })
            .collect()
    }

    /// The market for the next message, and one alert when its direction is unknown: Claude then judges each stock
    /// without it.
    fn market_for_prompt(&mut self) -> Market {
        let m = self.desk.market_now(&self.context());
        if let Some(why) = &m.missing
            && !self.market_unknown
        {
            self.alerts.push(format!(
                "Market: Claude is told that the market's direction is unknown, because {why}. It judges each stock \
                 on its own figures until the prices are back."
            ));
        }
        self.market_unknown = m.missing.is_some();
        m
    }

    fn user_message(
        &self,
        purpose: AiPurpose,
        market: &Market,
        universe: &[String],
        held: &[String],
    ) -> String {
        let cx = self.context();
        let held_map = self.desk.held();
        let model_code = |code: &str, version: u32| {
            if code == ai::catalogue::NO_TRADE {
                return code.to_string();
            }
            format!("{code}_V{version}")
        };
        let syms: Vec<(String, Option<Symbol>)> = universe
            .iter()
            .map(|s| (s.clone(), Symbol::new(s).ok()))
            .collect();
        let room = self.desk.rooms(&cx);
        let stocks: Vec<prompt::StockFacts> = syms
            .iter()
            .map(|(name, sym)| {
                let known = sym
                    .as_ref()
                    .map(|x| self.desk.facts(x, &cx))
                    .unwrap_or_default();
                prompt::StockFacts {
                    symbol: name,
                    earn_days: sym.as_ref().map_or(-1, |x| self.earn_days(x)),
                    room: room(&known),
                    current: sym
                        .as_ref()
                        .and_then(|x| self.desk.assignment(x))
                        .map_or_else(
                            || ai::catalogue::NO_TRADE.to_string(),
                            |(c, v)| model_code(c, v),
                        ),
                    ..known
                }
            })
            .collect();
        let r = self.usd_cad.0;
        let equity = self.desk.ledger().equity_cad(r);
        let positions: Vec<prompt::PositionFacts> = held
            .iter()
            .filter_map(|s| {
                let sym = Symbol::new(s).ok()?;
                let h = held_map.get(&sym)?;
                let p = self.desk.ledger().position(&sym)?;
                let last = self.desk.facts(&sym, &cx).price();
                Some(prompt::PositionFacts {
                    symbol: s,
                    strategy: model_code(h.strategy, h.version),
                    days_held: h.sessions,
                    qty: p.qty,
                    avg_cost: p.avg_cost,
                    last,
                    stop: h.stop,
                    target: h.target,
                    one_r: h.one_r,
                    pct_of_equity: last
                        .filter(|_| equity > Decimal::ZERO)
                        .map(|l| p.qty * l * r / equity * Decimal::ONE_HUNDRED),
                    own_exits: h.own_exits,
                })
            })
            .collect();
        let closed = self.closed_for_prompt();
        let limits = self.desk.limits_in_force();
        prompt::user_message(&prompt::Facts {
            purpose: purpose.db_name(),
            now: self.now,
            environment: V::ENV.as_str(),
            max_positions: limits.max_open_positions,
            open_positions: u32::try_from(held_map.len()).unwrap_or(u32::MAX),
            entries_left_today: limits
                .max_trades_per_day
                .saturating_sub(self.desk.entries_today()),
            max_holding_days: limits.max_holding_days,
            max_overnight_exposure_pct: limits.max_overnight_exposure_pct,
            market,
            stocks,
            positions,
            closed,
        })
    }

    /// Asks, checks the answer, and asks once more with what was wrong (Doc 6). None keeps everything as it is. Of
    /// `held`, the positions whose strategy does all its own selling are shown and not asked about.
    async fn consult(
        &mut self,
        purpose: AiPurpose,
        universe: &[String],
        held: &[String],
        trigger: String,
    ) -> Option<(Decision, u128)> {
        if purpose != AiPurpose::HoldExit {
            self.approved_since_last_call.clear();
            self.ranked_since_last_call.clear();
        }
        let market = self.market_for_prompt();
        let told = Told {
            text: self.user_message(purpose, &market, universe, held),
            market: Some(Box::new(market)),
        };
        let positions = self.desk.held();
        let own: BTreeSet<&str> = positions
            .iter()
            .filter(|(_, h)| h.own_exits)
            .map(|(s, _)| s.as_str())
            .collect();
        let asked: Vec<String> = held
            .iter()
            .filter(|s| !own.contains(s.as_str()))
            .cloned()
            .collect();
        let schema = schema::answer_schema(
            &self.catalogue,
            universe,
            &asked,
            purpose == AiPurpose::HoldExit,
        );
        let mut fix = None;
        for attempt in 1..=2u8 {
            if attempt == 2 && fix.is_none() {
                break;
            }
            let text = self
                .ask_with(
                    purpose,
                    &told,
                    &schema,
                    fix.take(),
                    attempt,
                    trigger.clone(),
                )
                .await?;
            let cx = ai::validate::Context {
                purpose,
                catalogue: &self.catalogue,
                universe,
                held: &asked,
            };
            match validate(&text, &cx) {
                Ok(d) => {
                    self.next_decision += 1;
                    return Some((d, self.next_decision));
                }
                Err(r) => {
                    self.outcome(attempt, r.outcome());
                    fix = Some(correction(&r));
                }
            }
        }
        None
    }

    fn apply_assignments(&mut self, d: &Decision, id: u128) {
        for a in &d.assignments {
            let Ok(s) = Symbol::new(&a.symbol) else {
                continue;
            };
            let code = a.strategy.map_or(ai::catalogue::NO_TRADE, |c| c.code);
            let made = match a.strategy {
                Some(c) => runner::runner(c.code, c.version, &a.params),
                None => Ok(runner::no_trade()),
            };
            let step = match made {
                Ok(step) => step,
                Err(why) => {
                    self.alerts
                        .push(format!("an assignment the strategy refused for {s}: {why}"));
                    continue;
                }
            };
            if self.desk.assign(&s, step, Some(id)) {
                let e = Event::new(Actor::Ai, "ASSIGNMENT")
                    .env(Self::HENV)
                    .entity("AI_DECISION", id)
                    .details(&json!({
                        "symbol": s.as_str(),
                        "strategy": code,
                        "version": a.strategy.map(|c| c.version),
                        "params": a.params_json(),
                        "confidence": a.confidence.to_string(),
                        "explanation": a.explanation,
                    }));
                self.record(e);
            }
        }
    }

    fn audit_positions(&mut self, d: &Decision, id: u128, when: &str) {
        for p in &d.positions {
            let e = Event::new(Actor::Ai, "HOLD_OR_EXIT")
                .env(Self::HENV)
                .entity("AI_DECISION", id)
                .details(&json!({
                    "symbol": p.symbol,
                    "action": if p.exit { "EXIT" } else { "HOLD" },
                    "rank": p.hold_rank,
                    "call": when,
                }));
            self.record(e);
        }
    }

    // ------------------------------------------------------------------ health, limits and the bot

    fn account_status(&self) -> Status {
        match self.journal.iter().rev().find_map(|n| match n {
            Note::Fault(m) => Some(m.clone()),
            _ => None,
        }) {
            Some(m) if self.bot.triggers().contains(&Trigger::ActorFault) => Status::Down(m),
            _ => Status::Healthy,
        }
    }

    /// Applies the monitor's triggers to the bot, and moves a starting bot to its target once entries could go.
    async fn health(&mut self) {
        let raised = self.monitor.triggers(Self::HENV, self.mono);
        self.held_by = raised
            .iter()
            .map(|r| {
                let checks: Vec<String> = r
                    .checks
                    .iter()
                    .map(|(c, w)| format!("{}: {}", check_name(*c), why_text(w)))
                    .collect();
                format!("{} ({})", r.trigger.code(), checks.join("; "))
            })
            .collect();
        if self.ready_once {
            let now: BTreeSet<Trigger> = raised.iter().map(|r| r.trigger).collect();
            for r in &raised {
                if !self.bot.triggers().contains(&r.trigger) {
                    self.bot.raise(r.trigger);
                    let checks: Vec<String> = r
                        .checks
                        .iter()
                        .map(|(c, w)| format!("{}: {}", check_name(*c), why_text(w)))
                        .collect();
                    let e = Event::new(Actor::System, "TRIGGER_RAISED")
                        .env(Self::HENV)
                        .details(&json!({ "trigger": r.trigger.code(), "checks": checks }));
                    self.record(e);
                }
            }
            let health_triggers = [
                Trigger::Database,
                Trigger::FeedStale,
                Trigger::ClockSkew,
                Trigger::Disk,
                Trigger::Gateway,
                Trigger::Unchecked,
            ];
            for t in health_triggers {
                if self.bot.triggers().contains(&t) && !now.contains(&t) {
                    self.bot.clear(t);
                    let e = Event::new(Actor::System, "TRIGGER_CLEARED")
                        .env(Self::HENV)
                        .details(&json!({ "trigger": t.code() }));
                    self.record(e);
                }
            }
        }
        if self.bot.state() == State::Starting
            && self.monitor.entries(Self::HENV, self.mono).is_open()
        {
            self.bot.apply(Command::Ready).ok();
            self.ready_once = true;
        }
    }

    /// The daily loss and drawdown limits, from the day's figures so far (Doc 7).
    fn limits_check(&mut self) {
        if self.today.is_none() || !self.ready_once {
            return;
        }
        let f = self.figures();
        let start = self.start_of_day_equity();
        let loss_cap = start * self.settings.limits.max_daily_loss_pct / Decimal::ONE_HUNDRED;
        if -f.trading_pnl_cad >= loss_cap && !self.bot.triggers().contains(&Trigger::DailyLoss) {
            self.bot.raise(Trigger::DailyLoss);
            let e = Event::new(Actor::System, "TRIGGER_RAISED")
                .env(Self::HENV)
                .details(&json!({
                    "trigger": "DAILY_LOSS",
                    "trading_pnl_cad": f.trading_pnl_cad.round_dp(2).to_string(),
                }));
            self.record(e);
        }
        if f.drawdown_pct >= self.settings.limits.max_drawdown_pct
            && !self.bot.triggers().contains(&Trigger::Drawdown)
        {
            self.bot.raise(Trigger::Drawdown);
            let e = Event::new(Actor::System, "TRIGGER_RAISED")
                .env(Self::HENV)
                .details(&json!({
                    "trigger": "DRAWDOWN",
                    "drawdown_pct": f.drawdown_pct.to_string(),
                }));
            self.record(e);
        }
    }

    /// The day's figures now, as the snapshot would have them.
    pub fn figures(&self) -> Snapshot {
        let date = self
            .today
            .as_ref()
            .map_or(self.now.date_naive(), |t| t.session.date);
        let s = snapshot::take(
            self.desk.ledger(),
            self.snapshots.last(),
            date,
            self.now,
            self.usd_cad.0,
            RateSource::IbkrQuote,
        );
        match self.peak_base {
            Some(base) => snapshot::with_peak_from(s, base),
            None => s,
        }
    }

    /// The equity the day's loss limit is a share of: the last daily snapshot's. Before an account's first
    /// snapshot it is what the account began with: a Virtual account's starting capital, and for a broker account
    /// the balance its books were opened with (its first check with the broker), at today's rate.
    fn start_of_day_equity(&self) -> Decimal {
        if let Some(s) = self.snapshots.last() {
            return s.equity_cad;
        }
        let opened = self.desk.ledger().entries().first().filter(|e| {
            V::BROKER
                && e.kind == execution::ledger::EntryKind::BrokerSync
                && e.currency == domain::Currency::Usd
        });
        match opened {
            Some(e) => e.amount * self.usd_cad.0,
            None => self.settings.starting_cad,
        }
    }

    /// Entries go only with the bot Running, no trigger raised, every check an entry needs fresh and up, and no halt.
    pub fn entries_open(&self) -> bool {
        self.bot.takes_entries()
            && self.bot.triggers().is_empty()
            && !self.halted()
            && self.monitor.entries(Self::HENV, self.mono).is_open()
    }

    fn entries_audit(&mut self) {
        let open = self.entries_open();
        if self.entries_were_open == Some(open) || (!self.ready_once && !open) {
            return;
        }
        self.entries_were_open = Some(open);
        let blocked: Vec<String> = match self.monitor.entries(Self::HENV, self.mono) {
            Gate::Open => Vec::new(),
            Gate::Blocked(v) => v
                .iter()
                .map(|(c, w)| format!("{}: {}", check_name(*c), why_text(w)))
                .collect(),
        };
        let triggers: Vec<&str> = self.bot.triggers().iter().map(|t| t.code()).collect();
        let e = Event::new(Actor::System, if open { "ENTRIES_RESUMED" } else { "ENTRIES_SUSPENDED" })
            .env(Self::HENV)
            .details(&json!({ "checks": blocked, "triggers": triggers, "state": self.bot.state().db_name() }));
        self.record(e);
    }

    fn risk_health(&self) -> risk::Health {
        let mut h = risk::Health::all_ok();
        if let Gate::Blocked(v) = self.monitor.entries(Self::HENV, self.mono) {
            for (c, _) in v {
                match c {
                    Check::Database => h.db_ok = false,
                    Check::MarketData => h.data_fresh = false,
                    Check::Clock => h.clock_ok = false,
                    Check::Disk => h.disk_ok = false,
                    Check::Reconciled(_) => h.reconciled = false,
                    Check::Gateway(_) | Check::Account(_) => h.broker_connected = false,
                }
            }
        }
        h.awake = !self.bot.triggers().contains(&Trigger::TimeJump);
        h
    }

    fn context(&self) -> Context {
        let (open, close, hold_or_exit, entry_cutoff, session, break_after) =
            match self.today.as_ref() {
                Some(t) => {
                    let p = t.schedule.plan();
                    (
                        p.open,
                        p.close,
                        p.hold_or_exit,
                        p.entry_cutoff,
                        t.session.date,
                        t.break_after,
                    )
                }
                None => (
                    self.now,
                    self.now,
                    self.now,
                    self.now,
                    self.now.date_naive(),
                    false,
                ),
            };
        let f = self.figures();
        let (watched, universe) = watched_and_traded(&self.approvals, self.trading_day());
        Context {
            now: self.now,
            session,
            open,
            close,
            hold_or_exit,
            entry_cutoff,
            last_session: self.today.as_ref().and_then(|t| t.last_session),
            break_before_next_session: break_after,
            entries_open: self.entries_open(),
            sending_open: self.monitor.sending(Self::HENV, self.mono).is_open(),
            manage: self.bot.manages_positions(),
            halted: self.halted(),
            bot_status: match self.bot.state() {
                State::Running => risk::BotStatus::Running,
                State::Paused => risk::BotStatus::Paused,
                State::Suspended => risk::BotStatus::Suspended,
                State::Stopped => risk::BotStatus::Stopped,
                _ => risk::BotStatus::Other,
            },
            health: self.risk_health(),
            earnings_before_next_open: {
                let mut m = BTreeMap::new();
                for s in watched.iter().cloned().chain(self.desk.held().into_keys()) {
                    if let Some(b) = self.earnings_before_next_open(&s) {
                        m.insert(s, b);
                    }
                }
                m
            },
            universe,
            watched,
            start_of_day_equity_cad: self.start_of_day_equity(),
            day_trading_pnl_cad: f.trading_pnl_cad,
            daily_loss_latched: self.bot.triggers().contains(&Trigger::DailyLoss),
            trading_equity_cad: f.trading_equity_cad,
            drawdown_peak_cad: f.high_water_mark_cad,
            drawdown_latched: self.bot.triggers().contains(&Trigger::Drawdown),
        }
    }

    /// What the desk did: audit rows for what the audit keeps (Doc 10, 10.4), and an account fault for anything
    /// the ledger or the simulator refused.
    fn after_desk(&mut self) {
        for n in self.desk.take_notes() {
            match &n {
                Note::Rejected {
                    symbol,
                    strategy,
                    rule,
                    why,
                    limit,
                    stop,
                    target,
                    ..
                } => {
                    let e = Event::new(Actor::System, "ENTRY_REFUSED")
                        .env(Self::HENV)
                        .details(&json!({
                            "symbol": symbol.as_str(),
                            "strategy": strategy,
                            "rule": rule,
                            "why": why,
                            "limit_usd": limit.to_string(),
                            "stop_usd": stop.to_string(),
                            "target_usd": target.map(|t| t.to_string()),
                        }));
                    self.record(e);
                    if let Some(t) = &self.today {
                        self.refused.add(t.session.date, rule);
                    }
                }
                Note::StopPlacedAgain { symbol, stop } => {
                    let e = Event::new(Actor::System, "STOP_PLACED_AGAIN")
                        .env(Self::HENV)
                        .details(&json!({ "symbol": symbol.as_str(), "stop": stop.to_string() }));
                    self.record(e);
                    self.alerts.push(format!(
                        "stop: {symbol} had no working stop; placed again at {stop}"
                    ));
                }
                Note::StopUnconfirmed {
                    symbol,
                    waited_ms,
                    action,
                } => {
                    if !self.bot.triggers().contains(&Trigger::StopUnconfirmed) {
                        self.bot.raise(Trigger::StopUnconfirmed);
                        let e = Event::new(Actor::System, "TRIGGER_RAISED")
                            .env(Self::HENV)
                            .details(&json!({ "trigger": "STOP_UNCONFIRMED", "symbol": symbol.as_str() }));
                        self.record(e);
                    }
                    let e = Event::new(Actor::System, "STOP_UNCONFIRMED")
                        .env(Self::HENV)
                        .details(&json!({
                            "symbol": symbol.as_str(),
                            "waited_ms": waited_ms,
                            "action": action.code(),
                        }));
                    self.record(e);
                    self.alerts.push(format!(
                        "stop: IBKR didn't confirm {symbol}'s stop within 10 seconds; {}. Entries are halted: check the stop in the IBKR app, then clear the hold on the Overview page.",
                        stop_check_words(*action)
                    ));
                }
                Note::StopFailed { symbol, why } => {
                    let e = Event::new(Actor::System, "STOP_FAILED_EXIT")
                        .env(Self::HENV)
                        .details(&json!({ "symbol": symbol.as_str(), "why": why }));
                    self.record(e);
                }
                Note::StrategyFault { symbol, message } => {
                    let e = Event::new(Actor::System, "STRATEGY_FAULT")
                        .env(Self::HENV)
                        .details(&json!({ "symbol": symbol.as_str(), "message": message }));
                    self.record(e);
                }
                Note::Overcharged {
                    symbol,
                    qty,
                    charged,
                    at_most,
                } => {
                    let plan = self.sim_model().plan.code();
                    let e = Event::new(Actor::System, "FEES_ABOVE_PLAN")
                        .env(Self::HENV)
                        .details(&json!({
                            "symbol": symbol.as_str(),
                            "qty": qty.normalize().to_string(),
                            "charged_usd": charged.to_string(),
                            "at_most_usd": at_most.round_dp(4).to_string(),
                            "plan": plan,
                        }));
                    self.record(e);
                    self.alerts.push(format!(
                        "Fees: IBKR charged USD {:.2} for {} {symbol}, and its Tiered plan costs at most USD {:.2} for \
                         that. The account looks to be on the Fixed plan, so new entries count on Fixed's fees for \
                         the rest of the day. Change the plan at IBKR, or pick Fixed on Virtual's Settings page \
                         under Simulator.",
                        charged.round_dp(2),
                        qty.normalize(),
                        at_most.round_dp(2),
                    ));
                }
                Note::Fault(m) => {
                    if !self.bot.triggers().contains(&Trigger::ActorFault) {
                        self.bot.raise(Trigger::ActorFault);
                        let e = Event::new(Actor::System, "ACCOUNT_FAULT")
                            .env(Self::HENV)
                            .details(&json!({ "why": m }));
                        self.record(e);
                    }
                    self.monitor.report(
                        Check::Account(Self::HENV),
                        Status::Down(m.clone()),
                        self.mono,
                    );
                }
                _ => {}
            }
            self.journal.push(n);
        }
    }

    // ------------------------------------------------------------------ reconciliation and the audit

    /// The ledger recomputes from its rows, and the actor's positions and the simulator's fills match it. After
    /// the close no money stays reserved for an entry.
    pub async fn reconcile(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        if let Err(problems) = self.desk.ledger().check() {
            out.extend(problems);
        }
        let ledger: BTreeMap<Symbol, Decimal> = self
            .desk
            .ledger()
            .positions()
            .iter()
            .map(|(s, p)| (s.clone(), p.qty))
            .collect();
        // What a start took back from the books was never bought in this run: it counts for both.
        let mut actor: BTreeMap<Symbol, Decimal> = self.desk.baseline().clone();
        for (s, q) in self.desk.actor_positions() {
            *actor.entry(s.clone()).or_default() += *q;
        }
        actor.retain(|_, q| !q.is_zero());
        if actor != ledger {
            out.push(format!("the actor holds {actor:?}, the ledger {ledger:?}"));
        }
        // The simulator's own record of its fills. A broker's record is IBKR's, which the reconciler reads.
        if let Some((bought, unknown)) = self.desk.venue_fills().await {
            out.extend(unknown);
            let mut sim: BTreeMap<Symbol, Decimal> = self.desk.baseline().clone();
            for (s, q) in bought {
                *sim.entry(s).or_default() += q;
            }
            sim.retain(|_, q| !q.is_zero());
            if sim != ledger {
                out.push(format!(
                    "the simulator's fills hold {sim:?}, the ledger {ledger:?}"
                ));
            }
        }
        let after_close = self
            .today
            .as_ref()
            .is_some_and(|t| self.now >= t.schedule.plan().close);
        if after_close && !self.desk.ledger().reserved_usd().is_zero() {
            out.push(format!(
                "USD {} still reserved after the close",
                self.desk.ledger().reserved_usd()
            ));
        }
        out
    }

    /// Each check with IBKR since this was last asked, oldest first, for `trd.ReconciliationRun`.
    pub fn take_rounds(&mut self) -> Vec<Checked> {
        std::mem::take(&mut self.rounds)
    }

    /// You asked for a check from the reconciliation screen: it runs at the next tick.
    pub fn ask_for_check(&mut self) {
        self.timetable.ask();
    }

    /// The shares you hold yourself in the account, which IBKR reports together with the bot's. A change is
    /// checked against IBKR at the next tick.
    pub fn set_yours(&mut self, yours: BTreeMap<Symbol, Decimal>) {
        if self.yours != yours {
            let e = Event::new(Actor::User, "YOUR_SHARES")
                .env(Self::HENV)
                .details(&json!({
                    "shares": yours
                        .iter()
                        .map(|(s, q)| (s.to_string(), q.normalize().to_string()))
                        .collect::<BTreeMap<_, _>>(),
                }));
            self.record(e);
            self.yours = yours;
            self.timetable.ask();
        }
    }

    /// The shares you marked as yours.
    pub fn yours(&self) -> &BTreeMap<Symbol, Decimal> {
        &self.yours
    }

    /// You chose "take IBKR's figure" on the reconciliation screen: the next check, which runs at the next
    /// tick, books the gap between IBKR's USD balance and the books' as a BROKER_SYNC row (Doc 2: the broker is
    /// the truth).
    pub fn take_broker_cash(&mut self, by: &str) {
        self.take_cash = Some(by.to_string());
        self.timetable.ask();
    }

    /// You cleared the block an order of yours at IBKR put on a stock's entries (Doc 8, 8.8). If the order is
    /// still there, the next check blocks the stock again. False when the stock wasn't blocked.
    pub fn clear_order_block(&mut self, s: &Symbol, by: &str) -> bool {
        let cleared = self.desk.clear_block(s, crate::desk::Block::ForeignOrder);
        if cleared {
            let e = Event::new(Actor::User, "ORDER_BLOCK_CLEARED")
                .env(Self::HENV)
                .details(&json!({ "symbol": s.to_string(), "by": by }));
            self.record(e);
            self.timetable.ask();
        }
        cleared
    }

    /// The stocks whose entries wait because IBKR holds an order for them that the bot didn't place.
    pub fn blocked_by_your_orders(&self) -> Vec<Symbol> {
        self.desk.blocked_by(crate::desk::Block::ForeignOrder)
    }

    /// The reconciliation with IBKR, when its timetable says one is due (Doc 8, 8.8; PORT-2): at startup, after
    /// a reconnect, when the database is back, at the close, when you ask, and every 5 minutes. IBKR is read and
    /// judged against the desk's books, the desk carries out what the check asks, and the result goes to the
    /// health board, where a difference suspends this account's entries until you resolve it.
    async fn broker_check(&mut self) {
        let Some(standing) = self.desk.venue_standing() else {
            return;
        };
        let database_ok = matches!(
            self.monitor.last(Check::Database),
            Some((Status::Healthy, _))
        );
        let plan = self.today.as_ref().map(|t| t.schedule.plan().clone());
        let closed_session = match (&self.today, &plan) {
            (Some(t), Some(p)) if self.now >= p.close => Some(t.session.date),
            // Today's session has opened and not closed: the last one that closed is an earlier one.
            (Some(t), _) => self.last_session.filter(|d| *d < t.session.date),
            (None, _) => self.last_session,
        };
        let facts = Facts {
            link_up: standing.link_up,
            reconcile_requests: standing.reconcile_requests,
            database_ok,
            closed_session,
        };
        let Some(why) = self.timetable.due(self.mono, &facts) else {
            return;
        };
        let Some(look) = self.desk.venue_look().await else {
            return;
        };
        if look.seen.cash.is_some() {
            self.last_cash = look.seen.cash;
        }
        // An account whose books are empty starts from IBKR's own balance.
        if let Some(cash) = look.seen.cash {
            match self.desk.open_cash(cash.usd) {
                Ok(true) => {
                    let e = Event::new(Actor::System, "BROKER_SYNC")
                        .env(Self::HENV)
                        .details(&json!({ "usd": cash.usd.to_string() }));
                    self.record(e);
                }
                Ok(false) => {}
                Err(e) => self
                    .alerts
                    .push(format!("IBKR's balance couldn't be booked: {e}")),
            }
        }
        // "Take IBKR's figure": the books' USD is made IBKR's before the two are compared.
        if let Some(by) = self.take_cash.take() {
            match look.seen.cash {
                Some(cash) => {
                    let books = self.desk.ledger().cash(domain::Currency::Usd);
                    let change = cash.usd - books;
                    if change.is_zero() {
                        // Nothing to book.
                    } else if let Err(e) = self.desk.sync_cash(change) {
                        self.alerts
                            .push(format!("IBKR's balance couldn't be booked: {e}"));
                    } else {
                        let e = Event::new(Actor::User, "BROKER_SYNC")
                            .env(Self::HENV)
                            .details(&json!({
                                "usd": cash.usd.to_string(),
                                "books_usd": books.to_string(),
                                "change_usd": change.to_string(),
                                "by": by,
                            }));
                        self.record(e);
                    }
                }
                None => self.alerts.push(
                    "IBKR's balance isn't known yet, so it wasn't taken as the books' own. Ask again \
                     once the account's check has read it."
                        .into(),
                ),
            }
        }
        let trading = plan
            .as_ref()
            .is_some_and(|p| self.now >= p.open && self.now < p.close);
        let intents = self.desk.open_intents();
        let ledger = self.desk.reconcile_ledger(&self.yours);
        let (filled, cash_moved) = self.desk.take_moved();
        let filled_since: std::collections::HashSet<String> =
            filled.iter().map(|s| s.as_str().to_string()).collect();
        let round = self.reconciler.judge(
            why,
            trading,
            &Books {
                intents: &intents,
                ledger: &ledger,
                ledger_usd: self.desk.ledger().cash(domain::Currency::Usd),
                reserved_usd: self.desk.ledger().reserved_usd(),
                filled_since: &filled_since,
                cash_moved_since: cash_moved,
            },
            &look.seen,
            self.now.timestamp_millis(),
        );
        if matches!(round.outcome, Outcome::Failed(_)) {
            self.timetable.failed(self.mono);
        } else {
            self.timetable.done(self.mono, &facts, &round);
        }
        self.desk
            .set_entry_cash(Some(round.cash.for_entries.unwrap_or(Decimal::ZERO)));
        let cx = self.context();
        let failed = self
            .desk
            .apply_all(&round.actions, &look.fills, &look.commissions, &cx)
            .await;
        self.after_desk();
        self.alerts.extend(round.alerts.iter().cloned());
        self.alerts.extend(
            failed.iter().map(|f| {
                format!("The reconciliation asked for something the desk couldn't do: {f}")
            }),
        );
        // The account's own books must add up too.
        let own = self.reconcile().await;
        self.last_reconcile = Some(self.mono);
        if let Some(status) = round.status() {
            let status = match (status, own.is_empty()) {
                (s, true) => s,
                (Status::Down(d), false) => Status::Down(format!("{d}; {}", own.join("; "))),
                (_, false) => Status::Down(own.join("; ")),
            };
            self.monitor
                .report(Check::Reconciled(Self::HENV), status, self.mono);
        }
        if round.unexpected().is_some() && !self.bot.triggers().contains(&Trigger::Unexpected) {
            self.bot.raise(Trigger::Unexpected);
            let e = Event::new(Actor::System, "TRIGGER_RAISED")
                .env(Self::HENV)
                .details(&json!({ "trigger": Trigger::Unexpected.code() }));
            self.record(e);
        }
        if why == Why::Close
            || round.outcome != Outcome::Ok
            || !own.is_empty()
            || !failed.is_empty()
        {
            let differences: Vec<String> = round
                .differences
                .iter()
                .map(|d| d.line())
                .chain(own.iter().cloned())
                .collect();
            let e = Event::new(Actor::System, "RECONCILED")
                .env(Self::HENV)
                .details(&json!({
                    "why": why.db_name(),
                    "outcome": round.outcome.db_name(),
                    "differences": differences,
                }));
            self.record(e);
        }
        self.rounds.push(Checked {
            at: self.now,
            round,
        });
    }

    /// The shadow simulator's comparison rows that are due (Doc 9, 9.10). Their times count from the desk's
    /// epoch ([`Desk::epoch`]). With `all`, every ended order's row, for a shutdown. A Virtual account has none.
    pub fn take_shadow(&mut self, all: bool) -> Vec<crate::shadow::Row> {
        self.desk.venue_mut().take_shadow_rows(all)
    }

    /// Reconciles and reports the result to the monitor. The audit keeps the after-close run and any that differs.
    async fn reconcile_and_report(&mut self, after_close: bool) -> Vec<String> {
        let differences = self.reconcile().await;
        self.last_reconcile = Some(self.mono);
        let status = if differences.is_empty() {
            Status::Healthy
        } else {
            Status::Down(differences.join("; "))
        };
        self.monitor
            .report(Check::Reconciled(Self::HENV), status, self.mono);
        if after_close || !differences.is_empty() {
            let e = Event::new(Actor::System, "RECONCILED")
                .env(Self::HENV)
                .details(&json!({ "differences": differences }));
            self.record(e);
        }
        differences
    }

    fn record(&mut self, event: Event) {
        self.next_audit_id += 1;
        if let Err(e) = self.audit.append(self.next_audit_id, self.now, event) {
            self.alerts.push(format!("audit: a row was refused: {e}"));
        }
    }
}

fn correction(r: &Rejection) -> String {
    match r {
        Rejection::Envelope(v) => corrective_message(v),
        Rejection::Schema(m) => format!(
            "Your answer was rejected and nothing was applied: it does not match the schema ({m}). Send the complete answer again."
        ),
    }
}

/// What the desk did about a stop IBKR hadn't confirmed, in words for the alert.
fn stop_check_words(a: crate::desk::StopCheck) -> &'static str {
    use crate::desk::StopCheck as C;
    match a {
        C::AlreadyProtected => "IBKR holds it working, so only its report was late",
        C::NothingToProtect => "it has already sold",
        C::NewStop => "IBKR didn't have it working, so one new stop went",
        C::NewStopRefused => {
            "IBKR didn't have it working, and another sell there could sell the same shares, so no new stop went and the position has no stop"
        }
        C::Exit => {
            "IBKR didn't have it working and the bid was at or below the stop, so the position is exiting"
        }
        C::CancelThenWait => {
            "IBKR's answer couldn't be read, so the stop is cancelled and a new one goes once IBKR says it has ended"
        }
    }
}
