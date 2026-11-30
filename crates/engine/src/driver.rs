//! The loop that drives one engine in the service (Doc 5; RISK-4): the halts first, then the market data and the
//! health reports in the order they come, and the clock every second.
//!
//! * **A halt goes first.** The loop waits on the halts, the inputs and the clock at once, and looks at the halts
//!   before anything else whenever more than one is ready. The engine also reads the halts itself at every entry
//!   ([`Engine::follow_halts`]), so a halt that arrives in the middle of a long step (an AI call) closes entries the
//!   moment it applies; the loop's [`Engine::halt`] then cancels the entries working and writes the rows.
//! * **A resume is yours.** When the halt that covered Virtual is lifted (from the dashboard, with the PIN), the loop
//!   resolves the engine's halt and resumes it, so entries open again once every check allows them.
//! * **What it shows.** After every step the loop publishes [`Shown`]: whether entries are open, and the bot's state.

use crate::bot::{State, Trigger};
use crate::engine::{Advisor, Engine};
use chrono::{DateTime, Utc};
use ops::Millis;
use ops::halts::HaltSet;
use ops::health::{Check, Env as HealthEnv, Status};
use rust_decimal::Decimal;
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

fn shown<A: Advisor>(e: &Engine<A>) -> Shown {
    Shown {
        entries_open: e.entries_open(),
        halted: e.halted(),
        state: e.bot().state(),
    }
}

/// Makes the engine match the halts: halted while one covers Virtual, resumed once none does.
async fn follow<A: Advisor, C: Clock>(e: &mut Engine<A>, set: &HaltSet, clock: &C) {
    let raised = e.bot().triggers().contains(&Trigger::Halt);
    match set.why(HealthEnv::Virtual) {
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
pub async fn run<A: Advisor, C: Clock>(
    mut engine: Engine<A>,
    mut halts: watch::Receiver<HaltSet>,
    mut inputs: mpsc::Receiver<Input>,
    clock: C,
    out: watch::Sender<Shown>,
) -> Engine<A> {
    engine.follow_halts(halts.clone());
    // A halt from before the start (the database's rows) applies before anything else.
    let first = halts.borrow_and_update().clone();
    follow(&mut engine, &first, &clock).await;
    out.send_replace(shown(&engine));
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
    }
    engine
}
