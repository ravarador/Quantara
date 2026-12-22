//! A Paper account's desk on the stand-in IBKR, for the tests that trade through it: the desk's own
//! (`paper_desk.rs`) and those of the account's books in the service (`apps/tradingd/tests/paper_books.rs`).

use super::support::PAPER_ACCOUNT;
use super::{Ibkr, START_USD, dec};
use broker_ibkr::adapter::{IbkrAdapter, Options};
use chrono::{DateTime, NaiveDate, TimeDelta, TimeZone, Utc};
use domain::{
    AccountId, Backdrop, Bar, BotId, Currency, Horizon, IntentId, Paper, PositionView, PriceLabel,
    Quote, Signal, Symbol,
};
use engine::desk::{Booked, Context, Desk, Note, OpenOrder, OrderEventKind};
use engine::reconciler::{self, Books, Reconciler, Round, Why};
use engine::runner::{Step, Wants};
use engine::venue::BrokerVenue;
use execution::ledger::Ledger;
use ibapi::orders::OrderStatusKind as K;
use ports::ExecutionAdapter;
use risk::Limits;
use rust_decimal::Decimal;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

pub type Adapter = IbkrAdapter<Paper, Arc<Ibkr>>;
pub type PaperDesk = Desk<BrokerVenue<Paper, Arc<Adapter>>>;

pub fn d(x: &str) -> Decimal {
    x.parse().unwrap()
}

pub fn aapl() -> Symbol {
    Symbol::new("AAPL").unwrap()
}

pub fn session() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, 1).unwrap()
}

/// Minutes after the open on Tuesday 1 December 2026 (9:30 in New York is 14:30 UTC).
pub fn at(minute: i64) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 1, 14, 30, 0).unwrap() + TimeDelta::minutes(minute)
}

/// A strategy that says what it is told, at the bars it is told.
pub struct Script(pub BTreeMap<i64, Vec<Signal>>);

impl Script {
    pub fn new(plan: Vec<(i64, Signal)>) -> Box<Script> {
        let mut m: BTreeMap<i64, Vec<Signal>> = BTreeMap::new();
        for (minute, s) in plan {
            m.entry(minute).or_default().push(s);
        }
        Box::new(Script(m))
    }
}

impl Step for Script {
    fn code(&self) -> &'static str {
        "ORB"
    }
    fn version(&self) -> u32 {
        1
    }
    fn horizon(&self) -> Horizon {
        Horizon::Intraday
    }
    fn own_exits(&self) -> bool {
        false
    }
    /// ORB's own defaults: a position taken back at a start gets the real ORB from them.
    fn params_json(&self) -> String {
        engine::runner::runner("ORB", 1, &BTreeMap::new())
            .expect("ORB's defaults")
            .params_json()
    }
    fn step(
        &mut self,
        bar: &Bar,
        _f: &domain::Features,
        _p: Option<&PositionView>,
        _backdrop: &Backdrop,
    ) -> Wants {
        let minute = (bar.start - at(0)).num_minutes();
        Wants {
            signals: self.0.remove(&minute).unwrap_or_default(),
            held_back: None,
        }
    }
}

pub fn enter(stop: &str, target: Option<&str>) -> Signal {
    Signal::Enter {
        stop: d(stop),
        target: target.map(d),
        reason: "scripted",
    }
}

pub struct World {
    pub ibkr: Arc<Ibkr>,
    pub adapter: Arc<Adapter>,
    pub desk: PaperDesk,
    pub now: DateTime<Utc>,
    pub notes: Vec<Note>,
    pub reconciler: Reconciler,
}

/// What a start reads back from the database.
pub struct Resume {
    pub ledger: Ledger<Paper>,
    pub kept: serde_json::Value,
    pub open: Vec<OpenOrder<Paper>>,
    pub now: DateTime<Utc>,
}

/// The orders the database would hold as not ended, from the rows a desk booked: an intent whose events so far
/// don't end it. This is `store::book::open_orders` done in memory, and the service's tests check the two agree.
pub fn open_orders(booked: &[Booked<Paper>]) -> Vec<OpenOrder<Paper>> {
    let mut out = Vec::new();
    for b in booked {
        let Booked::Intent(i) = b else { continue };
        let events: Vec<&engine::desk::OrderEventRow> = booked
            .iter()
            .filter_map(|b| match b {
                Booked::Event(e) if e.intent == i.intent.id => Some(e),
                _ => None,
            })
            .collect();
        // The order's state follows its last event, except that a request to cancel changes no status.
        let status = events
            .iter()
            .rev()
            .map(|e| e.kind)
            .find(|k| *k != OrderEventKind::CancelRequested);
        if matches!(
            status,
            Some(OrderEventKind::Filled | OrderEventKind::Cancelled | OrderEventKind::Rejected)
        ) {
            continue;
        }
        let last = events.last();
        out.push(OpenOrder {
            intent: i.intent.clone(),
            parent: i.parent,
            acked: matches!(
                status,
                Some(OrderEventKind::Acknowledged | OrderEventKind::PartiallyFilled)
            ),
            filled: last.map_or(Decimal::ZERO, |e| e.filled),
            avg_fill: last.and_then(|e| e.avg_fill_price),
            saved: i.at,
        });
    }
    out
}

impl World {
    /// A Paper account with 100,000 USD at IBKR and in its books, and AAPL's history seeded.
    pub async fn new(plan: Vec<(i64, Signal)>) -> World {
        World::on(Ibkr::new(), plan, |v| v).await
    }

    /// The same at a given IBKR, with the venue as `venue` makes it: with a journal, say.
    pub async fn on(
        ibkr: Arc<Ibkr>,
        plan: Vec<(i64, Signal)>,
        venue: impl FnOnce(BrokerVenue<Paper, Arc<Adapter>>) -> BrokerVenue<Paper, Arc<Adapter>>,
    ) -> World {
        World::start(ibkr, plan, venue, None, |_| {}).await
    }

    /// [`World::on`], with the adapter's options as `tune` leaves them: the order numbers saved before, say.
    pub async fn on_with(
        ibkr: Arc<Ibkr>,
        plan: Vec<(i64, Signal)>,
        venue: impl FnOnce(BrokerVenue<Paper, Arc<Adapter>>) -> BrokerVenue<Paper, Arc<Adapter>>,
        tune: impl FnOnce(&mut Options),
    ) -> World {
        World::start(ibkr, plan, venue, None, tune).await
    }

    /// The service stops and starts again: a new adapter and a new desk at the same IBKR, taking the account
    /// back from `books`, which is what the database held. Whatever IBKR said in between is lost.
    pub async fn restarted(self, plan: Vec<(i64, Signal)>, books: Resume) -> World {
        self.restarted_on(plan, books, |v| v).await
    }

    /// [`World::restarted`], with the new venue as `venue` makes it.
    pub async fn restarted_on(
        self,
        plan: Vec<(i64, Signal)>,
        books: Resume,
        venue: impl FnOnce(BrokerVenue<Paper, Arc<Adapter>>) -> BrokerVenue<Paper, Arc<Adapter>>,
    ) -> World {
        self.restarted_with(plan, books, venue, |_| {}).await
    }

    /// [`World::restarted_on`], with the new adapter's options as `tune` leaves them.
    pub async fn restarted_with(
        self,
        plan: Vec<(i64, Signal)>,
        books: Resume,
        venue: impl FnOnce(BrokerVenue<Paper, Arc<Adapter>>) -> BrokerVenue<Paper, Arc<Adapter>>,
        tune: impl FnOnce(&mut Options),
    ) -> World {
        let ibkr = self.ibkr.clone();
        drop(self);
        World::start(ibkr, plan, venue, Some(books), tune).await
    }

    /// What a start would read back from the database if every step so far was saved: the ledger as it is, the
    /// desk's notes and its open orders.
    pub fn books(&self) -> Resume {
        Resume {
            ledger: self.desk.ledger().clone(),
            kept: self.desk.kept(),
            open: open_orders(self.desk.booked()),
            now: self.now,
        }
    }

    async fn start(
        ibkr: Arc<Ibkr>,
        plan: Vec<(i64, Signal)>,
        venue: impl FnOnce(BrokerVenue<Paper, Arc<Adapter>>) -> BrokerVenue<Paper, Arc<Adapter>>,
        resume: Option<Resume>,
        tune: impl FnOnce(&mut Options),
    ) -> World {
        let (utx, urx) = mpsc::channel(4096);
        let (etx, erx) = mpsc::channel(4096);
        ibkr.with(|b| b.stream = Some(utx));
        let mut o = Options::new(PAPER_ACCOUNT, None, Box::new(|_, _| Ok(())));
        o.clock_ms = Box::new(|| 1_000_000);
        tune(&mut o);
        let (adapter, _pump) = Adapter::start(ibkr.clone(), o, urx, etx)
            .await
            .expect("the adapter starts");
        let account = AccountId::<Paper>::from_u128(1);
        let mut ledger = Ledger::<Paper>::new();
        ledger
            .broker_sync(
                Currency::Usd,
                START_USD,
                "IBKR's balance at the start",
                at(-600),
            )
            .unwrap();
        let (ledger, started) = match &resume {
            Some(r) => (r.ledger.clone(), r.now),
            None => (ledger, at(-600)),
        };
        let mut desk = Desk::on(
            venue(BrokerVenue::new(account, adapter.clone())),
            erx,
            account,
            BotId::from_u128(1),
            Limits::broker_defaults(Decimal::from(140_000)),
            ledger,
            started,
        )
        .unwrap();
        desk.set_fx(d("1.4000"), d("1.4005"));
        // A broker desk spends nothing before its first check with IBKR. These sessions have no check of their
        // own at the start, so the cap is lifted here; the tests of the cap set it themselves.
        desk.set_entry_cash(None);
        let daily: Vec<Bar> = (0..30)
            .map(|i| Bar {
                symbol: aapl(),
                start: at(0) - TimeDelta::days(31 - i),
                seconds: 23_400,
                open: d("100"),
                high: d("101"),
                low: d("99"),
                close: d("100"),
                volume: Decimal::from(3_900_000),
                label: PriceLabel::Live,
            })
            .collect();
        desk.seed_history(&aapl(), daily, vec![vec![Decimal::from(10_000); 390]; 30]);
        let now = resume.as_ref().map_or(at(0), |r| r.now);
        if let Some(r) = resume {
            desk = desk
                .restore_broker(&r.kept, r.open)
                .await
                .expect("the desk takes the account back");
            desk.set_entry_cash(None);
        }
        desk.open(now, session()).await;
        desk.assign(&aapl(), Script::new(plan), Some(7));
        World {
            ibkr,
            adapter,
            desk,
            now,
            notes: Vec::new(),
            reconciler: Reconciler::new(),
        }
    }

    pub fn cx(&self) -> Context {
        let equity = self.desk.ledger().equity_cad(self.desk.usd_cad());
        Context {
            now: self.now,
            session: session(),
            open: at(0),
            close: at(390),
            hold_or_exit: at(380),
            entry_cutoff: at(375),
            last_session: None,
            break_before_next_session: false,
            entries_open: true,
            sending_open: true,
            manage: true,
            halted: false,
            bot_status: risk::BotStatus::Running,
            health: risk::Health::all_ok(),
            universe: BTreeSet::from([aapl()]),
            watched: BTreeSet::from([aapl()]),
            earnings_before_next_open: BTreeMap::new(),
            start_of_day_equity_cad: Decimal::from(140_000),
            day_trading_pnl_cad: Decimal::ZERO,
            daily_loss_latched: false,
            trading_equity_cad: equity,
            drawdown_peak_cad: Decimal::from(140_000),
            drawdown_latched: false,
        }
    }

    /// Lets the adapter take everything IBKR pushed so far, and the desk everything the adapter then said. The
    /// two farm codes change nothing about orders: when the second one shows, all before it was taken.
    pub async fn sync(&mut self) {
        if self.ibkr.with(|b| b.hearing) {
            let mut h = self.adapter.health();
            for (code, up) in [(2103, false), (2104, true)] {
                self.ibkr.code(code, None);
                tokio::time::timeout(Duration::from_secs(5), h.wait_for(|h| h.data_farm_up == up))
                    .await
                    .expect("the adapter took the updates")
                    .unwrap();
            }
        }
        self.desk.pump().await;
        self.notes.extend(self.desk.take_notes());
    }

    /// One reconciliation, as the engine runs it: IBKR is read through the adapter and judged against the desk's
    /// books, and the desk carries out what the check asks. Returns the round and what the desk couldn't do.
    pub async fn check(&mut self, why: Why) -> (Round, Vec<String>) {
        let seen = reconciler::look(&self.adapter).await;
        let intents = self.desk.open_intents();
        let ledger = self.desk.reconcile_ledger(&BTreeMap::new());
        let round = self.reconciler.judge(
            why,
            true,
            &Books {
                intents: &intents,
                ledger: &ledger,
                ledger_usd: self.desk.ledger().cash(Currency::Usd),
                reserved_usd: self.desk.ledger().reserved_usd(),
                filled_since: &HashSet::new(),
                cash_moved_since: false,
            },
            &seen,
            seen.cash.map_or(0, |c| c.at_ms),
        );
        let fills = ExecutionAdapter::executions(&*self.adapter).await.unwrap();
        let commissions = self.adapter.commissions().await.unwrap();
        let cx = self.cx();
        let failed = self
            .desk
            .apply_all(&round.actions, &fills, &commissions, &cx)
            .await;
        self.sync().await;
        (round, failed)
    }

    /// IBKR does something while the adapter isn't listening: what it pushes then is lost for good.
    pub fn unheard<T>(&self, f: impl FnOnce(&Ibkr) -> T) -> T {
        self.ibkr.with(|b| b.hearing = false);
        let r = f(&self.ibkr);
        self.ibkr.with(|b| b.hearing = true);
        r
    }

    /// The bar that started a minute ago closes at `close`, with a quote a cent either side of it.
    pub async fn minute(&mut self, close: &str) {
        self.now += TimeDelta::minutes(1);
        let c = d(close);
        let bar = Bar {
            symbol: aapl(),
            start: self.now - TimeDelta::minutes(1),
            seconds: 60,
            open: c,
            high: c,
            low: c,
            close: c,
            volume: Decimal::from(10_000),
            label: PriceLabel::Live,
        };
        let cx = self.cx();
        self.desk.bar(&bar, &cx).await;
        self.quote(c - d("0.01"), c + d("0.01"), 0).await;
    }

    /// A quote `secs` seconds on.
    pub async fn quote(&mut self, bid: Decimal, ask: Decimal, secs: i64) {
        self.now += TimeDelta::seconds(secs);
        let q = Quote {
            symbol: aapl(),
            bid,
            ask,
            bid_size: d("500"),
            ask_size: d("500"),
            last: None,
            at: self.now,
            label: PriceLabel::Live,
        };
        let cx = self.cx();
        self.desk.quote(&q, &cx).await;
        self.sync().await;
    }

    /// The engine's look at the stops IBKR hasn't confirmed (ORD-5), as on each tick.
    pub async fn watch_stops(&mut self) {
        let cx = self.cx();
        self.desk.watch_stops(&cx).await;
        self.sync().await;
    }

    /// The IBKR order ids of the first bracket: entry, take-profit, stop.
    pub fn bracket(&self) -> [i32; 3] {
        let ids: Vec<i32> = self.ibkr.with(|b| b.orders.keys().copied().collect());
        [ids[0], ids[1], ids[2]]
    }

    /// The intent an IBKR order carries.
    pub fn intent(&self, order_id: i32) -> IntentId {
        self.ibkr
            .with(|b| IntentId::parse(&b.orders[&order_id].order.order_ref).unwrap())
    }

    /// (type, limit, stop, size, status) of an order at IBKR.
    pub fn at_ibkr(&self, order_id: i32) -> (String, Option<f64>, Option<f64>, f64, K) {
        self.ibkr.with(|b| {
            let o = &b.orders[&order_id];
            (
                o.order.order_type.clone(),
                o.order.limit_price,
                o.order.aux_price,
                o.order.total_quantity,
                o.status.clone(),
            )
        })
    }

    pub async fn fill(&mut self, order_id: i32, shares: f64, price: Option<f64>) -> String {
        let exec = self
            .ibkr
            .fill_at(order_id, shares, price)
            .expect("IBKR can fill it");
        self.sync().await;
        exec
    }

    pub fn held(&self) -> Decimal {
        self.desk
            .ledger()
            .position(&aapl())
            .map_or(Decimal::ZERO, |p| p.qty)
    }

    /// The order events booked for one intent, in order.
    pub fn events(&self, intent: IntentId) -> Vec<OrderEventKind> {
        self.desk
            .booked()
            .iter()
            .filter_map(|b| match b {
                Booked::Event(e) if e.intent == intent => Some(e.kind),
                _ => None,
            })
            .collect()
    }

    /// Enters at minute 1's close of 100 with a stop at 99 and a target at 102, and IBKR fills it whole. Returns
    /// the shares bought.
    pub async fn entered(target: Option<&str>, more: Vec<(i64, Signal)>) -> (World, Decimal) {
        let mut plan = vec![(0, enter("99", target))];
        plan.extend(more);
        let mut w = World::new(plan).await;
        w.minute("100").await;
        let [entry, _, _] = w.bracket();
        let qty = w.at_ibkr(entry).3;
        w.fill(entry, qty, None).await;
        assert_eq!(w.held(), dec(qty), "the entry filled: {:?}", w.notes);
        (w, dec(qty))
    }

    /// What must hold at the end of every test. `faults` is how many fault notes the test expects.
    pub fn finish(&mut self, faults: usize) {
        assert_eq!(self.ibkr.with(|b| b.broken.clone()), Vec::<String>::new());
        self.desk.ledger().check().unwrap();
        assert_eq!(
            self.held(),
            dec(self.ibkr.with(|b| b.shares)),
            "the ledger and IBKR hold the same shares"
        );
        let actor = self
            .desk
            .actor_positions()
            .get(&aapl())
            .copied()
            .unwrap_or_default();
        assert_eq!(actor, self.held(), "the actor's position");
        let found: Vec<&Note> = self
            .notes
            .iter()
            .filter(|n| matches!(n, Note::Fault(_)))
            .collect();
        assert_eq!(found.len(), faults, "{found:?}");
        // The shadow simulator followed every order without a complaint.
        assert_eq!(
            self.desk.venue_mut().take_shadow_faults(),
            Vec::<String>::new()
        );
        // Every commission IBKR charged is in the books: a dollar a fill.
        let fills = self.ibkr.with(|b| b.executions.len());
        let fees: Decimal = self.desk.ledger().trades().iter().map(|t| t.fees_usd).sum();
        assert_eq!(fees, Decimal::from(fills as u64), "a dollar for each fill");
        // And IBKR's cash is the ledger's.
        assert_eq!(
            self.desk.ledger().cash(Currency::Usd),
            self.ibkr.with(|b| b.usd),
            "USD cash"
        );
    }
}
