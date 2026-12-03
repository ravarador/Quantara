//! One Virtual account at work (Docs 5 and 9): each stock's strategy on closed bars, the risk check and sizing
//! for every entry, the orders and their protection, and every fill into the ledger with Virtual's costs.
//!
//! The desk is the account's single writer: its account actor saves each intent before it goes to the simulator
//! and tracks positions from the fills, and the same task records each fill in the ledger, so the two always agree
//! (the after-close reconciliation checks it).
//!
//! The simulator's adapter takes single orders, not brackets, so the desk links a position's stop with its target
//! itself: whichever fills cancels the other at once, and the pair counts once against the shares held, as IBKR's
//! bracket does (Doc 5, 5.5). Stops only move up. An exit first cancels the stop and the target and waits until
//! both are gone (Doc 5, 5.5's fallback, since there is no one-cancels-all route to keep the stop working), then
//! sells as a marketable limit at the bid less the larger of 1 cent and 5 basis points, re-priced every 15 seconds,
//! and from the fourth try 1% below the bid.

use crate::runner::Step;
use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use domain::{
    AccountId, Bar, BotId, Env, Horizon, IntentId, OrderIntent, OrderSpec, OrderType, PositionView,
    Purpose, Quote, RiskDecisionId, Side, Signal, Symbol, TimeInForce, Virtual,
};
use execution::ledger::{
    Budget, DEFAULT_FX_FEE_RATE, EntryContext, ExitReason, Fill, FxQuote, Ledger, LedgerError,
    Reservation, Why,
};
use execution::{AccountActor, BROKER_INBOX, SimAdapter};
use ports::{BrokerEvent, BrokerStatus};
use risk::sizing::{Commission, Sizing, SizingInput, size};
use risk::{Decision, Limits};
use rust_decimal::{Decimal, RoundingStrategy};
use sim::costs::{Fixed, RegFees, Segment, reg_fees};
use sim::engine::{Input, Ms};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use strategy::indicators::{Daily, Session as Features};
use tokio::sync::mpsc;

/// The unfilled rest of an entry is cancelled after this long (Doc 5, 5.5).
pub const ENTRY_TIMEOUT: TimeDelta = TimeDelta::seconds(60);
/// An exit not filled by now is re-priced at the current bid.
pub const EXIT_REPRICE: TimeDelta = TimeDelta::seconds(15);
/// From this try, the exit goes 1% below the bid.
pub const EXIT_LAST_TRY: u32 = 4;
/// The most an entry may pay over the signal bar's close, in percent.
pub const MAX_ENTRY_SLIPPAGE_PCT: Decimal = Decimal::from_parts(25, 0, 0, false, 2);
/// Costs may take at most this share of the planned profit, in percent (Doc 5, 5.6).
pub const MAX_COST_SHARE_PCT: Decimal = Decimal::from_parts(20, 0, 0, false, 0);
/// Bars of volume the liquidity cap looks at.
const LIQUIDITY_BARS: usize = 20;

fn cent_down(x: Decimal) -> Decimal {
    x.round_dp_with_strategy(2, RoundingStrategy::ToNegativeInfinity)
}

fn five_bp(price: Decimal) -> Decimal {
    (price * Decimal::new(5, 4)).max(Decimal::new(1, 2))
}

/// A trigger for one stock only (Doc 5, 5.3): it blocks that stock's entries and nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Block {
    /// Its prices went stale; clears after two fresh 1-minute bars in a row.
    Stale,
    /// Its strategy panicked; clears at the next session, or when you clear it.
    Fault,
    /// It opened more than 30% from its last close with no corporate action recorded: it may be a split nobody
    /// entered (Doc 9, 9.7). Clears only when you confirm.
    Gap,
}

/// What the desk did, for the audit trail, the dashboard and the tests.
#[derive(Debug, Clone, PartialEq)]
pub enum Note {
    /// An entry the risk check refused, with the rule that failed.
    Rejected {
        symbol: Symbol,
        rule: &'static str,
        at: DateTime<Utc>,
    },
    Entered {
        symbol: Symbol,
        intent: IntentId,
        qty: Decimal,
        limit: Decimal,
        strategy: &'static str,
        at: DateTime<Utc>,
    },
    Protected {
        symbol: Symbol,
        qty: Decimal,
        stop: Decimal,
        target: Option<Decimal>,
    },
    /// A morning check found no working stop and placed one again (Doc 5, 5.5).
    StopPlacedAgain {
        symbol: Symbol,
        stop: Decimal,
    },
    /// A stop couldn't be placed, so the position exits (Doc 10, 10.5).
    StopFailed {
        symbol: Symbol,
        why: String,
    },
    StopMoved {
        symbol: Symbol,
        from: Decimal,
        to: Decimal,
    },
    /// A signal the desk didn't act on, and why.
    Ignored {
        symbol: Symbol,
        why: String,
        at: DateTime<Utc>,
    },
    ExitStarted {
        symbol: Symbol,
        reason: ExitReason,
        at: DateTime<Utc>,
    },
    Closed {
        symbol: Symbol,
        reason: ExitReason,
        at: DateTime<Utc>,
    },
    StrategyFault {
        symbol: Symbol,
        message: String,
    },
    /// Something the ledger or the simulator refused, which should never happen: the engine suspends the account.
    Fault(String),
}

/// What the engine knows that the desk needs for one decision.
#[derive(Debug, Clone)]
pub struct Context {
    pub now: DateTime<Utc>,
    pub session: NaiveDate,
    pub open: DateTime<Utc>,
    pub close: DateTime<Utc>,
    pub hold_or_exit: DateTime<Utc>,
    pub entry_cutoff: DateTime<Utc>,
    pub break_before_next_session: bool,
    /// The bot is Running, no trigger is active, and every check an entry needs is fresh and up.
    pub entries_open: bool,
    /// Every check sending an order needs is fresh and up.
    pub sending_open: bool,
    /// The bot is in a state that manages positions.
    pub manage: bool,
    pub halted: bool,
    pub bot_status: risk::BotStatus,
    pub health: risk::Health,
    /// The stocks an approval in force lets the bot trade today.
    pub universe: BTreeSet<Symbol>,
    /// Whether each stock reports before the next open (Doc 8, 8.11); a stock with no known date isn't here.
    pub earnings_before_next_open: BTreeMap<Symbol, bool>,
    pub start_of_day_equity_cad: Decimal,
    pub day_trading_pnl_cad: Decimal,
    pub daily_loss_latched: bool,
    pub trading_equity_cad: Decimal,
    pub drawdown_peak_cad: Decimal,
    pub drawdown_latched: bool,
}

/// One `trd.RiskDecision` row: an entry's risk check, approved or refused, or the approval a stop, a target or an
/// exit gets as asked. An approval has its intent's id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RiskRow {
    pub id: u128,
    pub symbol: Symbol,
    pub is_entry: bool,
    pub requested: Decimal,
    pub approved: Option<Decimal>,
    pub failed_rule: Option<&'static str>,
    pub checks_json: String,
    pub at: DateTime<Utc>,
}

/// One `trd.OrderIntent` row, as it was when the desk sent it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntentRow {
    pub intent: OrderIntent<Virtual>,
    /// The stock's strategy and its version then.
    pub strategy: Option<(&'static str, u32)>,
    pub at: DateTime<Utc>,
}

/// What happened to an order: `trd.OrderEvent.EventType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderEventKind {
    /// The desk hands the order to the account's actor.
    SubmitRequested,
    /// The simulator has it.
    Acknowledged,
    Rejected,
    PartiallyFilled,
    Filled,
    CancelRequested,
    /// Cancelled, or a Day order that ended with its session.
    Cancelled,
}

impl OrderEventKind {
    pub const fn db_name(self) -> &'static str {
        match self {
            OrderEventKind::SubmitRequested => "SUBMIT_REQUESTED",
            OrderEventKind::Acknowledged => "ACKNOWLEDGED",
            OrderEventKind::Rejected => "REJECTED",
            OrderEventKind::PartiallyFilled => "PARTIALLY_FILLED",
            OrderEventKind::Filled => "FILLED",
            OrderEventKind::CancelRequested => "CANCEL_REQUESTED",
            OrderEventKind::Cancelled => "CANCELLED",
        }
    }

    /// The desk's own step, as against what the simulator said (`trd.OrderEvent.Source`).
    pub const fn from_desk(self) -> bool {
        matches!(
            self,
            OrderEventKind::SubmitRequested | OrderEventKind::CancelRequested
        )
    }
}

/// One `trd.OrderEvent` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderEventRow {
    pub intent: IntentId,
    pub kind: OrderEventKind,
    /// Shares filled so far, what is left of the order, and the average price of the fills so far.
    pub filled: Decimal,
    pub remaining: Decimal,
    pub avg_fill_price: Option<Decimal>,
    pub message: Option<String>,
    pub at: DateTime<Utc>,
}

/// What the desk decided and sent, and what became of each order, in order, for the database: a risk decision
/// always comes before its intent, and an intent before its events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Booked {
    Risk(RiskRow),
    Intent(IntentRow),
    Event(OrderEventRow),
}

#[derive(Debug, Clone)]
struct Order {
    symbol: Symbol,
    purpose: Purpose,
    exit_reason: ExitReason,
    qty: Decimal,
    filled: Decimal,
    /// What the fills so far were worth, for their average price.
    filled_value: Decimal,
    /// Filled whole, cancelled or refused: nothing more happens to it.
    ended: bool,
}

#[derive(Debug, Clone, Copy)]
struct Leg {
    intent: IntentId,
    price: Decimal,
    qty: Decimal,
    /// Cancelled to be placed again with this quantity and price.
    replace: Option<(Decimal, Decimal)>,
}

#[derive(Debug, Clone)]
struct Entry {
    intent: IntentId,
    sent: DateTime<Utc>,
    stop: Decimal,
    target: Option<Decimal>,
    filled: Decimal,
    cancelling: bool,
}

#[derive(Debug, Clone)]
struct ExitWork {
    reason: ExitReason,
    purpose: Purpose,
    order: Option<(IntentId, DateTime<Utc>)>,
    tries: u32,
    cancelling: bool,
    /// The stop and target were asked to make way for the exit.
    legs_cancelled: bool,
}

/// What the desk keeps about a position beyond the ledger's numbers.
#[derive(Debug, Clone)]
pub struct Held {
    pub strategy: &'static str,
    pub version: u32,
    pub horizon: Horizon,
    pub entry_session: NaiveDate,
    /// Sessions held, counting the entry day as 1.
    pub sessions: u32,
    pub stop: Decimal,
    pub target: Option<Decimal>,
    /// The price at which the position has moved 1R from its entry, for the hourly check.
    pub one_r: Decimal,
    pub ai_decision: Option<u128>,
    /// The strategy's reason for the entry, for the journal.
    pub entry_reason: &'static str,
}

/// A stock's bars, all oldest first.
#[derive(Debug, Clone, Copy, Default)]
pub struct History<'a> {
    /// Earlier sessions' daily bars.
    pub daily: &'a [Bar],
    /// Today's closed 1-minute bars.
    pub today: &'a [Bar],
    /// Earlier sessions' 1-minute volumes.
    pub volumes: &'a [Vec<Decimal>],
}

struct Stock {
    runner: Option<Box<dyn Step>>,
    ai_decision: Option<u128>,
    /// An assignment that waits for the open position to close (STR-3).
    next: Option<(Box<dyn Step>, Option<u128>)>,
    daily: Vec<Bar>,
    volumes: Vec<Vec<Decimal>>,
    today: Vec<Bar>,
    features: Option<Features>,
    quote: Option<Quote>,
    /// A closed bar's signals, waiting for a quote from the bar's close: an order is never priced from an old one.
    waiting: Vec<(Signal, Bar)>,
    blocks: BTreeSet<Block>,
    fresh_bars: u8,
    entered_today: bool,
    entry: Option<Entry>,
    stop: Option<Leg>,
    target: Option<Leg>,
    exit: Option<ExitWork>,
    held: Option<Held>,
}

impl Stock {
    fn new() -> Stock {
        Stock {
            runner: None,
            ai_decision: None,
            next: None,
            daily: Vec::new(),
            volumes: Vec::new(),
            today: Vec::new(),
            features: None,
            quote: None,
            waiting: Vec::new(),
            blocks: BTreeSet::new(),
            fresh_bars: 0,
            entered_today: false,
            entry: None,
            stop: None,
            target: None,
            exit: None,
            held: None,
        }
    }
}

pub struct Desk {
    account: AccountId<Virtual>,
    bot: BotId,
    actor: AccountActor<Virtual, SimAdapter>,
    events: mpsc::Receiver<BrokerEvent>,
    ledger: Ledger<Virtual>,
    limits: Limits,
    settings: risk::Settings,
    stocks: BTreeMap<Symbol, Stock>,
    orders: HashMap<IntentId, Order>,
    segments: HashMap<IntentId, Segment>,
    next_id: u128,
    /// The time of the last market input the simulator took.
    fed_ms: Ms,
    booked: Vec<Booked>,
    epoch: DateTime<Utc>,
    now: DateTime<Utc>,
    session: NaiveDate,
    usd_cad: Decimal,
    fx_ask: Decimal,
    sent: VecDeque<DateTime<Utc>>,
    entries_today: u32,
    fixed: Fixed,
    reg: RegFees,
    notes: Vec<Note>,
    /// What each working entry's position will be, until the entry ends.
    pending_held: HashMap<IntentId, Held>,
    /// The shares the account already held when this desk took it back at a start: the actor and the simulator
    /// of this run never saw them bought.
    baseline: BTreeMap<Symbol, Decimal>,
    /// From the run before: the session it had opened, the entries it made in it and the stocks they were in.
    /// The same session opened again carries on from them.
    resumed: Option<(NaiveDate, u32, BTreeSet<Symbol>)>,
}

impl Desk {
    pub fn new(
        account: AccountId<Virtual>,
        bot: BotId,
        limits: Limits,
        starting_cad: Decimal,
        epoch: DateTime<Utc>,
    ) -> Result<Desk, LedgerError> {
        let mut ledger = Ledger::new();
        ledger.deposit(domain::Currency::Cad, starting_cad, epoch)?;
        Desk::with_ledger(account, bot, limits, ledger, epoch)
    }

    fn with_ledger(
        account: AccountId<Virtual>,
        bot: BotId,
        limits: Limits,
        mut ledger: Ledger<Virtual>,
        epoch: DateTime<Utc>,
    ) -> Result<Desk, LedgerError> {
        let (tx, rx) = mpsc::channel(BROKER_INBOX);
        ledger.set_allocation(bot, Decimal::ONE_HUNDRED)?;
        Ok(Desk {
            account,
            bot,
            actor: AccountActor::new(account, SimAdapter::with_events(tx)),
            events: rx,
            ledger,
            limits,
            settings: risk::Settings::default(),
            stocks: BTreeMap::new(),
            orders: HashMap::new(),
            segments: HashMap::new(),
            next_id: 0,
            // Never before the desk's own start: an order placed first reaches the simulator at 0, and the
            // simulator takes nothing dated before what it has had.
            fed_ms: 0,
            booked: Vec::new(),
            epoch,
            now: epoch,
            session: epoch.date_naive(),
            usd_cad: Decimal::ONE,
            fx_ask: Decimal::ONE,
            sent: VecDeque::new(),
            entries_today: 0,
            fixed: Fixed::default(),
            reg: RegFees::default(),
            notes: Vec::new(),
            pending_held: HashMap::new(),
            baseline: BTreeMap::new(),
            resumed: None,
        })
    }

    /// What the desk knows that the account's books don't hold, as JSON, for the next start ([`Desk::restore`]):
    /// each position's strategy, stop and target, and the session's entries so far.
    pub fn kept(&self) -> serde_json::Value {
        let held: serde_json::Map<String, serde_json::Value> = self
            .stocks
            .iter()
            .filter_map(|(s, st)| {
                let h = st.held.as_ref()?;
                let params = st
                    .runner
                    .as_ref()
                    .filter(|r| r.code() == h.strategy)
                    .map(|r| r.params_json());
                Some((
                    s.as_str().to_string(),
                    serde_json::json!({
                        "strategy": h.strategy,
                        "params": params,
                        "entry_session": h.entry_session.to_string(),
                        "sessions": h.sessions,
                        "stop": h.stop.to_string(),
                        "target": h.target.map(|t| t.to_string()),
                        "one_r": h.one_r.to_string(),
                        "ai_decision": h.ai_decision.map(|d| d.to_string()),
                        "entry_reason": h.entry_reason,
                    }),
                ))
            })
            .collect();
        let entered: Vec<&str> = self
            .stocks
            .iter()
            .filter(|(_, st)| st.entered_today)
            .map(|(s, _)| s.as_str())
            .collect();
        // Before this run's first open, what the run before left is still what is true.
        let (session, entries, entered) = match &self.resumed {
            Some((d, n, syms)) => (*d, *n, syms.iter().map(|s| s.as_str()).collect::<Vec<_>>()),
            None => (self.session, self.entries_today, entered),
        };
        serde_json::json!({
            "session": session.to_string(),
            "entries_today": entries,
            "entered": entered,
            "held": held,
        })
    }

    /// The desk of an account taken back at a start: `ledger` is the account's books as they were saved, and
    /// `kept` what [`Desk::kept`] gave when they were. Every position gets its target and stop placed again, the
    /// stop last. A working entry isn't taken back: it ended with the run that sent it.
    pub async fn restore(
        account: AccountId<Virtual>,
        bot: BotId,
        limits: Limits,
        ledger: Ledger<Virtual>,
        epoch: DateTime<Utc>,
        kept: &serde_json::Value,
    ) -> Result<Desk, String> {
        let mut desk =
            Desk::with_ledger(account, bot, limits, ledger, epoch).map_err(|e| e.to_string())?;
        let text = |v: &serde_json::Value, k: &str| -> Result<String, String> {
            v.get(k)
                .and_then(|x| x.as_str())
                .map(str::to_string)
                .ok_or_else(|| format!("the kept state has no {k}"))
        };
        let dec = |v: &serde_json::Value, k: &str| -> Result<Decimal, String> {
            text(v, k)?
                .parse::<Decimal>()
                .map_err(|e| format!("the kept state's {k}: {e}"))
        };
        let date = |v: &serde_json::Value, k: &str| -> Result<NaiveDate, String> {
            text(v, k)?
                .parse::<NaiveDate>()
                .map_err(|e| format!("the kept state's {k}: {e}"))
        };
        let symbol = |s: &str| -> Result<Symbol, String> {
            Symbol::new(s).map_err(|e| format!("the kept state's stock {s}: {e:?}"))
        };
        let held = kept
            .get("held")
            .and_then(|h| h.as_object())
            .ok_or("the kept state has no positions list")?;
        let positions: BTreeSet<&str> =
            desk.ledger.positions().keys().map(|s| s.as_str()).collect();
        let kept_for: BTreeSet<&str> = held.keys().map(String::as_str).collect();
        if positions != kept_for {
            return Err(format!(
                "the books hold {positions:?} and the kept state knows {kept_for:?}"
            ));
        }
        let catalogue = strategy::catalogue();
        let mut protect = Vec::new();
        for (name, h) in held {
            let s = symbol(name)?;
            let code = text(h, "strategy")?;
            let info = catalogue.iter().find(|i| i.code == code).ok_or_else(|| {
                format!("{name} was entered by {code}, which is no longer a strategy")
            })?;
            let runner = match h.get("params").and_then(|p| p.as_str()) {
                Some(p) => Some(crate::runner::runner_from_json(info.code, p)?),
                None => None,
            };
            let target = match h.get("target") {
                Some(serde_json::Value::Null) | None => None,
                Some(_) => Some(dec(h, "target")?),
            };
            let ai_decision = match h.get("ai_decision").and_then(|d| d.as_str()) {
                Some(d) => Some(d.parse::<u128>().map_err(|e| format!("{name}: {e}"))?),
                None => None,
            };
            let stop = dec(h, "stop")?;
            let sessions = h
                .get("sessions")
                .and_then(|n| n.as_u64())
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| format!("{name}: the sessions held"))?;
            let st = desk.stocks.entry(s.clone()).or_insert_with(Stock::new);
            st.held = Some(Held {
                strategy: info.code,
                version: info.version,
                horizon: info.horizon,
                entry_session: date(h, "entry_session")?,
                sessions,
                stop,
                target,
                one_r: dec(h, "one_r")?,
                ai_decision,
                // Kept for as long as the process runs: a handful of short texts at a start.
                entry_reason: Box::leak(text(h, "entry_reason")?.into_boxed_str()),
            });
            st.runner = runner;
            st.ai_decision = ai_decision;
            let qty = desk.ledger.position(&s).map_or(Decimal::ZERO, |p| p.qty);
            desk.baseline.insert(s.clone(), qty);
            protect.push((s, qty, stop, target));
        }
        let entered = kept
            .get("entered")
            .and_then(|e| e.as_array())
            .ok_or("the kept state has no list of the stocks entered")?
            .iter()
            .map(|x| {
                x.as_str()
                    .ok_or("a stock entered".to_string())
                    .and_then(symbol)
            })
            .collect::<Result<BTreeSet<Symbol>, String>>()?;
        let entries = kept
            .get("entries_today")
            .and_then(|n| n.as_u64())
            .and_then(|n| u32::try_from(n).ok())
            .ok_or("the kept state has no count of entries")?;
        desk.resumed = Some((date(kept, "session")?, entries, entered));
        for (s, qty, stop, target) in protect {
            desk.protect(&s, qty, stop, target).await;
        }
        Ok(desk)
    }

    /// The shares held when the desk took the account back, which this run's actor and simulator never saw bought.
    pub fn baseline(&self) -> &BTreeMap<Symbol, Decimal> {
        &self.baseline
    }

    pub fn account(&self) -> AccountId<Virtual> {
        self.account
    }

    pub fn ledger(&self) -> &Ledger<Virtual> {
        &self.ledger
    }

    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    /// The limits in effect from now on, after you change them in Settings (Doc 7, 7.7).
    pub fn set_limits(&mut self, limits: Limits) {
        self.limits = limits;
    }

    pub fn actor_positions(&self) -> &BTreeMap<Symbol, Decimal> {
        self.actor.positions()
    }

    /// The simulator's own record of what filled, for the after-close reconciliation.
    pub async fn sim_executions(&self) -> Vec<ports::Execution> {
        ports::ExecutionAdapter::executions(self.actor.adapter())
            .await
            .unwrap_or_default()
    }

    /// What happened since the last call.
    /// Each order sent: its stock and side, for the reconciliation.
    pub fn sent_symbols(&self) -> HashMap<IntentId, (Symbol, Side)> {
        self.actor
            .adapter()
            .sent()
            .iter()
            .map(|i| (i.id, (i.symbol.clone(), i.spec.side())))
            .collect()
    }

    /// Every risk decision and order intent since the desk was made, oldest first. It only grows.
    pub fn booked(&self) -> &[Booked] {
        &self.booked
    }

    pub fn take_notes(&mut self) -> Vec<Note> {
        std::mem::take(&mut self.notes)
    }

    pub fn symbols(&self) -> Vec<Symbol> {
        self.stocks.keys().cloned().collect()
    }

    pub fn held(&self) -> BTreeMap<Symbol, Held> {
        self.stocks
            .iter()
            .filter_map(|(s, st)| st.held.clone().map(|h| (s.clone(), h)))
            .collect()
    }

    pub fn last_quote(&self, s: &Symbol) -> Option<&Quote> {
        self.stocks.get(s).and_then(|x| x.quote.as_ref())
    }

    pub fn last_close(&self, s: &Symbol) -> Option<Decimal> {
        let st = self.stocks.get(s)?;
        st.today.last().or(st.daily.last()).map(|b| b.close)
    }

    /// A stock's bars so far: what the AI's features are made from.
    pub fn history(&self, s: &Symbol) -> Option<History<'_>> {
        self.stocks.get(s).map(|st| History {
            daily: &st.daily,
            today: &st.today,
            volumes: &st.volumes,
        })
    }

    /// Entries made today, against the limit on trades a day.
    pub fn entries_today(&self) -> u32 {
        self.entries_today
    }

    pub fn assignment(&self, s: &Symbol) -> Option<(&'static str, u32)> {
        self.stocks
            .get(s)
            .and_then(|x| x.runner.as_ref().map(|r| (r.code(), r.version())))
    }

    pub fn blocks(&self, s: &Symbol) -> BTreeSet<Block> {
        self.stocks
            .get(s)
            .map(|x| x.blocks.clone())
            .unwrap_or_default()
    }

    /// The rate for the day and the ask the automatic conversion pays (Doc 9, 9.7).
    pub fn set_fx(&mut self, mid: Decimal, ask: Decimal) {
        self.usd_cad = mid;
        self.fx_ask = ask;
    }

    pub fn usd_cad(&self) -> Decimal {
        self.usd_cad
    }

    fn ms(&self, at: DateTime<Utc>) -> Ms {
        (at - self.epoch).num_milliseconds()
    }

    /// The simulator's time for a market input dated `at`. The simulator takes its inputs in time order, and the
    /// feed's don't come that way: a 1-minute bar is published about a second after it ends, behind quotes from
    /// that second, and two stocks' quotes can cross. An input dated before the last one is fed at the last one's
    /// time, so it is a late print and not a fault.
    fn feed_ms(&mut self, at: DateTime<Utc>) -> Ms {
        self.fed_ms = self.fed_ms.max(self.ms(at));
        self.fed_ms
    }

    fn id(&mut self) -> u128 {
        self.next_id += 1;
        self.next_id
    }

    /// Earlier sessions for a stock: daily bars, oldest first, and each session's 1-minute volumes.
    pub fn seed_history(&mut self, s: &Symbol, daily: Vec<Bar>, volumes: Vec<Vec<Decimal>>) {
        let st = self.stocks.entry(s.clone()).or_insert_with(Stock::new);
        st.daily = daily;
        st.volumes = volumes;
    }

    /// A new assignment for a stock. It applies to new entries; an open position keeps its entry strategy until it
    /// closes (STR-3). Returns whether anything changed.
    pub fn assign(&mut self, s: &Symbol, step: Box<dyn Step>, ai_decision: Option<u128>) -> bool {
        let st = self.stocks.entry(s.clone()).or_insert_with(Stock::new);
        let same = st
            .runner
            .as_ref()
            .is_some_and(|r| r.code() == step.code() && r.params_json() == step.params_json());
        if same {
            st.ai_decision = ai_decision.or(st.ai_decision);
            return false;
        }
        if st.held.is_some() || st.entry.is_some() {
            st.next = Some((step, ai_decision));
        } else {
            st.runner = Some(step);
            st.ai_decision = ai_decision;
        }
        true
    }

    /// A dividend's cash, credited to the account in USD (Doc 9, 9.7).
    pub fn record_dividend(
        &mut self,
        corporate_action: u128,
        usd: Decimal,
        at: DateTime<Utc>,
    ) -> Result<(), String> {
        self.ledger
            .record_dividend(corporate_action, domain::Currency::Usd, usd, at)
            .map_err(|e| e.to_string())
    }

    /// Stops the stock's entries until the block is cleared. Returns whether it is new.
    pub fn block(&mut self, s: &Symbol, b: Block) -> bool {
        self.stocks
            .entry(s.clone())
            .or_insert_with(Stock::new)
            .blocks
            .insert(b)
    }

    /// Whether the stock has had a bar this session.
    pub fn traded_today(&self, s: &Symbol) -> bool {
        self.stocks.get(s).is_some_and(|st| !st.today.is_empty())
    }

    pub fn clear_block(&mut self, s: &Symbol, b: Block) -> bool {
        self.stocks
            .get_mut(s)
            .is_some_and(|st| st.blocks.remove(&b))
    }

    /// The session opens: every stock starts its day's figures from the sessions before it.
    pub async fn open(&mut self, at: DateTime<Utc>, session: NaiveDate) {
        self.now = at;
        self.session = session;
        self.entries_today = 0;
        // The session the run before had opened already, opened again after a start: its entries still count,
        // and its positions were counted a session older then.
        let again = self.resumed.take().filter(|(d, _, _)| *d == session);
        for st in self.stocks.values_mut() {
            st.today.clear();
            st.entered_today = false;
            st.blocks.remove(&Block::Fault);
            st.features = Some(Features::new(
                Daily::from_bars(&st.daily),
                st.volumes.clone(),
            ));
            if let Some(h) = &mut st.held
                && h.entry_session != session
                && again.is_none()
            {
                h.sessions += 1;
            }
        }
        if let Some((_, entries, entered)) = again {
            self.entries_today = entries;
            for s in entered {
                self.stocks
                    .entry(s)
                    .or_insert_with(Stock::new)
                    .entered_today = true;
            }
        }
        if let Some(first) = self.stocks.keys().next().cloned() {
            let t = self.feed_ms(at);
            self.market(&first, Input::Open { t }).await;
        }
    }

    /// The session closes: its Day orders expire in the simulator, and its bars become history.
    pub async fn close(&mut self, at: DateTime<Utc>) {
        self.now = at;
        if let Some(first) = self.stocks.keys().next().cloned() {
            let t = self.feed_ms(at);
            self.market(&first, Input::Close { t }).await;
        }
        for st in self.stocks.values_mut() {
            if let (Some(first), Some(last)) = (st.today.first(), st.today.last()) {
                let day = Bar {
                    symbol: first.symbol.clone(),
                    start: first.start,
                    seconds: u32::try_from((last.end() - first.start).num_seconds()).unwrap_or(0),
                    open: first.open,
                    high: st.today.iter().map(|b| b.high).max().unwrap_or(first.high),
                    low: st.today.iter().map(|b| b.low).min().unwrap_or(first.low),
                    close: last.close,
                    volume: st.today.iter().map(|b| b.volume).sum(),
                    label: first.label,
                };
                st.daily.push(day);
                st.volumes.push(st.today.iter().map(|b| b.volume).collect());
            }
            st.entry = None;
            st.waiting.clear();
        }
        self.sent.clear();
    }

    async fn market(&mut self, s: &Symbol, input: Input) {
        if let Err(e) = self.actor.adapter().market(s, input).await {
            self.notes.push(Note::Fault(format!(
                "the simulator refused market data: {e}"
            )));
        }
        self.settle().await;
    }

    /// A closed 1-minute bar: the simulator sees the trade, then the stock's strategy decides.
    pub async fn bar(&mut self, bar: &Bar, cx: &Context) {
        self.now = cx.now;
        let s = bar.symbol.clone();
        let st = self.stocks.entry(s.clone()).or_insert_with(Stock::new);
        st.today.push(bar.clone());
        let total: Decimal = st.today.iter().map(|b| b.volume).sum();
        if st.blocks.contains(&Block::Stale) {
            st.fresh_bars += 1;
            if st.fresh_bars >= 2 {
                st.blocks.remove(&Block::Stale);
            }
        }
        let t = self.feed_ms(bar.end());
        self.market(
            &s,
            Input::Trade {
                t,
                price: bar.close,
                size: bar.volume,
                total,
            },
        )
        .await;
        if !cx.manage {
            return;
        }
        let minute = u32::try_from((bar.end() - cx.open).num_minutes()).unwrap_or(0);
        let due = bar.end() == cx.hold_or_exit;
        let view = self.view(&s);
        let st = self.stocks.get_mut(&s).expect("added above");
        let (Some(features), Some(runner)) = (st.features.as_mut(), st.runner.as_mut()) else {
            return;
        };
        if st.blocks.contains(&Block::Fault) {
            return;
        }
        let f = features.next(bar, minute, due);
        let result = catch_unwind(AssertUnwindSafe(|| runner.step(bar, &f, view.as_ref())));
        let signals = match result {
            Ok(s) => s,
            Err(p) => {
                let message = p
                    .downcast_ref::<&str>()
                    .map(|m| m.to_string())
                    .or_else(|| p.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "a panic".into());
                st.blocks.insert(Block::Fault);
                self.notes.push(Note::StrategyFault {
                    symbol: s.clone(),
                    message,
                });
                return;
            }
        };
        if self.fresh_quote(&s, bar.end()) {
            for sig in signals {
                self.signal(&s, sig, bar, cx).await;
            }
        } else {
            let st = self.stocks.get_mut(&s).expect("added above");
            st.waiting
                .extend(signals.into_iter().map(|g| (g, bar.clone())));
        }
    }

    /// A quote for the stock within the risk check's quote age of `t`.
    fn fresh_quote(&self, s: &Symbol, t: DateTime<Utc>) -> bool {
        let age = self.settings.max_quote_age;
        self.stocks[s]
            .quote
            .as_ref()
            .is_some_and(|q| t - q.at <= age && q.at - t <= age)
    }

    /// The stock's prices went stale (Doc 5, 5.3): its entries stop until two fresh bars in a row.
    pub fn mark_stale(&mut self, s: &Symbol) {
        if let Some(st) = self.stocks.get_mut(s) {
            st.blocks.insert(Block::Stale);
            st.fresh_bars = 0;
        }
    }

    fn view(&self, s: &Symbol) -> Option<PositionView> {
        let st = self.stocks.get(s)?;
        let h = st.held.as_ref()?;
        let p = self.ledger.position(s)?;
        Some(PositionView {
            symbol: s.clone(),
            qty: p.qty,
            avg_cost: p.avg_cost,
            entry_strategy: h.strategy,
            entry_version: h.version,
            stop: st.stop.map(|l| l.price),
            days_held: h.sessions,
        })
    }

    async fn signal(&mut self, s: &Symbol, sig: Signal, bar: &Bar, cx: &Context) {
        let held = self.stocks.get(s).is_some_and(|st| st.held.is_some());
        match sig {
            Signal::Enter {
                stop,
                target,
                reason,
            } => {
                if held {
                    self.ignore(s, format!("an entry while holding ({reason})"));
                } else {
                    self.try_entry(s, stop, target, reason, bar, cx).await;
                }
            }
            Signal::Exit { reason } => {
                if held {
                    self.start_exit(s, ExitReason::Signal, Purpose::Exit, cx)
                        .await;
                } else {
                    self.ignore(s, format!("an exit with nothing held ({reason})"));
                }
            }
            Signal::MoveStop { stop, reason } => self.move_stop(s, stop, reason, cx).await,
        }
    }

    fn ignore(&mut self, s: &Symbol, why: String) {
        self.notes.push(Note::Ignored {
            symbol: s.clone(),
            why,
            at: self.now,
        });
    }

    fn budget(&self) -> Budget {
        Budget {
            equity_cad: self.ledger.equity_cad(self.usd_cad),
            usd_cad: self.usd_cad,
        }
    }

    fn fx_quote(&self) -> FxQuote {
        FxQuote {
            ask: self.fx_ask,
            at: self.now,
        }
    }

    fn median_volume(&self, s: &Symbol) -> Decimal {
        let Some(st) = self.stocks.get(s) else {
            return Decimal::ZERO;
        };
        let mut v: Vec<Decimal> = st
            .volumes
            .last()
            .map(|d| d.iter().rev().take(LIQUIDITY_BARS).copied().collect())
            .unwrap_or_default();
        v.extend(st.today.iter().map(|b| b.volume));
        let mut last: Vec<Decimal> = v.into_iter().rev().take(LIQUIDITY_BARS).collect();
        if last.is_empty() {
            return Decimal::ZERO;
        }
        last.sort();
        let n = last.len();
        if n % 2 == 1 {
            last[n / 2]
        } else {
            (last[n / 2 - 1] + last[n / 2]) / Decimal::TWO
        }
    }

    fn working_entries(&self) -> u32 {
        self.stocks.values().filter(|s| s.entry.is_some()).count() as u32
    }

    fn open_positions(&self) -> u32 {
        self.ledger.positions().len() as u32
    }

    fn exposure_cad(&self, f: impl Fn(&Stock) -> bool) -> Decimal {
        let mut usd = Decimal::ZERO;
        for (s, st) in &self.stocks {
            if !f(st) {
                continue;
            }
            if let (Some(p), Some(q)) = (self.ledger.position(s), &st.quote) {
                usd += p.qty * q.mid();
            }
        }
        usd * self.usd_cad
    }

    fn account_view(&self, cx: &Context) -> risk::Account {
        let budget = self.budget();
        risk::Account {
            env: Env::Virtual,
            live_armed: true,
            halted: cx.halted,
            bot_status: cx.bot_status,
            health: cx.health.clone(),
            equity_cad: budget.equity_cad,
            start_of_day_equity_cad: cx.start_of_day_equity_cad,
            day_trading_pnl_cad: cx.day_trading_pnl_cad,
            daily_loss_latched: cx.daily_loss_latched,
            trading_equity_cad: cx.trading_equity_cad,
            drawdown_peak_cad: cx.drawdown_peak_cad,
            drawdown_latched: cx.drawdown_latched,
            open_positions: self.open_positions(),
            working_entries: self.working_entries(),
            entries_today: self.entries_today,
            actions_last_60s: self.sent.len() as u32,
            strategy_exposure_cad: self.exposure_cad(|_| true),
            overnight_exposure_cad: self.exposure_cad(|st| {
                st.held
                    .as_ref()
                    .is_some_and(|h| h.horizon == Horizon::MultiDay)
            }),
            available_usd: self.ledger.available_usd(
                Some(self.bot),
                budget,
                Some((self.fx_quote(), DEFAULT_FX_FEE_RATE)),
            ),
            usd_cad: self.usd_cad,
        }
    }

    async fn try_entry(
        &mut self,
        s: &Symbol,
        stop: Decimal,
        target: Option<Decimal>,
        reason: &'static str,
        bar: &Bar,
        cx: &Context,
    ) {
        let st = &self.stocks[s];
        let Some(q) = st.quote.clone() else {
            self.ignore(s, "an entry with no quote".into());
            return;
        };
        let Some(runner) = st.runner.as_ref() else {
            return;
        };
        let (code, version, horizon) = (runner.code(), runner.version(), runner.horizon());
        if horizon == Horizon::MultiDay
            && let Some(days) = crate::runner::max_days(runner.as_ref())
            && days > self.limits.max_holding_days
        {
            self.ignore(
                s,
                format!(
                    "{code} holds up to {days} days, over the limit of {}",
                    self.limits.max_holding_days
                ),
            );
            return;
        }
        // Rounded down to the cent, so the limit never passes either bound.
        let limit = cent_down(
            (q.ask + five_bp(q.ask))
                .min(bar.close * (Decimal::ONE + MAX_ENTRY_SLIPPAGE_PCT / Decimal::ONE_HUNDRED)),
        );
        let stop = cent_down(stop);
        let account = self.account_view(cx);
        let sizing = size(&SizingInput {
            equity_cad: account.equity_cad,
            usd_cad: self.usd_cad,
            entry_usd: limit,
            stop_usd: stop,
            target_usd: target,
            spread_usd: q.spread(),
            risk_per_trade_pct: self.limits.risk_per_trade_pct,
            max_position_pct: self.limits.max_position_pct,
            max_order_value_cad: self.limits.max_order_value_cad,
            available_usd: account.available_usd,
            liquidity_cap_shares: (self.limits.max_participation_pct / Decimal::ONE_HUNDRED
                * self.median_volume(s))
            .floor(),
            max_cost_share_of_reward_pct: MAX_COST_SHARE_PCT,
            commission: Commission::ibkr_fixed_us(),
        });
        let qty = match sizing {
            Sizing::Size { qty, .. } => qty,
            Sizing::Reject { rule, .. } => {
                self.notes.push(Note::Rejected {
                    symbol: s.clone(),
                    rule,
                    at: self.now,
                });
                return;
            }
        };
        let commission = Commission::ibkr_fixed_us().one_side(qty, limit);
        let st = &self.stocks[s];
        let stock = risk::Stock {
            approved_today: cx.universe.contains(s),
            owned_by_bot: true,
            blocked: !st.blocks.is_empty(),
            has_position: self.ledger.position(s).is_some(),
            has_working_entry: st.entry.is_some(),
            entered_today: st.entered_today,
            earnings_before_next_open: cx.earnings_before_next_open.get(s).copied(),
            median_1m_volume: self.median_volume(s),
            quote: Some(risk::Quote {
                bid: q.bid,
                ask: q.ask,
                at: q.at,
            }),
        };
        let entry = risk::Entry {
            env: Env::Virtual,
            qty,
            limit_usd: limit,
            stop_usd: stop,
            horizon,
            entry_commission_usd: commission,
        };
        let session = risk::Session {
            open: cx.open,
            close: cx.close,
            hold_decision_at: cx.hold_or_exit,
            break_before_next_session: cx.break_before_next_session,
        };
        let mut limits = self.limits.clone();
        limits.entry_cutoff_minutes =
            u32::try_from((cx.close - cx.entry_cutoff).num_minutes()).unwrap_or(15);
        let decision = risk::evaluate_entry(&risk::EntryCtx {
            entry: &entry,
            account: &account,
            stock: &stock,
            session: Some(&session),
            limits: &limits,
            settings: &self.settings,
            now: self.now,
        });
        let requested = qty;
        let checks_json = decision.checks_json();
        let qty = match decision {
            Decision::Approve { qty, .. } => qty,
            Decision::Reject { rule, .. } => {
                let id = self.id();
                self.booked.push(Booked::Risk(RiskRow {
                    id,
                    symbol: s.clone(),
                    is_entry: true,
                    requested,
                    approved: None,
                    failed_rule: Some(rule),
                    checks_json,
                    at: self.now,
                }));
                self.notes.push(Note::Rejected {
                    symbol: s.clone(),
                    rule,
                    at: self.now,
                });
                return;
            }
        };
        if !cx.entries_open {
            // The risk check saw the same health and should have refused; fail closed regardless.
            self.notes.push(Note::Rejected {
                symbol: s.clone(),
                rule: "R01_SYSTEM_HEALTHY",
                at: self.now,
            });
            return;
        }
        let id = IntentId::from_u128(self.id());
        self.booked.push(Booked::Risk(RiskRow {
            id: id.as_u128(),
            symbol: s.clone(),
            is_entry: true,
            requested,
            approved: Some(qty),
            failed_rule: None,
            checks_json,
            at: self.now,
        }));
        let costs = commission + Decimal::new(5, 2);
        if let Err(e) = self.ledger.reserve_entry(
            id,
            Reservation::new(Some(self.bot), qty, limit, costs),
            self.budget(),
            self.fx_quote(),
            DEFAULT_FX_FEE_RATE,
            self.now,
        ) {
            self.ignore(s, format!("no money for the entry: {e}"));
            return;
        }
        let ok = self
            .send(
                id,
                s,
                Purpose::Entry,
                qty,
                OrderType::Limit { limit },
                TimeInForce::Day,
                ExitReason::Signal,
            )
            .await;
        if !ok {
            self.ledger.release(id);
            return;
        }
        self.entries_today += 1;
        let st = self.stocks.get_mut(s).expect("known");
        st.entered_today = true;
        st.entry = Some(Entry {
            intent: id,
            sent: self.now,
            stop,
            target: target.map(cent_down),
            filled: Decimal::ZERO,
            cancelling: false,
        });
        let ai = st.ai_decision;
        self.notes.push(Note::Entered {
            symbol: s.clone(),
            intent: id,
            qty,
            limit,
            strategy: code,
            at: self.now,
        });
        self.pending_held.insert(
            id,
            Held {
                strategy: code,
                version,
                horizon,
                entry_session: self.session,
                sessions: 1,
                stop,
                target: target.map(cent_down),
                one_r: limit - stop,
                ai_decision: ai,
                entry_reason: reason,
            },
        );
        self.settle().await;
    }

    #[allow(clippy::too_many_arguments)]
    async fn send(
        &mut self,
        id: IntentId,
        s: &Symbol,
        purpose: Purpose,
        qty: Decimal,
        order_type: OrderType,
        tif: TimeInForce,
        exit_reason: ExitReason,
    ) -> bool {
        let spec = match OrderSpec::new(purpose, qty, order_type, tif) {
            Ok(spec) => spec,
            Err(e) => {
                self.notes.push(Note::Fault(format!("{s}: {e:?}")));
                return false;
            }
        };
        let intent = OrderIntent {
            id,
            account: self.account,
            bot: Some(self.bot),
            symbol: s.clone(),
            spec,
            risk_decision: RiskDecisionId::from_u128(id.as_u128()),
        };
        if purpose != Purpose::Entry {
            // A stop, a target or an exit only reduces a position: approved as asked, with no entry checks to list.
            self.booked.push(Booked::Risk(RiskRow {
                id: id.as_u128(),
                symbol: s.clone(),
                is_entry: false,
                requested: qty,
                approved: Some(qty),
                failed_rule: None,
                checks_json: "[]".into(),
                at: self.now,
            }));
        }
        self.booked.push(Booked::Intent(IntentRow {
            intent: intent.clone(),
            strategy: self.assignment(s),
            at: self.now,
        }));
        self.orders.insert(
            id,
            Order {
                symbol: s.clone(),
                purpose,
                exit_reason,
                qty,
                filled: Decimal::ZERO,
                filled_value: Decimal::ZERO,
                ended: false,
            },
        );
        self.order_event(id, OrderEventKind::SubmitRequested, None);
        while self
            .sent
            .front()
            .is_some_and(|t| self.now - *t >= TimeDelta::seconds(60))
        {
            self.sent.pop_front();
        }
        self.sent.push_back(self.now);
        match self.actor.place(&intent).await {
            Ok(_) => {
                self.order_event(id, OrderEventKind::Acknowledged, None);
                true
            }
            Err(e) => {
                self.order_event(id, OrderEventKind::Rejected, Some(e.to_string()));
                self.orders.remove(&id);
                if purpose == Purpose::Stop {
                    self.notes.push(Note::StopFailed {
                        symbol: s.clone(),
                        why: e.to_string(),
                    });
                } else {
                    self.ignore(s, format!("{} refused: {e}", purpose.as_str()));
                }
                false
            }
        }
    }

    /// One more row of an order's history. Nothing is written for an order that has ended already, so a cancel
    /// that crosses a fill leaves no row after the last one.
    fn order_event(&mut self, id: IntentId, kind: OrderEventKind, message: Option<String>) {
        let Some(o) = self.orders.get_mut(&id) else {
            return;
        };
        if o.ended {
            return;
        }
        o.ended = matches!(
            kind,
            OrderEventKind::Filled | OrderEventKind::Cancelled | OrderEventKind::Rejected
        );
        let row = OrderEventRow {
            intent: id,
            kind,
            filled: o.filled,
            remaining: o.qty - o.filled,
            avg_fill_price: (o.filled > Decimal::ZERO)
                .then(|| (o.filled_value / o.filled).round_dp(6)),
            message: message.map(|m| m.chars().take(1000).collect()),
            at: self.now,
        };
        self.booked.push(Booked::Event(row));
    }

    async fn cancel(&mut self, id: IntentId) {
        self.order_event(id, OrderEventKind::CancelRequested, None);
        if let Err(e) = ports::ExecutionAdapter::cancel(self.actor.adapter(), id).await {
            self.notes.push(Note::Fault(format!("cancel {id}: {e}")));
        }
    }

    /// Applies everything the simulator has said, and what follows from it, until it has nothing more to say.
    async fn settle(&mut self) {
        loop {
            let mut any = false;
            while let Ok(e) = self.events.try_recv() {
                any = true;
                self.actor.on_event(e.clone()).await;
                match e {
                    BrokerEvent::Fill(x) => self.on_fill(x).await,
                    BrokerEvent::Status { intent, status } => self.on_status(intent, status).await,
                    // The simulator charges its costs with the fill; a broker's report is booked in B62.
                    BrokerEvent::Commission(_) => {}
                }
            }
            if !any {
                break;
            }
        }
    }

    async fn on_fill(&mut self, x: ports::Execution) {
        let Some(o) = self.orders.get(&x.intent).cloned() else {
            self.notes.push(Note::Fault(format!(
                "a fill for an order the desk didn't place: {}",
                x.exec_id
            )));
            return;
        };
        let side = o.purpose.side();
        let seg = self.segments.entry(x.intent).or_default();
        let sim_side = match side {
            Side::Buy => sim::engine::Side::Buy,
            Side::Sell => sim::engine::Side::Sell,
        };
        let commission = (seg.execution(&self.fixed, x.qty, x.price)
            + reg_fees(&self.reg, sim_side, x.qty, x.price))
        .round_dp_with_strategy(4, RoundingStrategy::ToPositiveInfinity);
        let why = match o.purpose {
            Purpose::Entry => {
                let h = self.pending_held.get(&x.intent);
                Why::Entry(EntryContext {
                    strategy: h.map(|h| h.strategy.to_string()),
                    ai_decision: h.and_then(|h| h.ai_decision),
                    regime: None,
                    reason: h.map(|h| h.entry_reason.to_string()).unwrap_or_default(),
                })
            }
            Purpose::Stop => Why::Exit(ExitReason::Stop),
            Purpose::Target => Why::Exit(ExitReason::Target),
            Purpose::Exit | Purpose::Flatten => Why::Exit(o.exit_reason),
        };
        let fill = Fill {
            exec_id: x.exec_id.clone(),
            intent: Some(x.intent),
            bot: Some(self.bot),
            symbol: o.symbol.clone(),
            side,
            qty: x.qty,
            price: x.price,
            commission,
            at: self.now,
            session: self.session,
            usd_cad: self.usd_cad,
            why,
        };
        match self.ledger.record_fill(fill) {
            Ok(true) => {}
            Ok(false) => return,
            Err(e) => {
                self.notes.push(Note::Fault(format!(
                    "the ledger refused {}: {e}",
                    x.exec_id
                )));
                return;
            }
        }
        let kind = match self.orders.get_mut(&x.intent) {
            Some(order) => {
                order.filled += x.qty;
                order.filled_value += x.qty * x.price;
                if order.filled >= order.qty {
                    OrderEventKind::Filled
                } else {
                    OrderEventKind::PartiallyFilled
                }
            }
            None => OrderEventKind::PartiallyFilled,
        };
        self.order_event(x.intent, kind, None);
        let s = o.symbol.clone();
        let left = self.ledger.position(&s).map_or(Decimal::ZERO, |p| p.qty);
        match o.purpose {
            Purpose::Entry => {
                let pending = self.pending_held.get(&x.intent).cloned();
                let st = self.stocks.get_mut(&s).expect("known");
                if let Some(e) = &mut st.entry {
                    e.filled += x.qty;
                }
                if st.held.is_none() {
                    st.held = pending;
                }
            }
            Purpose::Stop | Purpose::Target | Purpose::Exit | Purpose::Flatten => {
                let reason = match o.purpose {
                    Purpose::Stop => ExitReason::Stop,
                    Purpose::Target => ExitReason::Target,
                    _ => o.exit_reason,
                };
                if left.is_zero() {
                    // The other legs can't fill now: cancel them.
                    let st = self.stocks.get_mut(&s).expect("known");
                    let others: Vec<IntentId> =
                        [st.stop.map(|l| l.intent), st.target.map(|l| l.intent)]
                            .into_iter()
                            .flatten()
                            .chain(st.exit.as_ref().and_then(|w| w.order.map(|(i, _)| i)))
                            .filter(|i| *i != x.intent)
                            .collect();
                    // An exit still working ends with its own order's status; one with nothing working ends now.
                    match &mut st.exit {
                        Some(w) if w.order.is_some() => w.cancelling = true,
                        _ => st.exit = None,
                    }
                    for i in others {
                        self.cancel(i).await;
                    }
                    let st = self.stocks.get_mut(&s).expect("known");
                    st.held = None;
                    if let Some((r, d)) = st.next.take() {
                        st.runner = Some(r);
                        st.ai_decision = d;
                    }
                    self.notes.push(Note::Closed {
                        symbol: s.clone(),
                        reason,
                        at: self.now,
                    });
                } else {
                    // Part sold: the protective legs shrink to what is left.
                    self.resize(&s, left).await;
                }
            }
        }
    }

    async fn resize(&mut self, s: &Symbol, left: Decimal) {
        let st = self.stocks.get_mut(s).expect("known");
        let mut cancel = Vec::new();
        for leg in [&mut st.stop, &mut st.target].into_iter().flatten() {
            if leg.qty > left && leg.replace.is_none() {
                leg.replace = Some((left, leg.price));
                cancel.push(leg.intent);
            }
        }
        for i in cancel {
            self.cancel(i).await;
        }
    }

    async fn on_status(&mut self, intent: IntentId, status: BrokerStatus) {
        if !matches!(status, BrokerStatus::Filled | BrokerStatus::Cancelled) {
            return;
        }
        let Some(o) = self.orders.get(&intent).cloned() else {
            return;
        };
        if status == BrokerStatus::Cancelled {
            self.order_event(intent, OrderEventKind::Cancelled, None);
        }
        let s = o.symbol.clone();
        match o.purpose {
            Purpose::Entry => {
                self.ledger.release(intent);
                let st = self.stocks.get_mut(&s).expect("known");
                let filled = st
                    .entry
                    .as_ref()
                    .filter(|e| e.intent == intent)
                    .map(|e| (e.filled, e.stop, e.target));
                st.entry = None;
                if let Some((filled, stop, target)) = filled
                    && filled > Decimal::ZERO
                {
                    self.protect(&s, filled, stop, target).await;
                }
                self.pending_held.remove(&intent);
            }
            Purpose::Stop | Purpose::Target => {
                let st = self.stocks.get_mut(&s).expect("known");
                let slot = if o.purpose == Purpose::Stop {
                    &mut st.stop
                } else {
                    &mut st.target
                };
                let Some(leg) = slot.filter(|l| l.intent == intent) else {
                    return;
                };
                *slot = None;
                let exiting = st.exit.is_some();
                let left = self.ledger.position(&s).map_or(Decimal::ZERO, |p| p.qty);
                if status == BrokerStatus::Cancelled && left > Decimal::ZERO {
                    if exiting {
                        // A leg made way for the exit.
                        self.next_exit(&s).await;
                    } else if let Some((qty, price)) = leg.replace {
                        let qty = qty.min(left);
                        self.place_leg(&s, o.purpose, qty, price).await;
                    }
                }
            }
            Purpose::Exit | Purpose::Flatten => {
                let st = self.stocks.get_mut(&s).expect("known");
                let Some(w) = st.exit.as_mut() else {
                    return;
                };
                if w.order.is_some_and(|(i, _)| i == intent) {
                    w.order = None;
                }
                let left = self.ledger.position(&s).map_or(Decimal::ZERO, |p| p.qty);
                if left.is_zero() {
                    st.exit = None;
                } else if status == BrokerStatus::Cancelled {
                    w.cancelling = false;
                    self.next_exit(&s).await;
                }
            }
        }
    }

    async fn place_leg(
        &mut self,
        s: &Symbol,
        purpose: Purpose,
        qty: Decimal,
        price: Decimal,
    ) -> bool {
        let id = IntentId::from_u128(self.id());
        let order_type = if purpose == Purpose::Stop {
            OrderType::Stop { stop: price }
        } else {
            OrderType::Limit { limit: price }
        };
        let ok = self
            .send(
                id,
                s,
                purpose,
                qty,
                order_type,
                TimeInForce::Gtc,
                ExitReason::Signal,
            )
            .await;
        if ok {
            let st = self.stocks.get_mut(s).expect("known");
            let leg = Some(Leg {
                intent: id,
                price,
                qty,
                replace: None,
            });
            if purpose == Purpose::Stop {
                st.stop = leg;
                if let Some(h) = &mut st.held {
                    h.stop = price;
                }
            } else {
                st.target = leg;
            }
        }
        ok
    }

    /// The target, then the stop, for the shares bought (Doc 5, 5.5: the stop is sent last).
    async fn protect(&mut self, s: &Symbol, qty: Decimal, stop: Decimal, target: Option<Decimal>) {
        if let Some(t) = target {
            self.place_leg(s, Purpose::Target, qty, t).await;
        }
        if self.place_leg(s, Purpose::Stop, qty, stop).await {
            self.notes.push(Note::Protected {
                symbol: s.clone(),
                qty,
                stop,
                target,
            });
        } else {
            // No stop: the position must not stay unprotected.
            let st = self.stocks.get_mut(s).expect("known");
            st.exit = Some(ExitWork {
                reason: ExitReason::Risk,
                purpose: Purpose::Exit,
                order: None,
                tries: 0,
                cancelling: false,
                legs_cancelled: false,
            });
            self.next_exit(s).await;
        }
    }

    /// At 9:00 and after a reconnect: every position must have a working stop (Doc 5, 5.5).
    pub async fn check_stops(&mut self) {
        let missing: Vec<(Symbol, Decimal, Decimal)> = self
            .stocks
            .iter()
            .filter(|(_, st)| st.stop.is_none() && st.exit.is_none())
            .filter_map(|(s, st)| {
                let p = self.ledger.position(s)?;
                let h = st.held.as_ref()?;
                Some((s.clone(), p.qty, h.stop))
            })
            .collect();
        for (s, qty, stop) in missing {
            if self.place_leg(&s, Purpose::Stop, qty, stop).await {
                self.notes.push(Note::StopPlacedAgain { symbol: s, stop });
            }
        }
    }

    /// Cancels a working stop as if the broker had dropped it, for the morning check's test.
    #[cfg(test)]
    pub async fn drop_stop(&mut self, s: &Symbol) {
        if let Some(l) = self.stocks.get_mut(s).and_then(|st| st.stop.take()) {
            self.orders.remove(&l.intent);
            ports::ExecutionAdapter::cancel(self.actor.adapter(), l.intent)
                .await
                .ok();
            self.settle().await;
        }
    }

    async fn move_stop(&mut self, s: &Symbol, to: Decimal, reason: &'static str, cx: &Context) {
        let to = cent_down(to);
        let Some(leg) = self
            .stocks
            .get(s)
            .filter(|st| st.exit.is_none())
            .and_then(|st| st.stop)
        else {
            return;
        };
        if to <= leg.price {
            self.ignore(
                s,
                format!(
                    "a stop moved down or not at all, {} to {to} ({reason})",
                    leg.price
                ),
            );
            return;
        }
        if leg.replace.is_some() || !cx.sending_open {
            return;
        }
        let st = self.stocks.get_mut(s).expect("known");
        if let Some(l) = &mut st.stop {
            l.replace = Some((l.qty, to));
        }
        self.notes.push(Note::StopMoved {
            symbol: s.clone(),
            from: leg.price,
            to,
        });
        self.cancel(leg.intent).await;
        self.settle().await;
    }

    /// Starts the exit ladder for a position. With sending blocked it waits, and starts when sending opens.
    pub async fn start_exit(
        &mut self,
        s: &Symbol,
        reason: ExitReason,
        purpose: Purpose,
        cx: &Context,
    ) {
        let Some(st) = self.stocks.get_mut(s) else {
            return;
        };
        if st.held.is_none() || st.exit.is_some() {
            return;
        }
        st.exit = Some(ExitWork {
            reason,
            purpose,
            order: None,
            tries: 0,
            cancelling: false,
            legs_cancelled: false,
        });
        self.notes.push(Note::ExitStarted {
            symbol: s.clone(),
            reason,
            at: self.now,
        });
        if cx.sending_open {
            self.next_exit(s).await;
        }
    }

    /// Sends the next exit order: after the target has made way, or after the last try was cancelled.
    async fn next_exit(&mut self, s: &Symbol) {
        let left = self.ledger.position(s).map_or(Decimal::ZERO, |p| p.qty);
        let st = self.stocks.get_mut(s).expect("known");
        let Some(w) = st.exit.as_mut() else {
            return;
        };
        if w.order.is_some() || w.cancelling || left.is_zero() {
            return;
        }
        // The simulator's adapter has no one-cancels-all route, so the stop and the target are cancelled, and seen
        // gone, before the exit sells (Doc 5, 5.5's fallback): the shares can never be sold twice. Each cancel's
        // confirmation brings the desk back here.
        let legs: Vec<IntentId> = [st.stop, st.target]
            .into_iter()
            .flatten()
            .map(|l| l.intent)
            .collect();
        if !legs.is_empty() {
            if !w.legs_cancelled {
                w.legs_cancelled = true;
                for i in legs {
                    self.cancel(i).await;
                }
            }
            return;
        }
        let Some(q) = st.quote.clone() else {
            return;
        };
        w.tries += 1;
        let price = if w.tries >= EXIT_LAST_TRY {
            cent_down(q.bid * Decimal::new(99, 2))
        } else {
            cent_down(q.bid - five_bp(q.bid))
        };
        let (purpose, reason) = (w.purpose, w.reason);
        let id = IntentId::from_u128(self.id());
        let ok = self
            .send(
                id,
                s,
                purpose,
                left,
                OrderType::Limit {
                    limit: price.max(Decimal::new(1, 2)),
                },
                TimeInForce::Gtc,
                reason,
            )
            .await;
        if ok && let Some(w) = self.stocks.get_mut(s).and_then(|st| st.exit.as_mut()) {
            w.order = Some((id, self.now));
        }
    }

    /// A new quote: the simulator sees it, positions are marked, and working orders are looked after.
    pub async fn quote(&mut self, q: &Quote, cx: &Context) {
        self.now = cx.now;
        let s = q.symbol.clone();
        self.stocks
            .entry(s.clone())
            .or_insert_with(Stock::new)
            .quote = Some(q.clone());
        let t = self.feed_ms(q.at);
        self.market(
            &s,
            Input::Quote {
                t,
                q: sim::engine::Quote {
                    bid: q.bid,
                    ask: q.ask,
                    bid_size: q.bid_size,
                    ask_size: q.ask_size,
                },
            },
        )
        .await;
        self.ledger.mark(&s, q.mid());
        let waiting = std::mem::take(&mut self.stocks.get_mut(&s).expect("added above").waiting);
        for (sig, bar) in waiting {
            if self.fresh_quote(&s, bar.end()) {
                self.signal(&s, sig, &bar, cx).await;
            } else {
                self.ignore(
                    &s,
                    format!(
                        "no quote within {} s of the bar's close",
                        self.settings.max_quote_age.num_seconds()
                    ),
                );
            }
        }
        self.look_after(&s, cx).await;
    }

    async fn look_after(&mut self, s: &Symbol, cx: &Context) {
        let now = self.now;
        let st = self.stocks.get_mut(s).expect("known");
        if let Some(e) = &mut st.entry
            && !e.cancelling
            && now - e.sent >= ENTRY_TIMEOUT
        {
            e.cancelling = true;
            let id = e.intent;
            self.cancel(id).await;
            self.settle().await;
        }
        if !cx.sending_open {
            return;
        }
        let st = self.stocks.get_mut(s).expect("known");
        let Some(w) = st.exit.as_mut() else {
            return;
        };
        match w.order {
            Some((id, sent)) if !w.cancelling && now - sent >= EXIT_REPRICE => {
                w.cancelling = true;
                self.cancel(id).await;
                self.settle().await;
            }
            None if !w.cancelling => {
                self.next_exit(s).await;
                self.settle().await;
            }
            _ => {}
        }
    }

    /// The entry cutoff: no new entries, and every unfilled entry is cancelled (SES-3).
    pub async fn cancel_entries(&mut self) {
        let working: Vec<IntentId> = self
            .stocks
            .values_mut()
            .filter_map(|st| {
                let e = st.entry.as_mut()?;
                (!e.cancelling).then(|| {
                    e.cancelling = true;
                    e.intent
                })
            })
            .collect();
        for id in working {
            self.cancel(id).await;
        }
        self.settle().await;
    }

    /// The emergency stop's part here: working entries are cancelled; exits and stops carry on (RISK-4).
    pub async fn halt(&mut self) -> Vec<IntentId> {
        let ids = self.actor.halt().await;
        self.settle().await;
        ids
    }

    pub fn resume(&mut self) {
        self.actor.resume();
    }
}

#[cfg(test)]
#[path = "desk_tests.rs"]
mod tests;
