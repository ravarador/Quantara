//! The hub at work: subscriptions on the feed, every instrument's events through [`Hub`], the engines' events out,
//! bars and gaps to the store once a second, and backfills from the history source.
//!
//! The store is behind [`Sink`] so the tests can watch every write; production uses [`crate::StoreSink`]. A write
//! that fails is kept and tried again on the next second, up to [`MAX_PENDING`] rows, so a short database outage
//! loses nothing; the Database check (Doc 10, 10.5) stops entries meanwhile.

use crate::hub::{Backfill, GapKey, Hub, HubEvent, Out, Settings, TooManyLines, Write};
use domain::{Bar, MarketEvent, Symbol};
use ports::{HistorySource, MarketDataFeed};
use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

/// Rows kept for a retry while the store refuses writes; beyond this the oldest are dropped and counted.
pub const MAX_PENDING: usize = 100_000;

/// One second's writes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Batch {
    pub bars_5s: Vec<Bar>,
    pub bars_1m: Vec<Bar>,
    pub gaps: Vec<GapRow>,
}

impl Batch {
    pub fn is_empty(&self) -> bool {
        self.bars_5s.is_empty() && self.bars_1m.is_empty() && self.gaps.is_empty()
    }

    fn len(&self) -> usize {
        self.bars_5s.len() + self.bars_1m.len() + self.gaps.len()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct GapRow {
    pub key: GapKey,
    pub symbol: Symbol,
    pub from: chrono::DateTime<chrono::Utc>,
    pub to: chrono::DateTime<chrono::Utc>,
    pub reason: domain::GapReason,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SinkError(pub String);

impl fmt::Display for SinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "market data store: {}", self.0)
    }
}

impl std::error::Error for SinkError {}

/// Where bars and gaps are kept.
pub trait Sink: Send + Sync + 'static {
    /// Stores one second's bars and gaps. Storing the same rows again must change nothing.
    fn write(&self, batch: &Batch) -> impl Future<Output = Result<(), SinkError>> + Send;

    /// Stores a gap's IBKR history bars and marks it backfilled, together.
    fn backfilled(
        &self,
        key: GapKey,
        bars: &[Bar],
    ) -> impl Future<Output = Result<(), SinkError>> + Send;
}

impl<S: Sink> Sink for Arc<S> {
    fn write(&self, batch: &Batch) -> impl Future<Output = Result<(), SinkError>> + Send {
        (**self).write(batch)
    }

    fn backfilled(
        &self,
        key: GapKey,
        bars: &[Bar],
    ) -> impl Future<Output = Result<(), SinkError>> + Send {
        (**self).backfilled(key, bars)
    }
}

/// The PC's clock: Unix milliseconds, and whether the exchange is in regular hours (from the calendar).
pub type Clock = Arc<dyn Fn() -> (i64, bool) + Send + Sync>;

/// What a running hub is asked to do.
#[derive(Debug)]
pub enum Command {
    /// Follow this universe: subscribe what's new, unsubscribe what's gone. Refused whole if it needs too many lines.
    Universe {
        symbols: Vec<Symbol>,
        /// Followed beside them; one that is among them too counts like the rest.
        aside: Vec<Symbol>,
        reply: oneshot::Sender<Result<Followed, TooManyLines>>,
    },
}

/// What a universe change did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Followed {
    pub added: Vec<Symbol>,
    pub removed: Vec<Symbol>,
    /// Instruments the feed refused, with its reason; they hold no line.
    pub refused: Vec<(Symbol, String)>,
}

/// Counts, for the logs and the dashboard.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Counts {
    pub written: u64,
    pub write_failures: u64,
    pub dropped: u64,
    pub backfills: u64,
    pub backfill_failures: u64,
}

/// A handle on a running hub.
#[derive(Clone)]
pub struct Handle {
    commands: mpsc::Sender<Command>,
}

impl Handle {
    pub async fn universe(&self, symbols: Vec<Symbol>) -> Result<Followed, TooManyLines> {
        self.universe_and(symbols, Vec::new()).await
    }

    /// The same with other instruments aside, which nobody trades: the feed's state never waits for their prices.
    pub async fn universe_and(
        &self,
        symbols: Vec<Symbol>,
        aside: Vec<Symbol>,
    ) -> Result<Followed, TooManyLines> {
        let (reply, rx) = oneshot::channel();
        let command = Command::Universe {
            symbols,
            aside,
            reply,
        };
        if self.commands.send(command).await.is_err() {
            return Ok(Followed::default());
        }
        rx.await.unwrap_or_else(|_| Ok(Followed::default()))
    }
}

/// Starts the hub. Its events go to `out`; it stops when every [`Handle`] is dropped or `out` is closed, and
/// returns its counts.
pub fn start<F, H, S>(
    feed: Arc<F>,
    history: Arc<H>,
    sink: Arc<S>,
    settings: Settings,
    clock: Clock,
    out: mpsc::Sender<HubEvent>,
) -> (Handle, JoinHandle<Counts>)
where
    F: MarketDataFeed,
    H: HistorySource,
    S: Sink,
{
    let (commands, rx) = mpsc::channel(16);
    let (done_tx, done) = mpsc::channel(256);
    let runner = Runner {
        feed,
        history,
        sink,
        clock,
        out,
        hub: Hub::new(settings),
        forwards: HashMap::new(),
        pending: Batch::default(),
        waiting: Vec::new(),
        done: done_tx,
        counts: Counts::default(),
    };
    (Handle { commands }, tokio::spawn(runner.run(rx, done)))
}

struct Runner<F, H, S> {
    feed: Arc<F>,
    history: Arc<H>,
    sink: Arc<S>,
    clock: Clock,
    out: mpsc::Sender<HubEvent>,
    hub: Hub,
    forwards: HashMap<Symbol, JoinHandle<()>>,
    pending: Batch,
    /// Backfills whose gap rows are still pending; they start once the store has the rows.
    waiting: Vec<Backfill>,
    done: mpsc::Sender<(GapKey, bool)>,
    counts: Counts,
}

impl<F: MarketDataFeed, H: HistorySource, S: Sink> Runner<F, H, S> {
    async fn run(
        mut self,
        mut commands: mpsc::Receiver<Command>,
        mut done: mpsc::Receiver<(GapKey, bool)>,
    ) -> Counts {
        let (events_tx, mut events) = mpsc::channel::<MarketEvent>(8192);
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let outs = tokio::select! {
                biased;
                c = commands.recv() => match c {
                    Some(Command::Universe { symbols, aside, reply }) => {
                        let r = self.universe(symbols, aside, &events_tx).await;
                        let _ = reply.send(r);
                        Vec::new()
                    }
                    None => break,
                },
                Some((key, ok)) = done.recv() => {
                    if ok {
                        self.counts.backfills += 1;
                    } else {
                        self.counts.backfill_failures += 1;
                    }
                    self.hub.backfilled(key, ok, self.now().0);
                    Vec::new()
                }
                Some(e) = events.recv() => self.hub.on_event(e, self.now().0),
                _ = tick.tick() => {
                    let (now, in_session) = self.now();
                    let outs = self.hub.on_clock(now, in_session);
                    self.flush().await;
                    outs
                }
            };
            if !self.apply(outs).await {
                break;
            }
        }
        for (s, f) in self.forwards.drain() {
            f.abort();
            self.feed.unsubscribe(&s).await;
        }
        self.flush().await;
        self.counts
    }

    fn now(&self) -> (i64, bool) {
        (self.clock)()
    }

    async fn universe(
        &mut self,
        mut symbols: Vec<Symbol>,
        aside: Vec<Symbol>,
        events: &mpsc::Sender<MarketEvent>,
    ) -> Result<Followed, TooManyLines> {
        let aside: BTreeSet<Symbol> = aside.into_iter().filter(|s| !symbols.contains(s)).collect();
        symbols.extend(aside.iter().cloned());
        let plan = self.hub.plan(&symbols)?;
        self.hub.set_aside(aside);
        let mut f = Followed::default();
        for s in plan.remove {
            self.hub.unsubscribe(&s);
            if let Some(h) = self.forwards.remove(&s) {
                h.abort();
            }
            self.feed.unsubscribe(&s).await;
            f.removed.push(s);
        }
        for s in plan.add {
            match self.feed.subscribe(&s).await {
                Ok(mut rx) => {
                    self.hub.subscribe(&s, self.now().0)?;
                    let tx = events.clone();
                    let h = tokio::spawn(async move {
                        while let Some(e) = rx.recv().await {
                            if tx.send(e).await.is_err() {
                                break;
                            }
                        }
                    });
                    self.forwards.insert(s.clone(), h);
                    f.added.push(s);
                }
                Err(e) => f.refused.push((s, e.0)),
            }
        }
        Ok(f)
    }

    /// Sends the events on and queues the writes; `false` once nobody listens.
    async fn apply(&mut self, outs: Vec<Out>) -> bool {
        for o in outs {
            match o {
                Out::Event(e) => {
                    if self.out.send(e).await.is_err() {
                        return false;
                    }
                }
                Out::Write(Write::Bar5s(b)) => self.pending.bars_5s.push(b),
                Out::Write(Write::Bar1m(b)) => self.pending.bars_1m.push(b),
                Out::Write(Write::Gap {
                    key,
                    symbol,
                    from,
                    to,
                    reason,
                }) => self.pending.gaps.push(GapRow {
                    key,
                    symbol,
                    from,
                    to,
                    reason,
                }),
                Out::Backfill(b) => {
                    // The gap's row goes first, so the backfill finds it; while the store refuses, it waits.
                    self.waiting.push(b);
                    self.flush().await;
                }
            }
        }
        true
    }

    fn backfill(&self, b: Backfill) {
        let (history, sink, done) = (self.history.clone(), self.sink.clone(), self.done.clone());
        tokio::spawn(async move {
            let ok = match history.minute_bars(&b.symbol, b.from, b.to).await {
                Ok(bars) => sink.backfilled(b.key, &bars).await.is_ok(),
                Err(_) => false,
            };
            let _ = done.send((b.key, ok)).await;
        });
    }

    async fn flush(&mut self) {
        if !self.pending.is_empty() {
            self.write().await;
        }
        if self.pending.gaps.is_empty() {
            for b in std::mem::take(&mut self.waiting) {
                self.backfill(b);
            }
        }
    }

    async fn write(&mut self) {
        match self.sink.write(&self.pending).await {
            Ok(()) => {
                self.counts.written += self.pending.len() as u64;
                self.pending = Batch::default();
            }
            Err(_) => {
                self.counts.write_failures += 1;
                // Over the limit, the oldest 5-second bars go first, then the oldest 1-minute bars; gaps are kept,
                // so every missing period is still recorded and backfilled.
                let mut excess = self.pending.len().saturating_sub(MAX_PENDING);
                for bars in [&mut self.pending.bars_5s, &mut self.pending.bars_1m] {
                    let n = excess.min(bars.len());
                    bars.drain(..n);
                    excess -= n;
                    self.counts.dropped += n as u64;
                }
            }
        }
    }
}
