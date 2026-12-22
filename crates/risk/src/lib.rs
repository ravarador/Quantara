//! The risk manager (Doc 7) and position sizing (Doc 5, 5.6). Pure and total: no I/O, no clock reads, and no
//! panic escapes.
//! Prices are USD; equity, P&L and limits are CAD; `usd_cad` is CAD for one USD.
//! Every comparison is done by cross-multiplying decimals, so a value exactly at a limit passes
//! and the smallest step past it fails, with no rounding in between.

use chrono::{DateTime, TimeDelta, Utc};
use domain::Env;
use rust_decimal::Decimal;
use serde::Serialize;
use std::panic::{AssertUnwindSafe, catch_unwind};

pub mod sizing;

pub const ENGINE_VERSION: &str = "risk-1";
pub const ENGINE_ERROR: &str = "R99_ENGINE_ERROR";

// ------------------------------------------------------------------ limits

/// One row of trd.RiskLimitSet. Ranges match the database CHECK constraints (Doc 3, 3.9).
#[derive(Debug, Clone, PartialEq)]
pub struct Limits {
    pub risk_per_trade_pct: Decimal,
    pub max_position_pct: Decimal,
    pub max_strategy_share_pct: Decimal,
    pub max_open_positions: u32,
    pub max_trades_per_day: u32,
    pub max_orders_per_minute: u32,
    pub max_daily_loss_pct: Decimal,
    pub max_drawdown_pct: Decimal,
    pub max_overnight_exposure_pct: Decimal,
    pub max_order_value_cad: Decimal,
    /// Sessions a position may be held, counting the entry day as day 1. 1 means never overnight.
    pub max_holding_days: u32,
    pub min_price_usd: Decimal,
    pub max_spread_bps: u32,
    pub max_participation_pct: Decimal,
    pub allow_weekend_holds: bool,
    pub hold_through_earnings: bool,
    pub entry_cutoff_minutes: u32,
}

fn pct(units: i64, scale: u32) -> Decimal {
    Decimal::new(units, scale)
}

impl Limits {
    /// Virtual: looser, so the bot collects more trades to learn from.
    pub fn virtual_defaults(starting_capital_cad: Decimal) -> Self {
        Limits {
            risk_per_trade_pct: pct(100, 2),
            max_position_pct: pct(25, 0),
            max_strategy_share_pct: pct(60, 0),
            max_open_positions: 10,
            max_trades_per_day: 40,
            max_orders_per_minute: 30,
            max_daily_loss_pct: pct(5, 0),
            max_drawdown_pct: pct(30, 0),
            max_overnight_exposure_pct: pct(100, 0),
            max_order_value_cad: suggested_order_cap(starting_capital_cad, pct(25, 0)),
            // As long as Trend Pullback's second version may hold.
            max_holding_days: 60,
            min_price_usd: pct(5, 0),
            max_spread_bps: 50,
            max_participation_pct: pct(5, 0),
            allow_weekend_holds: true,
            hold_through_earnings: false,
            entry_cutoff_minutes: 15,
        }
    }

    /// Paper and Live share one set, so Paper rehearses exactly what Live will do.
    pub fn broker_defaults(equity_cad: Decimal) -> Self {
        Limits {
            risk_per_trade_pct: pct(50, 2),
            max_position_pct: pct(20, 0),
            max_strategy_share_pct: pct(50, 0),
            max_open_positions: 5,
            max_trades_per_day: 10,
            max_orders_per_minute: 20,
            max_daily_loss_pct: pct(2, 0),
            max_drawdown_pct: pct(10, 0),
            max_overnight_exposure_pct: pct(50, 0),
            max_order_value_cad: suggested_order_cap(equity_cad, pct(20, 0)),
            max_holding_days: 5,
            min_price_usd: pct(5, 0),
            max_spread_bps: 30,
            max_participation_pct: pct(2, 0),
            allow_weekend_holds: true,
            hold_through_earnings: false,
            entry_cutoff_minutes: 15,
        }
    }

    /// The same ranges and decimal places as the database, so the API refuses what the database would.
    pub fn validate(&self) -> Result<(), Vec<String>> {
        let mut bad = Vec::new();
        let z = Decimal::ZERO;
        let mut range =
            |name: &str, v: Decimal, lo_exclusive: bool, lo: Decimal, hi: Decimal, dp: u32| {
                let lo_ok = if lo_exclusive { v > lo } else { v >= lo };
                if !lo_ok || v > hi {
                    bad.push(format!("{name} {v} is outside its range"));
                }
                if v.normalize().scale() > dp {
                    bad.push(format!("{name} {v} has more than {dp} decimal places"));
                }
            };
        range(
            "risk_per_trade_pct",
            self.risk_per_trade_pct,
            true,
            z,
            pct(5, 0),
            2,
        );
        range(
            "max_position_pct",
            self.max_position_pct,
            true,
            z,
            pct(100, 0),
            2,
        );
        range(
            "max_strategy_share_pct",
            self.max_strategy_share_pct,
            true,
            z,
            pct(100, 0),
            2,
        );
        range(
            "max_daily_loss_pct",
            self.max_daily_loss_pct,
            true,
            z,
            pct(50, 0),
            2,
        );
        range(
            "max_drawdown_pct",
            self.max_drawdown_pct,
            true,
            z,
            pct(90, 0),
            2,
        );
        range(
            "max_overnight_exposure_pct",
            self.max_overnight_exposure_pct,
            false,
            z,
            pct(100, 0),
            2,
        );
        range(
            "max_participation_pct",
            self.max_participation_pct,
            true,
            z,
            pct(25, 0),
            2,
        );
        range(
            "max_order_value_cad",
            self.max_order_value_cad,
            true,
            z,
            Decimal::new(999_999_999_999_999, 0),
            4,
        );
        range(
            "min_price_usd",
            self.min_price_usd,
            false,
            z,
            Decimal::new(999_999_999_999, 0),
            6,
        );
        let mut count = |name: &str, v: u32, lo: u32, hi: u32| {
            if v < lo || v > hi {
                bad.push(format!("{name} {v} is outside {lo} to {hi}"));
            }
        };
        count("max_open_positions", self.max_open_positions, 1, 100);
        count("max_trades_per_day", self.max_trades_per_day, 1, 500);
        count("max_orders_per_minute", self.max_orders_per_minute, 1, 60);
        count("max_holding_days", self.max_holding_days, 1, 60);
        count("max_spread_bps", self.max_spread_bps, 1, 1000);
        count("entry_cutoff_minutes", self.entry_cutoff_minutes, 0, 120);
        if bad.is_empty() { Ok(()) } else { Err(bad) }
    }

    /// Fields that `new` loosens compared with `self`. Mirrors TR_RiskLimitSet_CoolingOff, so the
    /// API can say which changes wait 15 minutes in Paper and Live before the database refuses them.
    pub fn loosened_by(&self, new: &Limits) -> Vec<&'static str> {
        let mut v = Vec::new();
        let mut up = |name, old: Decimal, new: Decimal| {
            if new > old {
                v.push(name)
            }
        };
        up(
            "RiskPerTradePct",
            self.risk_per_trade_pct,
            new.risk_per_trade_pct,
        );
        up(
            "MaxPositionPct",
            self.max_position_pct,
            new.max_position_pct,
        );
        up(
            "MaxStrategySharePct",
            self.max_strategy_share_pct,
            new.max_strategy_share_pct,
        );
        up(
            "MaxOpenPositions",
            self.max_open_positions.into(),
            new.max_open_positions.into(),
        );
        up(
            "MaxTradesPerDay",
            self.max_trades_per_day.into(),
            new.max_trades_per_day.into(),
        );
        up(
            "MaxOrdersPerMinute",
            self.max_orders_per_minute.into(),
            new.max_orders_per_minute.into(),
        );
        up(
            "MaxDailyLossPct",
            self.max_daily_loss_pct,
            new.max_daily_loss_pct,
        );
        up(
            "MaxDrawdownPct",
            self.max_drawdown_pct,
            new.max_drawdown_pct,
        );
        up(
            "MaxOvernightExposurePct",
            self.max_overnight_exposure_pct,
            new.max_overnight_exposure_pct,
        );
        up(
            "MaxOrderValueCad",
            self.max_order_value_cad,
            new.max_order_value_cad,
        );
        up(
            "MaxHoldingDays",
            self.max_holding_days.into(),
            new.max_holding_days.into(),
        );
        up("MinPrice", new.min_price_usd, self.min_price_usd); // lower is looser
        up(
            "MaxSpreadBps",
            self.max_spread_bps.into(),
            new.max_spread_bps.into(),
        );
        up(
            "MaxParticipationPct",
            self.max_participation_pct,
            new.max_participation_pct,
        );
        up(
            "AllowWeekendHolds",
            flag(self.allow_weekend_holds),
            flag(new.allow_weekend_holds),
        );
        up(
            "HoldThroughEarnings",
            flag(self.hold_through_earnings),
            flag(new.hold_through_earnings),
        );
        up(
            "EntryCutoffMinutes",
            new.entry_cutoff_minutes.into(),
            self.entry_cutoff_minutes.into(),
        ); // lower is looser
        v
    }
}

fn flag(b: bool) -> Decimal {
    if b { Decimal::ONE } else { Decimal::ZERO }
}

/// A share of equity, rounded down to CAD 100, offered as the order cap at setup; you confirm it.
pub fn suggested_order_cap(equity_cad: Decimal, share_pct: Decimal) -> Decimal {
    let hundred = Decimal::ONE_HUNDRED;
    let raw = equity_cad.checked_mul(share_pct).unwrap_or(Decimal::ZERO) / hundred;
    let capped = (raw / hundred).floor() * hundred;
    capped.max(hundred)
}

// ------------------------------------------------------------------ inputs

pub use domain::Horizon;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BotStatus {
    Running,
    Paused,
    Suspended,
    Stopped,
    Other,
}

/// Computed by the health monitor for this environment (Doc 5, 5.3). For Virtual, `broker_connected`
/// means the Gateway session that supplies prices.
#[derive(Debug, Clone)]
pub struct Health {
    pub broker_connected: bool,
    pub data_fresh: bool,
    pub db_ok: bool,
    pub clock_ok: bool,
    pub reconciled: bool,
    pub awake: bool,
    pub disk_ok: bool,
}

impl Health {
    pub fn all_ok() -> Self {
        Health {
            broker_connected: true,
            data_fresh: true,
            db_ok: true,
            clock_ok: true,
            reconciled: true,
            awake: true,
            disk_ok: true,
        }
    }
}

/// Today's session from the exchange calendar, already shifted for early closes (SES-1, SES-2).
#[derive(Debug, Clone)]
pub struct Session {
    pub open: DateTime<Utc>,
    pub close: DateTime<Utc>,
    pub hold_decision_at: DateTime<Utc>,
    pub break_before_next_session: bool,
}

#[derive(Debug, Clone)]
pub struct Quote {
    pub bid: Decimal,
    pub ask: Decimal,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct Stock {
    pub approved_today: bool,
    pub owned_by_bot: bool,
    /// A per-stock trigger such as stale prices or a strategy fault.
    pub blocked: bool,
    pub has_position: bool,
    pub has_working_entry: bool,
    pub entered_today: bool,
    /// None when no date is known; that stock is flagged on the dashboard instead (Doc 5, 5.8).
    pub earnings_before_next_open: Option<bool>,
    /// Median 1-minute volume of the last 20 bars, in shares.
    pub median_1m_volume: Decimal,
    pub quote: Option<Quote>,
}

/// The account actor's state at the moment of the check. All money in CAD unless named USD.
#[derive(Debug, Clone)]
pub struct Account {
    pub env: Env,
    pub live_armed: bool,
    /// A halt for ALL or for this environment (ops.vTradingHalt).
    pub halted: bool,
    pub bot_status: BotStatus,
    pub health: Health,
    /// The bot's equity: account equity times the bot's capital allocation.
    pub equity_cad: Decimal,
    pub start_of_day_equity_cad: Decimal,
    /// Realized plus unrealized trading P&L since the previous close, after fees, without FX moves or deposits.
    pub day_trading_pnl_cad: Decimal,
    pub daily_loss_latched: bool,
    /// Equity without deposits, withdrawals and FX P&L, so only trading moves the drawdown.
    pub trading_equity_cad: Decimal,
    /// The highest trading equity since the last drawdown reset.
    pub drawdown_peak_cad: Decimal,
    pub drawdown_latched: bool,
    pub open_positions: u32,
    pub working_entries: u32,
    /// Entries with a fill today, plus working entries.
    pub entries_today: u32,
    /// New orders and modifications in the last 60 seconds; a bracket counts once.
    pub actions_last_60s: u32,
    /// Market value of this strategy's positions and working entries.
    pub strategy_exposure_cad: Decimal,
    /// Market value of what will be held tonight, after the hold-or-exit decision.
    pub overnight_exposure_cad: Decimal,
    /// USD the bot may spend after reservations. In Virtual it includes CAD the simulator converts automatically.
    pub available_usd: Decimal,
    pub usd_cad: Decimal,
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub env: Env,
    pub qty: Decimal,
    pub limit_usd: Decimal,
    pub stop_usd: Decimal,
    pub horizon: Horizon,
    pub entry_commission_usd: Decimal,
}

#[derive(Debug, Clone)]
pub struct Settings {
    pub max_quote_age: TimeDelta,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            max_quote_age: TimeDelta::seconds(5),
        }
    }
}

pub struct EntryCtx<'a> {
    pub entry: &'a Entry,
    pub account: &'a Account,
    pub stock: &'a Stock,
    pub session: Option<&'a Session>,
    pub limits: &'a Limits,
    pub settings: &'a Settings,
    pub now: DateTime<Utc>,
}

/// Any sell that reduces a position: a bracket child, a standalone stop, an AI exit, a flatten,
/// or a change to one of them. Halts, limits and health never block an exit.
#[derive(Debug, Clone)]
pub struct Exit {
    pub env: Env,
    pub qty: Decimal,
    pub position_qty: Decimal,
    /// Working sells that could fill on their own, not counting this order; a bracket's stop and target count once.
    pub other_working_sells: Decimal,
    /// (current stop, requested stop) when this changes a protective stop.
    pub stop_change: Option<(Decimal, Decimal)>,
}

pub struct ExitCtx<'a> {
    pub exit: &'a Exit,
    pub account: &'a Account,
}

// ------------------------------------------------------------------ outputs

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Outcome {
    Pass,
    Fail,
    Error,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Check {
    pub rule: &'static str,
    pub outcome: Outcome,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    Approve {
        qty: Decimal,
        checks: Vec<Check>,
    },
    Reject {
        rule: &'static str,
        checks: Vec<Check>,
    },
}

impl Decision {
    pub fn failed_rule(&self) -> Option<&'static str> {
        match self {
            Decision::Approve { .. } => None,
            Decision::Reject { rule, .. } => Some(rule),
        }
    }
    pub fn checks(&self) -> &[Check] {
        match self {
            Decision::Approve { checks, .. } | Decision::Reject { checks, .. } => checks,
        }
    }
    /// The value stored in trd.RiskDecision.ChecksJson.
    pub fn checks_json(&self) -> String {
        serde_json::to_string(self.checks()).unwrap_or_else(|_| "[]".into())
    }
}

// ------------------------------------------------------------------ engine

/// What a rule found: pass, or fail with a reason. An Err means the rule could not be evaluated,
/// which is recorded as ERROR and rejects the order like a failure (RISK-1).
pub enum V {
    Pass,
    Fail(String),
}
pub type Calc<T> = Result<T, String>;
pub type Rule<C> = (&'static str, fn(&C) -> Calc<V>);

fn fail(msg: impl Into<String>) -> Calc<V> {
    Ok(V::Fail(msg.into()))
}
fn mul(a: Decimal, b: Decimal) -> Calc<Decimal> {
    a.checked_mul(b)
        .ok_or_else(|| format!("overflow in {a} x {b}"))
}
fn add(a: Decimal, b: Decimal) -> Calc<Decimal> {
    a.checked_add(b)
        .ok_or_else(|| format!("overflow in {a} + {b}"))
}
fn sub(a: Decimal, b: Decimal) -> Calc<Decimal> {
    a.checked_sub(b)
        .ok_or_else(|| format!("overflow in {a} - {b}"))
}
fn mul3(a: Decimal, b: Decimal, c: Decimal) -> Calc<Decimal> {
    mul(mul(a, b)?, c)
}
const H: Decimal = Decimal::ONE_HUNDRED;

pub type EntryRule = (&'static str, for<'a, 'b> fn(&'b EntryCtx<'a>) -> Calc<V>);
pub type ExitRule = (&'static str, for<'a, 'b> fn(&'b ExitCtx<'a>) -> Calc<V>);

/// Runs every rule, records each result, and rejects with the first failure in order.
pub fn run<C, F: Fn(&C) -> Calc<V>>(
    rules: &[(&'static str, F)],
    ctx: &C,
    qty: Decimal,
) -> Decision {
    let mut checks = Vec::with_capacity(rules.len());
    let mut first = None;
    for (name, f) in rules {
        let (outcome, detail) = match f(ctx) {
            Ok(V::Pass) => (Outcome::Pass, String::new()),
            Ok(V::Fail(m)) => (Outcome::Fail, m),
            Err(m) => (Outcome::Error, m),
        };
        if outcome != Outcome::Pass && first.is_none() {
            first = Some(*name);
        }
        checks.push(Check {
            rule: name,
            outcome,
            detail,
        });
    }
    match first {
        None => Decision::Approve { qty, checks },
        Some(rule) => Decision::Reject { rule, checks },
    }
}

/// A panic anywhere in the rules becomes a rejection instead of a crash. Needs panic = "unwind" (the default).
pub fn guarded(f: impl FnOnce() -> Decision) -> Decision {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| Decision::Reject {
        rule: ENGINE_ERROR,
        checks: vec![Check {
            rule: ENGINE_ERROR,
            outcome: Outcome::Error,
            detail: "the risk check panicked".into(),
        }],
    })
}

pub fn evaluate_entry(ctx: &EntryCtx) -> Decision {
    guarded(|| run(ENTRY_RULES, ctx, ctx.entry.qty))
}
pub fn evaluate_exit(ctx: &ExitCtx) -> Decision {
    guarded(|| run(EXIT_RULES, ctx, ctx.exit.qty))
}

pub const ENTRY_RULES: &[EntryRule] = &[
    ("R00_INPUT", r00_input),
    ("R01_SYSTEM_HEALTHY", r01_healthy),
    ("R02_LIVE_ARMED", r02_armed),
    ("R03_NOT_HALTED", r03_not_halted),
    ("R04_DRAWDOWN", r04_drawdown),
    ("R05_DAILY_LOSS", r05_daily_loss),
    ("R06_SESSION", r06_session),
    ("R07_LATE_ENTRY", r07_late_entry),
    ("R08_STOCK_ALLOWED", r08_stock_allowed),
    ("R09_ONE_ENTRY", r09_one_entry),
    ("R10_OPEN_POSITIONS", r10_open_positions),
    ("R11_TRADES_PER_DAY", r11_trades_per_day),
    ("R12_ORDER_RATE", r12_order_rate),
    ("R13_QUOTE", r13_quote),
    ("R14_MIN_PRICE", r14_min_price),
    ("R15_SPREAD", r15_spread),
    ("R16_RISK_PER_TRADE", r16_risk_per_trade),
    ("R17_POSITION_SIZE", r17_position_size),
    ("R18_ORDER_VALUE", r18_order_value),
    ("R19_STRATEGY_SHARE", r19_strategy_share),
    ("R20_CASH", r20_cash),
    ("R21_LIQUIDITY", r21_liquidity),
];

pub const EXIT_RULES: &[ExitRule] = &[
    ("X00_INPUT", x00_input),
    ("X01_NO_OVERSELL", x01_no_oversell),
    ("X02_STOP_ONLY_UP", x02_stop_only_up),
];

fn value_cad(c: &EntryCtx) -> Calc<Decimal> {
    mul3(c.entry.qty, c.entry.limit_usd, c.account.usd_cad)
}

fn r00_input(c: &EntryCtx) -> Calc<V> {
    let (e, a) = (c.entry, c.account);
    if e.env != a.env {
        return fail("the order's environment is not the account's");
    }
    if e.qty < Decimal::ONE || !e.qty.fract().is_zero() {
        return fail(format!(
            "quantity {} is not a whole number of at least 1",
            e.qty
        ));
    }
    if e.limit_usd <= Decimal::ZERO {
        return fail("the limit price must be above 0");
    }
    if e.stop_usd <= Decimal::ZERO || e.stop_usd >= e.limit_usd {
        return fail(format!(
            "stop {} must be above 0 and below the entry {} (long only)",
            e.stop_usd, e.limit_usd
        ));
    }
    if e.entry_commission_usd < Decimal::ZERO {
        return fail("negative commission estimate");
    }
    if a.usd_cad <= Decimal::ZERO || a.equity_cad <= Decimal::ZERO {
        return Err("no exchange rate or equity".into());
    }
    Ok(V::Pass)
}

fn r01_healthy(c: &EntryCtx) -> Calc<V> {
    let h = &c.account.health;
    let down: Vec<&str> = [
        (h.broker_connected, "broker connection"),
        (h.data_fresh, "fresh data"),
        (h.db_ok, "database"),
        (h.clock_ok, "clock"),
        (h.reconciled, "reconciliation"),
        (h.awake, "no recent sleep or time jump"),
        (h.disk_ok, "disk space"),
    ]
    .iter()
    .filter(|(ok, _)| !ok)
    .map(|(_, n)| *n)
    .collect();
    if down.is_empty() {
        Ok(V::Pass)
    } else {
        fail(format!("not healthy: {}", down.join(", ")))
    }
}

fn r02_armed(c: &EntryCtx) -> Calc<V> {
    if c.account.env == Env::Live && !c.account.live_armed {
        fail("Live is not armed")
    } else {
        Ok(V::Pass)
    }
}

fn r03_not_halted(c: &EntryCtx) -> Calc<V> {
    if c.account.halted {
        return fail("entries are halted");
    }
    if c.account.bot_status != BotStatus::Running {
        return fail(format!("the bot is {:?}", c.account.bot_status));
    }
    Ok(V::Pass)
}

fn r04_drawdown(c: &EntryCtx) -> Calc<V> {
    let (a, l) = (c.account, c.limits);
    if a.drawdown_latched {
        return fail("the drawdown limit was reached; resume with your PIN");
    }
    if a.drawdown_peak_cad <= Decimal::ZERO {
        return Err("no drawdown reference".into());
    }
    // trading equity >= peak x (1 - limit / 100), as trading equity x 100 >= peak x (100 - limit)
    if mul(a.trading_equity_cad, H)? < mul(a.drawdown_peak_cad, sub(H, l.max_drawdown_pct)?)? {
        return fail(format!(
            "trading equity {} is more than {}% below its peak {}",
            a.trading_equity_cad, l.max_drawdown_pct, a.drawdown_peak_cad
        ));
    }
    Ok(V::Pass)
}

fn r05_daily_loss(c: &EntryCtx) -> Calc<V> {
    let (a, l, e) = (c.account, c.limits, c.entry);
    if a.daily_loss_latched {
        return fail("the daily loss limit was reached today");
    }
    if a.start_of_day_equity_cad <= Decimal::ZERO {
        return Err("no start-of-day equity".into());
    }
    // today's P&L minus this entry's planned loss must stay at or above -limit% of start-of-day equity
    let planned_loss = mul3(e.qty, sub(e.limit_usd, e.stop_usd)?, a.usd_cad)?;
    let worst = sub(a.day_trading_pnl_cad, planned_loss)?;
    if add(
        mul(worst, H)?,
        mul(l.max_daily_loss_pct, a.start_of_day_equity_cad)?,
    )? < Decimal::ZERO
    {
        return fail(format!(
            "today's P&L {} minus this trade's planned loss {} would pass the {}% daily limit",
            a.day_trading_pnl_cad, planned_loss, l.max_daily_loss_pct
        ));
    }
    Ok(V::Pass)
}

fn r06_session(c: &EntryCtx) -> Calc<V> {
    let Some(s) = c.session else {
        return fail("not a trading day");
    };
    let cutoff = TimeDelta::try_minutes(c.limits.entry_cutoff_minutes.into())
        .and_then(|m| s.close.checked_sub_signed(m))
        .ok_or("bad cutoff")?;
    if c.now < s.open {
        return fail("before the open");
    }
    if c.now >= cutoff {
        return fail(format!("at or after the entry cutoff {cutoff}"));
    }
    Ok(V::Pass)
}

/// After the hold-or-exit time only a multi-day entry that may be held tonight is allowed,
/// because the 3:30 decision has already run (Doc 5, 5.8).
fn r07_late_entry(c: &EntryCtx) -> Calc<V> {
    let Some(s) = c.session else {
        return Ok(V::Pass);
    }; // R06 already rejects
    if c.now < s.hold_decision_at {
        return Ok(V::Pass);
    }
    let (l, a) = (c.limits, c.account);
    if c.entry.horizon == Horizon::Intraday {
        return fail("intraday entries stop at the hold-or-exit time");
    }
    if l.max_holding_days < 2 {
        return fail("max holding days does not allow an overnight hold");
    }
    if s.break_before_next_session && !l.allow_weekend_holds {
        return fail("weekend or holiday next and weekend holds are off");
    }
    if c.stock.earnings_before_next_open == Some(true) && !l.hold_through_earnings {
        return fail("earnings before the next open");
    }
    if mul(add(a.overnight_exposure_cad, value_cad(c)?)?, H)?
        > mul(l.max_overnight_exposure_pct, a.equity_cad)?
    {
        return fail("it would not fit the overnight exposure limit");
    }
    Ok(V::Pass)
}

fn r08_stock_allowed(c: &EntryCtx) -> Calc<V> {
    let s = c.stock;
    if !s.approved_today {
        return fail("not in today's approved universe");
    }
    if !s.owned_by_bot {
        return fail("another bot owns this stock");
    }
    if s.blocked {
        return fail("entries for this stock are blocked");
    }
    Ok(V::Pass)
}

fn r09_one_entry(c: &EntryCtx) -> Calc<V> {
    let s = c.stock;
    if s.has_position {
        return fail("already holding it; no adding in v1");
    }
    if s.has_working_entry {
        return fail("an entry is already working");
    }
    if s.entered_today {
        return fail("one entry per stock per day");
    }
    Ok(V::Pass)
}

fn r10_open_positions(c: &EntryCtx) -> Calc<V> {
    let a = c.account;
    let after = u64::from(a.open_positions) + u64::from(a.working_entries) + 1;
    if after > u64::from(c.limits.max_open_positions) {
        fail(format!(
            "{after} positions would pass the limit of {}",
            c.limits.max_open_positions
        ))
    } else {
        Ok(V::Pass)
    }
}

fn r11_trades_per_day(c: &EntryCtx) -> Calc<V> {
    let after = u64::from(c.account.entries_today) + 1;
    if after > u64::from(c.limits.max_trades_per_day) {
        fail(format!(
            "entry {after} today would pass the limit of {}",
            c.limits.max_trades_per_day
        ))
    } else {
        Ok(V::Pass)
    }
}

fn r12_order_rate(c: &EntryCtx) -> Calc<V> {
    let after = u64::from(c.account.actions_last_60s) + 1;
    if after > u64::from(c.limits.max_orders_per_minute) {
        fail(format!(
            "{after} order actions in a minute would pass the limit of {}",
            c.limits.max_orders_per_minute
        ))
    } else {
        Ok(V::Pass)
    }
}

fn r13_quote(c: &EntryCtx) -> Calc<V> {
    let q = c.stock.quote.as_ref().ok_or("no quote")?;
    let age = c.now.signed_duration_since(q.at);
    if age > c.settings.max_quote_age {
        return fail(format!("quote is {} ms old", age.num_milliseconds()));
    }
    if age < -c.settings.max_quote_age {
        return fail("quote time is in the future; check the clock");
    }
    if q.bid <= Decimal::ZERO || q.ask < q.bid {
        return fail(format!("unusable quote: bid {} ask {}", q.bid, q.ask));
    }
    Ok(V::Pass)
}

fn r14_min_price(c: &EntryCtx) -> Calc<V> {
    if c.entry.limit_usd < c.limits.min_price_usd {
        fail(format!(
            "price {} is under the minimum {}",
            c.entry.limit_usd, c.limits.min_price_usd
        ))
    } else {
        Ok(V::Pass)
    }
}

fn r15_spread(c: &EntryCtx) -> Calc<V> {
    let q = c.stock.quote.as_ref().ok_or("no quote")?;
    // (ask - bid) / mid x 10,000 <= limit, as (ask - bid) x 20,000 <= limit x (ask + bid)
    let lhs = mul(sub(q.ask, q.bid)?, Decimal::new(20_000, 0))?;
    let rhs = mul(Decimal::from(c.limits.max_spread_bps), add(q.ask, q.bid)?)?;
    if lhs > rhs {
        fail(format!(
            "spread {}..{} is wider than {} bps",
            q.bid, q.ask, c.limits.max_spread_bps
        ))
    } else {
        Ok(V::Pass)
    }
}

fn r16_risk_per_trade(c: &EntryCtx) -> Calc<V> {
    let (e, a) = (c.entry, c.account);
    let risk_cad = mul3(e.qty, sub(e.limit_usd, e.stop_usd)?, a.usd_cad)?;
    if mul(risk_cad, H)? > mul(c.limits.risk_per_trade_pct, a.equity_cad)? {
        fail(format!(
            "risk {risk_cad} CAD is over {}% of equity",
            c.limits.risk_per_trade_pct
        ))
    } else {
        Ok(V::Pass)
    }
}

fn r17_position_size(c: &EntryCtx) -> Calc<V> {
    let v = value_cad(c)?;
    if mul(v, H)? > mul(c.limits.max_position_pct, c.account.equity_cad)? {
        fail(format!(
            "position {v} CAD is over {}% of equity",
            c.limits.max_position_pct
        ))
    } else {
        Ok(V::Pass)
    }
}

fn r18_order_value(c: &EntryCtx) -> Calc<V> {
    let v = value_cad(c)?;
    if v > c.limits.max_order_value_cad {
        fail(format!(
            "order {v} CAD is over the {} CAD cap",
            c.limits.max_order_value_cad
        ))
    } else {
        Ok(V::Pass)
    }
}

fn r19_strategy_share(c: &EntryCtx) -> Calc<V> {
    let after = add(c.account.strategy_exposure_cad, value_cad(c)?)?;
    if mul(after, H)? > mul(c.limits.max_strategy_share_pct, c.account.equity_cad)? {
        fail(format!(
            "this strategy would hold {after} CAD, over {}% of equity",
            c.limits.max_strategy_share_pct
        ))
    } else {
        Ok(V::Pass)
    }
}

fn r20_cash(c: &EntryCtx) -> Calc<V> {
    let need = add(
        mul(c.entry.qty, c.entry.limit_usd)?,
        c.entry.entry_commission_usd,
    )?;
    if need > c.account.available_usd {
        fail(format!(
            "needs {need} USD, {} available; USD is never borrowed",
            c.account.available_usd
        ))
    } else {
        Ok(V::Pass)
    }
}

fn r21_liquidity(c: &EntryCtx) -> Calc<V> {
    if mul(c.entry.qty, H)? > mul(c.limits.max_participation_pct, c.stock.median_1m_volume)? {
        fail(format!(
            "{} shares is over {}% of the median minute volume {}",
            c.entry.qty, c.limits.max_participation_pct, c.stock.median_1m_volume
        ))
    } else {
        Ok(V::Pass)
    }
}

fn x00_input(c: &ExitCtx) -> Calc<V> {
    let x = c.exit;
    if x.env != c.account.env {
        return fail("the order's environment is not the account's");
    }
    if x.qty < Decimal::ONE || !x.qty.fract().is_zero() {
        return fail(format!(
            "quantity {} is not a whole number of at least 1",
            x.qty
        ));
    }
    if x.position_qty < Decimal::ZERO || x.other_working_sells < Decimal::ZERO {
        return Err("negative position or working sells".into());
    }
    Ok(V::Pass)
}

fn x01_no_oversell(c: &ExitCtx) -> Calc<V> {
    let x = c.exit;
    let sells = add(x.qty, x.other_working_sells)?;
    if sells > x.position_qty {
        fail(format!(
            "{sells} shares of sells against a position of {}; that would open a short",
            x.position_qty
        ))
    } else {
        Ok(V::Pass)
    }
}

fn x02_stop_only_up(c: &ExitCtx) -> Calc<V> {
    match c.exit.stop_change {
        Some((_, new)) if new <= Decimal::ZERO => fail("a stop must be above 0"),
        Some((old, new)) if new < old => fail(format!("a stop may only move up: {old} to {new}")),
        _ => Ok(V::Pass),
    }
}

// ------------------------------------------------------------------ the hold-or-exit time

#[derive(Debug, Clone)]
pub struct HoldCandidate {
    pub symbol: String,
    pub rank: u32,
    pub value_cad: Decimal,
}

/// Keeps the AI's highest-ranked holds and exits the lowest-ranked until the rest fits the overnight cap
/// (Doc 5, 5.8). Rank 1 is the strongest; ties go by symbol so the result never depends on input order.
pub fn overnight_plan(
    cands: &[HoldCandidate],
    equity_cad: Decimal,
    cap_pct: Decimal,
) -> (Vec<String>, Vec<String>) {
    let mut sorted: Vec<&HoldCandidate> = cands.iter().collect();
    sorted.sort_by(|a, b| a.rank.cmp(&b.rank).then_with(|| a.symbol.cmp(&b.symbol)));
    let cap = equity_cad.checked_mul(cap_pct).unwrap_or(Decimal::ZERO);
    let mut total: Decimal = sorted.iter().map(|c| c.value_cad).sum();
    let mut exits = Vec::new();
    while let Some(last) = sorted.last() {
        if total.checked_mul(H).is_some_and(|t| t <= cap) {
            break;
        }
        total -= last.value_cad;
        exits.push(last.symbol.clone());
        sorted.pop();
    }
    exits.reverse();
    (
        sorted.into_iter().map(|c| c.symbol.clone()).collect(),
        exits,
    )
}

/// Rules the AI can't override at the hold-or-exit time. `day` counts sessions with the entry day as 1.
pub fn hard_exit_reasons(
    day: u32,
    l: &Limits,
    break_next: bool,
    earnings_before_next_open: Option<bool>,
    eod_flatten: bool,
) -> Vec<&'static str> {
    let mut r = Vec::new();
    if day >= l.max_holding_days {
        r.push("MAX_HOLDING_DAYS");
    }
    if break_next && !l.allow_weekend_holds {
        r.push("WEEKEND_OR_HOLIDAY");
    }
    if earnings_before_next_open == Some(true) && !l.hold_through_earnings {
        r.push("EARNINGS");
    }
    if eod_flatten {
        r.push("END_OF_DAY_FLATTEN");
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    #[test]
    fn defaults_are_valid_and_virtual_is_looser() {
        let v = Limits::virtual_defaults(d("100000"));
        let b = Limits::broker_defaults(d("100000"));
        assert_eq!(v.validate(), Ok(()));
        assert_eq!(b.validate(), Ok(()));
        assert_eq!(v.max_order_value_cad, d("25000"));
        assert_eq!(b.max_order_value_cad, d("20000"));
        // Every field except the shared ones is looser in Virtual.
        let looser = b.loosened_by(&v);
        for f in [
            "RiskPerTradePct",
            "MaxPositionPct",
            "MaxStrategySharePct",
            "MaxOpenPositions",
            "MaxTradesPerDay",
            "MaxOrdersPerMinute",
            "MaxDailyLossPct",
            "MaxDrawdownPct",
            "MaxOvernightExposurePct",
            "MaxOrderValueCad",
            "MaxHoldingDays",
            "MaxSpreadBps",
            "MaxParticipationPct",
        ] {
            assert!(looser.contains(&f), "{f} is not looser in Virtual");
        }
        assert!(
            v.loosened_by(&b).is_empty(),
            "Virtual is never tighter than Paper and Live"
        );
    }

    #[test]
    fn order_cap_suggestion_rounds_down_to_100() {
        assert_eq!(suggested_order_cap(d("14321"), d("20")), d("2800"));
        assert_eq!(suggested_order_cap(d("100"), d("20")), d("100")); // never below CAD 100
    }

    #[test]
    fn validate_matches_the_database_ranges_on_both_sides() {
        let ok = Limits::broker_defaults(d("100000"));
        type Edit = fn(&mut Limits);
        let cases: &[(&str, Edit, Edit)] = &[
            (
                "risk_per_trade_pct",
                |l| l.risk_per_trade_pct = d("5.00"),
                |l| l.risk_per_trade_pct = d("5.01"),
            ),
            (
                "risk_per_trade_pct",
                |l| l.risk_per_trade_pct = d("0.01"),
                |l| l.risk_per_trade_pct = d("0"),
            ),
            (
                "max_position_pct",
                |l| l.max_position_pct = d("100"),
                |l| l.max_position_pct = d("100.01"),
            ),
            (
                "max_daily_loss_pct",
                |l| l.max_daily_loss_pct = d("50"),
                |l| l.max_daily_loss_pct = d("50.01"),
            ),
            (
                "max_drawdown_pct",
                |l| l.max_drawdown_pct = d("90"),
                |l| l.max_drawdown_pct = d("90.01"),
            ),
            (
                "max_overnight_exposure_pct",
                |l| l.max_overnight_exposure_pct = d("0"),
                |l| l.max_overnight_exposure_pct = d("-0.01"),
            ),
            (
                "max_participation_pct",
                |l| l.max_participation_pct = d("25"),
                |l| l.max_participation_pct = d("25.01"),
            ),
            (
                "max_open_positions",
                |l| l.max_open_positions = 100,
                |l| l.max_open_positions = 101,
            ),
            (
                "max_open_positions",
                |l| l.max_open_positions = 1,
                |l| l.max_open_positions = 0,
            ),
            (
                "max_trades_per_day",
                |l| l.max_trades_per_day = 500,
                |l| l.max_trades_per_day = 501,
            ),
            (
                "max_orders_per_minute",
                |l| l.max_orders_per_minute = 60,
                |l| l.max_orders_per_minute = 61,
            ),
            (
                "max_holding_days",
                |l| l.max_holding_days = 1,
                |l| l.max_holding_days = 0,
            ),
            (
                "max_holding_days",
                |l| l.max_holding_days = 60,
                |l| l.max_holding_days = 61,
            ),
            (
                "max_spread_bps",
                |l| l.max_spread_bps = 1000,
                |l| l.max_spread_bps = 1001,
            ),
            (
                "entry_cutoff_minutes",
                |l| l.entry_cutoff_minutes = 120,
                |l| l.entry_cutoff_minutes = 121,
            ),
            (
                "max_order_value_cad",
                |l| l.max_order_value_cad = d("0.0001"),
                |l| l.max_order_value_cad = d("0"),
            ),
            (
                "min_price_usd",
                |l| l.min_price_usd = d("0"),
                |l| l.min_price_usd = d("-0.000001"),
            ),
            (
                "decimal places",
                |l| l.risk_per_trade_pct = d("0.25"),
                |l| l.risk_per_trade_pct = d("0.255"),
            ),
        ];
        for (name, inside, outside) in cases {
            let mut a = ok.clone();
            inside(&mut a);
            assert_eq!(
                a.validate(),
                Ok(()),
                "{name}: the edge value should be allowed"
            );
            let mut b = ok.clone();
            outside(&mut b);
            assert!(
                b.validate().is_err(),
                "{name}: one step past the edge should be refused"
            );
        }
    }

    #[test]
    fn loosened_by_names_each_field_and_only_that_field() {
        let base = Limits::broker_defaults(d("100000"));
        type Edit = fn(&mut Limits);
        let cases: &[(&str, Edit, Edit)] = &[
            (
                "RiskPerTradePct",
                |l| l.risk_per_trade_pct += d("0.01"),
                |l| l.risk_per_trade_pct -= d("0.01"),
            ),
            (
                "MaxPositionPct",
                |l| l.max_position_pct += d("0.01"),
                |l| l.max_position_pct -= d("0.01"),
            ),
            (
                "MaxStrategySharePct",
                |l| l.max_strategy_share_pct += d("0.01"),
                |l| l.max_strategy_share_pct -= d("0.01"),
            ),
            (
                "MaxOpenPositions",
                |l| l.max_open_positions += 1,
                |l| l.max_open_positions -= 1,
            ),
            (
                "MaxTradesPerDay",
                |l| l.max_trades_per_day += 1,
                |l| l.max_trades_per_day -= 1,
            ),
            (
                "MaxOrdersPerMinute",
                |l| l.max_orders_per_minute += 1,
                |l| l.max_orders_per_minute -= 1,
            ),
            (
                "MaxDailyLossPct",
                |l| l.max_daily_loss_pct += d("0.01"),
                |l| l.max_daily_loss_pct -= d("0.01"),
            ),
            (
                "MaxDrawdownPct",
                |l| l.max_drawdown_pct += d("0.01"),
                |l| l.max_drawdown_pct -= d("0.01"),
            ),
            (
                "MaxOvernightExposurePct",
                |l| l.max_overnight_exposure_pct += d("0.01"),
                |l| l.max_overnight_exposure_pct -= d("0.01"),
            ),
            (
                "MaxOrderValueCad",
                |l| l.max_order_value_cad += d("0.0001"),
                |l| l.max_order_value_cad -= d("0.0001"),
            ),
            (
                "MaxHoldingDays",
                |l| l.max_holding_days += 1,
                |l| l.max_holding_days -= 1,
            ),
            (
                "MinPrice",
                |l| l.min_price_usd -= d("0.000001"),
                |l| l.min_price_usd += d("0.000001"),
            ),
            (
                "MaxSpreadBps",
                |l| l.max_spread_bps += 1,
                |l| l.max_spread_bps -= 1,
            ),
            (
                "MaxParticipationPct",
                |l| l.max_participation_pct += d("0.01"),
                |l| l.max_participation_pct -= d("0.01"),
            ),
            (
                "EntryCutoffMinutes",
                |l| l.entry_cutoff_minutes -= 1,
                |l| l.entry_cutoff_minutes += 1,
            ),
        ];
        for (name, looser, tighter) in cases {
            let mut up = base.clone();
            looser(&mut up);
            assert_eq!(
                base.loosened_by(&up),
                vec![*name],
                "{name}: loosening by one step must be named alone"
            );
            let mut down = base.clone();
            tighter(&mut down);
            assert!(
                base.loosened_by(&down).is_empty(),
                "{name}: tightening must not wait"
            );
        }
        assert!(
            base.loosened_by(&base).is_empty(),
            "no change must not wait"
        );
        type SetFlag = fn(&mut Limits, bool);
        let flags: [(&str, SetFlag); 2] = [
            ("AllowWeekendHolds", |l, v| l.allow_weekend_holds = v),
            ("HoldThroughEarnings", |l, v| l.hold_through_earnings = v),
        ];
        for (name, set) in flags {
            let mut off = base.clone();
            set(&mut off, false);
            let mut on = base.clone();
            set(&mut on, true);
            assert_eq!(
                off.loosened_by(&on),
                vec![name],
                "{name}: turning it on must wait"
            );
            assert!(
                on.loosened_by(&off).is_empty(),
                "{name}: turning it off must not wait"
            );
        }
    }

    fn panicking_rule(_: &u8) -> Calc<V> {
        panic!("injected fault")
    }
    fn erroring_rule(_: &u8) -> Calc<V> {
        Err("injected error".into())
    }
    fn passing_rule(_: &u8) -> Calc<V> {
        Ok(V::Pass)
    }

    #[test]
    fn a_rule_that_panics_rejects() {
        let rules: &[Rule<u8>] = &[("T_PASS", passing_rule), ("T_PANIC", panicking_rule)];
        let dcs = guarded(|| run(rules, &0u8, Decimal::ONE));
        assert_eq!(dcs.failed_rule(), Some(ENGINE_ERROR));
    }

    #[test]
    fn a_rule_that_errors_rejects_and_says_error() {
        let rules: &[Rule<u8>] = &[
            ("T_PASS", passing_rule),
            ("T_ERR", erroring_rule),
            ("T_PASS2", passing_rule),
        ];
        let dcs = guarded(|| run(rules, &0u8, Decimal::ONE));
        assert_eq!(dcs.failed_rule(), Some("T_ERR"));
        assert_eq!(dcs.checks().len(), 3, "every rule is still recorded");
        assert_eq!(dcs.checks()[1].outcome, Outcome::Error);
        assert_eq!(
            dcs.checks_json(),
            r#"[{"rule":"T_PASS","outcome":"PASS"},{"rule":"T_ERR","outcome":"ERROR","detail":"injected error"},{"rule":"T_PASS2","outcome":"PASS"}]"#
        );
    }

    #[test]
    fn overnight_plan_drops_from_the_bottom() {
        let c = |s: &str, rank, v: &str| HoldCandidate {
            symbol: s.into(),
            rank,
            value_cad: d(v),
        };
        let eq = d("100000");
        // 60,000 against a 50,000 cap: C goes, then B, though C alone would have fitted beside A.
        let (hold, exit) = overnight_plan(
            &[c("C", 3, "5000"), c("A", 1, "30000"), c("B", 2, "25000")],
            eq,
            d("50"),
        );
        assert_eq!(
            (hold, exit),
            (
                vec!["A".to_string()],
                vec!["B".to_string(), "C".to_string()]
            )
        );
        // Exactly at the cap: both stay.
        let (hold, exit) = overnight_plan(&[c("A", 1, "30000"), c("B", 2, "20000")], eq, d("50"));
        assert_eq!((hold.len(), exit.len()), (2, 0));
        // One cent over: the lower rank goes.
        let (hold, exit) =
            overnight_plan(&[c("A", 1, "30000"), c("B", 2, "20000.01")], eq, d("50"));
        assert_eq!((hold, exit), (vec!["A".to_string()], vec!["B".to_string()]));
        // A cap of 0 exits everything; equal ranks go by symbol.
        let (hold, exit) = overnight_plan(&[c("Z", 1, "1"), c("M", 1, "1")], eq, d("0"));
        assert!(hold.is_empty());
        assert_eq!(exit, vec!["M".to_string(), "Z".to_string()]);
    }

    #[test]
    fn hard_exit_rules_at_their_edges() {
        let mut l = Limits::broker_defaults(d("100000"));
        assert!(hard_exit_reasons(4, &l, false, Some(false), false).is_empty());
        assert_eq!(
            hard_exit_reasons(5, &l, false, Some(false), false),
            vec!["MAX_HOLDING_DAYS"]
        );
        l.max_holding_days = 1;
        assert_eq!(
            hard_exit_reasons(1, &l, false, None, false),
            vec!["MAX_HOLDING_DAYS"]
        );
        l.max_holding_days = 5;
        l.allow_weekend_holds = false;
        assert_eq!(
            hard_exit_reasons(1, &l, true, None, false),
            vec!["WEEKEND_OR_HOLIDAY"]
        );
        l.allow_weekend_holds = true;
        assert!(hard_exit_reasons(1, &l, true, None, false).is_empty());
        assert_eq!(
            hard_exit_reasons(1, &l, false, Some(true), false),
            vec!["EARNINGS"]
        );
        assert!(
            hard_exit_reasons(1, &l, false, None, false).is_empty(),
            "an unknown date is flagged, not forced"
        );
        l.hold_through_earnings = true;
        assert!(hard_exit_reasons(1, &l, false, Some(true), false).is_empty());
        assert_eq!(
            hard_exit_reasons(1, &l, false, None, true),
            vec!["END_OF_DAY_FLATTEN"]
        );
    }
}
