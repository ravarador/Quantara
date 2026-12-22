//! One account's money (Docs 3 and 5; CAP-1 to CAP-3, NFR-1, JRN-1): the append-only cash ledger and the executions
//! it follows, positions, cash per currency with reservations, the CAD to USD conversion, and the trade journal.
//!
//! The rows mirror `trd.CashLedger`, `trd.Execution` with `trd.Commission`, `trd.FxConversion`, `trd.Position` and
//! `trd.Trade`, and every row passes the same checks the database makes (`CK_Ledger_Signs`, `CK_Ledger_Links`,
//! `CK_Ledger_FakeMoney`, `CK_Ledger_BrokerSync`, `CK_Fx_*`, `CK_Position_LongOnly`). Rows are only ever added:
//! a correction is a new row. Cash, positions and the journal are projections of the rows, kept up to date as each
//! row is added, and [`Ledger::check`] recomputes them from the rows alone (Doc 13: "the ledger property").
//!
//! The environment is in the type: deposits, withdrawals, resets and the automatic conversion exist for
//! `Ledger<Virtual>` only, and broker syncs for Paper and Live only, so pretend money can't reach a real account.
//!
//! Amounts are rounded where the database rounds them: cash rows to 4 decimal places (`DECIMAL(19,4)`), the way
//! SQL Server converts a value to a smaller scale, half away from zero. Average costs and cost bases are kept
//! unrounded here and rounded only when written.

use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use domain::{BotId, BrokerEnv, Currency, Env, EnvKind, IntentId, Side, Symbol, Virtual};
use rust_decimal::{Decimal, RoundingStrategy};
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::marker::PhantomData;

/// `DECIMAL(19,4)`, as SQL Server rounds into it.
pub fn round4(x: Decimal) -> Decimal {
    x.round_dp_with_strategy(4, RoundingStrategy::MidpointAwayFromZero)
}

fn up_to_cent(x: Decimal) -> Decimal {
    x.round_dp_with_strategy(2, RoundingStrategy::ToPositiveInfinity)
}

/// `trd.CashLedger.EntryType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EntryKind {
    Deposit,
    Withdrawal,
    Reset,
    Buy,
    Sell,
    Commission,
    FxConvert,
    FxFee,
    Dividend,
    Interest,
    Adjustment,
    BrokerSync,
}

impl EntryKind {
    pub const ALL: [EntryKind; 12] = [
        EntryKind::Deposit,
        EntryKind::Withdrawal,
        EntryKind::Reset,
        EntryKind::Buy,
        EntryKind::Sell,
        EntryKind::Commission,
        EntryKind::FxConvert,
        EntryKind::FxFee,
        EntryKind::Dividend,
        EntryKind::Interest,
        EntryKind::Adjustment,
        EntryKind::BrokerSync,
    ];

    pub const fn db_name(self) -> &'static str {
        match self {
            EntryKind::Deposit => "DEPOSIT",
            EntryKind::Withdrawal => "WITHDRAWAL",
            EntryKind::Reset => "RESET",
            EntryKind::Buy => "BUY",
            EntryKind::Sell => "SELL",
            EntryKind::Commission => "COMMISSION",
            EntryKind::FxConvert => "FX_CONVERT",
            EntryKind::FxFee => "FX_FEE",
            EntryKind::Dividend => "DIVIDEND",
            EntryKind::Interest => "INTEREST",
            EntryKind::Adjustment => "ADJUSTMENT",
            EntryKind::BrokerSync => "BROKER_SYNC",
        }
    }

    /// `CK_Ledger_Amount` and `CK_Ledger_Signs`: buys, commissions, FX fees and withdrawals take money out; sells,
    /// deposits and dividends bring it in; the rest may go either way. Never zero.
    pub fn sign_allows(self, amount: Decimal) -> bool {
        if amount.is_zero() {
            return false;
        }
        match self {
            EntryKind::Buy | EntryKind::Commission | EntryKind::FxFee | EntryKind::Withdrawal => {
                amount < Decimal::ZERO
            }
            EntryKind::Sell | EntryKind::Deposit | EntryKind::Dividend => amount > Decimal::ZERO,
            EntryKind::FxConvert
            | EntryKind::Reset
            | EntryKind::Interest
            | EntryKind::Adjustment
            | EntryKind::BrokerSync => true,
        }
    }

    /// `CK_Ledger_Links`: a buy, sell or commission names its execution, an FX row its conversion, a dividend its
    /// corporate action.
    pub fn link_allows(self, link: &Link) -> bool {
        match self {
            EntryKind::Buy | EntryKind::Sell | EntryKind::Commission => {
                matches!(link, Link::Execution(_))
            }
            EntryKind::FxConvert | EntryKind::FxFee => matches!(link, Link::Fx(_)),
            EntryKind::Dividend => matches!(link, Link::CorporateAction(_)),
            _ => true,
        }
    }

    /// `CK_Ledger_FakeMoney` and `CK_Ledger_BrokerSync`.
    pub fn env_allows(self, env: Env) -> bool {
        match self {
            EntryKind::Deposit | EntryKind::Withdrawal | EntryKind::Reset => env == Env::Virtual,
            EntryKind::BrokerSync => env != Env::Virtual,
            _ => true,
        }
    }
}

/// What a cash row points at.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Link {
    None,
    /// The execution's exec id (IBKR's execId, or SIM- in Virtual).
    Execution(String),
    Fx(u64),
    CorporateAction(u128),
}

/// One `trd.CashLedger` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CashEntry {
    /// Rows are numbered from 1 in the order they were written.
    pub seq: u64,
    pub currency: Currency,
    /// Signed: + in, - out. At most 4 decimal places.
    pub amount: Decimal,
    pub kind: EntryKind,
    pub link: Link,
    pub at: DateTime<Utc>,
    pub note: Option<String>,
}

/// `trd.Trade.ExitReason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExitReason {
    Target,
    Stop,
    Signal,
    AiExit,
    MaxHold,
    Cutoff,
    Manual,
    Flatten,
    Risk,
}

impl ExitReason {
    pub const fn db_name(self) -> &'static str {
        match self {
            ExitReason::Target => "TARGET",
            ExitReason::Stop => "STOP",
            ExitReason::Signal => "SIGNAL",
            ExitReason::AiExit => "AI_EXIT",
            ExitReason::MaxHold => "MAX_HOLD",
            ExitReason::Cutoff => "CUTOFF",
            ExitReason::Manual => "MANUAL",
            ExitReason::Flatten => "FLATTEN",
            ExitReason::Risk => "RISK",
        }
    }
}

/// What the journal keeps about why a trade was opened (JRN-1).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EntryContext {
    /// The code of the strategy that asked for it, and the version that did.
    pub strategy: Option<String>,
    pub strategy_version: Option<u32>,
    pub ai_decision: Option<u128>,
    /// The market's label as the entry went (Doc 6, 6.3).
    pub regime: Option<String>,
    /// The stock's and the market's figures as the entry went, as JSON. Books read back have none: the trade's
    /// own row keeps them.
    pub features: Option<String>,
    pub reason: String,
}

/// Why a fill happened: a buy opens or adds to a trade, a sell reduces or closes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Why {
    Entry(EntryContext),
    Exit(ExitReason),
}

/// One execution with its commission: `trd.Execution` and `trd.Commission`. US stocks only, so in USD.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fill {
    pub exec_id: String,
    pub intent: Option<IntentId>,
    pub bot: Option<BotId>,
    pub symbol: Symbol,
    pub side: Side,
    pub qty: Decimal,
    /// USD a share.
    pub price: Decimal,
    /// Commission plus regulatory fees, in USD (Doc 9, 9.5). Zero or more.
    pub commission: Decimal,
    pub at: DateTime<Utc>,
    /// The exchange's date, from the calendar.
    pub session: NaiveDate,
    /// CAD for one USD at the fill, for the cost base in CAD and the journal.
    pub usd_cad: Decimal,
    pub why: Why,
}

impl Fill {
    /// The cash the fill itself moves, before the commission: `-qty x price` for a buy.
    pub fn cash(&self) -> Decimal {
        let value = round4(self.qty * self.price);
        match self.side {
            Side::Buy => -value,
            Side::Sell => value,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RateSource {
    IbkrQuote,
    BocDaily,
    BrokerFill,
}

impl RateSource {
    pub const fn db_name(self) -> &'static str {
        match self {
            RateSource::IbkrQuote => "IBKR_QUOTE",
            RateSource::BocDaily => "BOC_DAILY",
            RateSource::BrokerFill => "BROKER_FILL",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FxReason {
    AutoForOrder,
    Manual,
    Sweep,
    Broker,
}

impl FxReason {
    pub const fn db_name(self) -> &'static str {
        match self {
            FxReason::AutoForOrder => "AUTO_FOR_ORDER",
            FxReason::Manual => "MANUAL",
            FxReason::Sweep => "SWEEP",
            FxReason::Broker => "BROKER",
        }
    }
}

/// One `trd.FxConversion` row. It writes two FX_CONVERT rows, out and in, and an FX_FEE row when there is a fee.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FxConversion {
    /// Numbered from 1; set by the ledger.
    pub id: u64,
    pub from: Currency,
    pub to: Currency,
    pub from_amount: Decimal,
    pub to_amount: Decimal,
    /// `to` for one `from`.
    pub rate: Decimal,
    pub fee: Decimal,
    pub fee_currency: Currency,
    pub source: RateSource,
    pub reason: FxReason,
    pub intent: Option<IntentId>,
    pub at: DateTime<Utc>,
}

/// The USD.CAD quote an automatic conversion buys at (Doc 9, 9.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FxQuote {
    /// CAD for one USD.
    pub ask: Decimal,
    pub at: DateTime<Utc>,
}

/// An automatic conversion refuses a quote older than this (Doc 9, 9.7).
pub const MAX_FX_QUOTE_AGE: TimeDelta = TimeDelta::seconds(60);
/// What IBKR's automatic conversion adds to the rate (Doc 8, 8.10); CAP-3 makes it a setting.
pub const DEFAULT_FX_FEE_RATE: Decimal = Decimal::from_parts(3, 0, 0, false, 4);

/// An open position: `trd.Position`. Long only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Position {
    pub qty: Decimal,
    /// USD a share, commissions included.
    pub avg_cost: Decimal,
    /// The adjusted cost base in CAD, at the rate of each purchase (Doc 3, 3.10). Not tax advice.
    pub acb_cad: Decimal,
    pub bot: Option<BotId>,
    pub trade: usize,
    pub opened_at: DateTime<Utc>,
    pub last_at: DateTime<Utc>,
}

impl Position {
    /// What the shares held cost, in USD, commissions included.
    pub fn cost_usd(&self) -> Decimal {
        self.qty * self.avg_cost
    }
}

/// One round trip in the journal, from the first buy to the sell that leaves no shares: `trd.Trade`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trade {
    pub bot: Option<BotId>,
    pub symbol: Symbol,
    pub context: EntryContext,
    pub opened_at: DateTime<Utc>,
    pub opened_session: NaiveDate,
    pub max_qty: Decimal,
    pub bought_qty: Decimal,
    /// What the buys paid, before commissions: the sum of their BUY rows, made positive.
    pub bought_usd: Decimal,
    pub sold_qty: Decimal,
    pub sold_usd: Decimal,
    pub fees_usd: Decimal,
    /// The lowest and highest prices seen while it was open, from fills and marks.
    pub low: Decimal,
    pub high: Decimal,
    pub executions: Vec<String>,
    pub closed: Option<Closed>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Closed {
    pub at: DateTime<Utc>,
    pub avg_entry: Decimal,
    pub avg_exit: Decimal,
    pub gross_usd: Decimal,
    pub net_usd: Decimal,
    /// Net P&L at the rate of the closing fill: the trading result without currency moves (Doc 3, 3.10).
    pub trading_pnl_cad: Decimal,
    pub fx_at_close: Decimal,
    pub holding_minutes: i64,
    pub held_overnight: bool,
    pub reason: ExitReason,
    /// The worst and best moves from the average entry while open, in percent.
    pub mae_pct: Decimal,
    pub mfe_pct: Decimal,
}

/// Money set aside for a working entry until it fills or ends (CAP-1, CAP-2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reservation {
    pub bot: Option<BotId>,
    pub qty: Decimal,
    /// The entry's limit, USD a share.
    pub limit: Decimal,
    /// Commission and fees expected for the whole order, USD.
    pub costs: Decimal,
    pub filled: Decimal,
}

impl Reservation {
    pub fn new(bot: Option<BotId>, qty: Decimal, limit: Decimal, costs: Decimal) -> Self {
        Reservation {
            bot,
            qty,
            limit,
            costs,
            filled: Decimal::ZERO,
        }
    }

    /// USD still set aside: the unfilled shares at the limit, and their share of the costs.
    pub fn usd(&self) -> Decimal {
        let left = self.qty - self.filled;
        if left <= Decimal::ZERO {
            return Decimal::ZERO;
        }
        left * self.limit + self.costs * left / self.qty
    }
}

/// What a bot may spend: its share of the account's equity, and the account's own cash (CAP-2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    pub equity_cad: Decimal,
    /// CAD for one USD, the mid.
    pub usd_cad: Decimal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LedgerError {
    /// A row that breaks one of the database's rules for it.
    Rule(String),
    /// More shares sold than held: positions are long only.
    Oversold {
        symbol: Symbol,
        held: Decimal,
        sold: Decimal,
    },
    /// A fill that names the wrong side: a buy needs an entry context, a sell an exit reason.
    WrongWhy(String),
    NotEnoughCash {
        currency: Currency,
        have: Decimal,
        need: Decimal,
    },
    /// An automatic conversion with no usable USD.CAD quote, or one older than 60 seconds.
    StaleRate(String),
    /// The bot's own capital, or the account's spendable cash, doesn't cover the reservation.
    OverBudget {
        bot: Option<BotId>,
        available: Decimal,
        need: Decimal,
    },
    AlreadyReserved(IntentId),
    /// The allocations of an account's bots add up to more than 100%.
    Allocation(String),
    /// A reset while positions are open or entries are working.
    NotFlat,
}

impl fmt::Display for LedgerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LedgerError::Rule(why) => write!(f, "the ledger refuses the row: {why}"),
            LedgerError::Oversold { symbol, held, sold } => {
                write!(
                    f,
                    "selling {sold} {symbol} with {held} held: positions are long only"
                )
            }
            LedgerError::WrongWhy(why) => write!(f, "{why}"),
            LedgerError::NotEnoughCash {
                currency,
                have,
                need,
            } => write!(f, "{need} {currency} needed, {have} {currency} held"),
            LedgerError::StaleRate(why) => write!(f, "no conversion: {why}"),
            LedgerError::OverBudget {
                bot,
                available,
                need,
            } => match bot {
                Some(b) => write!(
                    f,
                    "bot {b} may spend USD {available}, the entry needs USD {need}"
                ),
                None => write!(
                    f,
                    "the account may spend USD {available}, the entry needs USD {need}"
                ),
            },
            LedgerError::AlreadyReserved(id) => write!(f, "intent {id} already has a reservation"),
            LedgerError::Allocation(why) => write!(f, "{why}"),
            LedgerError::NotFlat => {
                write!(
                    f,
                    "close every position and cancel every entry before a reset"
                )
            }
        }
    }
}

impl std::error::Error for LedgerError {}

/// Cash, positions and realized P&L recomputed from the rows alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recomputed {
    pub cad: Decimal,
    pub usd: Decimal,
    /// Shares, average cost and cost base, by stock, for stocks still held.
    pub positions: BTreeMap<Symbol, (Decimal, Decimal, Decimal)>,
    /// Net USD of the closed trades.
    pub closed_net_usd: Decimal,
}

/// The money records of one account in environment `E`.
#[derive(Debug, Clone)]
pub struct Ledger<E: EnvKind> {
    entries: Vec<CashEntry>,
    executions: Vec<Fill>,
    exec_ids: HashSet<String>,
    conversions: Vec<FxConversion>,
    cad: Decimal,
    usd: Decimal,
    positions: BTreeMap<Symbol, Position>,
    trades: Vec<Trade>,
    reservations: BTreeMap<IntentId, Reservation>,
    allocations: BTreeMap<BotId, Decimal>,
    marks: BTreeMap<Symbol, Decimal>,
    env: PhantomData<E>,
}

impl<E: EnvKind> Default for Ledger<E> {
    fn default() -> Self {
        Ledger {
            entries: Vec::new(),
            executions: Vec::new(),
            exec_ids: HashSet::new(),
            conversions: Vec::new(),
            cad: Decimal::ZERO,
            usd: Decimal::ZERO,
            positions: BTreeMap::new(),
            trades: Vec::new(),
            reservations: BTreeMap::new(),
            allocations: BTreeMap::new(),
            marks: BTreeMap::new(),
            env: PhantomData,
        }
    }
}

impl<E: EnvKind> Ledger<E> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn entries(&self) -> &[CashEntry] {
        &self.entries
    }

    pub fn executions(&self) -> &[Fill] {
        &self.executions
    }

    pub fn conversions(&self) -> &[FxConversion] {
        &self.conversions
    }

    /// Cash in one currency: the sum of its rows.
    pub fn cash(&self, currency: Currency) -> Decimal {
        match currency {
            Currency::Cad => self.cad,
            Currency::Usd => self.usd,
        }
    }

    pub fn positions(&self) -> &BTreeMap<Symbol, Position> {
        &self.positions
    }

    pub fn position(&self, symbol: &Symbol) -> Option<&Position> {
        self.positions.get(symbol)
    }

    /// Every trade, open and closed, in the order they opened.
    pub fn trades(&self) -> &[Trade] {
        &self.trades
    }

    pub fn reservations(&self) -> &BTreeMap<IntentId, Reservation> {
        &self.reservations
    }

    /// USD set aside for working entries.
    pub fn reserved_usd(&self) -> Decimal {
        self.reservations.values().map(Reservation::usd).sum()
    }

    fn push(
        &mut self,
        currency: Currency,
        amount: Decimal,
        kind: EntryKind,
        link: Link,
        at: DateTime<Utc>,
        note: Option<String>,
    ) -> Result<(), LedgerError> {
        let amount = round4(amount);
        let refuse = |why: &str| {
            Err(LedgerError::Rule(format!(
                "{} of {amount} {currency}: {why}",
                kind.db_name()
            )))
        };
        if !kind.sign_allows(amount) {
            return refuse("wrong sign, or zero (CK_Ledger_Signs)");
        }
        if !kind.link_allows(&link) {
            return refuse("it must name what it is for (CK_Ledger_Links)");
        }
        if !kind.env_allows(E::ENV) {
            return refuse("not in this environment (CK_Ledger_FakeMoney, CK_Ledger_BrokerSync)");
        }
        let seq = self.entries.len() as u64 + 1;
        self.entries.push(CashEntry {
            seq,
            currency,
            amount,
            kind,
            link,
            at,
            note,
        });
        match currency {
            Currency::Cad => self.cad += amount,
            Currency::Usd => self.usd += amount,
        }
        Ok(())
    }

    /// Records one execution with its commission: a BUY or SELL row, a COMMISSION row when there is one, the
    /// position and the journal. False when the exec id is already recorded, so a fill reported twice counts once.
    /// Nothing is written when the fill is refused.
    pub fn record_fill(&mut self, fill: Fill) -> Result<bool, LedgerError> {
        if self.exec_ids.contains(&fill.exec_id) {
            return Ok(false);
        }
        if fill.qty <= Decimal::ZERO || fill.price <= Decimal::ZERO {
            return Err(LedgerError::Rule(format!(
                "execution {}: quantity and price must be positive (CK_Execution_QtyPrice)",
                fill.exec_id
            )));
        }
        if fill.commission < Decimal::ZERO || fill.usd_cad <= Decimal::ZERO {
            return Err(LedgerError::Rule(format!(
                "execution {}: a commission is zero or more (CK_Commission_Amount), and the rate positive",
                fill.exec_id
            )));
        }
        match (&fill.why, fill.side) {
            (Why::Entry(_), Side::Buy) | (Why::Exit(_), Side::Sell) => {}
            _ => {
                return Err(LedgerError::WrongWhy(format!(
                    "execution {}: a buy is an entry and a sell an exit",
                    fill.exec_id
                )));
            }
        }
        let held = self
            .positions
            .get(&fill.symbol)
            .map_or(Decimal::ZERO, |p| p.qty);
        if fill.side == Side::Sell && fill.qty > held {
            return Err(LedgerError::Oversold {
                symbol: fill.symbol.clone(),
                held,
                sold: fill.qty,
            });
        }
        let link = Link::Execution(fill.exec_id.clone());
        let kind = match fill.side {
            Side::Buy => EntryKind::Buy,
            Side::Sell => EntryKind::Sell,
        };
        self.push(
            Currency::Usd,
            fill.cash(),
            kind,
            link.clone(),
            fill.at,
            None,
        )?;
        let commission = round4(fill.commission);
        if commission > Decimal::ZERO {
            self.push(
                Currency::Usd,
                -commission,
                EntryKind::Commission,
                link,
                fill.at,
                None,
            )?;
        }
        self.apply_to_position(&fill, commission);
        if let Some(i) = fill.intent
            && fill.side == Side::Buy
            && let Some(r) = self.reservations.get_mut(&i)
        {
            r.filled += fill.qty;
            if r.filled >= r.qty {
                self.reservations.remove(&i);
            }
        }
        self.exec_ids.insert(fill.exec_id.clone());
        self.executions.push(fill);
        Ok(true)
    }

    fn apply_to_position(&mut self, fill: &Fill, commission: Decimal) {
        let value = fill.cash().abs();
        match fill.side {
            Side::Buy => {
                let trade = match self.positions.get(&fill.symbol) {
                    Some(p) => p.trade,
                    None => {
                        let Why::Entry(context) = &fill.why else {
                            unreachable!("checked above")
                        };
                        self.trades.push(Trade {
                            bot: fill.bot,
                            symbol: fill.symbol.clone(),
                            context: context.clone(),
                            opened_at: fill.at,
                            opened_session: fill.session,
                            max_qty: Decimal::ZERO,
                            bought_qty: Decimal::ZERO,
                            bought_usd: Decimal::ZERO,
                            sold_qty: Decimal::ZERO,
                            sold_usd: Decimal::ZERO,
                            fees_usd: Decimal::ZERO,
                            low: fill.price,
                            high: fill.price,
                            executions: Vec::new(),
                            closed: None,
                        });
                        self.trades.len() - 1
                    }
                };
                let p = self
                    .positions
                    .entry(fill.symbol.clone())
                    .or_insert(Position {
                        qty: Decimal::ZERO,
                        avg_cost: Decimal::ZERO,
                        acb_cad: Decimal::ZERO,
                        bot: fill.bot,
                        trade,
                        opened_at: fill.at,
                        last_at: fill.at,
                    });
                let cost = p.qty * p.avg_cost + value + commission;
                p.qty += fill.qty;
                p.avg_cost = cost / p.qty;
                p.acb_cad += (value + commission) * fill.usd_cad;
                p.last_at = fill.at;
                let t = &mut self.trades[trade];
                t.bought_qty += fill.qty;
                t.bought_usd += value;
                t.max_qty = t.max_qty.max(p.qty);
                t.fees_usd += commission;
                t.low = t.low.min(fill.price);
                t.high = t.high.max(fill.price);
                t.executions.push(fill.exec_id.clone());
            }
            Side::Sell => {
                let p = self.positions.get_mut(&fill.symbol).expect("checked above");
                let trade = p.trade;
                p.acb_cad -= p.acb_cad * fill.qty / p.qty;
                p.qty -= fill.qty;
                p.last_at = fill.at;
                let gone = p.qty.is_zero();
                if gone {
                    self.positions.remove(&fill.symbol);
                }
                let t = &mut self.trades[trade];
                t.sold_qty += fill.qty;
                t.sold_usd += value;
                t.fees_usd += commission;
                t.low = t.low.min(fill.price);
                t.high = t.high.max(fill.price);
                t.executions.push(fill.exec_id.clone());
                if gone {
                    let Why::Exit(reason) = fill.why else {
                        unreachable!("checked above")
                    };
                    t.closed = Some(close(t, fill, reason));
                }
            }
        }
    }

    /// A price for a held stock, for equity and the journal's worst and best moves.
    pub fn mark(&mut self, symbol: &Symbol, price: Decimal) {
        if price <= Decimal::ZERO {
            return;
        }
        self.marks.insert(symbol.clone(), price);
        if let Some(p) = self.positions.get(symbol) {
            let t = &mut self.trades[p.trade];
            t.low = t.low.min(price);
            t.high = t.high.max(price);
        }
    }

    /// A price known from before this run, for a stock not marked yet: it values the position until the first
    /// mark, and is no price seen while the trade was open.
    pub fn value_at(&mut self, symbol: &Symbol, price: Decimal) {
        if price > Decimal::ZERO {
            self.marks.entry(symbol.clone()).or_insert(price);
        }
    }

    /// Each held stock's last mark.
    pub fn held_marks(&self) -> BTreeMap<Symbol, Decimal> {
        self.positions
            .keys()
            .filter_map(|s| Some((s.clone(), *self.marks.get(s)?)))
            .collect()
    }

    /// Market value of the positions in USD, at the last mark, or at cost for a stock not marked yet.
    pub fn market_value_usd(&self) -> Decimal {
        self.positions
            .iter()
            .map(|(s, p)| p.qty * self.marks.get(s).copied().unwrap_or(p.avg_cost))
            .sum()
    }

    /// Cash and positions in CAD at `usd_cad`.
    pub fn equity_cad(&self, usd_cad: Decimal) -> Decimal {
        self.cad + (self.usd + self.market_value_usd()) * usd_cad
    }

    /// Records a conversion and its rows: `from` out, `to` in, and the fee. The amounts are rounded to 4 places
    /// first, so the rows are all written or none is.
    pub fn record_conversion(&mut self, mut fx: FxConversion) -> Result<u64, LedgerError> {
        if fx.from == fx.to {
            return Err(LedgerError::Rule(
                "a conversion needs two currencies (CK_Fx_Pair)".into(),
            ));
        }
        fx.from_amount = round4(fx.from_amount);
        fx.to_amount = round4(fx.to_amount);
        fx.fee = round4(fx.fee);
        if fx.from_amount <= Decimal::ZERO
            || fx.to_amount <= Decimal::ZERO
            || fx.rate <= Decimal::ZERO
            || fx.fee < Decimal::ZERO
        {
            return Err(LedgerError::Rule(
                "amounts and the rate must be positive, and the fee zero or more (CK_Fx_Amounts)"
                    .into(),
            ));
        }
        let need = fx.from_amount
            + if fx.fee_currency == fx.from {
                fx.fee
            } else {
                Decimal::ZERO
            };
        if self.cash(fx.from) < need {
            return Err(LedgerError::NotEnoughCash {
                currency: fx.from,
                have: self.cash(fx.from),
                need,
            });
        }
        fx.id = self.conversions.len() as u64 + 1;
        let link = Link::Fx(fx.id);
        self.push(
            fx.from,
            -fx.from_amount,
            EntryKind::FxConvert,
            link.clone(),
            fx.at,
            None,
        )?;
        self.push(
            fx.to,
            fx.to_amount,
            EntryKind::FxConvert,
            link.clone(),
            fx.at,
            None,
        )?;
        if fx.fee > Decimal::ZERO {
            self.push(
                fx.fee_currency,
                -fx.fee,
                EntryKind::FxFee,
                link,
                fx.at,
                None,
            )?;
        }
        let id = fx.id;
        self.conversions.push(fx);
        Ok(id)
    }

    /// A dividend credited on its pay date (Doc 9, 9.7).
    pub fn record_dividend(
        &mut self,
        corporate_action: u128,
        currency: Currency,
        amount: Decimal,
        at: DateTime<Utc>,
    ) -> Result<(), LedgerError> {
        self.push(
            currency,
            amount,
            EntryKind::Dividend,
            Link::CorporateAction(corporate_action),
            at,
            None,
        )
    }

    /// Sets a bot's share of the account's equity (`trd.Bot.CapitalAllocationPct`). The account's bots never add up
    /// to more than 100%, so no bot's capital is another's (CAP-2).
    pub fn set_allocation(&mut self, bot: BotId, pct: Decimal) -> Result<(), LedgerError> {
        if pct <= Decimal::ZERO || pct > Decimal::ONE_HUNDRED {
            return Err(LedgerError::Allocation(format!(
                "an allocation is above 0% and at most 100%, not {pct}% (CK_Bot_Alloc)"
            )));
        }
        let others: Decimal = self
            .allocations
            .iter()
            .filter(|(b, _)| **b != bot)
            .map(|(_, p)| *p)
            .sum();
        if others + pct > Decimal::ONE_HUNDRED {
            return Err(LedgerError::Allocation(format!(
                "the account's bots would have {}% between them",
                others + pct
            )));
        }
        self.allocations.insert(bot, pct);
        Ok(())
    }

    /// USD the bot has committed: what its positions cost and what its working entries hold.
    pub fn committed_usd(&self, bot: BotId) -> Decimal {
        let held: Decimal = self
            .positions
            .values()
            .filter(|p| p.bot == Some(bot))
            .map(Position::cost_usd)
            .sum();
        let reserved: Decimal = self
            .reservations
            .values()
            .filter(|r| r.bot == Some(bot))
            .map(Reservation::usd)
            .sum();
        held + reserved
    }

    /// USD the account can spend now: USD cash less what working entries hold, and in Virtual the CAD the
    /// automatic conversion could turn into USD at `fx`, fee included (Doc 9, 9.7).
    pub fn spendable_usd(&self, fx: Option<(FxQuote, Decimal)>) -> Decimal {
        let mut usd = self.usd - self.reserved_usd();
        if E::ENV == Env::Virtual
            && let Some((quote, fee_rate)) = fx
            && quote.ask > Decimal::ZERO
            && self.cad > Decimal::ZERO
        {
            usd += self.cad / (quote.ask * (Decimal::ONE + fee_rate));
        }
        usd.max(Decimal::ZERO)
    }

    /// What `bot` may spend now: its capital less what it has committed, and no more than the account can spend
    /// (CAP-1, CAP-2). Without a bot, the account's spendable cash.
    pub fn available_usd(
        &self,
        bot: Option<BotId>,
        budget: Budget,
        fx: Option<(FxQuote, Decimal)>,
    ) -> Decimal {
        let account = self.spendable_usd(fx);
        let Some(bot) = bot else {
            return account;
        };
        let pct = self.allocations.get(&bot).copied().unwrap_or(Decimal::ZERO);
        let capital = if budget.usd_cad > Decimal::ZERO {
            budget.equity_cad * pct / Decimal::ONE_HUNDRED / budget.usd_cad
        } else {
            Decimal::ZERO
        };
        (capital - self.committed_usd(bot))
            .max(Decimal::ZERO)
            .min(account)
    }

    /// Sets money aside for a working entry, all or nothing (CAP-2). It is released as the entry fills, or by
    /// [`Ledger::release`] when the entry ends.
    pub fn reserve(
        &mut self,
        intent: IntentId,
        r: Reservation,
        budget: Budget,
    ) -> Result<(), LedgerError> {
        if self.reservations.contains_key(&intent) {
            return Err(LedgerError::AlreadyReserved(intent));
        }
        let available = self.available_usd(r.bot, budget, None);
        let need = r.usd();
        if need > available {
            return Err(LedgerError::OverBudget {
                bot: r.bot,
                available,
                need,
            });
        }
        self.reservations.insert(intent, r);
        Ok(())
    }

    /// Ends a reservation, for an entry cancelled, expired or refused. Returns what it still held.
    pub fn release(&mut self, intent: IntentId) -> Option<Reservation> {
        self.reservations.remove(&intent)
    }

    /// Recomputes cash and positions from the rows alone, without the projections.
    pub fn recompute(&self) -> Recomputed {
        let mut cad = Decimal::ZERO;
        let mut usd = Decimal::ZERO;
        for e in &self.entries {
            match e.currency {
                Currency::Cad => cad += e.amount,
                Currency::Usd => usd += e.amount,
            }
        }
        let mut positions: BTreeMap<Symbol, (Decimal, Decimal, Decimal)> = BTreeMap::new();
        let mut open: BTreeMap<Symbol, Decimal> = BTreeMap::new();
        let mut closed_net_usd = Decimal::ZERO;
        for f in &self.executions {
            // The fill's own rows, as written.
            let rows: Decimal = self
                .entries
                .iter()
                .filter(|e| e.link == Link::Execution(f.exec_id.clone()))
                .map(|e| e.amount)
                .sum();
            let (qty, avg, acb) = positions.remove(&f.symbol).unwrap_or_default();
            let flow = open.entry(f.symbol.clone()).or_default();
            *flow += rows;
            match f.side {
                Side::Buy => {
                    let paid = -rows;
                    let q = qty + f.qty;
                    positions.insert(
                        f.symbol.clone(),
                        (q, (qty * avg + paid) / q, acb + paid * f.usd_cad),
                    );
                }
                Side::Sell => {
                    let q = qty - f.qty;
                    if q.is_zero() {
                        closed_net_usd += *flow;
                        open.remove(&f.symbol);
                    } else {
                        positions.insert(f.symbol.clone(), (q, avg, acb - acb * f.qty / qty));
                    }
                }
            }
        }
        Recomputed {
            cad,
            usd,
            positions,
            closed_net_usd,
        }
    }

    /// Compares the projections with a recomputation from the rows (Doc 13, "the ledger property"; NFR-1). Lists
    /// every difference.
    pub fn check(&self) -> Result<(), Vec<String>> {
        let r = self.recompute();
        let mut wrong = Vec::new();
        if r.cad != self.cad {
            wrong.push(format!(
                "CAD cash {} but the rows add up to {}",
                self.cad, r.cad
            ));
        }
        if r.usd != self.usd {
            wrong.push(format!(
                "USD cash {} but the rows add up to {}",
                self.usd, r.usd
            ));
        }
        let held: BTreeMap<Symbol, (Decimal, Decimal, Decimal)> = self
            .positions
            .iter()
            .map(|(s, p)| (s.clone(), (p.qty, p.avg_cost, p.acb_cad)))
            .collect();
        if held != r.positions {
            wrong.push(format!(
                "positions {held:?} but the executions give {:?}",
                r.positions
            ));
        }
        let closed: Decimal = self
            .trades
            .iter()
            .filter_map(|t| t.closed.as_ref())
            .map(|c| c.net_usd)
            .sum();
        if closed != r.closed_net_usd {
            wrong.push(format!(
                "closed trades made USD {closed} but their rows add up to {}",
                r.closed_net_usd
            ));
        }
        for (i, e) in self.entries.iter().enumerate() {
            if e.seq != i as u64 + 1 {
                wrong.push(format!("row {} is numbered {}", i + 1, e.seq));
            }
            if !e.kind.sign_allows(e.amount)
                || !e.kind.link_allows(&e.link)
                || !e.kind.env_allows(E::ENV)
            {
                wrong.push(format!(
                    "row {} breaks the rules for {}",
                    e.seq,
                    e.kind.db_name()
                ));
            }
        }
        if wrong.is_empty() { Ok(()) } else { Err(wrong) }
    }
}

fn close(t: &Trade, fill: &Fill, reason: ExitReason) -> Closed {
    let avg_entry = t.bought_usd / t.bought_qty;
    let gross = t.sold_usd - t.bought_usd;
    let net = gross - t.fees_usd;
    let pct = |p: Decimal| round4((p - avg_entry) / avg_entry * Decimal::ONE_HUNDRED);
    Closed {
        at: fill.at,
        avg_entry,
        avg_exit: t.sold_usd / t.sold_qty,
        gross_usd: gross,
        net_usd: net,
        trading_pnl_cad: round4(net * fill.usd_cad),
        fx_at_close: fill.usd_cad,
        holding_minutes: (fill.at - t.opened_at).num_minutes(),
        held_overnight: fill.session > t.opened_session,
        reason,
        mae_pct: pct(t.low).min(Decimal::ZERO),
        mfe_pct: pct(t.high).max(Decimal::ZERO),
    }
}

/// One thing that happened to a Virtual account, for [`Ledger::replay`].
// Read once at a start and replayed at once: boxing the fill would buy nothing.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Past {
    Deposit {
        currency: Currency,
        amount: Decimal,
        at: DateTime<Utc>,
    },
    /// `amount` is what was taken out, as a positive number.
    Withdrawal {
        currency: Currency,
        amount: Decimal,
        at: DateTime<Utc>,
    },
    Dividend {
        corporate_action: u128,
        currency: Currency,
        amount: Decimal,
        at: DateTime<Utc>,
    },
    /// An execution with its commission.
    Fill(Fill),
    /// A conversion with its fee. Its id is given again by the ledger, in order.
    Conversion(FxConversion),
}

impl Past {
    pub fn at(&self) -> DateTime<Utc> {
        match self {
            Past::Deposit { at, .. } | Past::Withdrawal { at, .. } | Past::Dividend { at, .. } => {
                *at
            }
            Past::Fill(f) => f.at,
            Past::Conversion(c) => c.at,
        }
    }
}

/// Pretend money, for Virtual only (CAP-3).
impl Ledger<Virtual> {
    /// Starting capital, or more of it (Doc 9, 9.7).
    pub fn deposit(
        &mut self,
        currency: Currency,
        amount: Decimal,
        at: DateTime<Utc>,
    ) -> Result<(), LedgerError> {
        self.push(currency, amount, EntryKind::Deposit, Link::None, at, None)
    }

    /// Takes pretend money out; never more than is free.
    pub fn withdraw(
        &mut self,
        currency: Currency,
        amount: Decimal,
        at: DateTime<Utc>,
    ) -> Result<(), LedgerError> {
        let free = match currency {
            Currency::Cad => self.cad,
            Currency::Usd => self.usd - self.reserved_usd(),
        };
        if amount > free {
            return Err(LedgerError::NotEnoughCash {
                currency,
                have: free,
                need: amount,
            });
        }
        self.push(
            currency,
            -amount,
            EntryKind::Withdrawal,
            Link::None,
            at,
            None,
        )
    }

    /// The account's history as [`Ledger::replay`] takes it, from the rows alone: one item for each thing that
    /// happened, in the order its first cash row was written. It is an error when the rows hold something a
    /// replay can't do again: a reset, an adjustment or interest.
    pub fn past(&self) -> Result<Vec<Past>, LedgerError> {
        let mut out = Vec::new();
        let (mut fills, mut conversions) = (HashSet::new(), HashSet::new());
        for e in &self.entries {
            match (e.kind, &e.link) {
                (EntryKind::Deposit, _) => out.push(Past::Deposit {
                    currency: e.currency,
                    amount: e.amount,
                    at: e.at,
                }),
                (EntryKind::Withdrawal, _) => out.push(Past::Withdrawal {
                    currency: e.currency,
                    amount: -e.amount,
                    at: e.at,
                }),
                (EntryKind::Dividend, Link::CorporateAction(id)) => out.push(Past::Dividend {
                    corporate_action: *id,
                    currency: e.currency,
                    amount: e.amount,
                    at: e.at,
                }),
                (EntryKind::Buy | EntryKind::Sell | EntryKind::Commission, Link::Execution(x)) => {
                    if fills.insert(x.clone()) {
                        let fill = self.executions.iter().find(|f| &f.exec_id == x);
                        out.push(Past::Fill(fill.cloned().ok_or_else(|| {
                            LedgerError::Rule(format!("no execution {x} for its cash row"))
                        })?));
                    }
                }
                (EntryKind::FxConvert | EntryKind::FxFee, Link::Fx(id)) => {
                    if conversions.insert(*id) {
                        let fx = self.conversions.iter().find(|f| f.id == *id);
                        out.push(Past::Conversion(fx.cloned().ok_or_else(|| {
                            LedgerError::Rule(format!("no conversion {id} for its cash row"))
                        })?));
                    }
                }
                (kind, _) => {
                    return Err(LedgerError::Rule(format!(
                        "a {} row can't be replayed",
                        kind.db_name()
                    )));
                }
            }
        }
        Ok(out)
    }

    /// A ledger made by doing an account's history again, oldest first, as a start does with the rows the
    /// database kept (Stage 5, B54). The same history gives the same cash rows in the same order, the same
    /// positions and the same journal, with two things a replay can't know: no money is reserved, and a trade's
    /// lowest and highest prices come from its fills only, not from the prices seen in between.
    pub fn replay(past: impl IntoIterator<Item = Past>) -> Result<Ledger<Virtual>, LedgerError> {
        let mut l = Ledger::new();
        for p in past {
            match p {
                Past::Deposit {
                    currency,
                    amount,
                    at,
                } => l.deposit(currency, amount, at)?,
                Past::Withdrawal {
                    currency,
                    amount,
                    at,
                } => l.push(
                    currency,
                    -amount,
                    EntryKind::Withdrawal,
                    Link::None,
                    at,
                    None,
                )?,
                Past::Dividend {
                    corporate_action,
                    currency,
                    amount,
                    at,
                } => l.record_dividend(corporate_action, currency, amount, at)?,
                Past::Fill(f) => {
                    let id = f.exec_id.clone();
                    if !l.record_fill(f)? {
                        return Err(LedgerError::Rule(format!("execution {id} is there twice")));
                    }
                }
                Past::Conversion(fx) => {
                    l.record_conversion(fx)?;
                }
            }
        }
        Ok(l)
    }

    /// Takes each currency to zero with RESET rows, then deposits the new starting capital in CAD. The account must
    /// be flat first: positions sold and entries cancelled (Doc 9, 9.7). History stays.
    pub fn reset(&mut self, starting_cad: Decimal, at: DateTime<Utc>) -> Result<(), LedgerError> {
        if !self.positions.is_empty() || !self.reservations.is_empty() {
            return Err(LedgerError::NotFlat);
        }
        if round4(starting_cad) <= Decimal::ZERO {
            return Err(LedgerError::Rule(format!(
                "a reset starts again with more than nothing, not CAD {starting_cad}"
            )));
        }
        for currency in [Currency::Cad, Currency::Usd] {
            let held = self.cash(currency);
            if !held.is_zero() {
                self.push(currency, -held, EntryKind::Reset, Link::None, at, None)?;
            }
        }
        self.deposit(Currency::Cad, starting_cad, at)
    }

    /// Before an entry is sent: buys the USD it lacks with CAD at the live ask, fee included, and then reserves it
    /// (Doc 9, 9.7; CAP-3). The USD left over after the fill stays USD. All or nothing: a refused reservation
    /// converts nothing.
    pub fn reserve_entry(
        &mut self,
        intent: IntentId,
        r: Reservation,
        budget: Budget,
        quote: FxQuote,
        fee_rate: Decimal,
        now: DateTime<Utc>,
    ) -> Result<Option<u64>, LedgerError> {
        if self.reservations.contains_key(&intent) {
            return Err(LedgerError::AlreadyReserved(intent));
        }
        let need = r.usd();
        let free = self.usd - self.reserved_usd();
        if need <= free {
            self.reserve(intent, r, budget)?;
            return Ok(None);
        }
        if quote.ask <= Decimal::ZERO {
            return Err(LedgerError::StaleRate(
                "the USD.CAD quote has no ask".into(),
            ));
        }
        if now - quote.at > MAX_FX_QUOTE_AGE {
            return Err(LedgerError::StaleRate(format!(
                "the USD.CAD quote is {} seconds old",
                (now - quote.at).num_seconds()
            )));
        }
        let available = self.available_usd(r.bot, budget, Some((quote, fee_rate)));
        if need > available {
            return Err(LedgerError::OverBudget {
                bot: r.bot,
                available,
                need,
            });
        }
        // Also whatever USD is already short, so USD cash never ends below what is reserved.
        let usd = up_to_cent(need - free);
        let buy = sim::costs::buy_usd(usd, quote.ask, fee_rate);
        let id = self.record_conversion(FxConversion {
            id: 0,
            from: Currency::Cad,
            to: Currency::Usd,
            from_amount: buy.cad,
            to_amount: usd,
            rate: (usd / buy.cad).round_dp(8),
            fee: buy.fee_cad,
            fee_currency: Currency::Cad,
            source: RateSource::IbkrQuote,
            reason: FxReason::AutoForOrder,
            intent: Some(intent),
            at: now,
        })?;
        self.reservations.insert(intent, r);
        Ok(Some(id))
    }
}

/// One thing that happened to a broker account, as [`Ledger::replay_broker`] does it again.
// Read once at a start and replayed at once: boxing the fill would buy nothing.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrokerPast {
    /// A BROKER_SYNC row.
    Sync {
        currency: Currency,
        amount: Decimal,
        note: String,
        at: DateTime<Utc>,
    },
    /// An execution as it was first recorded: with the commission it came with, which from a broker is none.
    Fill(Fill),
    /// The commission that came for an execution afterwards.
    Commission {
        exec_id: String,
        usd: Decimal,
        at: DateTime<Utc>,
    },
    /// A dividend credited on its pay date.
    Dividend {
        corporate_action: u128,
        currency: Currency,
        amount: Decimal,
        at: DateTime<Utc>,
    },
    /// The cash plan's conversion, as the broker filled it (Doc 8, 8.10).
    Conversion(FxConversion),
}

/// What the cash plan's USD.CAD order did, once it has ended (Doc 8, 8.10).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokerConversion {
    /// USD bought.
    pub usd: Decimal,
    /// CAD paid for it, before the commission.
    pub cad: Decimal,
    /// IBKR's commission, in `fee_currency`.
    pub fee: Decimal,
    pub fee_currency: Currency,
    pub at: DateTime<Utc>,
}

/// Paper and Live: the broker is the truth (Doc 2), so reconciliation can write a BROKER_SYNC row.
impl<E: BrokerEnv> Ledger<E> {
    /// A ledger made by doing a broker account's history again, oldest first, as a start does with the rows the
    /// database kept. The same history gives the same cash rows in the same order and the same positions. As
    /// with [`Ledger::replay`], no money is reserved and a trade's lowest and highest prices come from its fills.
    pub fn replay_broker(
        past: impl IntoIterator<Item = BrokerPast>,
    ) -> Result<Ledger<E>, LedgerError> {
        let mut l = Ledger::new();
        for p in past {
            match p {
                BrokerPast::Sync {
                    currency,
                    amount,
                    note,
                    at,
                } => l.broker_sync(currency, amount, &note, at)?,
                BrokerPast::Fill(f) => {
                    let id = f.exec_id.clone();
                    if !l.record_fill(f)? {
                        return Err(LedgerError::Rule(format!("execution {id} is there twice")));
                    }
                }
                BrokerPast::Commission { exec_id, usd, at } => {
                    if !l.record_commission(&exec_id, usd, at)? {
                        return Err(LedgerError::Rule(format!(
                            "execution {exec_id} has its commission twice"
                        )));
                    }
                }
                BrokerPast::Dividend {
                    corporate_action,
                    currency,
                    amount,
                    at,
                } => l.record_dividend(corporate_action, currency, amount, at)?,
                BrokerPast::Conversion(fx) => {
                    l.record_conversion(fx)?;
                }
            }
        }
        Ok(l)
    }

    /// Books the cash plan's conversion (Doc 8, 8.10). A broker account's books hold its USD; its CAD stays at
    /// the broker. So the CAD the conversion spent comes into the books first, as a BROKER_SYNC row, and the
    /// conversion then takes it out again: the books' CAD ends where it was and their USD rises by what was
    /// bought, less a commission charged in USD. All of it or none: what the conversion's own rules would refuse
    /// is refused before the first row.
    pub fn record_broker_conversion(&mut self, c: BrokerConversion) -> Result<u64, LedgerError> {
        let (usd, cad, fee) = (round4(c.usd), round4(c.cad), round4(c.fee));
        if usd <= Decimal::ZERO || cad <= Decimal::ZERO || fee < Decimal::ZERO {
            return Err(LedgerError::Rule(
                "a conversion buys some USD with some CAD, and its commission is zero or more (CK_Fx_Amounts)"
                    .into(),
            ));
        }
        let rate = (usd / cad).round_dp(8);
        if rate <= Decimal::ZERO {
            return Err(LedgerError::Rule(format!(
                "CAD {cad} for USD {usd} is no rate (CK_Fx_Amounts)"
            )));
        }
        let fee_cad = if c.fee_currency == Currency::Cad {
            fee
        } else {
            Decimal::ZERO
        };
        self.broker_sync(
            Currency::Cad,
            cad + fee_cad,
            "CAD the cash plan's conversion spent at IBKR",
            c.at,
        )?;
        self.record_conversion(FxConversion {
            id: 0,
            from: Currency::Cad,
            to: Currency::Usd,
            from_amount: cad,
            to_amount: usd,
            rate,
            fee,
            fee_currency: c.fee_currency,
            source: RateSource::BrokerFill,
            reason: FxReason::Broker,
            intent: None,
            at: c.at,
        })
    }

    pub fn broker_sync(
        &mut self,
        currency: Currency,
        amount: Decimal,
        note: &str,
        at: DateTime<Utc>,
    ) -> Result<(), LedgerError> {
        self.push(
            currency,
            amount,
            EntryKind::BrokerSync,
            Link::None,
            at,
            Some(note.to_string()),
        )
    }

    /// IBKR's commission for an execution recorded earlier (Doc 8, 8.7): the report comes after its fill, so the
    /// fill is recorded with no commission and this adds it. The books end as if the commission had come with
    /// the fill: a COMMISSION row, the trade's fees, a closed trade's net result, and for a buy the cost of the
    /// shares still held. False when the execution has its commission already, so a report sent twice counts
    /// once. An execution the ledger doesn't have is refused: the fill is recorded first.
    pub fn record_commission(
        &mut self,
        exec_id: &str,
        usd: Decimal,
        at: DateTime<Utc>,
    ) -> Result<bool, LedgerError> {
        if usd < Decimal::ZERO {
            return Err(LedgerError::Rule(format!(
                "execution {exec_id}: a commission is zero or more (CK_Commission_Amount)"
            )));
        }
        let Some(i) = self.executions.iter().position(|f| f.exec_id == exec_id) else {
            return Err(LedgerError::Rule(format!(
                "execution {exec_id} isn't recorded, so its commission can't be"
            )));
        };
        let commission = round4(usd);
        if self.executions[i].commission > Decimal::ZERO || commission.is_zero() {
            return Ok(false);
        }
        self.push(
            Currency::Usd,
            -commission,
            EntryKind::Commission,
            Link::Execution(exec_id.to_string()),
            at,
            None,
        )?;
        self.executions[i].commission = commission;
        let symbol = self.executions[i].symbol.clone();
        let trade = self
            .trades
            .iter()
            .position(|t| t.executions.iter().any(|e| e == exec_id));
        if let Some(t) = trade.and_then(|n| self.trades.get_mut(n)) {
            t.fees_usd += commission;
            if let Some(c) = &mut t.closed {
                c.net_usd -= commission;
                c.trading_pnl_cad = round4(c.net_usd * c.fx_at_close);
            }
        }
        // The shares still held from that trade cost more now. Their numbers come from the rows, as the check
        // computes them, so the two can't differ by a rounding.
        if self.positions.get(&symbol).map(|p| p.trade) == trade
            && let Some((_, avg, acb)) = self.recompute().positions.get(&symbol).copied()
            && let Some(p) = self.positions.get_mut(&symbol)
        {
            p.avg_cost = avg;
            p.acb_cad = acb;
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    //! [`Ledger::check`] against projections tampered with from inside: each difference is found and named.
    use super::*;
    use chrono::TimeZone;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    fn at(m: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 1, 15, m, 0).unwrap()
    }

    fn fill(id: &str, side: Side, qty: &str, why: Why) -> Fill {
        Fill {
            exec_id: id.into(),
            intent: None,
            bot: None,
            symbol: Symbol::new("AAPL").unwrap(),
            side,
            qty: d(qty),
            price: d("100"),
            commission: d("1"),
            at: at(0),
            session: NaiveDate::from_ymd_opt(2026, 12, 1).unwrap(),
            usd_cad: d("1.30"),
            why,
        }
    }

    /// Cash in both currencies, one closed trade and one open position.
    fn ledger() -> Ledger<Virtual> {
        let mut l = Ledger::<Virtual>::new();
        l.deposit(Currency::Cad, d("1000"), at(0)).unwrap();
        l.deposit(Currency::Usd, d("5000"), at(0)).unwrap();
        let entry = || Why::Entry(EntryContext::default());
        l.record_fill(fill("E-1", Side::Buy, "10", entry()))
            .unwrap();
        l.record_fill(fill("E-2", Side::Sell, "10", Why::Exit(ExitReason::Signal)))
            .unwrap();
        l.record_fill(fill("E-3", Side::Buy, "5", entry())).unwrap();
        l.check().unwrap();
        l
    }

    fn found(l: &Ledger<Virtual>, what: &str) {
        let wrong = l.check().unwrap_err();
        assert!(wrong.iter().any(|w| w.contains(what)), "{wrong:?}");
    }

    /// A Paper account with USD 5,000 that IBKR reported, and fills that come without their commission.
    fn paper() -> Ledger<domain::Paper> {
        let mut l = Ledger::<domain::Paper>::new();
        l.broker_sync(Currency::Usd, d("5000"), "IBKR's balance", at(0))
            .unwrap();
        l
    }

    fn bare(id: &str, side: Side, qty: &str, price: &str, commission: &str) -> Fill {
        let why = match side {
            Side::Buy => Why::Entry(EntryContext::default()),
            Side::Sell => Why::Exit(ExitReason::Signal),
        };
        Fill {
            price: d(price),
            commission: d(commission),
            ..fill(id, side, qty, why)
        }
    }

    /// The books that matter: cash, positions and the journal.
    fn books<E: EnvKind>(
        l: &Ledger<E>,
    ) -> (Decimal, Decimal, Vec<Position>, Vec<Trade>, Vec<Fill>) {
        (
            l.cash(Currency::Cad),
            l.cash(Currency::Usd),
            l.positions().values().cloned().collect(),
            l.trades().to_vec(),
            l.executions().to_vec(),
        )
    }

    #[test]
    fn a_commission_after_its_fill_costs_what_one_with_the_fill_does() {
        let aapl = Symbol::new("AAPL").unwrap();
        let mut l = paper();
        l.record_fill(bare("E-1", Side::Buy, "10", "100", "0"))
            .unwrap();
        assert_eq!(l.cash(Currency::Usd), d("4000"));
        assert_eq!(l.position(&aapl).unwrap().avg_cost, d("100"));
        assert!(l.record_commission("E-1", d("1"), at(1)).unwrap());
        // 5,000 - 1,000 - 1 = 3,999. The 10 shares cost 1,001: 100.10 each, and 1,001 x 1.30 = 1,301.30 CAD.
        assert_eq!(l.cash(Currency::Usd), d("3999"));
        let p = l.position(&aapl).unwrap();
        assert_eq!(
            (p.qty, p.avg_cost, p.acb_cad),
            (d("10"), d("100.1"), d("1301.3"))
        );
        assert_eq!(l.trades()[0].fees_usd, d("1"));
        assert_eq!(l.executions()[0].commission, d("1"));
        l.check().unwrap();

        // The same books as when the commission comes with the fill.
        let mut with = paper();
        with.record_fill(bare("E-1", Side::Buy, "10", "100", "1"))
            .unwrap();
        assert_eq!(books(&l), books(&with));

        // The report again, or another figure for the same execution: counted once.
        assert!(!l.record_commission("E-1", d("1"), at(2)).unwrap());
        assert!(!l.record_commission("E-1", d("7"), at(2)).unwrap());
        assert_eq!(books(&l), books(&with));
        assert_eq!(
            l.entries()
                .iter()
                .filter(|e| e.kind == EntryKind::Commission)
                .count(),
            1
        );
    }

    #[test]
    fn a_late_commission_after_part_was_sold_and_after_all_was() {
        let aapl = Symbol::new("AAPL").unwrap();
        // Buy 10 at 100, sell 4 at 110 with its 0.50 commission, and only then the buy's 1.00.
        let mut l = paper();
        l.record_fill(bare("E-1", Side::Buy, "10", "100", "0"))
            .unwrap();
        l.record_fill(bare("E-2", Side::Sell, "4", "110", "0.5"))
            .unwrap();
        assert!(l.record_commission("E-1", d("1"), at(1)).unwrap());
        let p = l.position(&aapl).unwrap();
        // The 6 left still cost 100.10 each; their cost base is 60% of 1,301.30 CAD = 780.78.
        assert_eq!(
            (p.qty, p.avg_cost, p.acb_cad),
            (d("6"), d("100.1"), d("780.78"))
        );
        assert_eq!(l.trades()[0].fees_usd, d("1.5"));
        l.check().unwrap();
        let mut with = paper();
        with.record_fill(bare("E-1", Side::Buy, "10", "100", "1"))
            .unwrap();
        with.record_fill(bare("E-2", Side::Sell, "4", "110", "0.5"))
            .unwrap();
        assert_eq!(books(&l), books(&with));

        // The rest sold at 110 with no commission yet: the trade closes with 100 gross and 1.50 of fees.
        l.record_fill(bare("E-3", Side::Sell, "6", "110", "0"))
            .unwrap();
        let c = l.trades()[0].closed.clone().unwrap();
        assert_eq!(
            (c.gross_usd, c.net_usd, c.trading_pnl_cad),
            (d("100"), d("98.5"), d("128.05"))
        );
        // Its commission of 0.60 comes after the close: net 97.90, and 97.90 x 1.30 = 127.27 CAD.
        assert!(l.record_commission("E-3", d("0.6"), at(3)).unwrap());
        let c = l.trades()[0].closed.clone().unwrap();
        assert_eq!(
            (c.gross_usd, c.net_usd, c.trading_pnl_cad),
            (d("100"), d("97.9"), d("127.27"))
        );
        assert_eq!(l.trades()[0].fees_usd, d("2.1"));
        assert!(l.position(&aapl).is_none());
        // 5,000 - 1,000 + 440 + 660 - 1 - 0.5 - 0.6 = 5,097.90.
        assert_eq!(l.cash(Currency::Usd), d("5097.9"));
        l.check().unwrap();
        with.record_fill(bare("E-3", Side::Sell, "6", "110", "0.6"))
            .unwrap();
        assert_eq!(books(&l), books(&with));
    }

    #[test]
    fn a_late_commission_for_a_closed_trade_leaves_the_next_position_alone() {
        let aapl = Symbol::new("AAPL").unwrap();
        let mut l = paper();
        l.record_fill(bare("E-1", Side::Buy, "10", "100", "0"))
            .unwrap();
        l.record_fill(bare("E-2", Side::Sell, "10", "101", "0"))
            .unwrap();
        l.record_fill(bare("E-3", Side::Buy, "3", "102", "0.3"))
            .unwrap();
        let before = l.position(&aapl).unwrap().clone();
        assert!(l.record_commission("E-1", d("1"), at(5)).unwrap());
        assert!(l.record_commission("E-2", d("1"), at(5)).unwrap());
        assert_eq!(l.position(&aapl).unwrap(), &before);
        assert_eq!(l.trades()[0].closed.as_ref().unwrap().net_usd, d("8"));
        assert_eq!(l.trades()[1].fees_usd, d("0.3"));
        l.check().unwrap();
    }

    #[test]
    fn a_commission_the_ledger_cant_take() {
        let mut l = paper();
        l.record_fill(bare("E-1", Side::Buy, "10", "100", "0"))
            .unwrap();
        let before = books(&l);
        // Before its fill.
        let e = l.record_commission("E-9", d("1"), at(1)).unwrap_err();
        assert!(e.to_string().contains("E-9 isn't recorded"), "{e}");
        // Money in.
        let e = l.record_commission("E-1", d("-1"), at(1)).unwrap_err();
        assert!(e.to_string().contains("zero or more"), "{e}");
        // Nothing to pay: no row, and a later report with the real figure still counts.
        assert!(!l.record_commission("E-1", d("0"), at(1)).unwrap());
        assert_eq!(books(&l), before);
        assert_eq!(l.entries().len(), 2);
        assert!(l.record_commission("E-1", d("0.35"), at(2)).unwrap());
        assert_eq!(l.cash(Currency::Usd), d("3999.65"));
        // Kept to four decimal places, as the table keeps it.
        let mut l = paper();
        l.record_fill(bare("E-1", Side::Buy, "10", "100", "0"))
            .unwrap();
        assert!(l.record_commission("E-1", d("0.123449"), at(1)).unwrap());
        assert_eq!(l.executions()[0].commission, d("0.1234"));
        l.check().unwrap();
    }

    #[test]
    fn check_finds_cash_that_isnt_its_rows() {
        let mut l = ledger();
        l.cad += d("0.0001");
        found(&l, "CAD cash");
        let mut l = ledger();
        l.usd -= d("0.0001");
        found(&l, "USD cash");
    }

    #[test]
    fn check_finds_a_position_that_isnt_its_executions() {
        let aapl = Symbol::new("AAPL").unwrap();
        let mut l = ledger();
        l.positions.get_mut(&aapl).unwrap().qty += Decimal::ONE;
        found(&l, "positions");
        let mut l = ledger();
        l.positions.get_mut(&aapl).unwrap().avg_cost += d("0.01");
        found(&l, "positions");
        let mut l = ledger();
        l.positions.get_mut(&aapl).unwrap().acb_cad -= d("0.01");
        found(&l, "positions");
        let mut l = ledger();
        l.positions.remove(&aapl);
        found(&l, "positions");
    }

    #[test]
    fn check_finds_a_journal_that_isnt_its_rows() {
        let mut l = ledger();
        l.trades[0].closed.as_mut().unwrap().net_usd += d("0.01");
        found(&l, "closed trades");
    }

    #[test]
    fn check_finds_rows_out_of_order_or_against_the_rules() {
        let mut l = ledger();
        l.entries[1].seq = 7;
        found(&l, "row 2 is numbered 7");
        let mut l = ledger();
        // A commission that pays money in, kept consistent with the cash so only the rule is broken.
        let i = l
            .entries
            .iter()
            .position(|e| e.kind == EntryKind::Commission)
            .unwrap();
        l.entries[i].amount = -l.entries[i].amount;
        l.usd += d("2");
        found(&l, "breaks the rules for COMMISSION");
        let mut l = ledger();
        l.entries[0].kind = EntryKind::BrokerSync;
        found(&l, "breaks the rules for BROKER_SYNC");
    }
}
