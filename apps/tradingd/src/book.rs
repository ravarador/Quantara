//! The Virtual account's books on their way to the database (Stage 5, B54 part 2): after each of the engine's
//! steps, [`Books::step`] takes what the step added to the desk and the ledger and turns it into the rows of
//! `store::book`, for the day's writer to save in one transaction.
//!
//! The engine numbers its intents, fills and ledger rows from 1 at every start, so each row's id is made from the
//! run and that number: the same row gets the same id however often it is saved, and two runs never share one.

use chrono::{DateTime, Utc};
use engine::desk::Booked;
use engine::engine::{Advisor, Engine};
use engine::snapshot::CALC_VERSION;
use execution::ledger::{EntryKind, Link, Trade};
use rust_decimal::Decimal;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use store::book as rows;

/// How far the books have been read, and what was last saved of each trade.
#[derive(Debug, Clone)]
pub struct Books {
    run: [u8; 16],
    engine_version: String,
    booked: usize,
    executions: usize,
    conversions: usize,
    cash: usize,
    snapshots: usize,
    /// Per trade: how many executions it had and whether it was closed, when it was last saved.
    trades: Vec<(usize, bool)>,
    /// The engine's ids of the intents booked so far.
    sent: BTreeSet<u128>,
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
            executions: 0,
            conversions: 0,
            cash: 0,
            snapshots: 0,
            trades: Vec::new(),
            sent: BTreeSet::new(),
        }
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

    fn intent(&self, id: u128) -> u128 {
        self.id("intent", &id.to_string())
    }

    fn execution(&self, exec_id: &str) -> u128 {
        self.id("execution", exec_id)
    }

    fn fx(&self, id: u64) -> u128 {
        self.id("fx", &id.to_string())
    }

    fn trade(&self, index: usize) -> u128 {
        self.id("trade", &index.to_string())
    }

    /// `trd.Execution.ExecRef` must be unique in Virtual for good, and the simulator counts from 1 at each start.
    fn exec_ref(&self, exec_id: &str) -> String {
        let run: String = self.run[..4].iter().map(|b| format!("{b:02x}")).collect();
        match exec_id.strip_prefix("SIM-") {
            Some(n) => format!("SIM-{run}-{n}"),
            None => format!("SIM-{run}-{exec_id}"),
        }
    }

    /// What the engine added since the last call. Empty when nothing was.
    pub fn step<A: Advisor>(&mut self, e: &Engine<A>) -> rows::Step {
        let desk = e.desk();
        let ledger = desk.ledger();
        let mut step = rows::Step::default();

        for b in &desk.booked()[self.booked..] {
            match b {
                Booked::Risk(r) => step.risks.push(rows::Risk {
                    id: self.intent(r.id),
                    symbol: r.symbol.as_str().to_string(),
                    is_entry: r.is_entry,
                    requested: r.requested,
                    approved: r.approved,
                    failed_rule: r.failed_rule.map(str::to_string),
                    checks_json: r.checks_json.clone(),
                    engine_version: self.engine_version.clone(),
                    at: r.at,
                }),
                Booked::Intent(i) => {
                    self.sent.insert(i.intent.id.as_u128());
                    let spec = &i.intent.spec;
                    step.intents.push(rows::Intent {
                        id: self.intent(i.intent.id.as_u128()),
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
                        at: i.at,
                    });
                }
            }
        }
        self.booked = desk.booked().len();

        let fills = ledger.executions();
        for x in &fills[self.executions..] {
            // The desk's fills always come from one of its own intents; one that didn't has no row to point at.
            let Some(intent) = x.intent.filter(|i| self.sent.contains(&i.as_u128())) else {
                continue;
            };
            step.executions.push(rows::Execution {
                id: self.execution(&x.exec_id),
                exec_ref: self.exec_ref(&x.exec_id),
                intent: self.intent(intent.as_u128()),
                symbol: x.symbol.as_str().to_string(),
                side: x.side.as_str(),
                qty: x.qty,
                price: x.price,
                commission: x.commission,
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
            debug_assert!(c.kind != EntryKind::BrokerSync, "Virtual has no broker");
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
            let now = (t.executions.len(), t.closed.is_some());
            if self.trades.get(i) == Some(&now) {
                continue;
            }
            step.trades.push(self.trade_row(i, t));
            if i < self.trades.len() {
                self.trades[i] = now;
            } else {
                self.trades.push(now);
            }
        }

        if filled {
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

        for s in &e.snapshots()[self.snapshots..] {
            step.snapshots.push(rows::Snapshot {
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
            });
        }
        self.snapshots = e.snapshots().len();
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
            strategy: t.context.strategy.clone(),
            regime: t.context.regime.clone(),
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
