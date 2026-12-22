//! The Virtual account's books on their way to the database (Stage 5, B54 part 2): after each of the engine's
//! steps, [`Books::step`] takes what the step added to the desk and the ledger and turns it into the rows of
//! `store::book`, for the day's writer to save in one transaction.
//!
//! The engine numbers its intents, fills and ledger rows from 1 at every start, so each row's id is made from the
//! run and that number: the same row gets the same id however often it is saved, and two runs never share one.
//!
//! A Paper account's books go the same way, with what a broker makes different: an order's id is its reference at
//! IBKR and is saved as it is, a fill is known by IBKR's own id for it, and its commission comes in a later step
//! than the fill ([`rows::Step::commissions`]). [`rebuild_broker`] makes its ledger again at a start.
//!
//! At a start, [`rebuild`] makes the account's ledger again from the rows the database kept, and checks it against
//! them row by row. The engine carries on from it ([`Books::resumed`]), and the fills and trades it took back keep
//! the ids they have in the database.

use chrono::{DateTime, Utc};
use chrono_tz::America::New_York;
use domain::{
    AccountId, BotId, BrokerEnv, Currency, EnvKind, IntentId, OrderIntent, OrderSpec, OrderType,
    Purpose, RiskDecisionId, Side, Symbol, TimeInForce, Virtual,
};
use engine::desk::{Booked, Desk, IntentRow, OpenOrder, RiskRow};
use engine::engine::{Advisor, Engine};
use engine::snapshot::CALC_VERSION;
use engine::venue::Journal;
use engine::venue::Venue;
use execution::ledger::{
    BrokerPast, EntryContext, EntryKind, ExitReason, Fill, FxConversion, FxReason, Ledger, Link,
    Past, RateSource, Trade, Why, round4,
};
use rust_decimal::Decimal;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::pin::Pin;
use store::book as rows;
use tracing::info;

/// How far the books have been read, and what was last saved of each trade.
#[derive(Debug, Clone)]
pub struct Books {
    run: [u8; 16],
    engine_version: String,
    booked: usize,
    /// Order events handed over so far: each one's number in this run.
    events: usize,
    executions: usize,
    conversions: usize,
    cash: usize,
    snapshots: usize,
    /// Per trade: how many executions it had, whether it was closed and its fees, when it was last saved.
    trades: Vec<(usize, bool, Decimal)>,
    /// A broker account's books: see the module's notes.
    broker: bool,
    /// The fills saved without a commission, by their place in the ledger: a broker's comes later.
    unpaid: BTreeSet<usize>,
    /// The engine's ids of the intents booked so far.
    sent: BTreeSet<u128>,
    /// The engine's notes for its next start, as last handed over.
    kept: Option<String>,
    /// Taken back at the start: the database's id for each of those fills, by the ledger's name for it, and for
    /// each of those trades, in the ledger's order.
    old_executions: BTreeMap<String, u128>,
    old_trades: Vec<u128>,
    /// Daily balances of earlier days, put right at the start, for the first step to save.
    corrected: Vec<rows::Snapshot>,
}

impl Books {
    /// The books of the run of `bot` that started at `started`.
    pub fn new(bot: u128, started: DateTime<Utc>, engine_version: &str) -> Books {
        let mut h = Sha256::new();
        h.update(b"run");
        h.update(bot.to_be_bytes());
        h.update(started.timestamp_micros().to_be_bytes());
        let mut run = [0u8; 16];
        run.copy_from_slice(&h.finalize()[..16]);
        Books {
            run,
            engine_version: engine_version.chars().take(32).collect(),
            booked: 0,
            events: 0,
            executions: 0,
            conversions: 0,
            cash: 0,
            snapshots: 0,
            trades: Vec::new(),
            broker: false,
            unpaid: BTreeSet::new(),
            sent: BTreeSet::new(),
            kept: None,
            old_executions: BTreeMap::new(),
            old_trades: Vec::new(),
            corrected: Vec::new(),
        }
    }

    /// Daily balances of earlier days put right ([`crate::balances`]): the next step saves them, with the engine's
    /// notes that go with them.
    pub fn correct(&mut self, days: impl IntoIterator<Item = engine::snapshot::Snapshot>) {
        self.corrected
            .extend(days.into_iter().map(|s| snapshot_row(&s)));
    }

    /// The books of a run that took the account back: everything in `e`'s ledger now is in the database already,
    /// under the ids `rebuilt` found there, and only what comes after it is new.
    pub fn resumed<A: Advisor, V: Venue>(
        bot: u128,
        started: DateTime<Utc>,
        engine_version: &str,
        e: &Engine<A, V>,
        rebuilt: &Rebuilt<V::Env>,
    ) -> Books {
        Books::resumed_of(
            bot,
            started,
            engine_version,
            e.desk(),
            e.snapshots().len(),
            rebuilt,
        )
    }

    /// [`Books::resumed`] from the engine's parts: its desk and how many day snapshots it holds.
    pub fn resumed_of<V: Venue>(
        bot: u128,
        started: DateTime<Utc>,
        engine_version: &str,
        desk: &Desk<V>,
        snapshots: usize,
        rebuilt: &Rebuilt<V::Env>,
    ) -> Books {
        let ledger = desk.ledger();
        let mut b = Books::new(bot, started, engine_version);
        b.broker = V::BROKER;
        if V::BROKER {
            // A commission can still come for a fill the run before saved without one.
            b.unpaid = ledger
                .executions()
                .iter()
                .enumerate()
                .filter(|(_, x)| x.commission.is_zero())
                .map(|(i, _)| i)
                .collect();
        }
        b.executions = ledger.executions().len();
        b.conversions = ledger.conversions().len();
        b.cash = ledger.entries().len();
        b.snapshots = snapshots;
        b.trades = ledger
            .trades()
            .iter()
            .map(|t| (t.executions.len(), t.closed.is_some(), t.fees_usd))
            .collect();
        b.old_executions = rebuilt.executions.clone();
        b.old_trades = rebuilt.trades.clone();
        b
    }

    /// A row's id: from the run, the kind of row and the engine's own name for it.
    fn id(&self, kind: &str, name: &str) -> u128 {
        let mut h = Sha256::new();
        h.update(self.run);
        h.update(kind.as_bytes());
        h.update([0]);
        h.update(name.as_bytes());
        let mut b = [0u8; 16];
        b.copy_from_slice(&h.finalize()[..16]);
        // A version-4 shape, so it reads as a GUID like the others.
        b[6] = (b[6] & 0x0f) | 0x40;
        b[8] = (b[8] & 0x3f) | 0x80;
        u128::from_be_bytes(b)
    }

    /// A broker account's order is saved under its own id: that id is the order's reference at the broker, and
    /// the desk never makes one twice ([`engine::desk::run_ids`]).
    fn intent(&self, id: u128) -> u128 {
        if self.broker {
            return id;
        }
        self.id("intent", &id.to_string())
    }

    fn execution(&self, exec_id: &str) -> u128 {
        match self.old_executions.get(exec_id) {
            Some(id) => *id,
            None => self.id("execution", exec_id),
        }
    }

    fn fx(&self, id: u64) -> u128 {
        self.id("fx", &id.to_string())
    }

    fn trade(&self, index: usize) -> u128 {
        match self.old_trades.get(index) {
            Some(id) => *id,
            None => self.id("trade", &index.to_string()),
        }
    }

    /// `trd.Execution.ExecRef` must be unique in Virtual for good, and the simulator counts from 1 at each start.
    /// A broker's own id for a fill is unique already, and is the name reconciliation knows it by.
    fn exec_ref(&self, exec_id: &str) -> String {
        if self.broker {
            return exec_id.to_string();
        }
        let run: String = self.run[..4].iter().map(|b| format!("{b:02x}")).collect();
        match exec_id.strip_prefix("SIM-") {
            Some(n) => format!("SIM-{run}-{n}"),
            None => format!("SIM-{run}-{exec_id}"),
        }
    }

    /// What the engine added since the last call. Empty when nothing was.
    pub fn step<A: Advisor, V: Venue>(&mut self, e: &Engine<A, V>) -> rows::Step {
        let mut step = self.step_of(e.desk(), e.snapshots(), e.kept());
        // Virtual's fills are of the simulator in force; a broker's are IBKR's own.
        if !V::BROKER && !step.executions.is_empty() {
            step.sim_model = Some(e.sim_version());
        }
        step
    }

    /// [`Books::step`] from the engine's parts: its desk, the day snapshots it has taken and its notes for the
    /// next start.
    pub fn step_of<V: Venue>(
        &mut self,
        desk: &Desk<V>,
        snapshots: &[engine::snapshot::Snapshot],
        kept: String,
    ) -> rows::Step {
        self.broker = V::BROKER;
        let ledger = desk.ledger();
        let mut step = rows::Step::default();
        // Each of these goes to the log as well as the database, so the log alone shows what the bot did.
        let env = <V::Env as EnvKind>::ENV.as_str();

        for b in &desk.booked()[self.booked..] {
            match b {
                Booked::Risk(r) => {
                    info!(
                        event = "RISK_DECISION",
                        env,
                        symbol = r.symbol.as_str(),
                        kind = if r.is_entry { "ENTRY" } else { "EXIT" },
                        outcome = if r.approved.is_some() { "APPROVE" } else { "REFUSE" },
                        requested = %r.requested,
                        approved = %r.approved.unwrap_or_default(),
                        failed_rule = r.failed_rule.unwrap_or(""),
                        "the risk check on an order"
                    );
                    step.risks
                        .push(risk_row(r, self.intent(r.id), &self.engine_version))
                }
                Booked::Event(v) => {
                    self.events += 1;
                    step.events.push(rows::OrderEvent {
                        id: self.id("event", &self.events.to_string()),
                        intent: self.intent(v.intent.as_u128()),
                        event_type: v.kind.db_name(),
                        source: if v.kind.from_desk() {
                            "SYSTEM"
                        } else if V::BROKER {
                            "BROKER"
                        } else {
                            "SIMULATED"
                        },
                        filled: v.filled,
                        remaining: v.remaining,
                        avg_fill_price: v.avg_fill_price,
                        message: v.message.clone(),
                        at: v.at,
                    });
                }
                Booked::Intent(i) => {
                    self.sent.insert(i.intent.id.as_u128());
                    let row = intent_row(
                        i,
                        self.intent(i.intent.id.as_u128()),
                        i.parent.map(|p| self.intent(p.as_u128())),
                    );
                    info!(
                        event = "ORDER_SENT",
                        env,
                        symbol = row.symbol.as_str(),
                        purpose = row.purpose,
                        side = row.side,
                        qty = %row.qty,
                        order_type = row.order_type,
                        limit = %row.limit.map(|p| p.to_string()).unwrap_or_default(),
                        stop = %row.stop.map(|p| p.to_string()).unwrap_or_default(),
                        "an order sent"
                    );
                    step.intents.push(row);
                }
            }
        }
        self.booked = desk.booked().len();

        let fills = ledger.executions();
        // A commission that has come for a fill saved without one.
        let paid: Vec<usize> = self
            .unpaid
            .iter()
            .copied()
            .filter(|i| fills.get(*i).is_some_and(|x| x.commission > Decimal::ZERO))
            .collect();
        for i in paid {
            self.unpaid.remove(&i);
            step.commissions.push(rows::Commission {
                execution: self.execution(&fills[i].exec_id),
                amount: round4(fills[i].commission),
            });
        }
        for (n, x) in fills.iter().enumerate().skip(self.executions) {
            // The desk's fills always come from one of its own intents; one that didn't has no row to point at.
            // A broker account's order can be one an earlier run sent, whose row is there under the same id.
            let Some(intent) = x
                .intent
                .filter(|i| V::BROKER || self.sent.contains(&i.as_u128()))
            else {
                continue;
            };
            if V::BROKER && x.commission.is_zero() {
                self.unpaid.insert(n);
            }
            info!(
                event = "FILL",
                env,
                symbol = x.symbol.as_str(),
                side = x.side.as_str(),
                qty = %x.qty,
                price = %x.price,
                "an order filled"
            );
            step.executions.push(rows::Execution {
                id: self.execution(&x.exec_id),
                exec_ref: self.exec_ref(&x.exec_id),
                intent: self.intent(intent.as_u128()),
                symbol: x.symbol.as_str().to_string(),
                side: x.side.as_str(),
                qty: x.qty,
                price: x.price,
                commission: round4(x.commission),
                usd_cad: x.usd_cad,
                at: x.at,
            });
        }
        let filled = fills.len() > self.executions;
        self.executions = fills.len();

        for f in &ledger.conversions()[self.conversions..] {
            step.conversions.push(rows::Fx {
                id: self.fx(f.id),
                from: f.from.as_str(),
                to: f.to.as_str(),
                from_amount: f.from_amount,
                to_amount: f.to_amount,
                rate: f.rate,
                rate_source: f.source.db_name(),
                fee: f.fee,
                fee_currency: f.fee_currency.as_str(),
                reason: f.reason.db_name(),
                // The conversion comes before its entry is sent. If the entry never was, there is no row to name.
                intent: f
                    .intent
                    .filter(|i| self.sent.contains(&i.as_u128()))
                    .map(|i| self.intent(i.as_u128())),
                at: f.at,
            });
        }
        self.conversions = ledger.conversions().len();

        for c in &ledger.entries()[self.cash..] {
            let (execution, fx, corporate_action) = match &c.link {
                Link::None => (None, None, None),
                Link::Execution(x) => (Some(self.execution(x)), None, None),
                Link::Fx(id) => (None, Some(self.fx(*id)), None),
                Link::CorporateAction(id) => (None, None, Some(*id)),
            };
            debug_assert!(
                V::BROKER || c.kind != EntryKind::BrokerSync,
                "Virtual has no broker"
            );
            step.cash.push(rows::Cash {
                id: self.id("cash", &c.seq.to_string()),
                currency: c.currency.as_str(),
                amount: c.amount,
                entry_type: c.kind.db_name(),
                execution,
                fx,
                corporate_action,
                note: c.note.clone(),
                at: c.at,
            });
        }
        self.cash = ledger.entries().len();

        for (i, t) in ledger.trades().iter().enumerate() {
            let now = (t.executions.len(), t.closed.is_some(), t.fees_usd);
            if self.trades.get(i) == Some(&now) {
                continue;
            }
            let row = self.trade_row(i, t);
            let before = self.trades.get(i).copied();
            match &row.closed {
                None if before.is_none() => info!(
                    event = "TRADE_OPENED",
                    env,
                    symbol = row.symbol.as_str(),
                    reason = row.entry_reason.as_str(),
                    qty = %row.max_qty,
                    avg_entry = %row.avg_entry,
                    "a trade opened"
                ),
                Some(c) if !before.is_some_and(|b| b.1) => info!(
                    event = "TRADE_CLOSED",
                    env,
                    symbol = row.symbol.as_str(),
                    exit_reason = c.exit_reason,
                    qty = %row.max_qty,
                    avg_entry = %row.avg_entry,
                    avg_exit = %c.avg_exit,
                    net = %c.net,
                    net_cad = %c.trading_pnl_cad,
                    "a trade closed"
                ),
                _ => {}
            }
            step.trades.push(row);
            if i < self.trades.len() {
                self.trades[i] = now;
            } else {
                self.trades.push(now);
            }
        }

        // A late commission changes what the shares still held cost.
        if filled || !step.commissions.is_empty() {
            let held = desk.held();
            step.positions = Some(
                ledger
                    .positions()
                    .iter()
                    .map(|(s, p)| rows::Position {
                        symbol: s.as_str().to_string(),
                        qty: p.qty,
                        avg_cost: p.avg_cost,
                        acb_cad: p.acb_cad,
                        trade: self.trade(p.trade),
                        stop: held.get(s).map(|h| h.stop),
                        opened_at: p.opened_at,
                        last_at: p.last_at,
                    })
                    .collect(),
            );
        }

        step.snapshots.append(&mut self.corrected);
        step.snapshots
            .extend(snapshots[self.snapshots..].iter().map(snapshot_row));
        self.snapshots = snapshots.len();

        if self.kept.as_deref() != Some(kept.as_str()) {
            step.state = Some(kept.clone());
            self.kept = Some(kept);
        }
        step
    }

    fn trade_row(&self, index: usize, t: &Trade) -> rows::Trade {
        let avg_entry = match &t.closed {
            Some(c) => c.avg_entry,
            None if t.bought_qty.is_zero() => Decimal::ZERO,
            None => (t.bought_usd / t.bought_qty).round_dp(6),
        };
        rows::Trade {
            id: self.trade(index),
            symbol: t.symbol.as_str().to_string(),
            strategy: t.context.strategy.clone().map(|code| {
                let version = t.context.strategy_version.unwrap_or(1);
                (code, i32::try_from(version).unwrap_or(i32::MAX))
            }),
            regime: t.context.regime.clone(),
            features: t.context.features.clone(),
            opened_at: t.opened_at,
            max_qty: t.max_qty,
            avg_entry,
            entry_reason: t.context.reason.chars().take(400).collect(),
            executions: t.executions.iter().map(|x| self.execution(x)).collect(),
            closed: t.closed.as_ref().map(|c| rows::Closed {
                at: c.at,
                avg_exit: c.avg_exit,
                gross: c.gross_usd,
                net: c.net_usd,
                trading_pnl_cad: c.trading_pnl_cad,
                fx_at_close: c.fx_at_close,
                holding_minutes: i32::try_from(c.holding_minutes).unwrap_or(i32::MAX),
                held_overnight: c.held_overnight,
                exit_reason: c.reason.db_name(),
                mae_pct: c.mae_pct,
                mfe_pct: c.mfe_pct,
            }),
        }
    }
}

/// A daily balance as its row has it.
pub fn snapshot_row(s: &engine::snapshot::Snapshot) -> rows::Snapshot {
    rows::Snapshot {
        as_of: s.as_of,
        cash_cad: s.cash_cad,
        cash_usd: s.cash_usd,
        market_value_usd: s.market_value_usd,
        usd_cad: s.usd_cad,
        rate_source: s.rate_source.db_name(),
        equity_cad: s.equity_cad,
        realized_trading_pnl_cad: s.realized_trading_pnl_cad,
        unrealized_pnl_cad: s.unrealized_pnl_cad,
        fx_pnl_cad: s.fx_pnl_cad,
        fees_cad: s.fees_cad,
        high_water_mark_cad: s.high_water_mark_cad,
        drawdown_pct: s.drawdown_pct,
        open_positions: i32::try_from(s.open_positions).unwrap_or(i32::MAX),
        trades_closed: i32::try_from(s.trades_closed).unwrap_or(i32::MAX),
        calc_version: CALC_VERSION.to_string(),
    }
}

fn risk_row(r: &RiskRow, id: u128, engine_version: &str) -> rows::Risk {
    rows::Risk {
        id,
        symbol: r.symbol.as_str().to_string(),
        is_entry: r.is_entry,
        requested: r.requested,
        approved: r.approved,
        failed_rule: r.failed_rule.map(str::to_string),
        checks_json: r.checks_json.clone(),
        engine_version: engine_version.to_string(),
        at: r.at,
    }
}

fn intent_row<E: EnvKind>(i: &IntentRow<E>, id: u128, parent: Option<u128>) -> rows::Intent {
    let spec = &i.intent.spec;
    rows::Intent {
        id,
        symbol: i.intent.symbol.as_str().to_string(),
        purpose: spec.purpose().as_str(),
        side: spec.side().as_str(),
        qty: spec.qty(),
        order_type: spec.order_type().code(),
        limit: spec.order_type().limit_price(),
        stop: spec.order_type().stop_price(),
        tif: spec.tif().as_str(),
        strategy: i
            .strategy
            .map(|(c, v)| (c.to_string(), i32::try_from(v).unwrap_or(i32::MAX))),
        parent,
        at: i.at,
    }
}

/// What is written down before a broker account's order is sent: each order among `booked` with its risk
/// decision, under the ids [`Books`] saves them by, so the step that follows finds them there and adds nothing.
/// An order's events are not in it: the step saves those, in their order.
pub fn before_sending<E: BrokerEnv>(booked: &[Booked<E>], engine_version: &str) -> rows::Step {
    let mut step = rows::Step::default();
    let version: String = engine_version.chars().take(32).collect();
    for b in booked {
        match b {
            Booked::Risk(r) => step.risks.push(risk_row(r, r.id, &version)),
            Booked::Intent(i) => step.intents.push(intent_row(
                i,
                i.intent.id.as_u128(),
                i.parent.map(|p| p.as_u128()),
            )),
            Booked::Event(_) => {}
        }
    }
    step
}

/// A broker account's orders written to the database before they are sent ([`engine::venue::Journal`]). The
/// order waits for the commit: if the database is away it isn't sent.
pub struct SqlJournal {
    pub pool: store::Pool,
    pub env: rows::Env,
    pub account: u128,
    pub bot: u128,
    pub engine_version: String,
}

impl<E: BrokerEnv> Journal<E> for SqlJournal {
    fn commit<'a>(
        &'a mut self,
        booked: &'a [Booked<E>],
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>> {
        Box::pin(async move {
            let step = before_sending(booked, &self.engine_version);
            if step.is_empty() {
                return Ok(());
            }
            let mut c = self.pool.get().await.map_err(|e| e.to_string())?;
            rows::save_in(&mut c, self.env, self.account, self.bot, &step)
                .await
                .map_err(|e| e.to_string())
        })
    }
}

/// An order the database holds as not ended, as a broker desk takes it back at a start
/// ([`engine::desk::Desk::restore_broker`]).
pub fn open_order<E: BrokerEnv>(
    r: &rows::OpenOrderRow,
    account: AccountId<E>,
    bot: u128,
) -> Result<OpenOrder<E>, String> {
    let bad = |what: &str, v: &str| format!("order {}: {what} {v}", uuid::Uuid::from_u128(r.id));
    let purpose = [
        Purpose::Entry,
        Purpose::Stop,
        Purpose::Target,
        Purpose::Exit,
        Purpose::Flatten,
    ]
    .into_iter()
    .find(|p| p.as_str() == r.purpose)
    .ok_or_else(|| bad("the purpose", &r.purpose))?;
    let order_type = match (r.order_type.as_str(), r.limit, r.stop) {
        ("MKT", _, _) => OrderType::Market,
        ("LMT", Some(limit), _) => OrderType::Limit { limit },
        ("STP", _, Some(stop)) => OrderType::Stop { stop },
        ("STP_LMT", Some(limit), Some(stop)) => OrderType::StopLimit { stop, limit },
        _ => return Err(bad("the order type", &r.order_type)),
    };
    let tif = [TimeInForce::Day, TimeInForce::Gtc]
        .into_iter()
        .find(|t| t.as_str() == r.tif)
        .ok_or_else(|| bad("the time in force", &r.tif))?;
    let spec = OrderSpec::new(purpose, r.qty, order_type, tif)
        .map_err(|e| bad("the order itself", &format!("{e:?}")))?;
    Ok(OpenOrder {
        intent: OrderIntent {
            id: IntentId::from_u128(r.id),
            account,
            bot: Some(BotId::from_u128(bot)),
            symbol: Symbol::new(&r.symbol).map_err(|e| bad("the stock", &format!("{e:?}")))?,
            spec,
            risk_decision: RiskDecisionId::from_u128(r.id),
        },
        parent: r.parent.map(IntentId::from_u128),
        acked: matches!(r.status.as_deref(), Some("WORKING" | "PARTIALLY_FILLED")),
        filled: r.filled,
        avg_fill: r.avg_fill,
        saved: r.created,
    })
}

/// A Virtual account's ledger made again from the database's rows.
#[derive(Debug, Clone)]
pub struct Rebuilt<E: EnvKind = Virtual> {
    pub ledger: Ledger<E>,
    /// The engine's notes that were saved with the last step.
    pub kept: String,
    /// The database's id for each fill, by the ledger's name for it (its `ExecRef`).
    pub executions: BTreeMap<String, u128>,
    /// The database's id for each trade, in the ledger's order.
    pub trades: Vec<u128>,
}

fn currency(s: &str) -> Result<Currency, String> {
    match s {
        "CAD" => Ok(Currency::Cad),
        "USD" => Ok(Currency::Usd),
        other => Err(format!(
            "the books hold {other}, which is no currency of the account"
        )),
    }
}

fn exit_reason(s: &str) -> Option<ExitReason> {
    [
        ExitReason::Target,
        ExitReason::Stop,
        ExitReason::Signal,
        ExitReason::AiExit,
        ExitReason::MaxHold,
        ExitReason::Cutoff,
        ExitReason::Manual,
        ExitReason::Flatten,
        ExitReason::Risk,
    ]
    .into_iter()
    .find(|r| r.db_name() == s)
}

/// Does the account's history again from the rows since it last began, and checks the result against the same
/// rows: every cash row in order, both balances and every position. Any difference is an error, and the caller
/// begins the account again instead of trading on books it can't vouch for.
pub fn rebuild(saved: &rows::Saved, bot: u128) -> Result<Rebuilt, String> {
    let kept = saved
        .state
        .clone()
        .ok_or("the engine's own notes were never saved with these books (they are from an earlier version)")?;
    let ledger = Ledger::replay(past(saved, bot)?).map_err(|e| e.to_string())?;
    checked(ledger, saved, kept)
}

/// What the rows say happened to the account since it last began, oldest first.
pub fn past(saved: &rows::Saved, bot: u128) -> Result<Vec<Past>, String> {
    let fills: HashMap<u128, &rows::ExecutionRow> =
        saved.executions.iter().map(|x| (x.id, x)).collect();
    let conversions: HashMap<u128, &rows::FxRow> =
        saved.conversions.iter().map(|f| (f.id, f)).collect();
    let trades: HashMap<u128, &rows::TradeRow> = saved.trades.iter().map(|t| (t.id, t)).collect();

    let mut past = Vec::new();
    let (mut seen_fills, mut seen_fx) = (BTreeSet::new(), BTreeSet::new());
    for c in &saved.cash {
        let cur = currency(&c.currency)?;
        match c.entry_type.as_str() {
            "DEPOSIT" => past.push(Past::Deposit {
                currency: cur,
                amount: c.amount,
                at: c.at,
            }),
            "WITHDRAWAL" => past.push(Past::Withdrawal {
                currency: cur,
                amount: -c.amount,
                at: c.at,
            }),
            "DIVIDEND" => past.push(Past::Dividend {
                corporate_action: c
                    .corporate_action
                    .ok_or("a dividend that names no corporate action")?,
                currency: cur,
                amount: c.amount,
                at: c.at,
            }),
            "BUY" | "SELL" | "COMMISSION" => {
                let id = c
                    .execution
                    .ok_or("a fill's cash row that names no execution")?;
                if !seen_fills.insert(id) {
                    continue;
                }
                let x = fills
                    .get(&id)
                    .ok_or("a cash row whose execution isn't there")?;
                let trade = x.trade.and_then(|t| trades.get(&t));
                // The simulator's price for a fill that walked several levels has more places than the table
                // keeps, and the money that moved is what the books are made of: the price is taken from the
                // fill's own cash row, so the replay moves exactly that money.
                let price = match c.entry_type.as_str() {
                    "COMMISSION" => x.price,
                    _ if x.qty > Decimal::ZERO => c.amount.abs() / x.qty,
                    _ => x.price,
                };
                let side = match x.side.as_str() {
                    "BUY" => Side::Buy,
                    _ => Side::Sell,
                };
                let why = match side {
                    Side::Buy => Why::Entry(entry_of(trade)),
                    // Only the fill that closes the trade uses it, and that fill is the one it was written for.
                    Side::Sell => Why::Exit(
                        trade
                            .and_then(|t| t.exit_reason.as_deref())
                            .and_then(exit_reason)
                            .unwrap_or(ExitReason::Signal),
                    ),
                };
                past.push(Past::Fill(Fill {
                    exec_id: x.exec_ref.clone(),
                    intent: Some(IntentId::from_u128(x.intent)),
                    bot: Some(BotId::from_u128(bot)),
                    symbol: Symbol::new(&x.symbol).map_err(|e| format!("{}: {e:?}", x.symbol))?,
                    side,
                    qty: x.qty,
                    price,
                    commission: x.commission,
                    at: x.at,
                    session: x.at.with_timezone(&New_York).date_naive(),
                    usd_cad: x
                        .usd_cad
                        .ok_or("a fill saved without its USD.CAD rate (from an earlier version)")?,
                    why,
                }));
            }
            "FX_CONVERT" | "FX_FEE" => {
                let id =
                    c.fx.ok_or("a conversion's cash row that names no conversion")?;
                if !seen_fx.insert(id) {
                    continue;
                }
                let f = conversions
                    .get(&id)
                    .ok_or("a cash row whose conversion isn't there")?;
                past.push(Past::Conversion(conversion_of(f)?));
            }
            other => {
                return Err(format!(
                    "the books hold a {other} row, which a start can't do again"
                ));
            }
        }
    }
    Ok(past)
}

/// What a buy was made on, as far as its trade's row says it.
fn entry_of(trade: Option<&&rows::TradeRow>) -> EntryContext {
    let strategy = trade.and_then(|t| t.strategy.clone());
    EntryContext {
        strategy_version: strategy.as_ref().and_then(|(_, v)| u32::try_from(*v).ok()),
        strategy: strategy.map(|(code, _)| code),
        ai_decision: None,
        regime: trade.and_then(|t| t.regime.clone()),
        features: None,
        reason: trade.map(|t| t.entry_reason.clone()).unwrap_or_default(),
    }
}

/// The fill a BUY or SELL cash row was written for, as the ledger takes it, with `commission`.
fn fill_of(
    c: &rows::CashRow,
    x: &rows::ExecutionRow,
    trade: Option<&&rows::TradeRow>,
    bot: u128,
    commission: Decimal,
) -> Result<Fill, String> {
    // A price with more places than the table keeps, and the money that moved is what the books are made of:
    // the price is taken from the fill's own cash row, so the replay moves exactly that money.
    let price = if x.qty > Decimal::ZERO {
        c.amount.abs() / x.qty
    } else {
        x.price
    };
    let side = match x.side.as_str() {
        "BUY" => Side::Buy,
        _ => Side::Sell,
    };
    let why = match side {
        Side::Buy => Why::Entry(entry_of(trade)),
        Side::Sell => Why::Exit(
            trade
                .and_then(|t| t.exit_reason.as_deref())
                .and_then(exit_reason)
                .unwrap_or(ExitReason::Signal),
        ),
    };
    Ok(Fill {
        exec_id: x.exec_ref.clone(),
        intent: Some(IntentId::from_u128(x.intent)),
        bot: Some(BotId::from_u128(bot)),
        symbol: Symbol::new(&x.symbol).map_err(|e| format!("{}: {e:?}", x.symbol))?,
        side,
        qty: x.qty,
        price,
        commission,
        at: x.at,
        session: x.at.with_timezone(&New_York).date_naive(),
        usd_cad: x
            .usd_cad
            .ok_or("a fill saved without its USD.CAD rate (from an earlier version)")?,
        why,
    })
}

/// A saved conversion as the ledger records one.
fn conversion_of(f: &rows::FxRow) -> Result<FxConversion, String> {
    Ok(FxConversion {
        id: 0,
        from: currency(&f.from)?,
        to: currency(&f.to)?,
        from_amount: f.from_amount,
        to_amount: f.to_amount,
        rate: f.rate,
        fee: f.fee,
        fee_currency: currency(&f.fee_currency)?,
        source: [
            RateSource::IbkrQuote,
            RateSource::BocDaily,
            RateSource::BrokerFill,
        ]
        .into_iter()
        .find(|s| s.db_name() == f.rate_source)
        .ok_or("a conversion's rate source")?,
        reason: [
            FxReason::AutoForOrder,
            FxReason::Manual,
            FxReason::Sweep,
            FxReason::Broker,
        ]
        .into_iter()
        .find(|r| r.db_name() == f.reason)
        .ok_or("a conversion's reason")?,
        intent: f.intent.map(IntentId::from_u128),
        at: f.at,
    })
}

/// A broker account's ledger made again from the database's rows, each cash row in the order it was written: a
/// balance taken from the broker, a fill, and the commission that came for a fill afterwards. The result is
/// checked against the same rows as [`rebuild`] checks a Virtual account's. A broker account can't begin again
/// as a Virtual one does, so on an error the caller must not trade it.
pub fn rebuild_broker<E: BrokerEnv>(saved: &rows::Saved, bot: u128) -> Result<Rebuilt<E>, String> {
    let kept = saved
        .state
        .clone()
        .ok_or("the engine's own notes were never saved with these books")?;
    let fills: HashMap<u128, &rows::ExecutionRow> =
        saved.executions.iter().map(|x| (x.id, x)).collect();
    let trades: HashMap<u128, &rows::TradeRow> = saved.trades.iter().map(|t| (t.id, t)).collect();
    let conversions: HashMap<u128, &rows::FxRow> =
        saved.conversions.iter().map(|f| (f.id, f)).collect();
    let mut past = Vec::new();
    let mut seen = BTreeSet::new();
    let mut seen_fx = BTreeSet::new();
    for c in &saved.cash {
        let cur = currency(&c.currency)?;
        match c.entry_type.as_str() {
            "BROKER_SYNC" => past.push(BrokerPast::Sync {
                currency: cur,
                amount: c.amount,
                note: c.note.clone().unwrap_or_default(),
                at: c.at,
            }),
            "BUY" | "SELL" => {
                let id = c
                    .execution
                    .ok_or("a fill's cash row that names no execution")?;
                if !seen.insert(id) {
                    return Err("an execution with two cash rows of its own".into());
                }
                let x = fills
                    .get(&id)
                    .ok_or("a cash row whose execution isn't there")?;
                let trade = x.trade.and_then(|t| trades.get(&t));
                past.push(BrokerPast::Fill(fill_of(c, x, trade, bot, Decimal::ZERO)?));
            }
            "COMMISSION" => {
                let id = c
                    .execution
                    .ok_or("a commission's cash row that names no execution")?;
                let x = fills
                    .get(&id)
                    .ok_or("a cash row whose execution isn't there")?;
                past.push(BrokerPast::Commission {
                    exec_id: x.exec_ref.clone(),
                    usd: -c.amount,
                    at: c.at,
                });
            }
            // The cash plan's conversion (Doc 8, 8.10): its rows come one after the other, and the first
            // of them does all of it again.
            "FX_CONVERT" | "FX_FEE" => {
                let id =
                    c.fx.ok_or("a conversion's cash row that names no conversion")?;
                if !seen_fx.insert(id) {
                    continue;
                }
                let f = conversions
                    .get(&id)
                    .ok_or("a cash row whose conversion isn't there")?;
                past.push(BrokerPast::Conversion(conversion_of(f)?));
            }
            "DIVIDEND" => past.push(BrokerPast::Dividend {
                corporate_action: c
                    .corporate_action
                    .ok_or("a dividend that names no corporate action")?,
                currency: cur,
                amount: c.amount,
                at: c.at,
            }),
            other => {
                return Err(format!(
                    "the books hold a {other} row, which a start can't do again"
                ));
            }
        }
    }
    let ledger = Ledger::<E>::replay_broker(past).map_err(|e| e.to_string())?;
    checked(ledger, saved, kept)
}

/// The replay against the rows it was made from, and the ids those rows have in the database.
fn checked<E: EnvKind>(
    ledger: Ledger<E>,
    saved: &rows::Saved,
    kept: String,
) -> Result<Rebuilt<E>, String> {
    let fills: HashMap<u128, &rows::ExecutionRow> =
        saved.executions.iter().map(|x| (x.id, x)).collect();
    // The replay against the rows it was made from.
    if ledger.entries().len() != saved.cash.len() {
        return Err(format!(
            "the replay wrote {} cash rows and the books hold {}",
            ledger.entries().len(),
            saved.cash.len()
        ));
    }
    for (mine, theirs) in ledger.entries().iter().zip(&saved.cash) {
        if mine.currency.as_str() != theirs.currency
            || mine.amount != theirs.amount
            || mine.kind.db_name() != theirs.entry_type
        {
            return Err(format!(
                "cash row {}: the replay has {} {} {}, the books {} {} {}",
                mine.seq,
                mine.kind.db_name(),
                mine.amount,
                mine.currency,
                theirs.entry_type,
                theirs.amount,
                theirs.currency
            ));
        }
    }
    if let Err(problems) = ledger.check() {
        return Err(problems.join("; "));
    }
    if (ledger.cash(Currency::Cad), ledger.cash(Currency::Usd)) != (saved.cad, saved.usd) {
        return Err(format!(
            "the replay holds CAD {} and USD {}, the books CAD {} and USD {}",
            ledger.cash(Currency::Cad),
            ledger.cash(Currency::Usd),
            saved.cad,
            saved.usd
        ));
    }
    let held: BTreeMap<&str, Decimal> = ledger
        .positions()
        .iter()
        .map(|(s, p)| (s.as_str(), p.qty))
        .collect();
    let theirs: BTreeMap<&str, Decimal> = saved
        .positions
        .iter()
        .map(|p| (p.symbol.as_str(), p.qty))
        .collect();
    if held != theirs {
        return Err(format!("the replay holds {held:?}, the books {theirs:?}"));
    }
    for p in &saved.positions {
        let mine = &ledger.positions()[&Symbol::new(&p.symbol).map_err(|e| format!("{e:?}"))?];
        // The table rounds the average cost to 6 places and the cost base to 4, and each fill's rate to 8.
        if (mine.avg_cost - p.avg_cost).abs() > Decimal::new(1, 6)
            || (mine.acb_cad - p.acb_cad).abs() > Decimal::new(1, 2)
        {
            return Err(format!(
                "{}: the replay's cost is {} (CAD {}), the books' {} (CAD {})",
                p.symbol, mine.avg_cost, mine.acb_cad, p.avg_cost, p.acb_cad
            ));
        }
    }

    let executions: BTreeMap<String, u128> = saved
        .executions
        .iter()
        .map(|x| (x.exec_ref.clone(), x.id))
        .collect();
    let trade_ids = ledger
        .trades()
        .iter()
        .map(|t| {
            t.executions
                .first()
                .and_then(|x| executions.get(x))
                .and_then(|id| fills.get(id))
                .and_then(|x| x.trade)
                .ok_or_else(|| format!("the {} trade opened {} has no row", t.symbol, t.opened_at))
        })
        .collect::<Result<Vec<u128>, String>>()?;
    Ok(Rebuilt {
        ledger,
        kept,
        executions,
        trades: trade_ids,
    })
}
