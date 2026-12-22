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

use crate::entry::Outcome;
use crate::prompt::{StockFacts, stock_row};
use crate::reconcile;
use crate::reconciler::Action;
use crate::regime::{self, Breadth, Fund, Market};
use crate::runner::Step;
use crate::venue::{SimVenue, Venue};
use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use chrono_tz::America::New_York;
use domain::{
    AccountId, Backdrop, Bar, BotId, Env, EnvKind, Horizon, IntentId, OrderIntent, OrderSpec,
    OrderType, PositionView, Purpose, Quote, RiskDecisionId, Side, Signal, Symbol, TimeInForce,
    Virtual,
};
use execution::BROKER_INBOX;
use execution::ledger::{
    Budget, DEFAULT_FX_FEE_RATE, EntryContext, ExitReason, Fill, FxQuote, Ledger, LedgerError,
    Reservation, Why,
};
use ops::arming::Arming;
use ports::{BrokerEvent, BrokerStatus};
use risk::Limits;
use risk::sizing::Room;
use rust_decimal::{Decimal, RoundingStrategy};
use sim::costs::{Plan as PricePlan, Schedule, reg_fees};
use sim::engine::{Input, Ms};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use strategy::indicators::{Daily, Session as Features};
use tokio::sync::mpsc;
use tokio::sync::watch;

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
/// A bracket needs a take-profit. For a strategy that names none, it rests this many times the entry's risk above
/// the entry, where it is not expected to fill.
pub const FAR_TARGET_R: Decimal = Decimal::from_parts(20, 0, 0, false, 0);
/// A broker cancels a bracket's other child itself when one fills. One still working this long after its position
/// closed is cancelled by the desk.
pub const LEFTOVER_LEG: TimeDelta = TimeDelta::seconds(10);
/// Bars of volume the liquidity cap looks at.
const LIQUIDITY_BARS: usize = 20;

pub(crate) fn cent_down(x: Decimal) -> Decimal {
    x.round_dp_with_strategy(2, RoundingStrategy::ToNegativeInfinity)
}

pub(crate) fn five_bp(price: Decimal) -> Decimal {
    (price * Decimal::new(5, 4)).max(Decimal::new(1, 2))
}

/// What an exit asks on its `tries`-th try (Doc 5, 5.5): the bid less the larger of 1 cent and 5 basis points, and
/// from the fourth try 1% below the bid. Never under a cent.
fn exit_price(bid: Decimal, tries: u32) -> Decimal {
    let price = if tries >= EXIT_LAST_TRY {
        cent_down(bid * Decimal::new(99, 2))
    } else {
        cent_down(bid - five_bp(bid))
    };
    price.max(Decimal::new(1, 2))
}

/// A trigger for one stock only (Doc 5, 5.3): it blocks that stock's entries and nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Block {
    /// Its prices went stale; clears after two fresh 1-minute bars in a row.
    Stale,
    /// Its strategy panicked; clears at the next session, or when you clear it.
    Fault,
    /// IBKR has an open order for it that the bot didn't place (Doc 8, 8.8). Clears only when you clear it.
    ForeignOrder,
    /// It opened more than 30% from its last close with no corporate action recorded: it may be a split nobody
    /// entered (Doc 9, 9.7). Clears only when you confirm.
    Gap,
}

/// What the desk did, for the audit trail, the dashboard and the tests.
#[derive(Debug, Clone, PartialEq)]
pub enum Note {
    /// An entry that sizing or the risk check refused: the rule that failed and why, and the trade it would have
    /// been.
    Rejected {
        symbol: Symbol,
        strategy: &'static str,
        rule: &'static str,
        why: String,
        limit: Decimal,
        stop: Decimal,
        target: Option<Decimal>,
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
    /// IBKR didn't confirm a position's stop within 10 seconds (ORD-5): the engine halts the account's entries
    /// until you clear it. `action` is what the desk did once it asked IBKR: [`StopCheck`].
    StopUnconfirmed {
        symbol: Symbol,
        waited_ms: ops::Millis,
        action: StopCheck,
    },
    /// IBKR charged a fill well over what the price plan in Settings can cost ([`Desk::plan`]).
    Overcharged {
        symbol: Symbol,
        qty: Decimal,
        charged: Decimal,
        at_most: Decimal,
    },
    /// Something the ledger or the simulator refused, which should never happen: the engine suspends the account.
    Fault(String),
}

/// What the desk did about a stop IBKR hadn't confirmed in time, once it asked IBKR what it holds (ORD-5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopCheck {
    /// IBKR holds it working: only its report was late.
    AlreadyProtected,
    /// It sold: the fill closes the position.
    NothingToProtect,
    /// IBKR has it cancelled or rejected, or doesn't know it: one new stop went.
    NewStop,
    /// As for a new stop, but another sell IBKR may still fill would have sold the shares twice: none went.
    NewStopRefused,
    /// The bid was already at or below the stop in regular hours: the position exits through the exit ladder.
    Exit,
    /// IBKR's answer couldn't be read: the stop is cancelled, and its replacement waits for IBKR to say it ended.
    CancelThenWait,
}

impl StopCheck {
    pub const fn code(self) -> &'static str {
        match self {
            StopCheck::AlreadyProtected => "ALREADY_PROTECTED",
            StopCheck::NothingToProtect => "NOTHING_TO_PROTECT",
            StopCheck::NewStop => "NEW_STOP",
            StopCheck::NewStopRefused => "NEW_STOP_REFUSED",
            StopCheck::Exit => "EXIT",
            StopCheck::CancelThenWait => "CANCEL_THEN_WAIT",
        }
    }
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
    /// The session before this one: the last that daily bars can reach.
    pub last_session: Option<NaiveDate>,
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
    /// The stocks an approval in force has the bot watch today, those above among them.
    pub watched: BTreeSet<Symbol>,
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
pub struct IntentRow<E: EnvKind = Virtual> {
    pub intent: OrderIntent<E>,
    /// The stock's strategy and its version then.
    pub strategy: Option<(&'static str, u32)>,
    /// A bracket's take-profit and stop name their entry.
    pub parent: Option<IntentId>,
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
pub enum Booked<E: EnvKind = Virtual> {
    Risk(RiskRow),
    Intent(IntentRow<E>),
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
    /// The venue has said it has the order.
    acked: bool,
    /// For a bracket's take-profit and stop: their entry.
    parent: Option<IntentId>,
    /// When the desk booked it.
    saved: DateTime<Utc>,
    /// A reconciliation found the broker never received it. It stays known, in case it turns up later.
    never_sent: bool,
}

#[derive(Debug, Clone, Copy)]
struct Leg {
    intent: IntentId,
    price: Decimal,
    qty: Decimal,
    /// Cancelled to be placed again with this quantity and price.
    replace: Option<(Decimal, Decimal)>,
    /// A child of its entry's bracket at a broker, which cancels it when the bracket's other child fills.
    bracket: bool,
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
    /// At a broker: `order` is the position's own take-profit, moved down to the bid (Doc 5, 5.5).
    walking: bool,
    /// The take-profit couldn't be moved: the exit cancels both children and sells, as the simulator's does.
    no_walk: bool,
}

/// What the desk keeps about a position beyond the ledger's numbers.
#[derive(Debug, Clone)]
pub struct Held {
    pub strategy: &'static str,
    pub version: u32,
    pub horizon: Horizon,
    /// Its strategy's stop and last day do all its selling, so the AI isn't asked about it.
    pub own_exits: bool,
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

/// A working entry: what its position will be, and what held as it went, for the trade's row.
#[derive(Debug, Clone)]
struct Pending {
    held: Held,
    /// The market's label (`trd.Trade.RegimeAtEntry`).
    regime: Option<String>,
    /// The stock's and the market's figures, as JSON (`trd.Trade.FeaturesAtEntryJson`).
    features: Option<String>,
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
    /// When its last bar or quote came, by the desk's own clock: a delayed price carries an old time.
    seen: Option<DateTime<Utc>>,
    /// A closed bar's signals, waiting for a quote from the bar's close: an order is never priced from an old one.
    waiting: Vec<(Signal, Bar)>,
    blocks: BTreeSet<Block>,
    fresh_bars: u8,
    entered_today: bool,
    /// Today's backdrop held an entry back already: one note a day says so.
    held_back: bool,
    entry: Option<Entry>,
    stop: Option<Leg>,
    target: Option<Leg>,
    exit: Option<ExitWork>,
    held: Option<Held>,
    /// When the position closed with a bracket child left for the broker to cancel.
    leftover_since: Option<DateTime<Utc>>,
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
            seen: None,
            waiting: Vec::new(),
            blocks: BTreeSet::new(),
            fresh_bars: 0,
            entered_today: false,
            held_back: false,
            entry: None,
            stop: None,
            target: None,
            exit: None,
            held: None,
            leftover_since: None,
        }
    }
}

pub struct Desk<V: Venue = SimVenue> {
    account: AccountId<V::Env>,
    bot: BotId,
    venue: V,
    events: mpsc::Receiver<BrokerEvent>,
    ledger: Ledger<V::Env>,
    limits: Limits,
    settings: risk::Settings,
    stocks: BTreeMap<Symbol, Stock>,
    /// The day of the last wide search, and where it ranked each stock's six-month gain ([`Desk::set_strengths`]).
    strengths: Option<(NaiveDate, BTreeMap<Symbol, Decimal>)>,
    orders: HashMap<IntentId, Order>,
    next_id: u128,
    /// The time of the last market input the simulator took.
    fed_ms: Ms,
    booked: Vec<Booked<V::Env>>,
    epoch: DateTime<Utc>,
    now: DateTime<Utc>,
    session: NaiveDate,
    usd_cad: Decimal,
    fx_ask: Decimal,
    sent: VecDeque<DateTime<Utc>>,
    entries_today: u32,
    notes: Vec<Note>,
    /// What each working entry's position will be, until the entry ends.
    pending_held: HashMap<IntentId, Pending>,
    /// The shares the account already held when this desk took it back at a start: the actor and the simulator
    /// of this run never saw them bought.
    baseline: BTreeMap<Symbol, Decimal>,
    /// Stocks with a fill booked since the last reconciliation asked, and whether cash moved since.
    filled_since: BTreeSet<Symbol>,
    cash_moved: bool,
    /// The most USD an entry may spend, where a broker's own cash figure sets one (CAP-4).
    entry_cash: Option<Decimal>,
    /// How many of `booked` the venue has written down ([`Desk::commit`]).
    committed: usize,
    /// From the run before: the session it had opened, the entries it made in it and the stocks they were in.
    /// The same session opened again carries on from them.
    resumed: Option<(NaiveDate, u32, BTreeSet<Symbol>)>,
    /// Live's arming (ENV-5), read at every risk check and once more as an entry goes. Only a Live desk has one;
    /// a Live desk without one is never armed.
    arming: Option<watch::Receiver<Arming>>,
    /// The first Live sessions' cap on positions and entries a day (Stage 5, B80), while it holds.
    first_sessions: bool,
    /// Each position's stop until IBKR reports it working (ORD-5). Only a broker desk feeds it.
    stop_watch: crate::protect::StopWatch,
    /// The orders the desk asked to cancel: a stop among them is no longer waited for.
    cancels: HashSet<IntentId>,
    /// The simulator's settings in force (Doc 9, 9.10), the price plan the cost check counts on among them.
    model: sim::model::Model,
    /// The session in which the broker charged more than that plan can cost.
    overcharged: Option<NaiveDate>,
}

/// The first 10 Live sessions allow 2 positions and 3 entries a day (Stage 5; Doc 12, 12.8).
pub const FIRST_SESSIONS: u32 = 10;
pub const FIRST_SESSIONS_POSITIONS: u32 = 2;
pub const FIRST_SESSIONS_ENTRIES: u32 = 3;

impl Desk<SimVenue> {
    pub fn new(
        account: AccountId<Virtual>,
        bot: BotId,
        limits: Limits,
        starting_cad: Decimal,
        epoch: DateTime<Utc>,
    ) -> Result<Desk, LedgerError> {
        let mut ledger = Ledger::new();
        ledger.deposit(domain::Currency::Cad, starting_cad, epoch)?;
        let (tx, rx) = mpsc::channel(BROKER_INBOX);
        Desk::on(
            SimVenue::new(account, tx),
            rx,
            account,
            bot,
            limits,
            ledger,
            epoch,
        )
    }

    /// The desk of a Virtual account taken back at a start, on a simulator of its own ([`Desk::restore_on`]).
    pub async fn restore(
        account: AccountId<Virtual>,
        bot: BotId,
        limits: Limits,
        ledger: Ledger<Virtual>,
        epoch: DateTime<Utc>,
        kept: &serde_json::Value,
    ) -> Result<Desk, String> {
        let (tx, rx) = mpsc::channel(BROKER_INBOX);
        let desk = Desk::on(
            SimVenue::new(account, tx),
            rx,
            account,
            bot,
            limits,
            ledger,
            epoch,
        )
        .map_err(|e| e.to_string())?;
        desk.restore_on(kept).await
    }

    /// The simulator's own record of what filled, for the after-close reconciliation.
    pub async fn sim_executions(&self) -> Vec<ports::Execution> {
        ports::ExecutionAdapter::executions(self.venue.actor.adapter())
            .await
            .unwrap_or_default()
    }

    /// Each order sent: its stock and side, for the reconciliation.
    pub fn sent_symbols(&self) -> HashMap<IntentId, (Symbol, Side)> {
        self.venue
            .actor
            .adapter()
            .sent()
            .iter()
            .map(|i| (i.id, (i.symbol.clone(), i.spec.side())))
            .collect()
    }
}

/// A position's own facts as the kept state holds them.
fn held_json(h: &Held, params: Option<String>) -> serde_json::Value {
    serde_json::json!({
        "strategy": h.strategy,
        "version": h.version,
        "params": params,
        "entry_session": h.entry_session.to_string(),
        "sessions": h.sessions,
        "stop": h.stop.to_string(),
        "target": h.target.map(|t| t.to_string()),
        "one_r": h.one_r.to_string(),
        "ai_decision": h.ai_decision.map(|d| d.to_string()),
        "entry_reason": h.entry_reason,
    })
}

/// [`held_json`] read back, with the strategy's runner when its settings were kept. `name` is the stock, for
/// the error's words.
#[allow(clippy::type_complexity)]
fn held_from_json(
    name: &str,
    h: &serde_json::Value,
) -> Result<(Held, Option<Box<dyn Step>>), String> {
    let text = |k: &str| -> Result<String, String> {
        h.get(k)
            .and_then(|x| x.as_str())
            .map(str::to_string)
            .ok_or_else(|| format!("the kept state has no {k}"))
    };
    let dec = |k: &str| -> Result<Decimal, String> {
        text(k)?
            .parse::<Decimal>()
            .map_err(|e| format!("the kept state's {k}: {e}"))
    };
    let code = text("strategy")?;
    // Kept from before there was a second version of anything: the first.
    let version = match h.get("version") {
        None => 1,
        Some(v) => v
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| format!("{name}: the strategy's version"))?,
    };
    let catalogue = strategy::catalogue();
    let info = catalogue
        .iter()
        .find(|i| i.code == code && i.version == version)
        .ok_or_else(|| {
            format!("{name} was entered by {code} v{version}, which is no longer a strategy")
        })?;
    let runner = match h.get("params").and_then(|p| p.as_str()) {
        Some(p) => Some(crate::runner::runner_from_json(info.code, info.version, p)?),
        None => None,
    };
    let target = match h.get("target") {
        Some(serde_json::Value::Null) | None => None,
        Some(_) => Some(dec("target")?),
    };
    let ai_decision = match h.get("ai_decision").and_then(|d| d.as_str()) {
        Some(d) => Some(d.parse::<u128>().map_err(|e| format!("{name}: {e}"))?),
        None => None,
    };
    let sessions = h
        .get("sessions")
        .and_then(|n| n.as_u64())
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| format!("{name}: the sessions held"))?;
    let held = Held {
        strategy: info.code,
        version: info.version,
        horizon: info.horizon,
        own_exits: info.own_exits,
        entry_session: text("entry_session")?
            .parse::<NaiveDate>()
            .map_err(|e| format!("the kept state's entry_session: {e}"))?,
        sessions,
        stop: dec("stop")?,
        target,
        one_r: dec("one_r")?,
        ai_decision,
        // Kept for as long as the process runs: a handful of short texts at a start.
        entry_reason: Box::leak(text("entry_reason")?.into_boxed_str()),
    };
    Ok((held, runner))
}

/// An order the account's books hold as not ended, for a broker desk's start ([`Desk::restore_broker`]).
#[derive(Debug, Clone)]
pub struct OpenOrder<E: EnvKind> {
    pub intent: OrderIntent<E>,
    /// A bracket child's entry.
    pub parent: Option<IntentId>,
    /// The broker said it has the order.
    pub acked: bool,
    pub filled: Decimal,
    pub avg_fill: Option<Decimal>,
    /// When it was written down.
    pub saved: DateTime<Utc>,
}

/// Where a broker desk's order ids begin. An order's id is its reference at the broker, where an order can outlive
/// the run that sent it (a stop is good till cancelled), so two runs must never make the same id. The id is laid
/// out as a version 7 GUID: the milliseconds of the run's start first, then a count from 1 that has 62 bits.
pub fn run_ids(started: DateTime<Utc>) -> u128 {
    let ms = u128::from(started.timestamp_millis().max(0) as u64 & 0xFFFF_FFFF_FFFF);
    (ms << 80) | (0x7000 << 64) | (0x8000_0000_0000_0000)
}

impl<V: Venue> Desk<V> {
    /// A desk for `account` at `venue`, whose fills and statuses arrive on `events`. `epoch` is when the run
    /// started: a broker desk's order ids are made from it ([`run_ids`]).
    pub fn on(
        venue: V,
        events: mpsc::Receiver<BrokerEvent>,
        account: AccountId<V::Env>,
        bot: BotId,
        limits: Limits,
        mut ledger: Ledger<V::Env>,
        epoch: DateTime<Utc>,
    ) -> Result<Desk<V>, LedgerError> {
        ledger.set_allocation(bot, Decimal::ONE_HUNDRED)?;
        Ok(Desk {
            account,
            bot,
            venue,
            events,
            ledger,
            limits,
            settings: risk::Settings::default(),
            stocks: BTreeMap::new(),
            strengths: None,
            orders: HashMap::new(),
            next_id: if V::BROKER { run_ids(epoch) } else { 0 },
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
            notes: Vec::new(),
            pending_held: HashMap::new(),
            baseline: BTreeMap::new(),
            filled_since: BTreeSet::new(),
            cash_moved: false,
            // A broker account spends nothing before its first check with the broker (CAP-4).
            entry_cash: V::BROKER.then_some(Decimal::ZERO),
            committed: 0,
            resumed: None,
            arming: None,
            first_sessions: false,
            stop_watch: crate::protect::StopWatch::new(),
            cancels: HashSet::new(),
            model: sim::model::Model::default(),
            overcharged: None,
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
                    .filter(|r| r.code() == h.strategy && r.version() == h.version)
                    .map(|r| r.params_json());
                Some((s.as_str().to_string(), held_json(h, params)))
            })
            .collect();
        // At a broker an entry can still be working when the service stops, and fill while it is down: what its
        // position would be is kept under the entry's id.
        let pending: serde_json::Map<String, serde_json::Value> = self
            .stocks
            .iter()
            .filter(|_| V::BROKER)
            .filter_map(|(s, st)| {
                let e = st.entry.as_ref()?;
                let p = self.pending_held.get(&e.intent)?;
                let params = st
                    .runner
                    .as_ref()
                    .filter(|r| r.code() == p.held.strategy && r.version() == p.held.version)
                    .map(|r| r.params_json());
                let mut v = held_json(&p.held, params);
                v["symbol"] = serde_json::Value::from(s.as_str());
                v["regime"] = serde_json::Value::from(p.regime.clone());
                v["features"] = serde_json::Value::from(p.features.clone());
                Some((e.intent.to_string(), v))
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
        let mut kept = serde_json::json!({
            "session": session.to_string(),
            "entries_today": entries,
            "entered": entered,
            "held": held,
        });
        if V::BROKER {
            kept["pending"] = serde_json::Value::Object(pending);
        }
        kept
    }

    /// A new desk made the desk of an account taken back at a start: its ledger is the account's books as they
    /// were saved, and `kept` what [`Desk::kept`] gave when they were. Every position gets its target and stop placed again, the
    /// stop last. A working entry isn't taken back: it ended with the run that sent it.
    pub async fn restore_on(self, kept: &serde_json::Value) -> Result<Desk<V>, String> {
        let mut desk = self;
        let protect = desk.restore_held(kept)?;
        for (s, qty, stop, target) in protect {
            desk.protect(&s, qty, stop, target).await;
        }
        Ok(desk)
    }

    /// A new desk made the desk of a broker account taken back at a start: its ledger is the account's books as
    /// they were saved, `kept` what [`Desk::kept`] gave when they were, and `open` every order the books hold as
    /// not ended. Unlike a simulator, the broker still has those orders, so none is placed again: each is known
    /// to the desk as it was, a position's take-profit and stop in their places and a working entry with what
    /// its position would be. The venue is told the shares and the orders. A position found without one of its
    /// two orders gets it placed. An exit order of its own that was working is cancelled: the strategy asks
    /// again if it still wants out, and the stop stays.
    ///
    /// What happened at the broker while the service was down is not known here. The first check with the
    /// broker finds it: a fill is booked, an order that ended is settled, one never received is marked.
    pub async fn restore_broker(
        self,
        kept: &serde_json::Value,
        open: Vec<OpenOrder<V::Env>>,
    ) -> Result<Desk<V>, String> {
        let mut desk = self;
        let protect = desk.restore_held(kept)?;
        // The venue is told the shares below: none of them is a baseline it never saw.
        desk.baseline.clear();
        let pending = kept
            .get("pending")
            .and_then(|p| p.as_object())
            .cloned()
            .unwrap_or_default();
        let mut exits = Vec::new();
        for o in &open {
            let id = o.intent.id;
            let s = o.intent.symbol.clone();
            let spec = &o.intent.spec;
            let purpose = spec.purpose();
            desk.orders.insert(
                id,
                Order {
                    symbol: s.clone(),
                    purpose,
                    exit_reason: match purpose {
                        Purpose::Stop => ExitReason::Stop,
                        Purpose::Target => ExitReason::Target,
                        _ => ExitReason::Signal,
                    },
                    qty: spec.qty(),
                    filled: o.filled,
                    filled_value: o.filled * o.avg_fill.unwrap_or(Decimal::ZERO),
                    ended: false,
                    acked: o.acked,
                    parent: o.parent,
                    saved: o.saved,
                    never_sent: false,
                },
            );
            let held_qty = desk.ledger.position(&s).map(|p| p.qty);
            let st = desk.stocks.entry(s.clone()).or_insert_with(Stock::new);
            match purpose {
                Purpose::Entry => {
                    let from_pending = match pending.get(&id.to_string()) {
                        Some(v) => Some(held_from_json(s.as_str(), v)?),
                        None => None,
                    };
                    let (stop, target) = match (&from_pending, &st.held) {
                        (Some((h, _)), _) => (h.stop, h.target),
                        (None, Some(h)) => (h.stop, h.target),
                        (None, None) => {
                            desk.notes.push(Note::Fault(format!(
                                "{s}: entry {id} was working at the last stop and nothing was kept about it"
                            )));
                            exits.push(id);
                            continue;
                        }
                    };
                    st.entry = Some(Entry {
                        intent: id,
                        sent: o.saved,
                        stop,
                        target,
                        filled: o.filled,
                        cancelling: false,
                    });
                    if let Some((held, runner)) = from_pending {
                        if st.runner.is_none() {
                            st.runner = runner;
                        }
                        let text = |k: &str| {
                            let v = pending.get(&id.to_string())?.get(k)?;
                            v.as_str().map(str::to_string)
                        };
                        let (regime, features) = (text("regime"), text("features"));
                        desk.pending_held.insert(
                            id,
                            Pending {
                                held,
                                regime,
                                features,
                            },
                        );
                    }
                }
                Purpose::Target | Purpose::Stop => {
                    let order_type = spec.order_type();
                    let own = match purpose {
                        Purpose::Target => order_type.limit_price(),
                        _ => order_type.stop_price(),
                    };
                    // A stop raised since it was sent is where the position's own stop says.
                    let price = match (purpose, &st.held) {
                        (Purpose::Stop, Some(h)) => own.map_or(h.stop, |p| p.max(h.stop)),
                        (Purpose::Target, Some(h)) => h.target.or(own).unwrap_or_default(),
                        _ => own.unwrap_or_default(),
                    };
                    let leg = Leg {
                        intent: id,
                        price,
                        qty: held_qty.unwrap_or(spec.qty()),
                        replace: None,
                        bracket: o.parent.is_some(),
                    };
                    if purpose == Purpose::Target {
                        st.target = Some(leg);
                    } else {
                        st.stop = Some(leg);
                    }
                }
                Purpose::Exit | Purpose::Flatten => exits.push(id),
            }
        }
        let positions = desk
            .ledger
            .positions()
            .iter()
            .map(|(s, p)| (s.clone(), p.qty))
            .collect();
        let applied = desk
            .ledger
            .executions()
            .iter()
            .map(|x| x.exec_id.clone())
            .collect();
        desk.venue.resume(
            positions,
            open.iter().map(|o| (o.intent.clone(), o.filled)).collect(),
            applied,
        );
        for id in exits {
            desk.cancel(id).await;
        }
        for (s, qty, stop, target) in protect {
            desk.protect(&s, qty, stop, target).await;
        }
        Ok(desk)
    }

    /// The positions and the session's count of entries, from `kept`. Returns each position's stock, shares, stop
    /// and target.
    #[allow(clippy::type_complexity)]
    fn restore_held(
        &mut self,
        kept: &serde_json::Value,
    ) -> Result<Vec<(Symbol, Decimal, Decimal, Option<Decimal>)>, String> {
        let desk = self;
        let date = |v: &serde_json::Value, k: &str| -> Result<NaiveDate, String> {
            v.get(k)
                .and_then(|x| x.as_str())
                .ok_or_else(|| format!("the kept state has no {k}"))?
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
        let mut protect = Vec::new();
        for (name, h) in held {
            let s = symbol(name)?;
            let (h, runner) = held_from_json(name, h)?;
            let (stop, target, ai_decision) = (h.stop, h.target, h.ai_decision);
            let st = desk.stocks.entry(s.clone()).or_insert_with(Stock::new);
            st.held = Some(h);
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
        Ok(protect)
    }

    /// The shares held when the desk took the account back, which this run's actor and simulator never saw bought.
    pub fn baseline(&self) -> &BTreeMap<Symbol, Decimal> {
        &self.baseline
    }

    pub fn account(&self) -> AccountId<V::Env> {
        self.account
    }

    /// The venue's own record of its fills, for the check against the ledger ([`Venue::fills`]).
    pub async fn venue_fills(&self) -> Option<(BTreeMap<Symbol, Decimal>, Vec<String>)> {
        self.venue.fills().await
    }

    /// The start of the desk's own clock: the venue's times in milliseconds count from it.
    pub fn epoch(&self) -> DateTime<Utc> {
        self.epoch
    }

    /// Where the desk's orders go.
    pub fn venue_mut(&mut self) -> &mut V {
        &mut self.venue
    }

    pub fn ledger(&self) -> &Ledger<V::Env> {
        &self.ledger
    }

    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    /// The limits in effect from now on, after you change them in Settings (Doc 7, 7.7).
    pub fn set_limits(&mut self, limits: Limits) {
        self.limits = limits;
    }

    /// The simulator's settings from now on (Doc 9, 9.10).
    pub fn set_model(&mut self, model: sim::model::Model) {
        self.venue.set_model(&model);
        self.model = model;
    }

    /// The simulator's settings in force: Virtual's fills, or a broker account's shadow predictions.
    pub fn model(&self) -> &sim::model::Model {
        &self.model
    }

    /// The price plan the cost check counts on: the one in Settings, or Fixed for the rest of a session in which
    /// the broker charged more than that one can cost.
    pub fn plan(&self) -> PricePlan {
        if self.overcharged == Some(self.session) {
            PricePlan::Fixed
        } else {
            self.model.plan
        }
    }

    /// The limits the risk check uses: Settings' own, with the first Live sessions' cap where it holds. A lower
    /// figure in Settings wins.
    pub fn limits_in_force(&self) -> Limits {
        let mut l = self.limits.clone();
        if self.first_sessions {
            l.max_open_positions = l.max_open_positions.min(FIRST_SESSIONS_POSITIONS);
            l.max_trades_per_day = l.max_trades_per_day.min(FIRST_SESSIONS_ENTRIES);
        }
        l
    }

    /// Whether the first Live sessions' cap holds: while fewer than [`FIRST_SESSIONS`] Live sessions are behind
    /// the account. Only a Live desk takes it.
    pub fn set_first_sessions(&mut self, sessions_behind: u32) {
        self.first_sessions = V::ENV == Env::Live && sessions_behind < FIRST_SESSIONS;
    }

    pub fn first_sessions(&self) -> bool {
        self.first_sessions
    }

    /// Live's arming, from the service's [`Arming`] (ENV-5). Paper and Virtual never need one.
    pub fn set_arming(&mut self, arming: watch::Receiver<Arming>) {
        self.arming = Some(arming);
    }

    /// Whether an entry may go now: always outside Live; in Live only while armed.
    pub fn live_armed(&self) -> bool {
        V::ENV != Env::Live
            || self
                .arming
                .as_ref()
                .is_some_and(|a| a.borrow().is_armed(self.now))
    }

    pub fn actor_positions(&self) -> &BTreeMap<Symbol, Decimal> {
        self.venue.actor().positions()
    }

    /// Every risk decision and order intent since the desk was made, oldest first. It only grows.
    pub fn booked(&self) -> &[Booked<V::Env>] {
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

    /// An exit for the stock's position has started and not ended.
    pub fn exiting(&self, s: &Symbol) -> bool {
        self.stocks.get(s).is_some_and(|st| st.exit.is_some())
    }

    pub fn last_quote(&self, s: &Symbol) -> Option<&Quote> {
        self.stocks.get(s).and_then(|x| x.quote.as_ref())
    }

    pub fn last_close(&self, s: &Symbol) -> Option<Decimal> {
        let st = self.stocks.get(s)?;
        st.today.last().or(st.daily.last()).map(|b| b.close)
    }

    /// A stock's bars so far.
    pub fn history(&self, s: &Symbol) -> Option<History<'_>> {
        self.stocks.get(s).map(|st| History {
            daily: &st.daily,
            today: &st.today,
            volumes: &st.volumes,
        })
    }

    /// What is known of a stock at `cx.now`, for the AI's features: the sessions before, today's minutes since the
    /// open, and its last quote if it is from today. Until the open the desk still has the session before's
    /// minutes, and that session's last quote for a stock that hasn't traded since: neither is today's.
    pub fn facts<'a>(&'a self, s: &'a Symbol, cx: &Context) -> StockFacts<'a> {
        let known = self.stocks.get(s);
        let today = known.map_or(&[][..], |st| &st.today);
        let is_today = |q: &&Quote| q.at.with_timezone(&New_York).date_naive() == cx.session;
        StockFacts {
            symbol: s.as_str(),
            daily: known.map_or(&[], |st| &st.daily),
            today: &today[today.partition_point(|b| b.start < cx.open)..],
            volumes: known.map_or(&[], |st| &st.volumes),
            quote: known.and_then(|st| st.quote.as_ref()).filter(is_today),
            strength: self.strength(s, cx.session),
            ..StockFacts::default()
        }
    }

    /// What the account's size leaves for a stock with these facts ([`crate::entry::room_at`]); the account is
    /// looked at once for a whole list. A pre-market spread says nothing about the session's, so it isn't counted.
    pub fn rooms(&self, cx: &Context) -> impl Fn(&StockFacts) -> Option<Room> + use<V> {
        let (account, limits, plan) = (self.account_view(cx), self.limits_in_force(), self.plan());
        let open = cx.now >= cx.open;
        move |f| {
            let spread = f
                .quote
                .filter(|_| open)
                .map_or(Decimal::ZERO, Quote::spread);
            crate::entry::room_at(&account, &limits, plan, f.price()?, spread)
        }
    }

    /// The market at `cx.now` (Doc 6, 6.3): the two funds' prices, which come in like any stock's and are never
    /// traded for it, and how many of the watched stocks are up.
    pub fn market_now(&self, cx: &Context) -> Market {
        let open = cx.now >= cx.open;
        let up: Vec<bool> = cx
            .watched
            .iter()
            .filter_map(|s| {
                let r = stock_row(&self.facts(s, cx));
                let by = if open { r.vwap_dist_pct } else { r.chg_pct };
                by.map(|pct| pct > Decimal::ZERO)
            })
            .collect();
        let breadth = Breadth {
            above: up.iter().filter(|u| **u).count(),
            of: up.len(),
        };
        let [spy, qqq] = regime::FUNDS.map(|f| Symbol::new(f).expect("a fund's symbol"));
        let fund = |s| {
            let f = self.facts(s, cx);
            Fund {
                daily: f.daily,
                today: f.today,
                quote: f.quote,
                seen: self.stocks.get(s).and_then(|st| st.seen),
            }
        };
        regime::read(
            cx.now,
            open,
            cx.last_session,
            &fund(&spy),
            &fund(&qqq),
            breadth,
        )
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

    /// A held stock's price from before this run, until the session marks it ([`Ledger::value_at`]).
    pub fn value_at(&mut self, s: &Symbol, price: Decimal) {
        self.ledger.value_at(s, price);
    }

    /// Earlier sessions for a stock: daily bars, oldest first, and each session's 1-minute volumes.
    pub fn seed_history(&mut self, s: &Symbol, daily: Vec<Bar>, volumes: Vec<Vec<Decimal>>) {
        if let Some(last) = daily.last() {
            self.ledger.value_at(s, last.close);
        }
        let st = self.stocks.entry(s.clone()).or_insert_with(Stock::new);
        st.daily = daily;
        st.volumes = volumes;
    }

    /// Where `day`'s wide search ranked each stock's six-month gain, in percent, 100 the strongest. It counts for that
    /// session only: a stock's strength isn't known on a day whose search hasn't run.
    pub fn set_strengths(&mut self, day: NaiveDate, strengths: BTreeMap<Symbol, Decimal>) {
        self.strengths = Some((day, strengths));
    }

    /// A stock's strength in this session's wide search.
    pub fn strength(&self, s: &Symbol, session: NaiveDate) -> Option<Decimal> {
        let (day, strengths) = self.strengths.as_ref()?;
        strengths.get(s).copied().filter(|_| *day == session)
    }

    /// What the stock's own bars don't show, for a strategy that asks for it before it enters.
    fn backdrop(&self, s: &Symbol, cx: &Context) -> Backdrop {
        let spy = Symbol::new(regime::FUNDS[0]).expect("a fund's symbol");
        Backdrop {
            strength: self.strength(s, cx.session),
            market_up: self
                .stocks
                .get(&spy)
                .and_then(|st| regime::long_run_up(&st.daily, cx.last_session)),
        }
    }

    /// A new assignment for a stock. It applies to new entries; an open position keeps its entry strategy until it
    /// closes (STR-3). Returns whether anything changed.
    pub fn assign(&mut self, s: &Symbol, step: Box<dyn Step>, ai_decision: Option<u128>) -> bool {
        let st = self.stocks.entry(s.clone()).or_insert_with(Stock::new);
        let same = st.runner.as_ref().is_some_and(|r| {
            r.code() == step.code()
                && r.version() == step.version()
                && r.params_json() == step.params_json()
        });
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

    /// The stocks that have this block, in order.
    pub fn blocked_by(&self, b: Block) -> Vec<Symbol> {
        self.stocks
            .iter()
            .filter(|(_, st)| st.blocks.contains(&b))
            .map(|(s, _)| s.clone())
            .collect()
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
            st.held_back = false;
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

    /// The session closes: its Day orders expire in the simulator, its bars become history, and the positions are
    /// worth their last regular price until the next open ([`Desk::quote`]).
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
                self.ledger.mark(&day.symbol, day.close);
                st.daily.push(day);
                st.volumes.push(st.today.iter().map(|b| b.volume).collect());
            }
            st.entry = None;
            st.waiting.clear();
        }
        self.sent.clear();
    }

    async fn market(&mut self, s: &Symbol, input: Input) {
        if let Err(e) = self.venue.market(s, input).await {
            self.notes.push(Note::Fault(e));
        }
        self.settle().await;
    }

    /// A closed 1-minute bar: the simulator sees the trade, then the stock's strategy decides. A stock trades before
    /// the open and after the close too, and those minutes only show that its prices are coming in. A strategy counts
    /// its minutes from the open, and one bar from before it would be taken into the opening range, which then never
    /// has the length it must have for an entry.
    pub async fn bar(&mut self, bar: &Bar, cx: &Context) {
        self.now = cx.now;
        let s = bar.symbol.clone();
        let st = self.stocks.entry(s.clone()).or_insert_with(Stock::new);
        st.seen = Some(cx.now);
        if st.blocks.contains(&Block::Stale) {
            st.fresh_bars += 1;
            if st.fresh_bars >= 2 {
                st.blocks.remove(&Block::Stale);
            }
        }
        if bar.start < cx.open || bar.end() > cx.close {
            return;
        }
        st.today.push(bar.clone());
        let total: Decimal = st.today.iter().map(|b| b.volume).sum();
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
        let backdrop = self.backdrop(&s, cx);
        let st = self.stocks.get_mut(&s).expect("added above");
        let (Some(features), Some(runner)) = (st.features.as_mut(), st.runner.as_mut()) else {
            return;
        };
        if st.blocks.contains(&Block::Fault) {
            return;
        }
        let f = features.next(bar, minute, due);
        let result = catch_unwind(AssertUnwindSafe(|| {
            runner.step(bar, &f, view.as_ref(), &backdrop)
        }));
        let crate::runner::Wants { signals, held_back } = match result {
            Ok(w) => w,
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
        if let Some((entry, why)) = held_back {
            self.hold_back(&s, entry, why, bar);
        }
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
            risk: h.one_r,
            highest_close: st
                .daily
                .iter()
                .filter(|b| b.start.date_naive() >= h.entry_session)
                .map(|b| b.close)
                .max(),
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

    /// An entry the day's backdrop doesn't allow: a refusal like any other, noted once a day for a stock, since the
    /// setup can stand for hours.
    fn hold_back(&mut self, s: &Symbol, entry: Signal, why: String, bar: &Bar) {
        let st = self.stocks.get_mut(s).expect("known");
        let (Signal::Enter { stop, target, .. }, Some(runner), false) =
            (entry, st.runner.as_ref(), st.held_back)
        else {
            return;
        };
        let note = Note::Rejected {
            symbol: s.clone(),
            strategy: runner.code(),
            rule: "E01_NOT_ALLOWED_TODAY",
            why,
            limit: st
                .quote
                .as_ref()
                .map_or(bar.close, |q| crate::entry::limit(q, bar.close)),
            stop: cent_down(stop),
            target: target.map(cent_down),
            at: self.now,
        };
        st.held_back = true;
        self.notes.push(note);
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
            env: V::ENV,
            live_armed: self.live_armed(),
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
            available_usd: {
                let own = self.ledger.available_usd(
                    Some(self.bot),
                    budget,
                    Some((self.fx_quote(), DEFAULT_FX_FEE_RATE)),
                );
                self.entry_cash.map_or(own, |cap| own.min(cap))
            },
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
        let own_exits = runner.own_exits();
        let refused = |rule: &'static str, why: String| Note::Rejected {
            symbol: s.clone(),
            strategy: code,
            rule,
            why,
            limit: crate::entry::limit(&q, bar.close),
            stop: cent_down(stop),
            target: target.map(cent_down),
            at: self.now,
        };
        if horizon == Horizon::MultiDay
            && let Some(days) = crate::runner::max_days(runner.as_ref())
            && days > self.limits.max_holding_days
        {
            let note = refused(
                "E02_HOLDS_TOO_LONG",
                format!(
                    "{code} holds up to {days} days, over the limit of {}",
                    self.limits.max_holding_days
                ),
            );
            self.notes.push(note);
            return;
        }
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
        let account = self.account_view(cx);
        let limits = self.limits_in_force();
        let outcome = crate::entry::decide(&crate::entry::Ask {
            env: V::ENV,
            quote: &q,
            bar_close: bar.close,
            stop,
            target,
            horizon,
            limits: &limits,
            settings: &self.settings,
            account: &account,
            stock: &stock,
            plan: self.plan(),
            cx,
            now: self.now,
        });
        let plan = match outcome {
            Outcome::Approved(plan) => plan,
            Outcome::Unsized { rule, why } => {
                let note = refused(rule, why);
                self.notes.push(note);
                return;
            }
            Outcome::Refused {
                rule,
                why,
                requested,
                checks_json,
            } => {
                let note = refused(rule, why);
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
                self.notes.push(note);
                return;
            }
            Outcome::Closed => {
                let note = refused("R01_SYSTEM_HEALTHY", "new entries are closed".into());
                self.notes.push(note);
                return;
            }
        };
        let crate::entry::Plan {
            requested,
            qty,
            limit,
            stop,
            target,
            commission,
            checks_json,
        } = plan;
        let market = self.market_now(cx);
        let features = serde_json::json!({
            "stock": stock_row(&self.facts(s, cx)).to_json(),
            "market": market.to_json(),
        })
        .to_string();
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
        let (budget, fx) = (self.budget(), self.fx_quote());
        if let Err(e) = V::reserve(
            &mut self.ledger,
            id,
            Reservation::new(Some(self.bot), qty, limit, costs),
            budget,
            fx,
            self.now,
        ) {
            self.ignore(s, format!("no money for the entry: {e}"));
            return;
        }
        // At a broker the take-profit and the stop go with the entry, so the broker holds them from the first
        // share bought. The simulator gets the entry alone, and the two when it ends.
        let leg_target = if V::BROKER {
            Some(target.unwrap_or_else(|| cent_down(limit + FAR_TARGET_R * (limit - stop))))
        } else {
            target
        };
        let ok = match leg_target {
            Some(take) if V::BROKER => self.send_bracket(id, s, qty, limit, take, stop).await,
            _ => {
                self.send(
                    id,
                    s,
                    Purpose::Entry,
                    qty,
                    OrderType::Limit { limit },
                    TimeInForce::Day,
                    ExitReason::Signal,
                )
                .await
            }
        };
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
            target: leg_target,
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
        let held = Held {
            strategy: code,
            version,
            horizon,
            own_exits,
            entry_session: self.session,
            sessions: 1,
            stop,
            target,
            one_r: limit - stop,
            ai_decision: ai,
            entry_reason: reason,
        };
        self.pending_held.insert(
            id,
            Pending {
                held,
                regime: Some(market.regime.code().to_string()),
                features: Some(features),
            },
        );
        self.settle().await;
    }

    /// Books an order about to be sent: its risk decision if it only reduces a position, its intent, and the
    /// request to submit it. It counts as one action of the minute.
    #[allow(clippy::too_many_arguments)]
    fn prepare(
        &mut self,
        id: IntentId,
        s: &Symbol,
        purpose: Purpose,
        qty: Decimal,
        order_type: OrderType,
        tif: TimeInForce,
        exit_reason: ExitReason,
    ) -> Option<OrderIntent<V::Env>> {
        let spec = match OrderSpec::new(purpose, qty, order_type, tif) {
            Ok(spec) => spec,
            Err(e) => {
                self.notes.push(Note::Fault(format!("{s}: {e:?}")));
                return None;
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
            parent: None,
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
                acked: false,
                parent: None,
                saved: self.now,
                never_sent: false,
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
        Some(intent)
    }

    /// The venue has the order. The simulator has it as soon as it is placed; a broker says so with the order's
    /// first status.
    fn ack(&mut self, id: IntentId) {
        if let Some(o) = self.orders.get_mut(&id)
            && !o.acked
        {
            o.acked = true;
            self.order_event(id, OrderEventKind::Acknowledged, None);
        }
    }

    /// Writes down, where the venue keeps such a record, every row booked since the last time: an order is on
    /// record with its risk decision before the broker sees it (Doc 2). An order that can't be written down
    /// isn't sent.
    async fn commit(&mut self) -> Result<(), String> {
        let rows = &self.booked[self.committed..];
        self.venue
            .commit(rows)
            .await
            .map_err(|e| format!("not sent, because it couldn't be saved first: {e}"))?;
        self.committed = self.booked.len();
        Ok(())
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
        let Some(intent) = self.prepare(id, s, purpose, qty, order_type, tif, exit_reason) else {
            return false;
        };
        // Read once more as the entry goes: an arming that ended since the risk check (you disarmed, 5:00 PM
        // came) still stops it (ENV-5).
        let placed = if purpose == Purpose::Entry && !self.live_armed() {
            Err("R02_LIVE_ARMED: Live isn't armed".to_string())
        } else {
            match self.commit().await {
                Ok(()) => self.venue.place(&intent).await.map_err(|e| e.to_string()),
                Err(e) => Err(e),
            }
        };
        match placed {
            Ok(()) => {
                if !V::BROKER {
                    self.ack(id);
                }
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

    /// An entry with its take-profit and its stop as one bracket, at a broker (Doc 5, 5.5; Doc 8, 8.6). The three
    /// are sent or refused together. The children are for the whole entry, and are made smaller if it ends with
    /// less bought.
    async fn send_bracket(
        &mut self,
        entry: IntentId,
        s: &Symbol,
        qty: Decimal,
        limit: Decimal,
        take: Decimal,
        stop: Decimal,
    ) -> bool {
        let (target_id, stop_id) = (
            IntentId::from_u128(self.id()),
            IntentId::from_u128(self.id()),
        );
        let ids = [entry, target_id, stop_id];
        let signal = ExitReason::Signal;
        let legs = [
            self.prepare(
                entry,
                s,
                Purpose::Entry,
                qty,
                OrderType::Limit { limit },
                TimeInForce::Day,
                signal,
            ),
            self.prepare(
                target_id,
                s,
                Purpose::Target,
                qty,
                OrderType::Limit { limit: take },
                TimeInForce::Gtc,
                signal,
            ),
            self.prepare(
                stop_id,
                s,
                Purpose::Stop,
                qty,
                OrderType::Stop { stop },
                TimeInForce::Gtc,
                signal,
            ),
        ];
        // The children's rows were booked one by one: they name their entry before anything is written down.
        for b in self.booked.iter_mut().rev().take(12) {
            if let Booked::Intent(i) = b
                && [target_id, stop_id].contains(&i.intent.id)
            {
                i.parent = Some(entry);
            }
        }
        let why = match &legs {
            [Some(e), Some(t), Some(p)] => match self.commit().await {
                Ok(()) => match self.venue.bracket(e, t, p).await {
                    Ok(()) => None,
                    Err(e) => Some(e.to_string()),
                },
                Err(e) => Some(e),
            },
            _ => Some("a leg of the bracket couldn't be built".to_string()),
        };
        if let Some(why) = why {
            for id in ids {
                self.order_event(id, OrderEventKind::Rejected, Some(why.clone()));
                self.orders.remove(&id);
            }
            self.ignore(s, format!("ENTRY refused: {why}"));
            return false;
        }
        for child in [target_id, stop_id] {
            if let Some(o) = self.orders.get_mut(&child) {
                o.parent = Some(entry);
            }
        }
        let st = self.stocks.get_mut(s).expect("known");
        let leg = |intent, price| {
            Some(Leg {
                intent,
                price,
                qty,
                replace: None,
                bracket: true,
            })
        };
        st.target = leg(target_id, take);
        st.stop = leg(stop_id, stop);
        st.leftover_since = None;
        true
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
        self.cancels.insert(id);
        self.order_event(id, OrderEventKind::CancelRequested, None);
        if let Err(e) = self.venue.cancel(id).await {
            self.notes.push(Note::Fault(format!("cancel {id}: {e}")));
        }
    }

    /// The desk's clock for the stop watch, in milliseconds.
    fn watch_ms(&self) -> ops::Millis {
        ops::Millis::try_from(self.ms(self.now)).unwrap_or(0)
    }

    /// What IBKR said of a stop, for the stop watch (ORD-5). A stop the desk cancelled itself is not waited for.
    fn stop_heard(&mut self, intent: IntentId, status: BrokerStatus) {
        if !V::BROKER
            || self
                .orders
                .get(&intent)
                .is_none_or(|o| o.purpose != Purpose::Stop)
        {
            return;
        }
        let key = intent.to_string();
        match status {
            BrokerStatus::Cancelled if self.cancels.contains(&intent) => {
                self.stop_watch.forget(&key)
            }
            BrokerStatus::Working => self.stop_watch.status(&key, reconcile::Status::Working),
            BrokerStatus::Filled => self.stop_watch.status(&key, reconcile::Status::Filled),
            BrokerStatus::Cancelled => self.stop_watch.status(&key, reconcile::Status::Cancelled),
            BrokerStatus::Unknown => self.stop_watch.status(&key, reconcile::Status::Unknown),
        }
    }

    /// The stops IBKR hasn't confirmed within 10 seconds (ORD-5). For each, IBKR is asked what it holds before
    /// anything else goes, and the desk acts on its answer ([`crate::protect::after_unconfirmed_stop`]); the note
    /// it leaves has the engine halt the account's entries until you clear the hold. Only a broker desk has any.
    pub async fn watch_stops(&mut self, cx: &Context) {
        if !V::BROKER {
            return;
        }
        self.now = self.now.max(cx.now);
        let late = self.stop_watch.overdue(self.watch_ms());
        if late.is_empty() {
            return;
        }
        let snapshot = match self.venue.look().await {
            Some(l) => l.seen.snapshot.ok(),
            None => None,
        };
        let regular_hours = cx.now >= cx.open && cx.now < cx.close;
        for o in late {
            let (Ok(s), Ok(stop)) = (Symbol::new(&o.symbol), IntentId::parse(&o.stop)) else {
                continue;
            };
            let action = self
                .unconfirmed(&s, stop, snapshot.as_ref(), regular_hours, cx)
                .await;
            self.notes.push(Note::StopUnconfirmed {
                symbol: s,
                waited_ms: o.waited_ms,
                action,
            });
        }
        self.settle().await;
    }

    async fn unconfirmed(
        &mut self,
        s: &Symbol,
        stop: IntentId,
        snapshot: Option<&reconcile::Snapshot>,
        regular_hours: bool,
        cx: &Context,
    ) -> StopCheck {
        let key = stop.to_string();
        let found = snapshot.and_then(|sn| {
            sn.open
                .iter()
                .chain(sn.completed.iter())
                .find(|b| b.order_ref == key)
        });
        let st = self.stocks.get(s);
        let stop_price = st
            .and_then(|st| st.stop.filter(|l| l.intent == stop).map(|l| l.price))
            .or_else(|| st.and_then(|st| st.held.as_ref().map(|h| h.stop)))
            .unwrap_or(Decimal::ZERO);
        let bid = st
            .and_then(|st| st.quote.as_ref().map(|q| q.bid))
            .unwrap_or(Decimal::ZERO);
        let facts = crate::protect::StopFacts {
            snapshot_ok: snapshot.is_some(),
            stop: found,
            stop_price,
            bid,
            regular_hours,
        };
        match crate::protect::after_unconfirmed_stop(&facts) {
            crate::protect::StopAction::AlreadyProtected => {
                self.stop_watch.status(&key, reconcile::Status::Working);
                StopCheck::AlreadyProtected
            }
            crate::protect::StopAction::NothingToProtect => StopCheck::NothingToProtect,
            crate::protect::StopAction::PlaceNewStop => {
                let held = self.ledger.position(s).map_or(Decimal::ZERO, |p| p.qty);
                // Every sell IBKR may still fill but the position's own take-profit, which pairs with the stop.
                let target = self
                    .stocks
                    .get(s)
                    .and_then(|st| st.target)
                    .map(|l| l.intent.to_string());
                let others: Vec<reconcile::BrokerOrder> = snapshot
                    .map(|sn| {
                        sn.open
                            .iter()
                            .filter(|b| Some(&b.order_ref) != target.as_ref() && b.order_ref != key)
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default();
                if !crate::protect::may_sell(held, &others, s.as_str(), held) {
                    return StopCheck::NewStopRefused;
                }
                // The old stop is over at IBKR: its place is free for the new one.
                self.stop_watch.forget(&key);
                self.on_status(stop, BrokerStatus::Cancelled).await;
                self.cover(s).await;
                StopCheck::NewStop
            }
            crate::protect::StopAction::ExitNow => {
                self.stop_watch.forget(&key);
                self.on_status(stop, BrokerStatus::Cancelled).await;
                self.start_exit(s, ExitReason::Stop, Purpose::Exit, cx)
                    .await;
                StopCheck::Exit
            }
            crate::protect::StopAction::CancelThenWait => {
                if let Some(leg) = self
                    .stocks
                    .get_mut(s)
                    .and_then(|st| st.stop.as_mut())
                    .filter(|l| l.intent == stop)
                {
                    leg.replace = Some((leg.qty, leg.price));
                }
                self.stop_watch.forget(&key);
                self.cancel(stop).await;
                StopCheck::CancelThenWait
            }
        }
    }

    /// Applies everything the simulator has said, and what follows from it, until it has nothing more to say.
    async fn settle(&mut self) {
        loop {
            let mut any = false;
            while let Ok(e) = self.events.try_recv() {
                any = true;
                self.take(e).await;
            }
            if !any {
                break;
            }
        }
    }

    /// One thing the venue said: the account's actor hears it first, then the desk acts on it.
    async fn take(&mut self, e: BrokerEvent) {
        self.venue.actor_mut().on_event(e.clone()).await;
        if let BrokerEvent::Status { intent, status } = &e {
            self.stop_heard(*intent, *status);
        }
        match e {
            BrokerEvent::Fill(x) => self.on_fill(x).await,
            BrokerEvent::Status { intent, status } => self.on_status(intent, status).await,
            // The simulator charges its costs with the fill; a broker reports them after it.
            BrokerEvent::Commission(c) => self.on_commission(c),
        }
    }

    /// A broker's commission for a fill it reported before (Doc 8, 8.7).
    fn on_commission(&mut self, c: ports::Commission) {
        if c.currency != "USD" {
            self.notes.push(Note::Fault(format!(
                "the commission for {} is in {}, not USD: not booked",
                c.exec_id, c.currency
            )));
            return;
        }
        if let Err(e) = V::commission(&mut self.ledger, &c.exec_id, c.amount, self.now) {
            self.notes.push(Note::Fault(format!(
                "the ledger refused the commission for {}: {e}",
                c.exec_id
            )));
        }
        self.check_plan(&c);
    }

    /// A commission half as much again as the plan in Settings can cost for the fill, fees and all, says the
    /// account is on IBKR's other plan. The cost check then counts on Fixed for the rest of the session, so no
    /// entry goes out that can't pay for itself, and the engine tells you.
    fn check_plan(&mut self, c: &ports::Commission) {
        if self.plan() == PricePlan::Fixed {
            return;
        }
        let Some(x) = self
            .ledger
            .executions()
            .iter()
            .rev()
            .find(|x| x.exec_id == c.exec_id)
        else {
            return;
        };
        let side = match x.side {
            Side::Buy => sim::engine::Side::Buy,
            Side::Sell => sim::engine::Side::Sell,
        };
        let at_most = Schedule::of(self.model.plan).order(x.qty, x.qty * x.price)
            + reg_fees(&self.model.reg, side, x.qty, x.price);
        if c.amount * Decimal::TWO <= at_most * Decimal::from(3) {
            return;
        }
        let (symbol, qty) = (x.symbol.clone(), x.qty);
        self.overcharged = Some(self.session);
        self.notes.push(Note::Overcharged {
            symbol,
            qty,
            charged: c.amount,
            at_most,
        });
    }

    /// Everything the venue has reported since the last look. A broker reports when it will, so the engine asks
    /// here on every tick; the simulator has reported by the time the desk's own calls return.
    pub async fn pump(&mut self) {
        self.settle().await;
    }

    async fn on_fill(&mut self, x: ports::Execution) {
        let Some(o) = self.orders.get(&x.intent).cloned() else {
            self.notes.push(Note::Fault(format!(
                "a fill for an order the desk didn't place: {}",
                x.exec_id
            )));
            return;
        };
        self.ack(x.intent);
        let side = o.purpose.side();
        let commission = self.venue.cost(x.intent, side, x.qty, x.price);
        // A take-profit an exit moved down to the bid sells for the exit's reason, not as a target reached.
        let walked = self
            .stocks
            .get(&o.symbol)
            .and_then(|st| st.exit.as_ref())
            .filter(|w| w.walking && w.order.is_some_and(|(i, _)| i == x.intent))
            .map(|w| w.reason);
        let why = match o.purpose {
            Purpose::Entry => {
                let p = self.pending_held.get(&x.intent);
                let h = p.map(|p| &p.held);
                Why::Entry(EntryContext {
                    strategy: h.map(|h| h.strategy.to_string()),
                    strategy_version: h.map(|h| h.version),
                    ai_decision: h.and_then(|h| h.ai_decision),
                    regime: p.and_then(|p| p.regime.clone()),
                    features: p.and_then(|p| p.features.clone()),
                    reason: h.map(|h| h.entry_reason.to_string()).unwrap_or_default(),
                })
            }
            Purpose::Stop => Why::Exit(ExitReason::Stop),
            Purpose::Target => Why::Exit(walked.unwrap_or(ExitReason::Target)),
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
            Ok(true) => {
                self.filled_since.insert(o.symbol.clone());
                self.cash_moved = true;
                let at_ms = self.fed_ms.max(self.ms(self.now));
                self.venue.filled(x.intent, at_ms, x.qty, x.price);
            }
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
                let pending = self.pending_held.get(&x.intent).map(|p| p.held.clone());
                let st = self.stocks.get_mut(&s).expect("known");
                if let Some(e) = &mut st.entry {
                    e.filled += x.qty;
                }
                if st.held.is_none() {
                    st.held = pending;
                }
                // IBKR has 10 seconds from the first fill to report the bracket's stop working (ORD-5).
                if V::BROKER
                    && let Some(leg) = st.stop
                {
                    let at = self.watch_ms();
                    self.stop_watch
                        .entry_filled(&leg.intent.to_string(), s.as_str(), at);
                }
            }
            Purpose::Stop | Purpose::Target | Purpose::Exit | Purpose::Flatten => {
                let reason = match o.purpose {
                    Purpose::Stop => ExitReason::Stop,
                    Purpose::Target => walked.unwrap_or(ExitReason::Target),
                    _ => o.exit_reason,
                };
                if left.is_zero() {
                    // The other legs can't fill now: cancel them. A broker cancels a bracket's other child itself
                    // when one fills, so that one is left to it, and looked at again in a while.
                    let st = self.stocks.get_mut(&s).expect("known");
                    let by_bracket = [st.stop, st.target]
                        .into_iter()
                        .flatten()
                        .any(|l| l.bracket && l.intent == x.intent);
                    let theirs: Vec<IntentId> = [st.stop, st.target]
                        .into_iter()
                        .flatten()
                        .filter(|l| by_bracket && l.bracket && l.intent != x.intent)
                        .map(|l| l.intent)
                        .collect();
                    if !theirs.is_empty() {
                        st.leftover_since = Some(self.now);
                    }
                    let others: Vec<IntentId> =
                        [st.stop.map(|l| l.intent), st.target.map(|l| l.intent)]
                            .into_iter()
                            .flatten()
                            .chain(st.exit.as_ref().and_then(|w| w.order.map(|(i, _)| i)))
                            .filter(|i| *i != x.intent && !theirs.contains(i))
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
                    // Part sold: the protective legs shrink to what is left. At a broker the order that sold keeps
                    // its size: what it has left to sell is the rest already.
                    self.resize(&s, left, V::BROKER.then_some(x.intent)).await;
                }
            }
        }
    }

    /// Makes the stop and the target no larger than `left`, leaving `except` as it is. A broker changes the
    /// order in place; the simulator's is cancelled and placed again, and so is a broker's that wouldn't change.
    async fn resize(&mut self, s: &Symbol, left: Decimal, except: Option<IntentId>) {
        let st = self.stocks.get_mut(s).expect("known");
        let large: Vec<IntentId> = [st.stop, st.target]
            .into_iter()
            .flatten()
            .filter(|l| l.qty > left && l.replace.is_none() && Some(l.intent) != except)
            .map(|l| l.intent)
            .collect();
        let mut cancel = Vec::new();
        for intent in large {
            let in_place = if V::BROKER {
                match self.venue.resize(intent, left).await {
                    Ok(()) => true,
                    Err(e) => {
                        self.notes.push(Note::Fault(format!(
                            "{s}: {intent} couldn't be made smaller in place ({e}); it is placed again"
                        )));
                        false
                    }
                }
            } else {
                false
            };
            let st = self.stocks.get_mut(s).expect("known");
            for leg in [&mut st.stop, &mut st.target].into_iter().flatten() {
                if leg.intent != intent {
                    continue;
                }
                if in_place {
                    leg.qty = left;
                } else {
                    leg.replace = Some((left, leg.price));
                    cancel.push(intent);
                }
            }
            if in_place && let Some(o) = self.orders.get_mut(&intent) {
                o.qty = left;
            }
        }
        for i in cancel {
            self.cancel(i).await;
        }
    }

    async fn on_status(&mut self, intent: IntentId, status: BrokerStatus) {
        if status != BrokerStatus::Cancelled {
            self.ack(intent);
        }
        if !matches!(status, BrokerStatus::Filled | BrokerStatus::Cancelled) {
            return;
        }
        self.venue.ended(intent);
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
                if st.stop.is_none() && st.target.is_none() {
                    st.leftover_since = None;
                }
                let left = self.ledger.position(&s).map_or(Decimal::ZERO, |p| p.qty);
                // The take-profit an exit was moving has ended: sold, or cancelled under it.
                if let Some(w) = st.exit.as_mut()
                    && w.order.is_some_and(|(i, _)| i == intent)
                {
                    w.order = None;
                    w.walking = false;
                    w.no_walk = true;
                    w.cancelling = false;
                    if left.is_zero() {
                        st.exit = None;
                    }
                }
                let exiting = st.exit.is_some();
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
                bracket: false,
            });
            if purpose == Purpose::Stop {
                st.stop = leg;
                if let Some(h) = &mut st.held {
                    h.stop = price;
                }
                // A stop placed for shares already held has its 10 seconds from now.
                if V::BROKER && self.ledger.position(s).is_some() {
                    let at = self.watch_ms();
                    self.stop_watch
                        .entry_filled(&id.to_string(), s.as_str(), at);
                }
            } else {
                st.target = leg;
            }
        }
        ok
    }

    /// The target, then the stop, for the shares bought (Doc 5, 5.5: the stop is sent last).
    /// A leg the position has already, from its entry's bracket at a broker, is made no larger than the shares
    /// bought and otherwise left alone.
    async fn protect(&mut self, s: &Symbol, qty: Decimal, stop: Decimal, target: Option<Decimal>) {
        let st = &self.stocks[s];
        let (has_target, has_stop) = (st.target.is_some(), st.stop.is_some());
        if has_target || has_stop {
            self.resize(s, qty, None).await;
        }
        if !has_target && let Some(t) = target {
            self.place_leg(s, Purpose::Target, qty, t).await;
        }
        if has_stop || self.place_leg(s, Purpose::Stop, qty, stop).await {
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
                walking: false,
                no_walk: false,
            });
            self.next_exit(s).await;
        }
    }

    // ------------------------------------------------------------------ the reconciliation's side (Doc 8, 8.8)

    /// Where the venue's link stands ([`Venue::standing`]).
    pub fn venue_standing(&self) -> Option<crate::venue::Standing> {
        self.venue.standing()
    }

    /// Reads the venue for one reconciliation ([`Venue::look`]).
    pub async fn venue_look(&self) -> Option<crate::venue::Look> {
        self.venue.look().await
    }

    /// The stocks with a fill booked since this was last asked, and whether cash moved since: a check doesn't
    /// count a difference a fill in between explains.
    pub fn take_moved(&mut self) -> (BTreeSet<Symbol>, bool) {
        (
            std::mem::take(&mut self.filled_since),
            std::mem::take(&mut self.cash_moved),
        )
    }

    /// The most USD an entry may spend from now on, as the last reconciliation found it: the lower of the ledger
    /// and the broker's own figure, or nothing while the broker's figure is missing or old (CAP-4; Doc 7, R20).
    pub fn set_entry_cash(&mut self, usd: Option<Decimal>) {
        self.entry_cash = usd;
    }

    /// The cap [`set_entry_cash`](Self::set_entry_cash) holds, or `None` before any reconciliation set one.
    pub fn entry_cash(&self) -> Option<Decimal> {
        self.entry_cash
    }

    /// A broker account whose books hold no cash yet starts from the broker's own USD balance. True if the
    /// balance was booked now.
    pub fn open_cash(&mut self, usd: Decimal) -> Result<bool, LedgerError> {
        if !self.ledger.entries().is_empty() {
            return Ok(false);
        }
        V::opening_cash(&mut self.ledger, usd, self.now)?;
        Ok(!self.ledger.entries().is_empty())
    }

    /// The venue, for what only reads it or goes past the desk's own orders (the cash plan's conversion).
    pub fn venue(&self) -> &V {
        &self.venue
    }

    /// Books the cash plan's conversion once its order has ended (Doc 8, 8.10). Cash moved, so the next check
    /// with the broker doesn't count a difference the conversion explains.
    pub fn book_conversion(
        &mut self,
        c: execution::ledger::BrokerConversion,
    ) -> Result<u64, LedgerError> {
        let id = V::book_conversion(&mut self.ledger, c)?;
        self.cash_moved = true;
        Ok(id)
    }

    /// A conversion is on its way at the broker and not in the books yet: the two cash figures can't agree.
    pub fn cash_in_flight(&mut self) {
        self.cash_moved = true;
    }

    /// A broker account's books take the broker's own USD balance: the gap is booked as one more BROKER_SYNC
    /// row. A Virtual account has no broker, so nothing is booked.
    pub fn sync_cash(&mut self, change_usd: Decimal) -> Result<(), LedgerError> {
        V::sync_cash(&mut self.ledger, change_usd, self.now)
    }

    /// The orders the desk has open, as the reconciliation's rules take them: not yet confirmed by the venue,
    /// working, or found never sent by an earlier check. In order of their ids.
    pub fn open_intents(&self) -> Vec<reconcile::Intent> {
        let mut ids: Vec<&IntentId> = self
            .orders
            .iter()
            .filter(|(_, o)| !o.ended || o.never_sent)
            .map(|(id, _)| id)
            .collect();
        ids.sort();
        ids.into_iter()
            .map(|id| {
                let o = &self.orders[id];
                reconcile::Intent {
                    intent_id: id.to_string(),
                    symbol: o.symbol.as_str().to_string(),
                    side: match o.purpose.side() {
                        Side::Buy => reconcile::Side::Buy,
                        Side::Sell => reconcile::Side::Sell,
                    },
                    qty: o.qty,
                    state: if o.never_sent {
                        reconcile::Saved::NeverSent
                    } else if o.acked {
                        reconcile::Saved::Working
                    } else {
                        reconcile::Saved::Unconfirmed
                    },
                    protective_stop: o.purpose == Purpose::Stop,
                    parent: o.parent.map(|p| p.to_string()),
                    saved_ms: o.saved.timestamp_millis(),
                }
            })
            .collect()
    }

    /// The ledger's executions and positions, as the reconciliation's rules take them. `yours` are shares you
    /// hold yourself in the account and marked as yours.
    pub fn reconcile_ledger(&self, yours: &BTreeMap<Symbol, Decimal>) -> reconcile::Ledger {
        reconcile::Ledger {
            executions: self
                .ledger
                .executions()
                .iter()
                .map(|f| {
                    let signed = if f.side == Side::Buy { f.qty } else { -f.qty };
                    (f.exec_id.clone(), (f.symbol.as_str().to_string(), signed))
                })
                .collect(),
            positions: self
                .ledger
                .positions()
                .iter()
                .map(|(s, p)| (s.as_str().to_string(), p.qty))
                .collect(),
            yours: yours
                .iter()
                .map(|(s, q)| (s.as_str().to_string(), *q))
                .collect(),
        }
    }

    /// Carries out one thing a reconciliation asks of the desk ([`Action`]). `fills` are the day's executions as
    /// the broker lists them, for a fill the desk never heard of. An `Err` is something the desk couldn't do,
    /// for you to be told.
    pub async fn apply(
        &mut self,
        action: &Action,
        fills: &[ports::Execution],
        cx: &Context,
    ) -> Result<(), String> {
        self.now = cx.now;
        let intent_of = |text: &str| {
            IntentId::parse(text).map_err(|_| format!("{text} is not one of the desk's order ids"))
        };
        let symbol_of =
            |text: &str| Symbol::new(text).map_err(|e| format!("{text} is not a stock: {e:?}"));
        match action {
            Action::RecordFill { exec_id } => {
                let x = fills
                    .iter()
                    .find(|x| &x.exec_id == exec_id)
                    .ok_or_else(|| format!("IBKR no longer lists the fill {exec_id}"))?;
                if !self.orders.contains_key(&x.intent) {
                    return Err(format!(
                        "the fill {exec_id} is for an order the desk doesn't know ({})",
                        x.intent
                    ));
                }
                self.take(BrokerEvent::Fill(x.clone())).await;
            }
            Action::ReplaceFill { old, new } => {
                return Err(format!(
                    "IBKR corrected the fill {old} to {new}. The ledger keeps the first one: a correction isn't \
                     booked yet"
                ));
            }
            Action::MarkNeverSent { intent } => {
                let id = intent_of(intent)?;
                let o = self
                    .orders
                    .get_mut(&id)
                    .ok_or_else(|| format!("the desk doesn't know the order {id}"))?;
                o.never_sent = true;
                self.order_event(
                    id,
                    OrderEventKind::Rejected,
                    Some("IBKR never received it. It is not sent again.".into()),
                );
                // What follows is what follows a cancel: an entry's money is released, a leg's place is free.
                self.on_status(id, BrokerStatus::Cancelled).await;
            }
            Action::Confirm { intent } => self.ack(intent_of(intent)?),
            Action::Settle { intent, verdict } => {
                let id = intent_of(intent)?;
                let status = match verdict {
                    reconcile::Verdict::Filled { .. } => BrokerStatus::Filled,
                    _ => BrokerStatus::Cancelled,
                };
                self.take(BrokerEvent::Status { intent: id, status }).await;
            }
            Action::CancelLate { intent } => {
                let id = intent_of(intent)?;
                self.venue.cancel(id).await.map_err(|e| e.to_string())?;
            }
            Action::Adopt { intent } => {
                let id = intent_of(intent)?;
                let o = self
                    .orders
                    .get_mut(&id)
                    .ok_or_else(|| format!("the desk doesn't know the order {id}"))?;
                o.never_sent = false;
                o.ended = false;
                o.acked = true;
            }
            Action::PlaceStop { symbol } => self.cover(&symbol_of(symbol)?).await,
            Action::CutStop { symbol } => {
                let s = symbol_of(symbol)?;
                let left = self.ledger.position(&s).map_or(Decimal::ZERO, |p| p.qty);
                if left.is_zero() {
                    let legs: Vec<IntentId> = self
                        .stocks
                        .get(&s)
                        .into_iter()
                        .flat_map(|st| [st.stop, st.target])
                        .flatten()
                        .map(|l| l.intent)
                        .collect();
                    for id in legs {
                        self.cancel(id).await;
                    }
                } else if self.stocks.contains_key(&s) {
                    self.resize(&s, left, None).await;
                }
            }
            Action::BlockStock { symbol, .. } => {
                self.block(&symbol_of(symbol)?, Block::ForeignOrder);
            }
        }
        self.settle().await;
        Ok(())
    }

    /// Carries out everything one reconciliation asks, missed fills first, so an order is settled with its fills
    /// in the books. `commissions` are the day's, as the broker lists them: each one for a fill in the books is
    /// booked, once. Returns what couldn't be done, one line each.
    pub async fn apply_all(
        &mut self,
        actions: &[Action],
        fills: &[ports::Execution],
        commissions: &[ports::Commission],
        cx: &Context,
    ) -> Vec<String> {
        let mut failed = Vec::new();
        let is_fill = |a: &&Action| matches!(a, Action::RecordFill { .. });
        let first = actions.iter().filter(is_fill);
        let then = actions.iter().filter(|a| !is_fill(a));
        for (n, action) in first.chain(then).enumerate() {
            if n == actions.iter().filter(is_fill).count() {
                self.book_commissions(commissions);
            }
            if let Err(e) = self.apply(action, fills, cx).await {
                failed.push(e);
            }
        }
        self.book_commissions(commissions);
        failed
    }

    fn book_commissions(&mut self, commissions: &[ports::Commission]) {
        let known: BTreeSet<&str> = self
            .ledger
            .executions()
            .iter()
            .filter(|f| f.commission.is_zero())
            .map(|f| f.exec_id.as_str())
            .collect();
        let due: Vec<ports::Commission> = commissions
            .iter()
            .filter(|c| known.contains(c.exec_id.as_str()))
            .cloned()
            .collect();
        for c in due {
            self.on_commission(c);
        }
    }

    /// Makes the stock's stop cover every share held: placed if there is none, and placed again for all of them
    /// if it is for fewer.
    async fn cover(&mut self, s: &Symbol) {
        let Some(qty) = self.ledger.position(s).map(|p| p.qty) else {
            return;
        };
        let Some(st) = self.stocks.get_mut(s) else {
            return;
        };
        let Some(stop) = st.held.as_ref().map(|h| h.stop) else {
            return;
        };
        if st.exit.is_some() {
            return;
        }
        match &mut st.stop {
            None => {
                if self.place_leg(s, Purpose::Stop, qty, stop).await {
                    self.notes.push(Note::StopPlacedAgain {
                        symbol: s.clone(),
                        stop,
                    });
                }
            }
            Some(leg) if leg.qty < qty && leg.replace.is_none() => {
                leg.replace = Some((qty, leg.price));
                let id = leg.intent;
                self.cancel(id).await;
            }
            Some(_) => {}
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
            ports::ExecutionAdapter::cancel(self.venue.actor().adapter(), l.intent)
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
        if V::BROKER {
            // The same order, at the higher price: the position is never without its stop.
            match self.venue.raise_stop(leg.intent, to).await {
                Ok(()) => {
                    let st = self.stocks.get_mut(s).expect("known");
                    if let Some(l) = &mut st.stop {
                        l.price = to;
                    }
                    if let Some(h) = &mut st.held {
                        h.stop = to;
                    }
                    self.notes.push(Note::StopMoved {
                        symbol: s.clone(),
                        from: leg.price,
                        to,
                    });
                }
                Err(e) => self.ignore(s, format!("the stop stays at {}: {e}", leg.price)),
            }
            self.settle().await;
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
            walking: false,
            no_walk: false,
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
        if V::BROKER && !w.no_walk && st.target.is_some() {
            self.walk_exit(s).await;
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
        let price = exit_price(q.bid, w.tries);
        let (purpose, reason) = (w.purpose, w.reason);
        let id = IntentId::from_u128(self.id());
        let ok = self
            .send(
                id,
                s,
                purpose,
                left,
                OrderType::Limit { limit: price },
                TimeInForce::Gtc,
                reason,
            )
            .await;
        if ok && let Some(w) = self.stocks.get_mut(s).and_then(|st| st.exit.as_mut()) {
            w.order = Some((id, self.now));
        }
    }

    /// The exit at a broker (Doc 5, 5.5): the position's own take-profit is moved down to the bid, so the stop
    /// keeps working until the shares are sold and the broker then cancels it. Priced as the simulator's exit is,
    /// and moved again every 15 seconds. If the take-profit can't be moved, the exit falls back to cancelling both
    /// children and selling.
    async fn walk_exit(&mut self, s: &Symbol) {
        let st = self.stocks.get_mut(s).expect("known");
        let (Some(w), Some(leg)) = (st.exit.as_mut(), st.target) else {
            return;
        };
        if leg.replace.is_some() {
            // Being placed again at another size: the exit waits for the new order.
            return;
        }
        let Some(q) = st.quote.clone() else {
            return;
        };
        let tries = w.tries + 1;
        let price = exit_price(q.bid, tries);
        let moved = self.venue.reprice_target(leg.intent, price).await;
        let st = self.stocks.get_mut(s).expect("known");
        let Some(w) = st.exit.as_mut() else {
            return;
        };
        match moved {
            Ok(()) => {
                w.tries = tries;
                w.walking = true;
                w.order = Some((leg.intent, self.now));
                if let Some(l) = &mut st.target {
                    l.price = price;
                }
            }
            Err(e) => {
                w.walking = false;
                w.no_walk = true;
                w.order = None;
                self.notes.push(Note::Fault(format!(
                    "{s}: the take-profit couldn't be moved to the bid ({e}); the exit cancels and sells"
                )));
            }
        }
    }

    /// A new quote: the simulator sees it, positions are marked in regular hours, when a quote is a price they
    /// could be sold at, and working orders are looked after.
    pub async fn quote(&mut self, q: &Quote, cx: &Context) {
        self.now = cx.now;
        let s = q.symbol.clone();
        let st = self.stocks.entry(s.clone()).or_insert_with(Stock::new);
        st.quote = Some(q.clone());
        st.seen = Some(cx.now);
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
        if q.at >= cx.open && q.at < cx.close {
            self.ledger.mark(&s, q.mid());
        }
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
        // A bracket child the broker should have cancelled with its position's close, and hasn't.
        let st = self.stocks.get_mut(s).expect("known");
        if st.leftover_since.is_some_and(|t| now - t >= LEFTOVER_LEG) {
            st.leftover_since = None;
            let leftover: Vec<IntentId> = [st.target, st.stop]
                .into_iter()
                .flatten()
                .map(|l| l.intent)
                .collect();
            if st.held.is_none() {
                for id in leftover {
                    self.cancel(id).await;
                }
                self.settle().await;
            }
        }
        if !cx.sending_open {
            return;
        }
        let st = self.stocks.get_mut(s).expect("known");
        let Some(w) = st.exit.as_mut() else {
            return;
        };
        match w.order {
            Some((_, sent)) if w.walking && !w.cancelling && now - sent >= EXIT_REPRICE => {
                self.walk_exit(s).await;
                self.settle().await;
            }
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
        let ids = self.venue.actor_mut().halt().await;
        self.settle().await;
        ids
    }

    pub fn resume(&mut self) {
        self.venue.actor_mut().resume();
    }
}

#[cfg(test)]
#[path = "desk_tests.rs"]
mod tests;
