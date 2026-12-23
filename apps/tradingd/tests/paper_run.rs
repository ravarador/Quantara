//! The Paper day inside the trading service ([`tradingd::paper`]; the Paper desk stage, part 4), on Tuesday
//! 1 December 2026 with Tokio's time paused. IBKR is the stand-in of the engine's tests, the database is memory,
//! and the test plays the Virtual day's part: the prices, the rate and the health of what both days share.
//!
//! On these prices the opening-range strategy buys AAPL in the first quarter hour and its stop sells the shares
//! before noon. Nothing here can reach IBKR.

#[path = "../../../crates/engine/tests/standin/mod.rs"]
mod standin;

use api::recon::{Ask, DeskLink, DeskState};
use broker_ibkr::adapter::SaveOrderId;
use broker_ibkr::gateway::Update;
use calendar::earnings::Release;
use chrono::{DateTime, Duration as Span, NaiveDate, TimeZone, Utc};
use chrono_tz::America::New_York;
use domain::{Bar, Live, MarketEvent, Paper, PriceLabel, Symbol};
use engine::desk::Booked;
use engine::driver::Input;
use engine::engine::{Answer, Call, Failure};
use engine::universe::{Approval, CorporateAction};
use engine::venue::Journal;
use ops::halts::HaltSet;
use ops::health::{Check, Env as HealthEnv, Status};
use ports::{DailyBar, DailyHistory, FeedError};
use risk::Limits;
use rust_decimal::Decimal;
use standin::Ibkr;
use standin::support::PAPER_ACCOUNT;
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use store::book::{self as rows, Step};
use store::broker_order::Before;
use store::recon::{OpenDiff, RunRow};
use store::shadow::ShadowRow;
use tokio::sync::{mpsc, watch};
use tradingd::book::before_sending;
use tradingd::day::{self, AuditRow, BookError, History, Notifier, Reads, Setup, Shared, Watched};
use tradingd::paper::{self, DayEnv, Deps, Loaded, Marked, OrderGateway, PaperEngine, PaperStore};

const ACCOUNT: u128 = 0xA2;
const BOT: u128 = 0xB2;
const VERSION: &str = "tradingd test";

type Ai = Box<dyn FnMut(&Call) -> Result<Answer, Failure> + Send>;
type Ran<E = Paper> = Option<PaperEngine<Ai, Arc<Ibkr>, E>>;

fn d(x: &str) -> Decimal {
    Decimal::from_str(x).unwrap()
}

fn aapl() -> Symbol {
    Symbol::new("AAPL").unwrap()
}

fn date() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, 1).unwrap()
}

fn et(h: u32, m: u32) -> DateTime<Utc> {
    New_York
        .from_local_datetime(&date().and_hms_opt(h, m, 0).unwrap())
        .unwrap()
        .with_timezone(&Utc)
}

/// The AI of the engine's traded day: the morning call gives every stock the opening-range strategy.
fn orb_every_morning<E: DayEnv>() -> Ai {
    use serde_json::{Value, json};
    Box::new(|call: &Call| {
        // Paper may choose the longer hold, as Virtual may. Live keeps the list it had.
        let paper = E::ENV == domain::Env::Paper;
        assert_eq!(call.system.contains("TREND_PULLBACK_V2"), paper);
        assert_eq!(call.system.contains("BREAKOUT_SWING_V1"), !paper);
        let stocks = engine::prompt::symbols_in(&call.user, "stocks");
        let held = engine::prompt::symbols_in(&call.user, "positions");
        let mut answer = json!({ "summary": "Scripted answer." });
        match call.purpose.db_name() {
            "MORNING" => {
                let a: Vec<Value> = stocks
                    .iter()
                    .map(|s| {
                        json!({"symbol": s, "strategy": "ORB_V1", "params": [
                            {"name": "range_minutes", "value": 5}, {"name": "rel_volume", "value": 1.0},
                            {"name": "deadline_minute", "value": 270}, {"name": "max_stop_pct", "value": 3.0}],
                            "confidence": 0.7, "explanation": "opening range on volume"})
                    })
                    .collect();
                if !stocks.is_empty() {
                    answer["assignments"] = Value::Array(a);
                }
                if !held.is_empty() {
                    answer["positions"] = json!([]);
                }
            }
            "HOURLY" | "EVENT" => {
                if !stocks.is_empty() {
                    answer["assignments"] = json!([]);
                }
                if !held.is_empty() {
                    answer["positions"] = json!([]);
                }
            }
            "HOLD_EXIT" => {
                let p: Vec<Value> = held
                    .iter()
                    .map(|s| json!({"symbol": s, "action": "HOLD", "confidence": 0.6, "explanation": "fine"}))
                    .collect();
                answer["positions"] = Value::Array(p);
            }
            _ => {
                answer = json!({"summary": "A scripted review.", "strategy_notes": [], "suggestions": []});
            }
        }
        Ok(Answer::new(answer.to_string(), d("0.02")))
    })
}

/// What the market does to the orders IBKR holds, at the quote `bid`/`ask`: a buy limit at or over the ask fills, a
/// sell limit at or under the bid fills, and a stop at or over the bid sells there.
fn market(ibkr: &Ibkr, bid: Decimal, ask: Decimal) -> usize {
    use ibapi::orders::Action;
    /// (order id, buy, limit, stop, shares left)
    type Live = (i32, bool, Option<f64>, Option<f64>, f64);
    let live: Vec<Live> = ibkr.with(|b| {
        b.orders
            .iter()
            .filter(|(_, o)| o.transmitted && o.live())
            .map(|(id, o)| {
                (
                    *id,
                    o.order.action == Action::Buy,
                    o.order.limit_price,
                    o.order.aux_price,
                    o.left(),
                )
            })
            .collect()
    });
    let mut fills = 0;
    for (id, buy, limit, stop, left) in live {
        let hit = match (buy, limit, stop) {
            (true, Some(l), _) => standin::dec(l) >= ask,
            (false, Some(l), _) => standin::dec(l) <= bid,
            (false, None, Some(s)) => standin::dec(s) >= bid,
            _ => false,
        };
        if hit && ibkr.fill_at(id, left, None).is_some() {
            fills += 1;
        }
    }
    fills
}

// ---- The database, in memory ----------------------------------------------------------------------------------

#[derive(Default)]
struct Rows {
    /// The Paper account has a bot: a promotion made one.
    has_bot: bool,
    /// The limits in Settings, when a test changes them.
    limits: Option<Limits>,
    /// Every step saved, the ones written before an order was sent among them, in the order they were saved.
    book: Vec<Step>,
    /// How many of `book` came from the journal, before an order left.
    journaled: usize,
    /// Each order number saved, with how many orders had arrived at IBKR by then.
    numbers: Vec<(u128, i32, usize)>,
    runs: Vec<RunRow>,
    shadow: Vec<ShadowRow>,
    audit: Vec<AuditRow>,
    calls: BTreeMap<u128, store::ai::CallRow>,
    events: Vec<(String, String)>,
    statuses: Vec<String>,
    /// Reads and writes fail until this time.
    away_until: Option<DateTime<Utc>>,
    /// The database refuses every check's row for itself.
    refuses_runs: bool,
    /// The position rows a start reads don't match the fills.
    wrong_positions: bool,
    /// What was tried while the database was away.
    failed: Vec<&'static str>,
    /// The differences nobody has resolved, as the reconciliation screen leaves them.
    open_diffs: Vec<OpenDiff>,
    /// The shares you marked as yours.
    yours: BTreeMap<String, Decimal>,
    /// The cash plan's Settings amount, in USD.
    cash_plan: Decimal,
    /// When the day started on the account before (Live counts its sessions from them).
    day_starts: Vec<DateTime<Utc>>,
    /// AAPL's approval was for an earlier day.
    approval_ended: bool,
}

struct Memory {
    now: day::Now,
    rows: Arc<Mutex<Rows>>,
    ibkr: Arc<Ibkr>,
}

impl Memory {
    fn up(&self, what: &'static str) -> Result<std::sync::MutexGuard<'_, Rows>, String> {
        let mut rows = self.rows.lock().unwrap();
        if rows.away_until.is_some_and(|t| (self.now)() < t) {
            rows.failed.push(what);
            return Err("TCP: the connection was forcibly closed".into());
        }
        Ok(rows)
    }
}

/// SQL Server's `trd.OrderState.Status` after an event of this type, as `store::book` sets it.
fn status_after(event_type: &str) -> Option<&'static str> {
    match event_type {
        "SUBMIT_REQUESTED" => Some("PENDING_SUBMIT"),
        "ACKNOWLEDGED" => Some("WORKING"),
        "PARTIALLY_FILLED" => Some("PARTIALLY_FILLED"),
        "FILLED" => Some("FILLED"),
        "CANCELLED" => Some("CANCELLED"),
        "REJECTED" => Some("REJECTED"),
        _ => None,
    }
}

const OPEN: [&str; 5] = [
    "PENDING_SUBMIT",
    "SUBMITTED",
    "WORKING",
    "PARTIALLY_FILLED",
    "UNKNOWN",
];

/// Each intent once, oldest first, with its state as the database would hold it: (intent, status, filled, average).
type State = (Option<String>, Decimal, Option<Decimal>);

fn orders_of(book: &[Step]) -> Vec<(rows::Intent, State)> {
    let mut intents: Vec<rows::Intent> = Vec::new();
    for i in book.iter().flat_map(|s| &s.intents) {
        if !intents.iter().any(|x| x.id == i.id) {
            intents.push(i.clone());
        }
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut states: BTreeMap<u128, State> = BTreeMap::new();
    for e in book.iter().flat_map(|s| &s.events) {
        if !seen.insert(e.id) {
            continue;
        }
        let was = states.get(&e.intent).and_then(|s| s.0.clone());
        let status = status_after(e.event_type)
            .map(str::to_string)
            .or(was)
            .unwrap_or_else(|| "UNKNOWN".to_string());
        states.insert(e.intent, (Some(status), e.filled, e.avg_fill_price));
    }
    intents
        .into_iter()
        .map(|i| {
            let s = states
                .get(&i.id)
                .cloned()
                .unwrap_or((None, Decimal::ZERO, None));
            (i, s)
        })
        .collect()
}

fn is_open(status: &Option<String>) -> bool {
    status.as_deref().is_none_or(|s| OPEN.contains(&s))
}

/// The books as `store::book::load_in` and `open_orders` would give them back from the rows of every step.
fn loaded_of(r: &Rows) -> Loaded {
    use rows::{CashRow, ExecutionRow, FxRow, OpenOrderRow, PositionRow, Saved, TradeRow};
    let book = &r.book;
    let mut saved = Saved::default();
    let mut trades: Vec<&rows::Trade> = Vec::new();
    for t in book.iter().flat_map(|s| &s.trades) {
        trades.retain(|x| x.id != t.id);
        trades.push(t);
    }
    let late: BTreeMap<u128, Decimal> = book
        .iter()
        .flat_map(|s| &s.commissions)
        .map(|c| (c.execution, c.amount))
        .collect();
    for step in book {
        for c in &step.cash {
            match c.currency {
                "CAD" => saved.cad += c.amount,
                _ => saved.usd += c.amount,
            }
            saved.cash.push(CashRow {
                currency: c.currency.into(),
                amount: c.amount,
                entry_type: c.entry_type.into(),
                execution: c.execution,
                fx: c.fx,
                corporate_action: c.corporate_action,
                note: c.note.clone(),
                at: c.at,
            });
        }
        for x in &step.executions {
            saved.executions.push(ExecutionRow {
                id: x.id,
                exec_ref: x.exec_ref.clone(),
                intent: x.intent,
                symbol: x.symbol.clone(),
                side: x.side.into(),
                qty: x.qty,
                price: x.price,
                commission: late.get(&x.id).copied().unwrap_or(x.commission),
                usd_cad: Some(x.usd_cad),
                at: x.at,
                trade: trades
                    .iter()
                    .find(|t| t.executions.contains(&x.id))
                    .map(|t| t.id),
            });
        }
        for f in &step.conversions {
            saved.conversions.push(FxRow {
                id: f.id,
                from: f.from.into(),
                to: f.to.into(),
                from_amount: f.from_amount,
                to_amount: f.to_amount,
                rate: f.rate,
                rate_source: f.rate_source.into(),
                fee: f.fee,
                fee_currency: f.fee_currency.into(),
                reason: f.reason.into(),
                intent: f.intent,
                at: f.at,
            });
        }
        if let Some(p) = &step.positions {
            saved.positions = p
                .iter()
                .map(|p| PositionRow {
                    symbol: p.symbol.clone(),
                    qty: p.qty,
                    avg_cost: p.avg_cost,
                    acb_cad: p.acb_cad,
                })
                .collect();
        }
        if let Some(state) = &step.state {
            saved.state = Some(state.clone());
        }
    }
    saved.trades = trades
        .iter()
        .map(|t| TradeRow {
            id: t.id,
            strategy: t.strategy.clone(),
            regime: t.regime.clone(),
            entry_reason: t.entry_reason.clone(),
            exit_reason: t.closed.as_ref().map(|c| c.exit_reason.to_string()),
        })
        .collect();
    if r.wrong_positions {
        for p in &mut saved.positions {
            p.qty += Decimal::ONE;
        }
    }
    let orders = orders_of(book);
    let open = orders
        .iter()
        .filter(|(_, s)| is_open(&s.0))
        .map(|(i, s)| OpenOrderRow {
            id: i.id,
            symbol: i.symbol.clone(),
            purpose: i.purpose.into(),
            qty: i.qty,
            order_type: i.order_type.into(),
            limit: i.limit,
            stop: i.stop,
            tif: i.tif.into(),
            parent: i.parent,
            status: s.0.clone(),
            filled: s.1,
            avg_fill: s.2,
            created: i.at,
        })
        .collect();
    let numbers = Before {
        last: r.numbers.iter().map(|n| n.1).max(),
        open: r
            .numbers
            .iter()
            .filter(|n| {
                orders
                    .iter()
                    .find(|(i, _)| i.id == n.0)
                    .is_none_or(|(_, s)| is_open(&s.0))
            })
            .map(|n| n.0)
            .collect(),
    };
    Loaded {
        saved,
        open,
        numbers,
        diffs: r.open_diffs.clone(),
        yours: r.yours.clone(),
    }
}

/// An order written down before it is sent, as `tradingd::book::SqlJournal` writes it.
struct MemJournal {
    now: day::Now,
    rows: Arc<Mutex<Rows>>,
}

impl<E: domain::BrokerEnv> Journal<E> for MemJournal {
    fn commit<'a>(
        &'a mut self,
        booked: &'a [Booked<E>],
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>> {
        Box::pin(async move {
            let step = before_sending(booked, VERSION);
            if step.is_empty() {
                return Ok(());
            }
            let mut rows = self.rows.lock().unwrap();
            if rows.away_until.is_some_and(|t| (self.now)() < t) {
                rows.failed.push("journal");
                return Err("TCP: the connection was forcibly closed".into());
            }
            rows.book.push(step);
            rows.journaled += 1;
            Ok(())
        })
    }
}

/// `sessions` sessions of an orderly uptrend before the day.
fn trend(sessions: u32) -> Vec<(NaiveDate, Bar)> {
    let sessions = i64::from(sessions);
    let cal = calendar::Calendar::nyse();
    let mut days = Vec::new();
    let mut day = date();
    while (days.len() as i64) < sessions {
        day = day::previous_session(&cal, day).unwrap();
        days.push(day);
    }
    days.reverse();
    days.into_iter()
        .enumerate()
        .map(|(i, date)| {
            let close = d("150") * (Decimal::ONE - Decimal::new(sessions - i as i64, 3));
            let start = cal.day(date).unwrap().session().unwrap().open;
            (
                date,
                Bar {
                    symbol: aapl(),
                    start,
                    seconds: 23_400,
                    open: close - d("0.20"),
                    high: close + d("0.50"),
                    low: close - d("1.00"),
                    close,
                    volume: Decimal::from(3_900_000),
                    label: PriceLabel::Historical,
                },
            )
        })
        .collect()
}

/// A broker account's usual limits, with the longest hold raised as Trend Pullback's second version needs. Without
/// that you are told each morning that it can't buy.
fn limits() -> Limits {
    Limits {
        max_holding_days: 60,
        ..Limits::broker_defaults(Decimal::from(140_000))
    }
}

impl Reads for Memory {
    async fn universe(&self, _bot: u128, _day: NaiveDate) -> Result<Vec<Watched>, String> {
        if self.up("universe")?.approval_ended {
            return Ok(Vec::new());
        }
        Ok(vec![Watched {
            approval: Approval::standing(aapl()),
            instrument_id: 1,
        }])
    }
    /// The positions of the last step that saved them.
    async fn held(&self, _account: u128, _bot: u128) -> Result<BTreeMap<Symbol, u128>, String> {
        let rows = self.up("held")?;
        let last = rows.book.iter().rev().find_map(|s| s.positions.as_ref());
        Ok(last
            .into_iter()
            .flatten()
            .map(|p| (Symbol::new(&p.symbol).unwrap(), 1))
            .collect())
    }
    async fn limits(&self, _account: u128) -> Result<Option<Limits>, String> {
        let rows = self.up("limits")?;
        Ok(Some(rows.limits.clone().unwrap_or_else(limits)))
    }
    async fn earnings(
        &self,
        _instruments: &[u128],
        _from: NaiveDate,
    ) -> Result<BTreeMap<u128, Vec<Release>>, String> {
        drop(self.up("earnings")?);
        Ok(BTreeMap::new())
    }
    async fn actions(&self, _from: NaiveDate) -> Result<Vec<CorporateAction>, String> {
        drop(self.up("actions")?);
        Ok(Vec::new())
    }
    async fn market_funds(&self) -> Result<Vec<(Symbol, u128)>, String> {
        drop(self.up("market_funds")?);
        let [spy, qqq] = engine::regime::FUNDS.map(|f| Symbol::new(f).unwrap());
        Ok(vec![(spy, 2), (qqq, 3)])
    }
    async fn history(
        &self,
        _symbol: &Symbol,
        _instrument: u128,
        _before: NaiveDate,
        sessions: u32,
    ) -> Result<History, String> {
        drop(self.up("history")?);
        Ok(History {
            daily: trend(sessions),
            volumes: vec![vec![Decimal::from(10_000); 390]; 60],
            minutes_missing: Vec::new(),
        })
    }
    async fn keep_daily_bars(&self, _instrument: u128, _bars: &[DailyBar]) -> Result<(), String> {
        Ok(())
    }
}

impl<E: DayEnv> PaperStore<E> for Memory {
    type Journal = MemJournal;

    async fn setup(&self, _now: DateTime<Utc>) -> Result<Option<Setup>, String> {
        let rows = self.up("setup")?;
        Ok(rows.has_bot.then(|| Setup {
            account_id: ACCOUNT,
            bot_id: BOT,
            starting_cad: Decimal::ZERO,
            limits: limits(),
            budget: ai::budget::BudgetPolicy::new(d("50"), 50, 80).unwrap(),
            spent_this_month_usd: Decimal::ZERO,
        }))
    }

    async fn load(&self, _account: u128) -> Result<Loaded, String> {
        let rows = self.up("load")?;
        Ok(loaded_of(&rows))
    }

    async fn marked(&self, _account: u128) -> Result<Marked, String> {
        let rows = self.up("marked")?;
        Ok(Marked {
            diffs: rows.open_diffs.clone(),
            yours: rows.yours.clone(),
        })
    }

    async fn cash_plan(&self) -> Result<Decimal, String> {
        Ok(self.up("cash plan")?.cash_plan)
    }

    fn journal(&self, _account: u128, _bot: u128) -> MemJournal {
        MemJournal {
            now: self.now.clone(),
            rows: self.rows.clone(),
        }
    }

    fn order_ids(&self) -> SaveOrderId {
        let (rows, ibkr) = (self.rows.clone(), self.ibkr.clone());
        Box::new(move |intent, order_id| {
            let arrived = ibkr.with(|b| b.arrived.len());
            rows.lock()
                .unwrap()
                .numbers
                .push((intent.as_u128(), order_id, arrived));
            Ok(())
        })
    }

    async fn save_book(&self, _account: u128, _bot: u128, step: &Step) -> Result<(), BookError> {
        self.up("book")
            .map_err(BookError::Away)?
            .book
            .push(step.clone());
        Ok(())
    }

    async fn save_run(&self, run: &RunRow) -> Result<(), BookError> {
        let mut rows = self.up("run").map_err(BookError::Away)?;
        if rows.refuses_runs {
            return Err(BookError::Refused(
                "a CHECK constraint refused the row".into(),
            ));
        }
        rows.runs.push(run.clone());
        // Each difference stays open until the reconciliation screen resolves it.
        for d in &run.diffs {
            rows.open_diffs.push(OpenDiff {
                diff_id: d.diff_id,
                run_id: run.run_id,
                trigger: run.trigger.clone(),
                found_utc: run.started_utc,
                kind: d.kind.clone(),
                symbol: d.symbol.clone(),
                expected: d.expected.clone(),
                actual: d.actual.clone(),
            });
        }
        Ok(())
    }

    async fn save_shadow(&self, row: &ShadowRow) -> Result<(), BookError> {
        self.up("shadow")
            .map_err(BookError::Away)?
            .shadow
            .push(row.clone());
        Ok(())
    }

    async fn save_audit(&self, row: &AuditRow) -> Result<(), BookError> {
        self.up("audit")
            .map_err(BookError::Away)?
            .audit
            .push(row.clone());
        Ok(())
    }

    async fn save_call(&self, row: &store::ai::CallRow) -> Result<(), String> {
        self.up("call")?.calls.insert(row.call_id, row.clone());
        Ok(())
    }

    async fn record_event(&self, event: &str, details: &str) -> Result<(), String> {
        self.up("event")?
            .events
            .push((event.into(), details.into()));
        Ok(())
    }

    async fn bot_status(&self, _bot: u128, status: &str) -> Result<(), String> {
        self.up("bot status")?.statuses.push(status.into());
        Ok(())
    }

    async fn day_starts(&self, _account: u128) -> Result<Vec<DateTime<Utc>>, String> {
        Ok(self.up("day starts")?.day_starts.clone())
    }
}

// ---- IB Gateway's order session, the dashboard and the Virtual day's part ----------------------------------------

/// The stand-in's order session: refused until `up_from`, and gone for good each time `lost` is sent.
struct Orders {
    ibkr: Arc<Ibkr>,
    now: day::Now,
    up_from: Mutex<DateTime<Utc>>,
    connects: Mutex<Vec<(DateTime<Utc>, bool)>>,
    lost: watch::Sender<u32>,
}

impl Orders {
    fn new(ibkr: &Arc<Ibkr>, now: &day::Now, up_from: DateTime<Utc>) -> Arc<Orders> {
        Arc::new(Orders {
            ibkr: ibkr.clone(),
            now: now.clone(),
            up_from: Mutex::new(up_from),
            connects: Mutex::new(Vec::new()),
            lost: watch::channel(0).0,
        })
    }

    /// ibapi gives up on the connection: nothing IBKR says is heard any more, and IB Gateway takes no new
    /// connection until `back`.
    fn lose(&self, back: DateTime<Utc>) {
        self.ibkr.with(|b| b.hearing = false);
        *self.up_from.lock().unwrap() = back;
        self.lost.send_modify(|n| *n += 1);
    }
}

impl OrderGateway for Orders {
    type Gw = Arc<Ibkr>;

    async fn connect(&self) -> Result<(Arc<Ibkr>, mpsc::Receiver<Update>), String> {
        let t = (self.now)();
        let up = t >= *self.up_from.lock().unwrap();
        self.connects.lock().unwrap().push((t, up));
        if !up {
            return Err("connection refused".into());
        }
        let (tx, rx) = mpsc::channel(4096);
        self.ibkr.with(|b| {
            b.stream = Some(tx);
            b.hearing = true;
        });
        Ok((self.ibkr.clone(), rx))
    }

    async fn ended(&self, _gw: &Arc<Ibkr>) -> String {
        let mut lost = self.lost.subscribe();
        let _ = lost.changed().await;
        "ibapi gave up reconnecting after 20 attempts".into()
    }
}

/// The dashboard: every alert with its environment, and every health report.
struct Board {
    now: day::Now,
    events: Mutex<Vec<(Option<HealthEnv>, String, String)>>,
    health: Mutex<Vec<(DateTime<Utc>, Check, Status)>>,
}

impl Notifier for Board {
    fn event(&self, key: &str, message: &str) {
        self.events
            .lock()
            .unwrap()
            .push((None, key.into(), message.into()));
    }
    fn event_for(&self, env: HealthEnv, key: &str, message: &str) {
        self.events
            .lock()
            .unwrap()
            .push((Some(env), key.into(), message.into()));
    }
    fn health(&self, check: Check, status: Status) {
        self.health
            .lock()
            .unwrap()
            .push(((self.now)(), check, status));
    }
}

impl Board {
    fn of(&self, check: Check) -> Vec<(DateTime<Utc>, Status)> {
        self.health
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, c, _)| *c == check)
            .map(|(t, _, s)| (*t, s.clone()))
            .collect()
    }
}

/// The market data session is never asked: the database has every stock's history.
struct NoFeed;

impl DailyHistory for NoFeed {
    async fn daily_bars(
        &self,
        symbol: &Symbol,
        _sessions: u32,
    ) -> Result<Vec<DailyBar>, FeedError> {
        Err(FeedError(format!("no history for {symbol}")))
    }
}

impl ports::HistorySource for NoFeed {
    async fn minute_bars(
        &self,
        symbol: &Symbol,
        _from: DateTime<Utc>,
        _to: DateTime<Utc>,
    ) -> Result<Vec<Bar>, FeedError> {
        Err(FeedError(format!("no minutes for {symbol}")))
    }
}

/// AAPL's session, as the engine's traded day has it, beside the market's funds.
fn session_events() -> Vec<MarketEvent> {
    let mut spec = testkit::SymbolSpec::new("AAPL", 14_940);
    spec.volatility_bp = 12;
    let [spy, qqq] = engine::regime::FUNDS.map(|f| testkit::SymbolSpec::new(f, 15_010));
    testkit::DaySpec {
        open: et(9, 30),
        close: et(16, 0),
        bar_seconds: 60,
        seed: 7,
        symbols: vec![spec, spy, qqq],
    }
    .build()
    .events
}

/// Everything around one Paper day.
struct World {
    now: day::Now,
    ibkr: Arc<Ibkr>,
    rows: Arc<Mutex<Rows>>,
    memory: Arc<Memory>,
    orders: Arc<Orders>,
    board: Arc<Board>,
    settings: day::DaySettings,
    /// Orders the market filled at IBKR.
    fills: Arc<Mutex<usize>>,
    /// The Virtual day's tasks.
    shared: Vec<tokio::task::JoinHandle<()>>,
    /// The reconciliation screen's link.
    desk: DeskLink,
    /// What the Virtual day's wide search found.
    ranking: watch::Sender<day::Ranking>,
}

/// One run of the Paper day, or of the Live one.
struct Run<E: DayEnv = Paper> {
    task: tokio::task::JoinHandle<Ran<E>>,
    stop: watch::Sender<bool>,
    halts: watch::Sender<HaltSet>,
    lines: watch::Receiver<Vec<Symbol>>,
}

impl World {
    /// 7:55 in New York, with a Paper account that has a bot and an IB Gateway that is up.
    fn new() -> World {
        World::on(Ibkr::new())
    }

    /// The same with a live account at the live IB Gateway (Stage 5, B80).
    fn live() -> World {
        World::on(Ibkr::live())
    }

    fn on(ibkr: Arc<Ibkr>) -> World {
        let start = tokio::time::Instant::now();
        let t0 = et(7, 55);
        let now: day::Now =
            Arc::new(move || t0 + Span::from_std(tokio::time::Instant::now() - start).unwrap());
        let rows = Arc::new(Mutex::new(Rows {
            has_bot: true,
            ..Rows::default()
        }));
        World {
            memory: Arc::new(Memory {
                now: now.clone(),
                rows: rows.clone(),
                ibkr: ibkr.clone(),
            }),
            orders: Orders::new(&ibkr, &now, t0),
            board: Arc::new(Board {
                now: now.clone(),
                events: Mutex::new(Vec::new()),
                health: Mutex::new(Vec::new()),
            }),
            settings: day::DaySettings::default(),
            fills: Arc::default(),
            shared: Vec::new(),
            desk: DeskLink::default(),
            ranking: watch::channel(None).0,
            now,
            ibkr,
            rows,
        }
    }

    /// Starts the Paper day with what a Virtual day beside it would share: the health of the database, the
    /// market data session, the clock and the disk every 2 seconds with the rate, and AAPL's prices from now on.
    fn start(&mut self) -> Run {
        self.start_as::<Paper>(PAPER_ACCOUNT, None)
    }

    /// The Live day, with Live's arming as the API holds it.
    fn start_live(&mut self, arming: watch::Receiver<ops::arming::Arming>) -> Run<Live> {
        self.start_as::<Live>(standin::LIVE_ACCOUNT, Some(arming))
    }

    fn start_as<E: DayEnv>(
        &mut self,
        code: &str,
        arming: Option<watch::Receiver<ops::arming::Arming>>,
    ) -> Run<E> {
        let (in_tx, in_rx) = mpsc::channel::<Input>(day::INPUT_QUEUE);
        let (lines_tx, lines) = watch::channel(Vec::new());
        let (_feed_tx, feed) = watch::channel::<Option<Arc<NoFeed>>>(None);
        let (stop, stop_rx) = watch::channel(false);
        let (halts, halts_rx) = watch::channel(HaltSet::new());
        let health = {
            let tx = in_tx.clone();
            tokio::spawn(async move {
                loop {
                    for i in [
                        Input::Report(Check::Database, Status::Healthy),
                        Input::Report(Check::MarketData, Status::Healthy),
                        Input::Skew(15),
                        Input::Disk(d("48.0")),
                        Input::Fx {
                            mid: d("1.4000"),
                            ask: d("1.4005"),
                        },
                    ] {
                        if tx.send(i).await.is_err() {
                            return;
                        }
                    }
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                }
            })
        };
        let prices = {
            let (tx, now, ibkr, fills) = (
                in_tx.clone(),
                self.now.clone(),
                self.ibkr.clone(),
                self.fills.clone(),
            );
            tokio::spawn(async move {
                let from = now();
                for e in session_events() {
                    let at = match &e {
                        MarketEvent::Bar(b) => b.end(),
                        MarketEvent::Quote(q) => q.at,
                        _ => continue,
                    };
                    if at < from {
                        continue;
                    }
                    let wait = at - now();
                    if wait > Span::zero() {
                        tokio::time::sleep(wait.to_std().unwrap()).await;
                    }
                    let sent = match e {
                        MarketEvent::Bar(mut b) => {
                            b.label = PriceLabel::Live;
                            tx.send(Input::Bar(b)).await
                        }
                        MarketEvent::Quote(mut q) => {
                            q.label = PriceLabel::Live;
                            let (bid, ask, traded) = (q.bid, q.ask, q.symbol == aapl());
                            let sent = tx.send(Input::Quote(q)).await;
                            if !traded {
                                continue;
                            }
                            // The market trades at this quote against what IBKR holds a moment later, an
                            // order the engine sent on seeing it among them.
                            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                            *fills.lock().unwrap() += market(&ibkr, bid, ask);
                            sent
                        }
                        _ => Ok(()),
                    };
                    if sent.is_err() {
                        return;
                    }
                }
            })
        };
        self.shared.push(health);
        self.shared.push(prices);
        let deps = Deps {
            store: self.memory.clone(),
            orders: self.orders.clone(),
            notify: self.board.clone(),
            halts: halts_rx,
            now: self.now.clone(),
            settings: self.settings.clone(),
            account_code: code.to_string(),
            desk: self.desk.clone(),
            arming,
        };
        let shared = Shared {
            inputs: in_rx,
            own: in_tx,
            lines: lines_tx,
            feed,
            ranking: self.ranking.subscribe(),
            stop: stop_rx,
        };
        Run {
            task: tokio::spawn(paper::run::<E, _, _, _, _, _>(
                deps,
                orb_every_morning::<E>(),
                shared,
            )),
            stop,
            halts,
            lines,
        }
    }

    async fn until(&self, t: DateTime<Utc>) {
        let wait = t - (self.now)();
        if wait > Span::zero() {
            tokio::time::sleep(wait.to_std().unwrap()).await;
        }
    }

    /// The service stops: the Paper day, and the Virtual day's part with it.
    async fn stop<E: DayEnv>(&mut self, run: Run<E>) -> Ran<E> {
        run.stop.send(true).unwrap();
        let ran = run.task.await.unwrap();
        for t in self.shared.drain(..) {
            t.abort();
        }
        ran
    }

    fn alerts(&self) -> Vec<(Option<HealthEnv>, String, String)> {
        self.board.events.lock().unwrap().clone()
    }
}

fn sum(book: &[Step], ccy: &str) -> Decimal {
    book.iter()
        .flat_map(|s| &s.cash)
        .filter(|c| c.currency == ccy)
        .map(|c| c.amount)
        .sum()
}

// ---- The tests ------------------------------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn a_paper_day_trades_through_ibkr_and_everything_it_did_is_saved() {
    if std::env::var("DAY_LOG").is_ok() {
        let _ = tracing_subscriber::fmt().with_test_writer().try_init();
    }
    let mut w = World::new();
    let run = w.start();
    w.until(et(17, 30)).await;
    // The lines the Paper bot's approvals need, for the shared market data session.
    assert!(run.lines.borrow().contains(&aapl()));
    let asked = (w.now)();
    let engine = w.stop(run).await.expect("the Paper day ran");
    assert!((w.now)() - asked <= Span::seconds(30));

    // The engine: one trade, bought on the opening range and sold by its stop, all of it at IBKR.
    let ledger = engine.desk().ledger();
    assert_eq!(
        ledger.trades().len(),
        1,
        "audit {:?}, arrived {}, alerts {:?}, held by {:?}, calls {:?}",
        engine
            .audit()
            .rows()
            .iter()
            .fold(BTreeMap::<String, usize>::new(), |mut m, r| {
                *m.entry(r.event.action.clone()).or_default() += 1;
                m
            }),
        w.ibkr.with(|b| b.arrived.len()),
        engine.alerts(),
        engine.held_by(),
        engine
            .calls()
            .iter()
            .map(|c| (c.purpose.db_name(), c.outcome))
            .collect::<Vec<_>>()
    );
    let trade = &ledger.trades()[0];
    let closed = trade.closed.as_ref().expect("the trade closed");
    assert_eq!(closed.reason, execution::ledger::ExitReason::Stop);
    assert!(trade.bought_qty > Decimal::ZERO && trade.bought_qty == trade.sold_qty);
    assert!(ledger.positions().is_empty() && ledger.check().is_ok());
    assert_eq!(*w.fills.lock().unwrap(), 2, "an entry and a stop filled");
    assert_eq!(w.ibkr.with(|b| b.shares), 0.0);
    assert_eq!(
        ledger.cash(domain::Currency::Usd),
        w.ibkr.with(|b| b.usd),
        "the books' cash is IBKR's"
    );
    assert_eq!(w.ibkr.with(|b| b.broken.clone()), Vec::<String>::new());
    assert_eq!(engine.bot().state(), engine::bot::State::Stopped);
    assert!(engine.audit().verify().is_whole());

    let rows = w.rows.lock().unwrap();
    let book = &rows.book;
    // The account's first cash is IBKR's own balance, once; a Paper account has no deposit.
    let kinds: Vec<&str> = book
        .iter()
        .flat_map(|s| &s.cash)
        .map(|c| c.entry_type)
        .collect();
    assert_eq!(kinds.iter().filter(|k| **k == "BROKER_SYNC").count(), 1);
    assert_eq!(kinds[0], "BROKER_SYNC");
    assert!(!kinds.contains(&"DEPOSIT"));
    assert_eq!(sum(book, "USD"), ledger.cash(domain::Currency::Usd));
    assert_eq!(sum(book, "CAD"), Decimal::ZERO);
    // Every fill once, under IBKR's own id for it, with its commission.
    let fills: Vec<&rows::Execution> = book.iter().flat_map(|s| &s.executions).collect();
    let at_ibkr: Vec<String> = w.ibkr.with(|b| {
        b.executions
            .iter()
            .map(|x| x.execution.execution_id.clone())
            .collect()
    });
    assert_eq!(
        fills.iter().map(|x| x.exec_ref.clone()).collect::<Vec<_>>(),
        at_ibkr
    );
    let late: Decimal = book
        .iter()
        .flat_map(|s| &s.commissions)
        .map(|c| c.amount)
        .sum();
    let with_fill: Decimal = fills.iter().map(|x| x.commission).sum();
    assert!(late + with_fill > Decimal::ZERO, "commissions are booked");
    // The trade's last row is closed by its stop, and no position is left.
    let last = book.iter().flat_map(|s| &s.trades).next_back().unwrap();
    assert_eq!(last.closed.as_ref().unwrap().exit_reason, "STOP");
    // It keeps which way the market went at its entry, read from the funds' prices, and the figures behind it.
    let regime = last.regime.as_deref().expect("the market's label");
    let kept: serde_json::Value = serde_json::from_str(last.features.as_ref().unwrap()).unwrap();
    assert_ne!(regime, "UNKNOWN", "{kept}");
    assert_eq!(kept["market"]["regime"], regime);
    assert!(kept["market"]["SPY"]["vwap_dist_pct"].is_string(), "{kept}");
    assert!(kept["stock"]["rvol"].is_string(), "{kept}");
    assert!(
        book.iter()
            .filter_map(|s| s.positions.as_ref())
            .next_back()
            .unwrap()
            .is_empty()
    );
    // The after-close snapshot and the engine's notes for the next start.
    let snaps: Vec<&rows::Snapshot> = book.iter().flat_map(|s| &s.snapshots).collect();
    assert_eq!(snaps.len(), 1);
    assert_eq!((snaps[0].open_positions, snaps[0].trades_closed), (0, 1));
    assert_eq!(snaps[0].cash_usd, sum(book, "USD"));
    assert!(book.iter().any(|s| s.state.is_some()));

    // Every order was written down before it left, and so was its number.
    let orders = orders_of(book);
    let sent = w.ibkr.with(|b| b.arrived.clone());
    assert!(rows.journaled >= 1);
    assert!(!rows.numbers.is_empty());
    for (i, (order_id, _, new)) in sent.iter().enumerate() {
        if !*new {
            continue;
        }
        let n = rows
            .numbers
            .iter()
            .find(|n| n.1 == *order_id)
            .unwrap_or_else(|| panic!("order {order_id} left without a saved number"));
        assert!(n.2 <= i, "number {order_id} was saved after its order left");
        assert!(
            orders.iter().any(|(intent, _)| intent.id == n.0),
            "order {order_id} isn't in the books"
        );
    }
    // Each intent's first step is the journal's: it holds the intent and nothing that happened to it.
    for (intent, _) in &orders {
        let first = book
            .iter()
            .find(|s| s.intents.iter().any(|i| i.id == intent.id))
            .unwrap();
        assert!(first.executions.is_empty() && first.cash.is_empty());
    }
    assert!(orders.iter().all(|(_, s)| !is_open(&s.0)), "{orders:?}");

    // Every check with IBKR is saved: the one at the start, the periodic ones and the one after the close.
    let triggers: Vec<&str> = rows.runs.iter().map(|r| r.trigger.as_str()).collect();
    assert_eq!(triggers[0], "STARTUP");
    assert!(triggers.contains(&"EOD"), "{triggers:?}");
    assert!(
        triggers.iter().filter(|t| **t == "PERIODIC").count() > 100,
        "{}",
        triggers.len()
    );
    assert!(
        rows.runs
            .iter()
            .all(|r| r.env == "PAPER" && r.account_id == ACCOUNT && r.result == "OK"),
        "{:?}",
        rows.runs.iter().find(|r| r.result != "OK")
    );
    // The simulator's row beside each order IBKR ended.
    assert!(!rows.shadow.is_empty());
    assert!(rows.shadow.iter().all(|r| r.env == "PAPER"));
    let filled: Vec<&ShadowRow> = rows.shadow.iter().filter(|r| r.actual.is_some()).collect();
    assert_eq!(filled.len(), 2);
    for r in &rows.shadow {
        assert!(orders.iter().any(|(i, _)| i.id == r.intent));
    }

    // The engine's audit rows, its AI calls and its state, all Paper's.
    assert!(!rows.audit.is_empty());
    assert!(rows.audit.iter().all(|r| r.env != Some("VIRTUAL")));
    assert!(rows.audit.iter().any(|r| r.action == "BROKER_SYNC"));
    let purposes: Vec<&str> = rows.calls.values().map(|c| c.purpose.as_str()).collect();
    assert!(purposes.contains(&"MORNING") && purposes.contains(&"DAILY_REVIEW"));
    assert!(
        rows.calls
            .values()
            .all(|c| c.env == "PAPER" && c.bot_id == BOT)
    );
    // The morning's message told an uptrend, before the open, and its row says so; the review is told none.
    for c in rows.calls.values() {
        let told = c.snapshot.as_ref().map(|s| s.regime.as_str());
        match c.purpose.as_str() {
            "MORNING" => assert_eq!(told, Some("TREND_UP")),
            "DAILY_REVIEW" => assert_eq!(told, None),
            _ => assert!(told.is_some_and(|r| r != "UNKNOWN"), "{c:?}"),
        }
    }
    assert_eq!(rows.calls.len(), engine.calls().len());
    assert_eq!(rows.statuses[..2], ["STARTING", "RUNNING"]);
    assert_eq!(rows.statuses.last().map(String::as_str), Some("STOPPED"));
    let events: Vec<&str> = rows.events.iter().map(|e| e.0.as_str()).collect();
    assert_eq!(events, ["PAPER_DAY_STARTED", "DAY_REVIEWED"]);
    assert!(
        rows.events[1].1.contains("\"differences\":[]"),
        "{}",
        rows.events[1].1
    );
    drop(rows);

    // The dashboard: the summary and nothing alarming, each under Paper; the three Paper checks healthy all day.
    let alerts = w.alerts();
    assert!(
        alerts
            .iter()
            .all(|(env, _, _)| *env == Some(HealthEnv::Paper)),
        "{alerts:?}"
    );
    let keys: Vec<&str> = alerts.iter().map(|a| a.1.as_str()).collect();
    assert_eq!(keys, ["summary.paper"], "{alerts:?}");
    let gateway = w.board.of(Check::Gateway(HealthEnv::Paper));
    assert!(gateway.len() > 10_000, "{}", gateway.len());
    assert!(gateway.iter().all(|(_, s)| *s == Status::Healthy));
    let account = w.board.of(Check::Account(HealthEnv::Paper));
    assert!(account.len() > 10_000, "{}", account.len());
    assert!(
        account.iter().all(|(_, s)| *s == Status::Healthy),
        "{:?}",
        account.iter().find(|(_, s)| *s != Status::Healthy)
    );
    let reconciled = w.board.of(Check::Reconciled(HealthEnv::Paper));
    assert!(
        reconciled.len() > 100 && reconciled.len() < 200,
        "{}",
        reconciled.len()
    );
    assert!(reconciled.iter().all(|(_, s)| *s == Status::Healthy));
    assert!(w.board.of(Check::Gateway(HealthEnv::Virtual)).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_restart_with_shares_held_takes_the_account_back_from_the_saved_rows() {
    let mut w = World::new();
    let run = w.start();
    w.until(et(10, 0)).await;
    let first = w.stop(run).await.expect("the first run ran");
    let held = first
        .desk()
        .ledger()
        .position(&aapl())
        .expect("AAPL is held at 10:00")
        .clone();
    let stop_price = first.desk().held()[&aapl()].stop;
    let usd = first.desk().ledger().cash(domain::Currency::Usd);
    drop(first);
    let (steps, last_number, orders_before) = {
        let rows = w.rows.lock().unwrap();
        (
            rows.book.len(),
            rows.numbers.iter().map(|n| n.1).max().unwrap(),
            w.ibkr.with(|b| b.arrived.len()),
        )
    };
    // IBKR still holds the shares, with their take-profit and their stop.
    assert_eq!(standin::dec(w.ibkr.with(|b| b.shares)), held.qty);
    let live = |w: &World| -> Vec<(i32, Option<f64>)> {
        w.ibkr.with(|b| {
            b.orders
                .iter()
                .filter(|(_, o)| o.transmitted && o.live())
                .map(|(id, o)| (*id, o.order.aux_price))
                .collect()
        })
    };
    let live_before = live(&w);
    assert_eq!(live_before.len(), 2);

    w.until(et(10, 1)).await;
    let run = w.start();
    w.until(et(10, 2)).await;
    {
        // Taken back as it was: no money moved, no order sent again, the same stop at IBKR.
        let rows = w.rows.lock().unwrap();
        let new = &rows.book[steps..];
        assert!(new.iter().all(|s| s.cash.is_empty()), "{new:?}");
        assert!(new.iter().all(|s| s.executions.is_empty()));
        assert_eq!(w.ibkr.with(|b| b.arrived.len()), orders_before);
        assert!(rows.numbers.iter().all(|n| n.1 <= last_number));
        assert_eq!(live(&w), live_before);
        assert!(
            live_before
                .iter()
                .any(|(_, stop)| stop.map(standin::dec) == Some(stop_price))
        );
        assert_eq!(w.ibkr.with(|b| b.cancel_calls.len()), 0);
        let last = rows.runs.last().unwrap();
        assert_eq!(
            (last.trigger.as_str(), last.result.as_str()),
            ("STARTUP", "OK")
        );
    }
    w.until(et(17, 30)).await;
    let engine = w.stop(run).await.expect("the second run ran");

    // One trade, opened by the first run and closed by the stop IBKR held all along.
    let ledger = engine.desk().ledger();
    assert_eq!(ledger.trades().len(), 1);
    let trade = &ledger.trades()[0];
    assert_eq!(
        trade.closed.as_ref().expect("closed").reason,
        execution::ledger::ExitReason::Stop
    );
    assert_eq!((trade.bought_qty, trade.sold_qty), (held.qty, held.qty));
    assert_eq!(trade.opened_at, held.opened_at);
    assert!(ledger.positions().is_empty() && ledger.check().is_ok());
    assert!(ledger.cash(domain::Currency::Usd) != usd);
    assert_eq!(ledger.cash(domain::Currency::Usd), w.ibkr.with(|b| b.usd));
    assert_eq!(w.ibkr.with(|b| b.broken.clone()), Vec::<String>::new());

    let rows = w.rows.lock().unwrap();
    let book = &rows.book;
    assert_eq!(
        book.iter()
            .flat_map(|s| &s.cash)
            .filter(|c| c.entry_type == "BROKER_SYNC")
            .count(),
        1,
        "IBKR's balance is booked once, by the first run"
    );
    assert_eq!(sum(book, "USD"), ledger.cash(domain::Currency::Usd));
    let trades: Vec<&rows::Trade> = book.iter().flat_map(|s| &s.trades).collect();
    assert!(
        trades.iter().all(|t| t.id == trades[0].id),
        "one trade, one id"
    );
    let refs: Vec<&str> = book
        .iter()
        .flat_map(|s| &s.executions)
        .map(|x| x.exec_ref.as_str())
        .collect();
    assert_eq!(refs.len(), 2);
    assert!(refs[0] != refs[1]);
    assert!(rows.runs.iter().all(|r| r.result == "OK"));
    let events: Vec<&str> = rows.events.iter().map(|e| e.0.as_str()).collect();
    assert_eq!(
        events,
        ["PAPER_DAY_STARTED", "PAPER_DAY_STARTED", "DAY_REVIEWED"]
    );
    // The second run made its morning call once its stock, its position and the market had their prices again, and
    // no other call for the approvals it read. The stand-in's answer leaves the position out, so it is asked twice.
    let calls: Vec<(&str, u8)> = engine
        .calls()
        .iter()
        .map(|c| (c.purpose.db_name(), c.attempt))
        .collect();
    assert_eq!(calls, [("MORNING", 1), ("MORNING", 2), ("DAILY_REVIEW", 1)]);
    let morning = &engine.calls()[0];
    assert_eq!(
        morning.trigger,
        "the morning evaluation: 1 approved, 1 held"
    );
    // The first prices after the start are those of 10:02.
    let after = morning.at - et(10, 2);
    assert!((0..5).contains(&after.num_seconds()), "{}", morning.at);
    let market = morning.market.as_ref().unwrap();
    assert_eq!(market.missing, None);
    let body: serde_json::Value =
        serde_json::from_str(morning.request_json.as_deref().unwrap()).unwrap();
    let said = body["messages"][0]["content"].as_str().unwrap();
    // The shares it holds, with what they are worth.
    let position = said.lines().find(|l| l.starts_with("AAPL,ORB_V1,1,"));
    assert!(position.is_some_and(|l| !l.contains(",,")), "{said}");
    // You are told once that the engine started during the session, and nothing else alarming.
    let alerts = w.alerts();
    let keys: Vec<&str> = alerts.iter().map(|a| a.1.as_str()).collect();
    assert_eq!(keys, ["trading.paper", "summary.paper"], "{alerts:?}");
    assert!(
        alerts[0].2.contains("the engine started at 10:01 AM"),
        "{}",
        alerts[0].2
    );
}

/// A stock bought on a one-day approval keeps its line on the feed until it is sold, and gives it back then.
#[tokio::test(start_paused = true)]
async fn a_held_stock_keeps_its_line_until_it_is_sold_though_its_approval_has_ended() {
    let mut w = World::new();
    let run = w.start();
    w.until(et(10, 0)).await;
    let first = w.stop(run).await.expect("the first run ran");
    assert!(first.desk().ledger().position(&aapl()).is_some());
    drop(first);
    w.rows.lock().unwrap().approval_ended = true;

    w.until(et(10, 1)).await;
    let run = w.start();
    w.until(et(10, 2)).await;
    assert!(run.lines.borrow().contains(&aapl()));
    w.until(et(17, 30)).await;
    assert!(!run.lines.borrow().contains(&aapl()));
    let engine = w.stop(run).await.expect("the second run ran");
    let ledger = engine.desk().ledger();
    assert_eq!(ledger.trades().len(), 1);
    assert!(ledger.trades()[0].closed.is_some() && ledger.positions().is_empty());
}

#[tokio::test(start_paused = true)]
async fn books_that_cant_be_made_again_keep_paper_from_trading_and_say_so() {
    let mut w = World::new();
    let run = w.start();
    w.until(et(10, 0)).await;
    w.stop(run).await.expect("the first run ran");
    let (orders_before, cancels_before) = w.ibkr.with(|b| (b.arrived.len(), b.cancel_calls.len()));
    let saved = w.rows.lock().unwrap().book.len();
    w.rows.lock().unwrap().wrong_positions = true;

    w.until(et(10, 1)).await;
    let run = w.start();
    w.until(et(12, 0)).await;
    assert!(!run.task.is_finished(), "it waits for the service to stop");
    let ran = w.stop(run).await;
    assert!(ran.is_none(), "no engine ran");

    // Nothing was sent, cancelled or saved; the stop IBKR holds is left where it is.
    assert_eq!(
        w.ibkr.with(|b| (b.arrived.len(), b.cancel_calls.len())),
        (orders_before, cancels_before)
    );
    assert_eq!(w.rows.lock().unwrap().book.len(), saved);
    let alerts = w.alerts();
    let refused: Vec<&(Option<HealthEnv>, String, String)> = alerts
        .iter()
        .filter(|a| a.2.contains("Paper is not trading"))
        .collect();
    assert_eq!(refused.len(), 1, "{alerts:?}");
    assert_eq!(
        (refused[0].0, refused[0].1.as_str()),
        (Some(HealthEnv::Paper), "trading.paper")
    );
    assert!(
        refused[0].2.contains("couldn't be taken back"),
        "{}",
        refused[0].2
    );
    let account = w.board.of(Check::Account(HealthEnv::Paper));
    assert!(
        matches!(account.last(), Some((t, Status::Down(_))) if *t >= et(10, 1)),
        "{:?}",
        account.last()
    );
}

#[tokio::test(start_paused = true)]
async fn the_paper_day_waits_for_its_bot_and_for_ib_gateway() {
    let mut w = World::new();
    w.rows.lock().unwrap().has_bot = false;
    w.orders = Orders::new(&w.ibkr, &w.now, et(8, 30));
    let run = w.start();
    // No bot: IB Gateway isn't even asked.
    w.until(et(7, 57)).await;
    assert!(w.orders.connects.lock().unwrap().is_empty());
    assert!(w.board.health.lock().unwrap().is_empty());
    assert!(w.rows.lock().unwrap().events.is_empty());
    // A promotion makes the bot. IB Gateway is down until 8:30: a warning on the health page before the hours
    // the day watches it, which begin at 8:00, and down from then.
    w.rows.lock().unwrap().has_bot = true;
    w.until(et(8, 29)).await;
    let connects = w.orders.connects.lock().unwrap().clone();
    assert!(
        connects.len() > 10 && connects.iter().all(|c| !c.1),
        "{connects:?}"
    );
    assert!(connects[0].0 <= et(7, 57) + Span::seconds(16));
    let gaps: Vec<i64> = connects
        .windows(2)
        .map(|p| (p[1].0 - p[0].0).num_seconds())
        .collect();
    assert_eq!(gaps[..6], [1, 2, 4, 8, 16, 30]);
    assert!(gaps[6..].iter().all(|g| *g == 30));
    let gateway = w.board.of(Check::Gateway(HealthEnv::Paper));
    assert_eq!(gateway.len(), connects.len());
    for (t, s) in &gateway {
        match s {
            Status::Degraded(m) if *t < et(8, 0) => {
                assert!(
                    m.contains("isn't connected") && m.contains("outside market hours"),
                    "{m}"
                );
            }
            Status::Down(m) if *t >= et(8, 0) => assert!(m.contains("isn't connected"), "{m}"),
            other => panic!("at {t}: {other:?}"),
        }
    }
    assert!(gateway.first().unwrap().0 < et(8, 0) && gateway.last().unwrap().0 > et(8, 0));
    assert!(w.rows.lock().unwrap().events.is_empty());
    // Up: the day starts, and trades its session.
    w.until(et(8, 32)).await;
    assert_eq!(w.rows.lock().unwrap().events[0].0, "PAPER_DAY_STARTED");
    assert_eq!(
        w.board
            .of(Check::Gateway(HealthEnv::Paper))
            .last()
            .unwrap()
            .1,
        Status::Healthy
    );
    w.until(et(12, 0)).await;
    let engine = w.stop(run).await.expect("the Paper day ran");
    assert_eq!(engine.desk().ledger().trades().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn the_paper_day_never_runs_on_delayed_prices() {
    let mut w = World::new();
    w.settings.hub.allow_delayed = true;
    let run = w.start();
    w.until(et(12, 0)).await;
    assert!(!run.task.is_finished());
    assert!(w.stop(run).await.is_none());
    assert!(w.orders.connects.lock().unwrap().is_empty());
    assert_eq!(w.ibkr.with(|b| b.arrived.len()), 0);
    let rows = w.rows.lock().unwrap();
    assert!(rows.book.is_empty() && rows.events.is_empty() && rows.runs.is_empty());
    assert!(w.board.health.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_login_that_isnt_the_paper_account_is_refused_and_nothing_trades() {
    let mut w = World::new();
    let run = {
        // tradingd.toml names another account than the one IB Gateway is logged in to.
        let mut run = w.start();
        run.task.abort();
        let _ = (&mut run.task).await;
        for t in w.shared.drain(..) {
            t.abort();
        }
        let (in_tx, in_rx) = mpsc::channel::<Input>(day::INPUT_QUEUE);
        let (lines_tx, lines) = watch::channel(Vec::new());
        let (_feed_tx, feed) = watch::channel::<Option<Arc<NoFeed>>>(None);
        let (stop, stop_rx) = watch::channel(false);
        let (halts, halts_rx) = watch::channel(HaltSet::new());
        let deps = Deps {
            store: w.memory.clone(),
            orders: w.orders.clone(),
            notify: w.board.clone(),
            halts: halts_rx,
            now: w.now.clone(),
            settings: w.settings.clone(),
            account_code: "DU9999999".to_string(),
            desk: w.desk.clone(),
            arming: None,
        };
        let shared = Shared {
            inputs: in_rx,
            own: in_tx,
            lines: lines_tx,
            feed,
            ranking: w.ranking.subscribe(),
            stop: stop_rx,
        };
        Run {
            task: tokio::spawn(paper::run::<Paper, _, _, _, _, _>(
                deps,
                orb_every_morning::<Paper>(),
                shared,
            )),
            stop,
            halts,
            lines,
        }
    };
    w.board.events.lock().unwrap().clear();
    w.board.health.lock().unwrap().clear();
    w.until(et(11, 0)).await;
    assert!(w.stop(run).await.is_none());
    assert_eq!(w.ibkr.with(|b| b.arrived.len()), 0);
    let alerts = w.alerts();
    assert_eq!(alerts.len(), 1, "{alerts:?}");
    assert!(
        alerts[0]
            .2
            .contains("isn't the one this service is set up for")
    );
    assert!(alerts[0].2.contains("Paper is not trading"));
    assert!(matches!(
        w.board.of(Check::Account(HealthEnv::Paper)).last(),
        Some((_, Status::Down(_)))
    ));
}

#[tokio::test(start_paused = true)]
async fn rows_wait_for_a_database_that_is_away_and_are_saved_in_order_when_it_is_back() {
    let mut w = World::new();
    let run = w.start();
    // Away from 9:40 to 10:30: over the entry, if one is tried, and many checks.
    w.until(et(9, 40)).await;
    let before = {
        let mut rows = w.rows.lock().unwrap();
        rows.away_until = Some(et(10, 30));
        (rows.book.len(), rows.runs.len())
    };
    w.until(et(10, 29)).await;
    {
        let rows = w.rows.lock().unwrap();
        assert_eq!((rows.book.len(), rows.runs.len()), before);
        assert!(rows.failed.contains(&"run") || rows.failed.contains(&"book"));
    }
    w.until(et(17, 30)).await;
    let engine = w.stop(run).await.expect("the Paper day ran");
    let rows = w.rows.lock().unwrap();
    // Every check the engine made is saved once, in the order it was made.
    let times: Vec<DateTime<Utc>> = rows.runs.iter().map(|r| r.started_utc).collect();
    assert!(times.windows(2).all(|p| p[0] <= p[1]));
    let ids: std::collections::BTreeSet<u128> = rows.runs.iter().map(|r| r.run_id).collect();
    assert_eq!(ids.len(), rows.runs.len());
    assert!(
        rows.runs
            .iter()
            .any(|r| r.started_utc >= et(9, 45) && r.started_utc < et(10, 25)),
        "the checks made while it was away are saved afterwards"
    );
    // The books' cash rows still add up to the engine's cash.
    assert_eq!(
        sum(&rows.book, "USD"),
        engine.desk().ledger().cash(domain::Currency::Usd)
    );
    assert_eq!(rows.calls.len(), engine.calls().len());
    // Nothing was dropped, so nobody is told the pages miss rows.
    assert!(!w.alerts().iter().any(|a| a.2.contains("refused")));
}

#[tokio::test(start_paused = true)]
async fn a_row_the_database_refuses_is_dropped_with_one_alert_and_the_day_goes_on() {
    let mut w = World::new();
    w.rows.lock().unwrap().refuses_runs = true;
    let run = w.start();
    w.until(et(12, 0)).await;
    let engine = w.stop(run).await.expect("the Paper day ran");
    assert_eq!(
        engine.desk().ledger().trades().len(),
        1,
        "the trading goes on"
    );
    let rows = w.rows.lock().unwrap();
    assert!(rows.runs.is_empty());
    assert!(!rows.book.is_empty() && !rows.audit.is_empty());
    let told: Vec<String> = w
        .alerts()
        .into_iter()
        .filter(|a| a.2.contains("the database refused"))
        .map(|a| a.2)
        .collect();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("a check with IBKR"), "{}", told[0]);
}

#[tokio::test(start_paused = true)]
async fn the_service_halt_for_paper_stops_its_entries_and_virtuals_halt_doesnt() {
    use ops::audit::Actor;
    use ops::halts::{Action, Halt, Scope};
    let halt = |env: HealthEnv| {
        let mut set = HaltSet::new();
        set.apply(
            Scope::Env(env),
            Action::Halt,
            Halt {
                actor: Actor::User,
                reason: "a test".into(),
                since_utc: et(8, 0),
            },
        );
        set
    };
    // Virtual's halt changes nothing for Paper.
    let mut w = World::new();
    let run = w.start();
    run.halts.send(halt(HealthEnv::Virtual)).unwrap();
    w.until(et(12, 0)).await;
    let engine = w.stop(run).await.expect("the Paper day ran");
    assert_eq!(engine.desk().ledger().trades().len(), 1);

    // Paper's own halt: no entry all morning.
    let mut w = World::new();
    let run = w.start();
    run.halts.send(halt(HealthEnv::Paper)).unwrap();
    w.until(et(12, 0)).await;
    let engine = w.stop(run).await.expect("the Paper day ran");
    assert!(engine.desk().ledger().trades().is_empty());
    assert_eq!(w.ibkr.with(|b| b.arrived.len()), 0);
}

/// IB Gateway stays down longer than ibapi keeps trying, as at its nightly restart: the order session is gone for
/// good. Here it happens at 10:00 with shares held, and IB Gateway is back at 10:30; the stop sells meanwhile.
#[tokio::test(start_paused = true)]
async fn an_order_session_gone_for_good_is_opened_again_and_the_account_taken_back() {
    let mut w = World::new();
    let run = w.start();
    w.until(et(10, 0)).await;
    let sent = w.ibkr.with(|b| b.arrived.len());
    let held = w.ibkr.with(|b| b.shares);
    assert!(held > 0.0, "shares are held at 10:00");
    let saved_before = w.rows.lock().unwrap().book.len();
    w.orders.lose(et(10, 30));

    // You are told once; the Gateway's check is down while it is tried again; nothing more is sent.
    w.until(et(10, 29)).await;
    let alerts = w.alerts();
    assert_eq!(alerts.len(), 1, "{alerts:?}");
    assert_eq!(
        (alerts[0].0, alerts[0].1.as_str()),
        (Some(HealthEnv::Paper), "trading.paper")
    );
    assert!(
        alerts[0].2.contains("order session ended"),
        "{}",
        alerts[0].2
    );
    let gateway = w.board.of(Check::Gateway(HealthEnv::Paper));
    let since: Vec<&(DateTime<Utc>, Status)> = gateway
        .iter()
        .filter(|(t, _)| *t > et(10, 0) + Span::seconds(3))
        .collect();
    assert!(since.len() > 10, "{}", since.len());
    assert!(
        since
            .iter()
            .all(|(_, s)| matches!(s, Status::Down(m) if m.contains("isn't connected"))),
        "{since:?}"
    );
    let tried = w.orders.connects.lock().unwrap().clone();
    assert!(
        tried.len() > 10 && tried[1..].iter().all(|c| !c.1),
        "{tried:?}"
    );
    // The stop sold at IBKR while nobody was listening, and everything the first engine did was saved.
    assert_eq!(w.ibkr.with(|b| b.shares), 0.0);
    assert_eq!(*w.fills.lock().unwrap(), 2);
    {
        let rows = w.rows.lock().unwrap();
        assert!(rows.book.len() >= saved_before);
        assert_eq!(
            rows.book.iter().flat_map(|s| &s.executions).count(),
            1,
            "only the entry's fill is in the books yet"
        );
        assert_eq!(rows.events.len(), 1);
    }

    // Back at 10:30: a new session, the account taken back, and its first check books the stop's fill.
    w.until(et(10, 32)).await;
    {
        let rows = w.rows.lock().unwrap();
        let events: Vec<&str> = rows.events.iter().map(|e| e.0.as_str()).collect();
        assert_eq!(events, ["PAPER_DAY_STARTED", "PAPER_DAY_STARTED"]);
        assert_eq!(rows.book.iter().flat_map(|s| &s.executions).count(), 2);
        let last = rows
            .book
            .iter()
            .flat_map(|s| &s.trades)
            .next_back()
            .unwrap();
        assert!(last.closed.is_some(), "the trade is closed in the books");
        assert_eq!(
            rows.runs.iter().filter(|r| r.trigger == "STARTUP").count(),
            2
        );
    }
    assert_eq!(
        w.board
            .of(Check::Gateway(HealthEnv::Paper))
            .last()
            .unwrap()
            .1,
        Status::Healthy
    );
    w.until(et(17, 30)).await;
    let engine = w.stop(run).await.expect("the Paper day ran");

    let ledger = engine.desk().ledger();
    assert_eq!(ledger.trades().len(), 1);
    assert!(ledger.trades()[0].closed.is_some());
    assert!(ledger.positions().is_empty() && ledger.check().is_ok());
    assert_eq!(ledger.cash(domain::Currency::Usd), w.ibkr.with(|b| b.usd));
    assert_eq!(
        w.ibkr.with(|b| b.arrived.len()),
        sent,
        "no order was sent again"
    );
    assert_eq!(w.ibkr.with(|b| b.broken.clone()), Vec::<String>::new());
    let rows = w.rows.lock().unwrap();
    assert_eq!(
        rows.book
            .iter()
            .flat_map(|s| &s.cash)
            .filter(|c| c.entry_type == "BROKER_SYNC")
            .count(),
        1
    );
    assert_eq!(sum(&rows.book, "USD"), ledger.cash(domain::Currency::Usd));
    // The same AI client answers the second engine: the after-close review is made and saved.
    assert!(
        rows.calls
            .values()
            .any(|c| c.purpose == "DAILY_REVIEW" && c.outcome == "OK")
    );
    assert_eq!(rows.statuses.last().map(String::as_str), Some("STOPPED"));
    let last = rows.events.last().unwrap();
    assert_eq!(last.0, "DAY_REVIEWED");
    assert!(last.1.contains("\"differences\":[]"), "{}", last.1);
}

/// Where the morning's search ranked each stock is there for the engine that runs then, and for the one made after an
/// order session is lost, though the search doesn't run again.
#[tokio::test(start_paused = true)]
async fn papers_engine_has_the_mornings_ranking_even_after_its_order_session_was_lost() {
    for lost in [false, true] {
        let mut w = World::new();
        let run = w.start();
        w.until(et(8, 10)).await;
        w.ranking
            .send_replace(Some((date(), [(aapl(), d("93"))].into())));
        w.until(et(10, 0)).await;
        if lost {
            w.orders.lose(et(10, 30));
        }
        w.until(et(10, 40)).await;
        let starts = w.rows.lock().unwrap().events.len();
        assert_eq!(starts, if lost { 2 } else { 1 });
        let engine = w.stop(run).await.expect("the Paper day ran");
        assert_eq!(
            engine.desk().strength(&aapl(), date()),
            Some(d("93")),
            "lost: {lost}"
        );
    }
}

/// Live's AI isn't offered the strategy that asks for a strength, so its engine isn't given any.
#[tokio::test(start_paused = true)]
async fn lives_engine_is_given_no_ranking() {
    let mut w = World::live();
    let arming = arming();
    let run = w.start_live(arming.subscribe());
    w.until(et(8, 10)).await;
    w.ranking
        .send_replace(Some((date(), [(aapl(), d("93"))].into())));
    w.until(et(8, 30)).await;
    let engine = w.stop(run).await.expect("the Live day ran");
    assert_eq!(engine.desk().strength(&aapl(), date()), None);
}

#[tokio::test(start_paused = true)]
async fn ib_gateway_losing_ibkr_is_reported_and_checked_when_it_is_back() {
    let mut w = World::new();
    let run = w.start();
    // IB Gateway loses IBKR from 9:32 to 9:50, over the opening range's breakout.
    w.until(et(9, 32)).await;
    w.ibkr.code(1100, None);
    w.ibkr.with(|b| b.link_up = false);
    w.until(et(9, 50)).await;
    let orders = w.ibkr.with(|b| b.arrived.len());
    assert_eq!(orders, 0, "nothing is sent while the link is down");
    w.ibkr.with(|b| b.link_up = true);
    w.ibkr.code(1101, None);
    w.until(et(9, 52)).await;
    let engine = w.stop(run).await.expect("the Paper day ran");
    drop(engine);
    let gateway = w.board.of(Check::Gateway(HealthEnv::Paper));
    let down: Vec<&(DateTime<Utc>, Status)> = gateway
        .iter()
        .filter(|(_, s)| matches!(s, Status::Down(_)))
        .collect();
    assert!(down.len() > 500, "{}", down.len());
    assert!(
        down.iter()
            .all(|(t, _)| *t >= et(9, 32) && *t <= et(9, 50) + Span::seconds(3)),
        "{:?} {:?}",
        down.first(),
        down.last()
    );
    assert!(matches!(&down[0].1, Status::Down(m) if m.contains("not connected to IBKR")));
    assert_eq!(gateway.last().unwrap().1, Status::Healthy);
    // The bot's entries were held meanwhile, which its state on the dashboard said.
    let rows = w.rows.lock().unwrap();
    assert!(
        rows.statuses.iter().any(|s| s == "SUSPENDED"),
        "{:?}",
        rows.statuses
    );
    // Back: a check with IBKR at once, saved as the one after a reconnect.
    let reconnect: Vec<&RunRow> = rows
        .runs
        .iter()
        .filter(|r| r.trigger == "RECONNECT")
        .collect();
    assert_eq!(
        reconnect.len(),
        1,
        "{:?}",
        rows.runs.iter().map(|r| &r.trigger).collect::<Vec<_>>()
    );
    assert!(reconnect[0].started_utc >= et(9, 50) && reconnect[0].result == "OK");
    assert!(
        !rows
            .runs
            .iter()
            .any(|r| r.started_utc > et(9, 33) && r.started_utc < et(9, 50)),
        "no check runs while the link is down"
    );
}

#[tokio::test]
async fn the_shared_inputs_are_copied_to_paper_without_ever_holding_virtual_up() {
    use tradingd::day::Fan;
    let quote = |label: PriceLabel| {
        Input::Quote(domain::Quote {
            symbol: aapl(),
            bid: d("100"),
            ask: d("100.02"),
            bid_size: Decimal::from(100),
            ask_size: Decimal::from(100),
            last: None,
            at: et(10, 0),
            label,
        })
    };
    let (first_tx, mut first) = mpsc::channel(16);
    let (also_tx, mut also) = mpsc::channel(2);
    let fan = Fan::new(first_tx, Some(also_tx));
    // A live price and a health report go to both.
    fan.send(quote(PriceLabel::Live)).await.unwrap();
    fan.send(Input::Report(Check::Database, Status::Healthy))
        .await
        .unwrap();
    assert!(matches!(first.recv().await, Some(Input::Quote(_))));
    assert!(matches!(first.recv().await, Some(Input::Report(..))));
    assert!(matches!(also.recv().await, Some(Input::Quote(_))));
    assert!(matches!(also.recv().await, Some(Input::Report(..))));
    // A delayed price goes to Virtual only.
    fan.send(quote(PriceLabel::Delayed)).await.unwrap();
    assert!(matches!(first.recv().await, Some(Input::Quote(q)) if q.label == PriceLabel::Delayed));
    assert!(also.try_recv().is_err());
    assert_eq!(fan.dropped(), 0);
    // Paper's queue is full and nobody reads it: Virtual still gets everything, and the rest is counted.
    for _ in 0..5 {
        fan.send(Input::Skew(1)).await.unwrap();
    }
    for _ in 0..5 {
        assert!(matches!(first.recv().await, Some(Input::Skew(1))));
    }
    assert_eq!(fan.dropped(), 3);
    // Paper's day ended: Virtual goes on.
    drop(also);
    fan.send(Input::Skew(2)).await.unwrap();
    assert!(matches!(first.recv().await, Some(Input::Skew(2))));
    assert_eq!(fan.dropped(), 3);
}

/// The hold panel on the Paper day: a drawdown limit of 0% holds the bot, the panel shows it until you clear it,
/// and the clear runs the bot again.
#[tokio::test(start_paused = true)]
async fn the_hold_panel_shows_and_clears_the_paper_days_drawdown_hold() {
    let mut w = World::new();
    let run = w.start();
    w.until(et(8, 1)).await;
    assert!(w.desk.state().running);
    assert!(w.desk.state().holds.is_empty());
    let mut none_allowed = limits();
    none_allowed.max_drawdown_pct = Decimal::ZERO;
    w.rows.lock().unwrap().limits = Some(none_allowed);
    w.until(et(8, 2)).await;
    assert_eq!(w.desk.state().holds, ["DRAWDOWN"]);
    w.rows.lock().unwrap().limits = None;
    w.until(et(8, 3)).await;
    assert_eq!(w.desk.state().holds, ["DRAWDOWN"], "it waits for you");
    assert!(w.desk.ask(Ask::ClearHold {
        trigger: "DRAWDOWN".into(),
        by: "ravni".into()
    }));
    w.until(et(8, 4)).await;
    assert!(w.desk.state().holds.is_empty(), "{:?}", w.desk.state());
    let engine = w.stop(run).await.expect("the Paper day ran");
    assert!(engine.bot().triggers().is_empty());
    assert!(
        engine
            .audit()
            .rows()
            .iter()
            .any(|r| r.event.action == "DRAWDOWN_PERIOD_RESET")
    );
}

/// What you do on the reconciliation screen reaches the engine that trades the account: a check when you ask,
/// your shares and the open differences read again, IBKR's cash figure, a cleared order block, and the bot
/// running again. The screen sees how the day stands, and that none runs once it stopped.
#[tokio::test(start_paused = true)]
async fn what_you_do_on_the_reconciliation_screen_reaches_the_paper_engine() {
    let mut w = World::new();
    assert_eq!(w.desk.state(), DeskState::default());
    assert!(!w.desk.ask(Ask::Check), "no day runs yet");
    let run = w.start();
    w.until(et(8, 1)).await;
    let quiet = DeskState {
        running: true,
        ..DeskState::default()
    };
    assert_eq!(w.desk.state(), quiet);
    let checks = |w: &World| -> Vec<(String, String, usize)> {
        w.rows
            .lock()
            .unwrap()
            .runs
            .iter()
            .map(|r| (r.trigger.clone(), r.result.clone(), r.diffs.len()))
            .collect()
    };
    let check = |t: &str, r: &str, n: usize| (t.to_string(), r.to_string(), n);
    assert_eq!(
        checks(&w),
        [check("STARTUP", "OK", 0), check("PERIODIC", "OK", 0)]
    );

    // 50 shares that no order of the bot explains. "Check now" finds them without waiting for the next five
    // minutes, and the screen shows that the bot waits for you.
    w.ibkr.with(|b| b.shares = 50.0);
    assert!(w.desk.ask(Ask::Check));
    w.until(et(8, 2)).await;
    assert_eq!(
        checks(&w)[2..],
        [check("MANUAL", "OK", 0), check("MANUAL", "MISMATCH", 1)]
    );
    let unexpected = DeskState {
        unexpected: true,
        ..quiet.clone()
    };
    assert_eq!(w.desk.state(), unexpected);
    let first = {
        let r = w.rows.lock().unwrap();
        assert_eq!(r.open_diffs.len(), 1);
        let d = &r.open_diffs[0];
        assert_eq!(
            (d.kind.as_str(), d.symbol.as_deref(), d.actual.as_str()),
            ("POSITION", Some("AAPL"), "50 shares")
        );
        d.diff_id
    };

    // You resolve the difference without dealing with the shares: the day reads the open ones again, so the
    // next check writes it down as a new difference instead of taking it for the one it knows.
    w.rows.lock().unwrap().open_diffs.clear();
    assert!(w.desk.ask(Ask::Reload));
    w.until(et(8, 3)).await;
    assert_eq!(
        checks(&w)[4..],
        [check("MANUAL", "OK", 0), check("MANUAL", "MISMATCH", 1)]
    );
    {
        let r = w.rows.lock().unwrap();
        assert_eq!(r.open_diffs.len(), 1);
        assert_ne!(r.open_diffs[0].diff_id, first);
    }

    // You mark the 50 shares as yours and resolve it: the check is clean, and the bot still waits for you.
    {
        let mut r = w.rows.lock().unwrap();
        r.open_diffs.clear();
        r.yours.insert("AAPL".into(), d("50"));
    }
    assert!(w.desk.ask(Ask::Reload));
    w.until(et(8, 4)).await;
    assert_eq!(checks(&w)[6..], [check("MANUAL", "OK", 0)]);
    assert!(w.rows.lock().unwrap().open_diffs.is_empty());
    assert_eq!(w.desk.state(), unexpected);
    // "Resume": it runs again, and the check that follows agrees.
    assert!(w.desk.ask(Ask::Resume { by: "ravni".into() }));
    w.until(et(8, 5)).await;
    assert_eq!(w.desk.state(), quiet);
    assert_eq!(checks(&w)[7..], [check("MANUAL", "OK", 0)]);

    // An order of yours, placed by hand: its stock shows as blocked until the order is gone and you clear it.
    w.ibkr.with(|b| b.by_hand(900, "AAPL", 10.0, 500.0));
    assert!(w.desk.ask(Ask::Check));
    w.until(et(8, 6)).await;
    assert_eq!(
        w.desk.state(),
        DeskState {
            blocked_by_your_orders: vec!["AAPL".into()],
            ..quiet.clone()
        }
    );
    w.ibkr.with(|b| b.end(900));
    assert!(w.desk.ask(Ask::ClearOrderBlock {
        symbol: "AAPL".into(),
        by: "ravni".into()
    }));
    w.until(et(8, 7)).await;
    assert_eq!(w.desk.state(), quiet);

    // IBKR's cash is USD 100 above the books in two checks running: a difference, and the bot waits for you.
    w.ibkr.with(|b| b.usd += d("100"));
    w.until(et(8, 20)).await;
    let mismatch = DeskState {
        mismatch: true,
        ..quiet.clone()
    };
    assert_eq!(w.desk.state(), mismatch);
    {
        let r = w.rows.lock().unwrap();
        assert_eq!(r.open_diffs.len(), 1);
        assert_eq!(r.open_diffs[0].kind, "CASH");
    }
    // "Take IBKR's figure": the books take it and the check is clean. Then "Resume".
    let before = checks(&w).len();
    assert!(w.desk.ask(Ask::TakeCash { by: "ravni".into() }));
    w.until(et(8, 21)).await;
    assert_eq!(checks(&w)[before..], [check("MANUAL", "OK", 0)]);
    assert_eq!(w.desk.state(), mismatch, "it waits for you");
    assert!(w.desk.ask(Ask::Resume { by: "ravni".into() }));
    w.until(et(8, 22)).await;
    assert_eq!(w.desk.state(), quiet);

    // The database is away when the screen says something changed: the check still runs, on what the day knows.
    let before = checks(&w).len();
    w.rows.lock().unwrap().away_until = Some(et(8, 24));
    assert!(w.desk.ask(Ask::Reload));
    w.until(et(8, 26)).await;
    {
        let r = w.rows.lock().unwrap();
        assert!(r.failed.contains(&"marked"), "{:?}", r.failed);
    }
    assert_eq!(checks(&w)[before..], [check("MANUAL", "OK", 0)]);

    // The hold panel's clear reaches the engine too; nothing holds the bot, so it is refused.
    assert!(w.desk.ask(Ask::ClearHold {
        trigger: "ACTOR_FAULT".into(),
        by: "ravni".into()
    }));
    w.until(et(8, 27)).await;
    assert_eq!(w.desk.state(), quiet);

    let engine = w.stop(run).await.expect("the Paper day ran");
    assert!(engine.bot().triggers().is_empty());
    assert_eq!(engine.yours().get(&aapl()), Some(&d("50")));
    assert_eq!(
        engine.desk().ledger().cash(domain::Currency::Usd),
        w.ibkr.with(|b| b.usd)
    );
    let did = |action: &str| -> Vec<String> {
        engine
            .audit()
            .rows()
            .iter()
            .filter(|r| r.event.action == action)
            .map(|r| r.event.details_json.clone().unwrap_or_default())
            .collect()
    };
    assert_eq!(did("YOUR_SHARES").len(), 1);
    assert_eq!(did("ORDER_BLOCK_CLEARED").len(), 1);
    assert!(
        did("BROKER_SYNC")
            .iter()
            .any(|d| d.contains("\"by\":\"ravni\"")),
        "{:?}",
        did("BROKER_SYNC")
    );
    assert_eq!(did("RESUME").len(), 2);
    let refused = did("HOLD_CLEAR_REFUSED");
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert!(
        refused[0].contains("\"trigger\":\"ACTOR_FAULT\"")
            && refused[0].contains("\"by\":\"ravni\""),
        "{refused:?}"
    );
    // Once the day has stopped the screen is told that none runs, and nothing can be asked of it.
    assert_eq!(w.desk.state(), DeskState::default());
    assert!(!w.desk.ask(Ask::Check));

    // The next start reads your shares with the books, so its first check agrees and nothing waits for you.
    let before = checks(&w).len();
    let run = w.start();
    w.until(et(8, 28)).await;
    assert_eq!(checks(&w)[before..], [check("STARTUP", "OK", 0)]);
    assert_eq!(w.desk.state(), quiet);
    let engine = w.stop(run).await.expect("the Paper day ran");
    assert_eq!(engine.yours().get(&aapl()), Some(&d("50")));
}

#[tokio::test(start_paused = true)]
async fn the_cash_plans_conversion_goes_before_nine_and_is_saved_with_the_books() {
    let mut w = World::new();
    // The account holds USD 100,000 and CAD 100,000 at IBKR; Settings asks for USD 130,000.
    w.ibkr.with(|b| b.cad = d("100000"));
    w.rows.lock().unwrap().cash_plan = d("130000");
    let run = w.start();
    w.until(et(8, 29) + Span::seconds(50)).await;
    assert!(w.ibkr.fx_orders().is_empty(), "nothing before 8:30");
    w.until(et(8, 30) + Span::seconds(20)).await;
    let fx = w.ibkr.fx_orders();
    assert_eq!(fx.len(), 1, "{:?}", w.alerts());
    let (id, o) = &fx[0];
    assert_eq!(o.order.total_quantity, 30_000.0);
    // The ask the day passes on is 1.4005, on the pair's tick already.
    assert_eq!(o.order.limit_price, Some(1.4005));
    assert_eq!(o.order.order_ref, "FX:2026-12-01");
    w.ibkr.fill_fx(*id, 30_000.0, Some(1.4004)).unwrap();
    w.until(et(8, 32)).await;
    {
        let r = w.rows.lock().unwrap();
        let fx: Vec<_> = r.book.iter().flat_map(|s| &s.conversions).collect();
        assert_eq!(fx.len(), 1);
        assert_eq!((fx[0].from, fx[0].to), ("CAD", "USD"));
        assert_eq!(
            (fx[0].from_amount, fx[0].to_amount),
            (d("42012"), d("30000"))
        );
        assert_eq!((fx[0].rate_source, fx[0].reason), ("BROKER_FILL", "BROKER"));
        assert_eq!((fx[0].fee, fx[0].fee_currency), (d("2"), "USD"));
        assert_eq!(fx[0].intent, None);
        // The CAD it spent came in and went out again; the USD it bought, less the commission, stays.
        assert_eq!(sum(&r.book, "CAD"), d("0"));
        assert_eq!(sum(&r.book, "USD"), d("129998"));
        let sent: Vec<&AuditRow> = r
            .audit
            .iter()
            .filter(|a| a.action == "FX_ORDER_SENT" || a.action == "FX_CONVERTED")
            .collect();
        assert_eq!(sent.len(), 2, "{sent:?}");
    }
    assert!(
        w.alerts()
            .iter()
            .any(|(_, _, t)| t.contains("Cash plan: bought USD 30000")),
        "{:?}",
        w.alerts()
    );
    w.until(et(8, 50)).await;
    assert_eq!(w.ibkr.fx_orders().len(), 1, "one order a day");
    let ran = w.stop(run).await.expect("the Paper day ran");
    let ledger = ran.desk().ledger();
    assert_eq!(ledger.cash(domain::Currency::Usd), d("129998"));
    assert_eq!(ledger.conversions().len(), 1);
    ledger.check().unwrap();
    // The checks after it agree with IBKR.
    let r = w.rows.lock().unwrap();
    assert!(
        r.runs.iter().all(|r| r.result == "OK"),
        "{:?}",
        r.runs
            .iter()
            .map(|r| (&r.trigger, &r.result))
            .collect::<Vec<_>>()
    );
}

// ---- The Live day (Stage 5, B80) ----------------------------------------------------------------------------------

/// Live's arming as the API holds it: disarmed at every start.
fn arming() -> watch::Sender<ops::arming::Arming> {
    watch::Sender::new(ops::arming::Arming::disarmed())
}

fn at_ibkr(ibkr: &Ibkr) -> usize {
    ibkr.with(|b| b.orders.len())
}

#[tokio::test(start_paused = true)]
async fn a_live_day_that_is_never_armed_trades_nothing_and_says_it_is_running() {
    let mut w = World::live();
    let arm = arming();
    let run = w.start_live(arm.subscribe());
    w.until(et(17, 30)).await;
    let engine = w.stop(run).await.expect("the Live day ran");
    assert!(engine.desk().ledger().trades().is_empty());
    assert_eq!(at_ibkr(&w.ibkr), 0, "no order went to IBKR");
    assert!(
        engine.journal().iter().any(|n| matches!(
            n,
            engine::desk::Note::Rejected {
                rule: "R02_LIVE_ARMED",
                ..
            }
        )),
        "{:?}",
        engine.journal()
    );
    let rows = w.rows.lock().unwrap();
    assert!(
        rows.events
            .iter()
            .any(|(e, d)| e == "LIVE_DAY_STARTED" && d.contains("\"account\"")),
        "{:?}",
        rows.events
    );
    assert!(!rows.events.iter().any(|(e, _)| e.starts_with("PAPER_")));
    // Its own health rows, and none of Paper's.
    assert!(!w.board.of(Check::Gateway(HealthEnv::Live)).is_empty());
    assert!(w.board.of(Check::Gateway(HealthEnv::Paper)).is_empty());
    assert!(w.board.of(Check::Account(HealthEnv::Paper)).is_empty());
    // A first Live session: the cap holds, and is in the audit.
    assert!(
        rows.audit
            .iter()
            .any(|a| a.action == "FIRST_SESSIONS_CAP" && a.env == Some("LIVE")),
        "{:?}",
        rows.audit.iter().map(|a| &a.action).collect::<Vec<_>>()
    );
}

#[tokio::test(start_paused = true)]
async fn an_armed_live_day_trades_through_ibkr_and_saves_it_as_live() {
    let mut w = World::live();
    let arm = arming();
    arm.send_modify(|a| {
        a.arm("ravni", et(7, 50));
    });
    let run = w.start_live(arm.subscribe());
    w.until(et(17, 30)).await;
    let engine = w.stop(run).await.expect("the Live day ran");
    let ledger = engine.desk().ledger();
    assert_eq!(ledger.trades().len(), 1, "{:?}", engine.alerts());
    let closed = ledger.trades()[0].closed.as_ref().expect("closed");
    assert_eq!(closed.reason, execution::ledger::ExitReason::Stop);
    assert_eq!(*w.fills.lock().unwrap(), 2, "an entry and a stop filled");
    assert_eq!(ledger.cash(domain::Currency::Usd), w.ibkr.with(|b| b.usd));
    assert_eq!(w.ibkr.with(|b| b.broken.clone()), Vec::<String>::new());
    let rows = w.rows.lock().unwrap();
    assert!(
        rows.journaled >= 1,
        "every order written down before it went"
    );
    assert!(!rows.book.is_empty() && !rows.runs.is_empty());
    assert!(
        rows.runs.iter().all(|r| r.env == "LIVE"),
        "{:?}",
        rows.runs.first()
    );
    assert!(rows.shadow.iter().all(|r| r.env == "LIVE"));
    assert!(!rows.calls.is_empty());
    assert!(rows.calls.values().all(|c| c.env == "LIVE"));
    // The alerts of the day are Live's.
    for (env, key, _) in w.alerts() {
        assert_ne!(env, Some(HealthEnv::Paper), "{key}");
        assert!(!key.ends_with(".paper"), "{key}");
    }
}

#[tokio::test(start_paused = true)]
async fn ten_live_sessions_behind_the_account_lift_the_first_sessions_cap() {
    let mut w = World::live();
    // Ten trading days before 1 December 2026, with a weekend start that isn't a session.
    let cal = calendar::Calendar::nyse();
    let mut starts = Vec::new();
    let mut day = date();
    while starts.len() < 10 {
        day = day.pred_opt().unwrap();
        if let Ok(x) = cal.day(day)
            && let Some(s) = x.session()
        {
            starts.push(s.open - Span::minutes(90));
        }
    }
    starts.push(et(8, 0) - Span::days(2));
    w.rows.lock().unwrap().day_starts = starts.clone();
    assert_eq!(paper::sessions_behind(&cal, &starts, et(8, 0)), 10);
    let run = w.start_live(arming().subscribe());
    w.until(et(9, 0)).await;
    let engine = w.stop(run).await.expect("the Live day ran");
    let l = engine.desk().limits_in_force();
    assert_eq!((l.max_open_positions, l.max_trades_per_day), (5, 10));
    assert!(!engine.desk().first_sessions());
    assert!(
        !w.rows
            .lock()
            .unwrap()
            .audit
            .iter()
            .any(|a| a.action == "FIRST_SESSIONS_CAP")
    );
}

#[test]
fn a_session_behind_is_a_trading_day_before_today_on_which_the_day_started() {
    let cal = calendar::Calendar::nyse();
    let now = et(10, 0);
    // Today's own start isn't behind it; two starts on one day are one session; a Saturday isn't one.
    let starts = [
        et(8, 0),
        et(8, 0) - Span::days(1),
        et(12, 0) - Span::days(1),
        et(8, 0) - Span::days(3),
        et(8, 0) - Span::days(4),
    ];
    // Tuesday 1 December: Monday 30 November, Saturday 28 (no session), Friday 27 November.
    assert_eq!(paper::sessions_behind(&cal, &starts, now), 2);
    assert_eq!(paper::sessions_behind(&cal, &[], now), 0);
}
