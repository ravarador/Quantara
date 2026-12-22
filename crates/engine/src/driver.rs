//! The loop that drives one engine in the service (Doc 5; RISK-4): the halts first, then the market data and the
//! health reports in the order they come, and the clock every second.
//!
//! * **A halt goes first.** The loop waits on the halts, the inputs and the clock at once, and looks at the halts
//!   before anything else whenever more than one is ready. The engine also reads the halts itself at every entry
//!   ([`Engine::follow_halts`]), so a halt that arrives in the middle of a long step (an AI call) closes entries the
//!   moment it applies; the loop's [`Engine::halt`] then cancels the entries working and writes the rows.
//! * **A resume is yours.** When the halt that covered the engine's environment is lifted (from the dashboard, with the PIN), the loop
//!   resolves the engine's halt and resumes it, so entries open again once every check allows them.
//! * **What it shows.** After every step the loop publishes [`Shown`]: whether entries are open, and the bot's state.
//!   An observer ([`run_observed`]) also sees the whole engine after every step, so the service can save what the
//!   step added (the AI's calls, once their answers are checked) and pass its alerts on.
//! * **What the service tells it.** Besides prices and health, the loop takes what the database says: the approvals,
//!   earnings dates, corporate actions, history, the day's USD.CAD and the limits; and what the morning's wide search
//!   found. Each is applied between steps.

use crate::bot::{State, Trigger};
use crate::engine::{Advisor, Engine};
use crate::universe::{Approval, CorporateAction};
use crate::venue::Venue;
use calendar::earnings::Release;
use chrono::{DateTime, NaiveDate, Utc};
use ops::Millis;
use ops::halts::HaltSet;
use ops::health::{Check, Status};
use risk::Limits;
use rust_decimal::Decimal;
use std::collections::BTreeMap;
use std::time::Duration;
use tokio::sync::{mpsc, watch};

/// How often the engine's clock moves on without any input.
pub const TICK: Duration = Duration::from_secs(1);

/// What the loop is given.
#[derive(Debug, Clone)]
pub enum Input {
    Bar(domain::Bar),
    Quote(domain::Quote),
    /// The market data hub found this stock stale or blocked: its entries stop until two fresh bars (Doc 5, 5.3).
    Stale(domain::Symbol),
    Report(Check, Status),
    Disk(Decimal),
    Skew(u64),
    /// Every approval in force, as `trd.UniverseEntry` holds them now (UNI-3, UNI-4).
    Universe(Vec<Approval>),
    /// One stock's earnings dates in force (Doc 8, 8.11).
    Earnings(domain::Symbol, Vec<Release>),
    /// The corporate actions you entered (Doc 9, 9.7).
    Actions(Vec<CorporateAction>),
    /// A stock's earlier sessions: daily bars, oldest first, and each session's 1-minute volumes.
    History {
        symbol: domain::Symbol,
        daily: Vec<domain::Bar>,
        volumes: Vec<Vec<Decimal>>,
    },
    /// The approvals and the history of each of their stocks have been read since the start.
    HistoryRead,
    /// Today's USD.CAD: the mid, and the ask a conversion pays.
    Fx {
        mid: Decimal,
        ask: Decimal,
    },
    /// The limits in effect now (Doc 7, 7.7).
    Limits(Limits),
    /// The cash plan's Settings amount: the USD the account should hold before the open (Doc 8, 8.10).
    CashPlan(Decimal),
    /// The reconciliation screen's "Check now" (Doc 8, 8.8).
    AskCheck,
    /// The shares you marked as yours in the account (`trd.ManualHolding`), all of them.
    Yours(BTreeMap<domain::Symbol, Decimal>),
    /// "Take IBKR's figure" for the account's cash, and who chose it.
    TakeCash(String),
    /// You cleared the block an order of yours put on this stock's entries, and who did.
    ClearOrderBlock(domain::Symbol, String),
    /// You dealt with what a reconciliation found, a difference or a position the bot didn't open, so the bot
    /// may run again: the reconciliation screen's "Resume".
    ResumeReconciled,
    /// You cleared a hold on the dashboard's panel, and who did: the trigger, then Running (Doc 5, 5.3).
    ClearHold(Trigger, String),
    /// Virtual's simulator settings as saved now: a change waits for the next open once an order is booked.
    SimModel(sim::model::Model),
    /// The scanner's suggestions Claude may judge today, and whether the environment's Settings let it (V004).
    Candidates(crate::picks::Candidates),
    /// How strong the morning's wide search found each of the most traded stocks on this day, in percent.
    Strengths(NaiveDate, BTreeMap<domain::Symbol, Decimal>),
}

/// The time, as the engine takes it: the wall clock and a monotonic one.
pub trait Clock: Send {
    fn now(&self) -> DateTime<Utc>;
    fn mono(&self) -> Millis;
}

/// The PC's clocks.
pub struct Wall {
    start: tokio::time::Instant,
}

impl Wall {
    pub fn new() -> Wall {
        Wall {
            start: tokio::time::Instant::now(),
        }
    }
}

impl Default for Wall {
    fn default() -> Self {
        Wall::new()
    }
}

impl Clock for Wall {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
    fn mono(&self) -> Millis {
        Millis::try_from(self.start.elapsed().as_millis()).unwrap_or(Millis::MAX)
    }
}

/// What the dashboard shows of the engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shown {
    pub entries_open: bool,
    pub halted: bool,
    pub state: State,
}

fn shown<A: Advisor, V: Venue>(e: &Engine<A, V>) -> Shown {
    Shown {
        entries_open: e.entries_open(),
        halted: e.halted(),
        state: e.bot().state(),
    }
}

/// Makes the engine match the halts: halted while one covers its environment, resumed once none does.
async fn follow<A: Advisor, V: Venue, C: Clock>(e: &mut Engine<A, V>, set: &HaltSet, clock: &C) {
    let raised = e.bot().triggers().contains(&Trigger::Halt);
    match set.why(Engine::<A, V>::HENV) {
        Some((_, h)) if !raised => {
            e.halt(h.actor, clock.now(), clock.mono()).await;
        }
        None if raised
            && e.resolve(Trigger::Halt, clock.now(), clock.mono())
                .await
                .is_ok() =>
        {
            // Paused to Running; with another trigger still raised it stays where it is.
            let _ = e.resume(clock.now());
        }
        _ => {}
    }
}

/// Runs `engine` until `inputs` closes, and gives it back. `halts` is the service's halts; `out` hears what the
/// engine shows after every step.
pub async fn run<A: Advisor, V: Venue, C: Clock>(
    engine: Engine<A, V>,
    halts: watch::Receiver<HaltSet>,
    inputs: mpsc::Receiver<Input>,
    clock: C,
    out: watch::Sender<Shown>,
) -> Engine<A, V> {
    run_observed(engine, halts, inputs, clock, out, |_: &mut Engine<A, V>| {}).await
}

/// [`run`], with `observe` called after every step with the engine as the step left it.
pub async fn run_observed<A: Advisor, V: Venue, C: Clock, O: FnMut(&mut Engine<A, V>) + Send>(
    mut engine: Engine<A, V>,
    mut halts: watch::Receiver<HaltSet>,
    mut inputs: mpsc::Receiver<Input>,
    clock: C,
    out: watch::Sender<Shown>,
    mut observe: O,
) -> Engine<A, V> {
    engine.follow_halts(halts.clone());
    // A halt from before the start (the database's rows) applies before anything else.
    let first = halts.borrow_and_update().clone();
    follow(&mut engine, &first, &clock).await;
    out.send_replace(shown(&engine));
    observe(&mut engine);
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut halts_open = true;
    loop {
        tokio::select! {
            biased;
            changed = halts.changed(), if halts_open => {
                if changed.is_err() {
                    // The halts went away with the service: the last state stays.
                    halts_open = false;
                    continue;
                }
                let set = halts.borrow_and_update().clone();
                follow(&mut engine, &set, &clock).await;
            }
            input = inputs.recv() => {
                let Some(input) = input else { break };
                let (now, mono) = (clock.now(), clock.mono());
                match input {
                    Input::Bar(b) => engine.bar(&b, now, mono).await,
                    Input::Quote(q) => engine.quote(&q, now, mono).await,
                    Input::Stale(s) => engine.stale(&s),
                    Input::Report(c, s) => engine.report(c, s, mono),
                    Input::Disk(free) => engine.report_disk(free, mono),
                    Input::Skew(ms) => engine.report_skew(ms, mono),
                    Input::Universe(a) => engine.set_universe(a, now),
                    Input::Earnings(s, r) => engine.set_earnings(&s, r),
                    Input::Actions(a) => engine.set_corporate_actions(a),
                    Input::History { symbol, daily, volumes } => {
                        engine.seed_history(&symbol, daily, volumes)
                    }
                    Input::HistoryRead => engine.history_read(),
                    Input::Fx { mid, ask } => engine.set_fx(mid, ask),
                    Input::Limits(l) => engine.set_limits(l, now),
                    Input::CashPlan(usd) => engine.set_cash_plan(usd),
                    Input::AskCheck => engine.ask_for_check(),
                    Input::Yours(y) => engine.set_yours(y),
                    Input::TakeCash(by) => engine.take_broker_cash(&by),
                    Input::ClearOrderBlock(s, by) => {
                        engine.clear_order_block(&s, &by);
                    }
                    Input::ResumeReconciled => {
                        // Paused to Running; with another trigger still raised it stays where it is. If IBKR
                        // still shows what raised one, the next check raises it again.
                        for t in [Trigger::ReconMismatch, Trigger::Unexpected] {
                            if engine.bot().triggers().contains(&t) {
                                let _ = engine.resolve(t, now, mono).await;
                            }
                        }
                        let _ = engine.resume(now);
                        engine.ask_for_check();
                    }
                    Input::ClearHold(t, by) => {
                        let _ = engine.clear_hold(t, &by, now, mono).await;
                    }
                    Input::SimModel(m) => engine.set_sim_model(m),
                    Input::Candidates(c) => engine.set_candidates(c),
                    Input::Strengths(day, s) => engine.set_strengths(day, s),
                }
            }
            _ = tick.tick() => engine.tick(clock.now(), clock.mono()).await,
        }
        out.send_if_modified(|s| {
            let now = shown(&engine);
            let changed = *s != now;
            *s = now;
            changed
        });
        observe(&mut engine);
    }
    engine
}
