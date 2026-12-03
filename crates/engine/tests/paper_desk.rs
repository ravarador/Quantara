//! The desk on a Paper account, through the IBKR adapter, against the stand-in IBKR of [`standin`] (Doc 5, 5.5;
//! Doc 8, 8.6 and 8.7). The desk is the one Virtual uses; what a broker changes is tested here: the entry goes as
//! a bracket, a stop is raised and a child made smaller in place, an exit moves the take-profit down to the bid,
//! IBKR cancels the other child itself, and each fill's commission is booked when IBKR reports it.
//!
//! Every test ends with [`World::finish`]: the stand-in saw nothing IBKR wouldn't accept, the ledger recomputes
//! from its rows, and the ledger, the account actor and the stand-in hold the same shares. Nothing here can reach
//! IBKR.

mod standin;

use broker_ibkr::adapter::{IbkrAdapter, Options};
use chrono::{DateTime, NaiveDate, TimeDelta, TimeZone, Utc};
use domain::{
    AccountId, Bar, BotId, Currency, Horizon, IntentId, Paper, PositionView, PriceLabel, Purpose,
    Quote, Signal, Symbol,
};
use engine::desk::{Block, Booked, Context, Desk, Note, OrderEventKind};
use engine::reconciler::{self, Action, Books, Outcome, Reconciler, Round, Why};
use engine::runner::Step;
use engine::venue::BrokerVenue;
use execution::ledger::{ExitReason, Ledger};
use ibapi::orders::OrderStatusKind as K;
use ports::ExecutionAdapter;
use risk::Limits;
use rust_decimal::Decimal;
use standin::support::PAPER_ACCOUNT;
use standin::{Ibkr, START_USD, dec};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

type Adapter = IbkrAdapter<Paper, Arc<Ibkr>>;
type PaperDesk = Desk<BrokerVenue<Paper, Arc<Adapter>>>;

fn d(x: &str) -> Decimal {
    x.parse().unwrap()
}

fn aapl() -> Symbol {
    Symbol::new("AAPL").unwrap()
}

fn session() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, 1).unwrap()
}

/// Minutes after the open on Tuesday 1 December 2026 (9:30 in New York is 14:30 UTC).
fn at(minute: i64) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 1, 14, 30, 0).unwrap() + TimeDelta::minutes(minute)
}

/// A strategy that says what it is told, at the bars it is told.
struct Script(BTreeMap<i64, Vec<Signal>>);

impl Script {
    fn new(plan: Vec<(i64, Signal)>) -> Box<Script> {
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
    fn params_json(&self) -> String {
        "{}".into()
    }
    fn step(&mut self, bar: &Bar, _f: &domain::Features, _p: Option<&PositionView>) -> Vec<Signal> {
        let minute = (bar.start - at(0)).num_minutes();
        self.0.remove(&minute).unwrap_or_default()
    }
}

fn enter(stop: &str, target: Option<&str>) -> Signal {
    Signal::Enter {
        stop: d(stop),
        target: target.map(d),
        reason: "scripted",
    }
}

struct World {
    ibkr: Arc<Ibkr>,
    adapter: Arc<Adapter>,
    desk: PaperDesk,
    now: DateTime<Utc>,
    notes: Vec<Note>,
    reconciler: Reconciler,
}

impl World {
    /// A Paper account with 100,000 USD at IBKR and in its books, and AAPL's history seeded.
    async fn new(plan: Vec<(i64, Signal)>) -> World {
        let ibkr = Ibkr::new();
        let (utx, urx) = mpsc::channel(4096);
        let (etx, erx) = mpsc::channel(4096);
        ibkr.with(|b| b.stream = Some(utx));
        let mut o = Options::new(PAPER_ACCOUNT, None, Box::new(|_, _| Ok(())));
        o.clock_ms = Box::new(|| 1_000_000);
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
        let mut desk = Desk::on(
            BrokerVenue::new(account, adapter.clone()),
            erx,
            account,
            BotId::from_u128(1),
            Limits::broker_defaults(Decimal::from(140_000)),
            ledger,
            at(-600),
        )
        .unwrap();
        desk.set_fx(d("1.4000"), d("1.4005"));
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
        desk.open(at(0), session()).await;
        desk.assign(&aapl(), Script::new(plan), Some(7));
        World {
            ibkr,
            adapter,
            desk,
            now: at(0),
            notes: Vec::new(),
            reconciler: Reconciler::new(),
        }
    }

    fn cx(&self) -> Context {
        let equity = self.desk.ledger().equity_cad(self.desk.usd_cad());
        Context {
            now: self.now,
            session: session(),
            open: at(0),
            close: at(390),
            hold_or_exit: at(380),
            entry_cutoff: at(375),
            break_before_next_session: false,
            entries_open: true,
            sending_open: true,
            manage: true,
            halted: false,
            bot_status: risk::BotStatus::Running,
            health: risk::Health::all_ok(),
            universe: BTreeSet::from([aapl()]),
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
    async fn sync(&mut self) {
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
    async fn check(&mut self, why: Why) -> (Round, Vec<String>) {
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
    fn unheard<T>(&self, f: impl FnOnce(&Ibkr) -> T) -> T {
        self.ibkr.with(|b| b.hearing = false);
        let r = f(&self.ibkr);
        self.ibkr.with(|b| b.hearing = true);
        r
    }

    /// The bar that started a minute ago closes at `close`, with a quote a cent either side of it.
    async fn minute(&mut self, close: &str) {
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
    async fn quote(&mut self, bid: Decimal, ask: Decimal, secs: i64) {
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

    /// The IBKR order ids of the first bracket: entry, take-profit, stop.
    fn bracket(&self) -> [i32; 3] {
        let ids: Vec<i32> = self.ibkr.with(|b| b.orders.keys().copied().collect());
        [ids[0], ids[1], ids[2]]
    }

    /// The intent an IBKR order carries.
    fn intent(&self, order_id: i32) -> IntentId {
        self.ibkr
            .with(|b| IntentId::parse(&b.orders[&order_id].order.order_ref).unwrap())
    }

    /// (type, limit, stop, size, status) of an order at IBKR.
    fn at_ibkr(&self, order_id: i32) -> (String, Option<f64>, Option<f64>, f64, K) {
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

    async fn fill(&mut self, order_id: i32, shares: f64, price: Option<f64>) -> String {
        let exec = self
            .ibkr
            .fill_at(order_id, shares, price)
            .expect("IBKR can fill it");
        self.sync().await;
        exec
    }

    fn held(&self) -> Decimal {
        self.desk
            .ledger()
            .position(&aapl())
            .map_or(Decimal::ZERO, |p| p.qty)
    }

    /// The order events booked for one intent, in order.
    fn events(&self, intent: IntentId) -> Vec<OrderEventKind> {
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
    async fn entered(target: Option<&str>, more: Vec<(i64, Signal)>) -> (World, Decimal) {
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
    fn finish(&mut self, faults: usize) {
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

#[tokio::test]
async fn the_entry_goes_to_ibkr_as_a_bracket_and_its_commission_is_booked_when_it_comes() {
    let mut w = World::new(vec![(0, enter("99", Some("102")))]).await;
    w.minute("100").await;
    let [entry, target, stop] = w.bracket();
    assert_eq!(w.ibkr.with(|b| b.orders.len()), 3);
    let qty = w.at_ibkr(entry).3;
    assert!(qty >= 10.0, "sized by the limits: {qty}");
    // The entry pays at most the ask plus 5 basis points: 100.01 + 0.05.
    assert_eq!(
        w.at_ibkr(entry),
        ("LMT".into(), Some(100.06), None, qty, K::Submitted)
    );
    assert_eq!(
        w.at_ibkr(target),
        ("LMT".into(), Some(102.0), None, qty, K::Submitted)
    );
    assert_eq!(
        w.at_ibkr(stop),
        ("STP".into(), None, Some(99.0), qty, K::PreSubmitted)
    );
    // The stop was sent last, and it is the one that transmits the bracket.
    let arrived: Vec<i32> = w.ibkr.with(|b| b.arrived.iter().map(|a| a.0).collect());
    assert_eq!(arrived, [entry, target, stop]);
    // Each order's history: the desk asked, then IBKR said it has it.
    for id in [entry, target, stop] {
        assert_eq!(
            w.events(w.intent(id)),
            [
                OrderEventKind::SubmitRequested,
                OrderEventKind::Acknowledged
            ]
        );
    }
    assert!(
        matches!(&w.notes[..], [Note::Entered { qty: q, limit, .. }] if *q == dec(qty) && *limit == d("100.06")),
        "{:?}",
        w.notes
    );
    let reserved = w.desk.ledger().reserved_usd();
    assert!(reserved >= dec(qty) * d("100.06"), "{reserved}");

    w.fill(entry, qty, None).await;
    assert_eq!(w.held(), dec(qty));
    assert!(w.desk.ledger().reserved_usd().is_zero());
    assert_eq!(
        w.events(w.intent(entry)),
        [
            OrderEventKind::SubmitRequested,
            OrderEventKind::Acknowledged,
            OrderEventKind::Filled
        ]
    );
    assert!(
        w.notes.iter().any(
            |n| matches!(n, Note::Protected { qty: q, stop, target: Some(t), .. } if *q == dec(qty) && *stop == d("99") && *t == d("102"))
        ),
        "{:?}",
        w.notes
    );
    // Nothing more was sent: IBKR holds the two children since the bracket went.
    assert_eq!(w.ibkr.with(|b| b.arrived.len()), 3);
    let held = &w.desk.held()[&aapl()];
    assert_eq!(
        (held.stop, held.target, held.ai_decision),
        (d("99"), Some(d("102")), Some(7))
    );
    // IBKR's dollar of commission came after the fill and is in the cost of the shares.
    let p = w.desk.ledger().position(&aapl()).unwrap();
    assert_eq!(p.avg_cost * p.qty, dec(qty) * d("100.06") + Decimal::ONE);
    assert_eq!(w.desk.ledger().trades()[0].fees_usd, Decimal::ONE);
    w.finish(0);
}

#[tokio::test]
async fn an_entry_that_fills_in_part_has_its_children_made_smaller_in_place() {
    let mut w = World::new(vec![(0, enter("99", Some("102")))]).await;
    w.minute("100").await;
    let [entry, target, stop] = w.bracket();
    let qty = w.at_ibkr(entry).3;
    w.fill(entry, 40.0, None).await;
    assert_eq!(w.held(), d("40"));
    // While the entry works, the children stay as they went.
    assert_eq!((w.at_ibkr(target).3, w.at_ibkr(stop).3), (qty, qty));
    // 60 seconds on, the rest of the entry is cancelled, and the children are made 40 shares.
    w.quote(d("99.99"), d("100.01"), 61).await;
    assert_eq!(w.at_ibkr(entry).4, K::Cancelled);
    assert_eq!((w.at_ibkr(target).3, w.at_ibkr(stop).3), (40.0, 40.0));
    assert_eq!(
        (w.at_ibkr(target).4, w.at_ibkr(stop).4),
        (K::Submitted, K::PreSubmitted)
    );
    assert_eq!(
        w.ibkr.with(|b| b.orders.len()),
        3,
        "no order was placed again"
    );
    assert_eq!(w.ibkr.with(|b| b.cancel_calls.clone()), [entry]);
    assert!(w.desk.ledger().reserved_usd().is_zero());
    assert!(
        w.notes
            .iter()
            .any(|n| matches!(n, Note::Protected { qty, .. } if *qty == d("40"))),
        "{:?}",
        w.notes
    );
    // The stop then sells the 40 and IBKR cancels the take-profit.
    w.fill(stop, 40.0, None).await;
    assert_eq!(w.held(), Decimal::ZERO);
    assert_eq!(w.at_ibkr(target).4, K::Cancelled);
    w.finish(0);
}

#[tokio::test]
async fn an_entry_that_never_fills_takes_its_children_with_it() {
    let mut w = World::new(vec![(0, enter("99", Some("102")))]).await;
    w.minute("100").await;
    let [entry, target, stop] = w.bracket();
    w.quote(d("99.99"), d("100.01"), 61).await;
    for id in [entry, target, stop] {
        assert_eq!(w.at_ibkr(id).4, K::Cancelled);
    }
    // The desk asked for the entry's cancel only: IBKR cancels a bracket's children with their parent.
    assert_eq!(w.ibkr.with(|b| b.cancel_calls.clone()), [entry]);
    assert_eq!(
        w.events(w.intent(stop)),
        [
            OrderEventKind::SubmitRequested,
            OrderEventKind::Acknowledged,
            OrderEventKind::Cancelled
        ]
    );
    assert!(w.desk.ledger().reserved_usd().is_zero());
    assert!(w.desk.held().is_empty());
    w.finish(0);
}

#[tokio::test]
async fn a_child_that_fills_leaves_the_other_for_ibkr_to_cancel() {
    for by_stop in [false, true] {
        let (mut w, qty) = World::entered(Some("102"), vec![]).await;
        let [entry, target, stop] = w.bracket();
        let (filled, other) = if by_stop {
            (stop, target)
        } else {
            (target, stop)
        };
        w.fill(filled, w.at_ibkr(filled).3, None).await;
        assert_eq!(w.held(), Decimal::ZERO);
        assert_eq!(w.at_ibkr(other).4, K::Cancelled);
        assert!(
            w.ibkr.with(|b| b.cancel_calls.is_empty()),
            "the desk asked for no cancel"
        );
        let reason = if by_stop {
            ExitReason::Stop
        } else {
            ExitReason::Target
        };
        assert!(
            w.notes
                .iter()
                .any(|n| matches!(n, Note::Closed { reason: r, .. } if *r == reason)),
            "{:?}",
            w.notes
        );
        assert!(w.desk.held().is_empty());
        let trade = &w.desk.ledger().trades()[0];
        let closed = trade.closed.as_ref().expect("the trade closed");
        // Bought at 100.06, sold at the child's price, less a dollar each way.
        let sold = if by_stop { d("99") } else { d("102") };
        assert_eq!(closed.net_usd, qty * (sold - d("100.06")) - Decimal::TWO);
        // Ten seconds on there is nothing left over to cancel.
        w.quote(d("99.99"), d("100.01"), 11).await;
        assert!(w.ibkr.with(|b| b.cancel_calls.is_empty()));
        let _ = entry;
        w.finish(0);
    }
}

#[tokio::test]
async fn a_child_ibkr_fails_to_cancel_is_cancelled_by_the_desk_ten_seconds_on() {
    let (mut w, _) = World::entered(Some("102"), vec![]).await;
    let [_, target, stop] = w.bracket();
    w.ibkr.with(|b| b.keeps_siblings = true);
    w.fill(target, w.at_ibkr(target).3, None).await;
    assert_eq!(w.held(), Decimal::ZERO);
    assert_eq!(w.at_ibkr(stop).4, K::PreSubmitted, "IBKR left it working");
    w.quote(d("101.99"), d("102.01"), 9).await;
    assert!(w.ibkr.with(|b| b.cancel_calls.is_empty()), "not yet");
    w.quote(d("101.99"), d("102.01"), 1).await;
    assert_eq!(w.ibkr.with(|b| b.cancel_calls.clone()), [stop]);
    assert_eq!(w.at_ibkr(stop).4, K::Cancelled);
    // Once, not on every quote after.
    w.quote(d("101.99"), d("102.01"), 20).await;
    assert_eq!(w.ibkr.with(|b| b.cancel_calls.len()), 1);
    w.finish(0);
}

#[tokio::test]
async fn a_stop_is_raised_in_place_and_never_lowered() {
    let up = Signal::MoveStop {
        stop: d("99.507"),
        reason: "trail",
    };
    let down = Signal::MoveStop {
        stop: d("99.20"),
        reason: "trail",
    };
    let (mut w, qty) = World::entered(Some("102"), vec![(2, up), (3, down)]).await;
    let [_, _, stop] = w.bracket();
    w.minute("100").await;
    w.minute("100.50").await;
    // The same order at IBKR, at the new price rounded down to the cent, for the same shares.
    assert_eq!(
        w.at_ibkr(stop),
        (
            "STP".into(),
            None,
            Some(99.5),
            w.at_ibkr(stop).3,
            K::PreSubmitted
        )
    );
    assert_eq!(dec(w.at_ibkr(stop).3), qty);
    assert_eq!(w.ibkr.with(|b| b.orders.len()), 3, "no new order");
    assert!(
        w.ibkr.with(|b| b.cancel_calls.is_empty()),
        "never cancelled"
    );
    assert!(
        w.notes.iter().any(
            |n| matches!(n, Note::StopMoved { from, to, .. } if *from == d("99") && *to == d("99.50"))
        ),
        "{:?}",
        w.notes
    );
    assert_eq!(w.desk.held()[&aapl()].stop, d("99.50"));
    let changes = w.ibkr.with(|b| b.arrived.len());
    w.minute("100.50").await;
    assert_eq!(w.at_ibkr(stop).2, Some(99.5), "a lower stop is not sent");
    assert_eq!(w.ibkr.with(|b| b.arrived.len()), changes);
    // The desk itself knows where the stop stands and refuses; it doesn't leave that to IBKR.
    assert!(
        w.notes.iter().any(
            |n| matches!(n, Note::Ignored { why, .. } if why.starts_with("a stop moved down or not at all, 99.50 to 99.20"))
        ),
        "{:?}",
        w.notes
    );
    assert_eq!(w.desk.held()[&aapl()].stop, d("99.50"));
    w.finish(0);
}

#[tokio::test]
async fn an_exit_moves_the_take_profit_down_to_the_bid_and_the_stop_keeps_working() {
    let (mut w, qty) =
        World::entered(Some("102"), vec![(2, Signal::Exit { reason: "done" })]).await;
    let [_, target, stop] = w.bracket();
    w.minute("100").await;
    // The exit starts on the quote after the bar: bid 100.49, less 5 basis points and down to the cent, is 100.43.
    w.minute("100.50").await;
    assert_eq!(w.at_ibkr(target).1, Some(100.43));
    assert_eq!(
        w.at_ibkr(stop).4,
        K::PreSubmitted,
        "the stop still protects"
    );
    assert_eq!(w.ibkr.with(|b| b.orders.len()), 3, "no order of its own");
    assert!(w.ibkr.with(|b| b.cancel_calls.is_empty()));
    // Not before 15 seconds, then at the new bid; the fourth try is 1% under the bid.
    w.quote(d("100.30"), d("100.32"), 14).await;
    assert_eq!(w.at_ibkr(target).1, Some(100.43));
    w.quote(d("100.30"), d("100.32"), 1).await;
    assert_eq!(w.at_ibkr(target).1, Some(100.24));
    w.quote(d("100.20"), d("100.22"), 15).await;
    assert_eq!(w.at_ibkr(target).1, Some(100.14));
    w.quote(d("100.00"), d("100.02"), 15).await;
    assert_eq!(w.at_ibkr(target).1, Some(99.0));
    assert_eq!(w.at_ibkr(target).3, w.at_ibkr(stop).3);
    // It sells at 100: the position closes for the exit's reason, and IBKR cancels the stop.
    w.fill(target, w.at_ibkr(target).3, Some(100.0)).await;
    assert_eq!(w.held(), Decimal::ZERO);
    assert_eq!(w.at_ibkr(stop).4, K::Cancelled);
    assert!(w.ibkr.with(|b| b.cancel_calls.is_empty()));
    assert!(
        w.notes.iter().any(|n| matches!(
            n,
            Note::Closed {
                reason: ExitReason::Signal,
                ..
            }
        )),
        "{:?}",
        w.notes
    );
    let trade = &w.desk.ledger().trades()[0];
    let closed = trade.closed.as_ref().unwrap();
    assert_eq!(closed.reason, ExitReason::Signal);
    assert_eq!(
        closed.net_usd,
        qty * (d("100") - d("100.06")) - Decimal::TWO
    );
    assert!(!w.desk.exiting(&aapl()), "the exit is over");
    // Nothing more happens on later quotes.
    let arrived = w.ibkr.with(|b| b.arrived.len());
    w.quote(d("100.00"), d("100.02"), 30).await;
    assert_eq!(w.ibkr.with(|b| b.arrived.len()), arrived);
    w.finish(0);
}

#[tokio::test]
async fn an_exit_whose_take_profit_wont_move_cancels_both_children_and_sells() {
    let (mut w, qty) =
        World::entered(Some("102"), vec![(2, Signal::Exit { reason: "done" })]).await;
    let [_, target, stop] = w.bracket();
    w.minute("100").await;
    // The request to move the take-profit is lost on the way.
    w.ibkr
        .with(|b| b.place_fails = Some((b.place_calls + 1, false)));
    w.minute("100.50").await;
    assert_eq!(w.at_ibkr(target).1, Some(102.0), "it never moved");
    // The desk falls back: both children are cancelled, and once they are gone a sell of its own goes.
    w.quote(d("100.49"), d("100.51"), 1).await;
    assert_eq!(
        (w.at_ibkr(target).4, w.at_ibkr(stop).4),
        (K::Cancelled, K::Cancelled)
    );
    let ids: Vec<i32> = w.ibkr.with(|b| b.orders.keys().copied().collect());
    assert_eq!(ids.len(), 4, "one sell order: {ids:?}");
    let sell = ids[3];
    assert_eq!(
        w.at_ibkr(sell),
        (
            "LMT".into(),
            Some(100.43),
            None,
            w.at_ibkr(sell).3,
            K::Submitted
        )
    );
    assert_eq!(dec(w.at_ibkr(sell).3), qty);
    w.fill(sell, w.at_ibkr(sell).3, None).await;
    assert_eq!(w.held(), Decimal::ZERO);
    assert!(
        w.notes.iter().any(|n| matches!(
            n,
            Note::Closed {
                reason: ExitReason::Signal,
                ..
            }
        )),
        "{:?}",
        w.notes
    );
    assert!(w.desk.held().is_empty());
    assert!(!w.desk.exiting(&aapl()), "the exit is over");
    w.finish(1);
}

#[tokio::test]
async fn a_commission_that_isnt_in_usd_is_reported_and_not_booked() {
    let mut w = World::new(vec![(0, enter("99", Some("102")))]).await;
    w.ibkr.with(|b| b.commission_currency = Some("CAD".into()));
    w.minute("100").await;
    let [entry, _, _] = w.bracket();
    let qty = w.at_ibkr(entry).3;
    w.fill(entry, qty, None).await;
    assert_eq!(w.held(), dec(qty), "the fill itself is booked");
    assert_eq!(w.desk.ledger().trades()[0].fees_usd, Decimal::ZERO);
    let faults: Vec<&Note> = w
        .notes
        .iter()
        .filter(|n| matches!(n, Note::Fault(m) if m.contains("is in CAD, not USD")))
        .collect();
    assert_eq!(faults.len(), 1, "{:?}", w.notes);
    w.desk.ledger().check().unwrap();
}

#[tokio::test]
async fn a_strategy_with_no_target_gets_a_take_profit_far_above() {
    let (mut w, qty) = World::entered(None, vec![]).await;
    let [_, target, stop] = w.bracket();
    // 20 times the entry's risk above the entry: 100.06 + 20 x 1.06.
    assert_eq!(
        w.at_ibkr(target),
        (
            "LMT".into(),
            Some(121.26),
            None,
            w.at_ibkr(stop).3,
            K::Submitted
        )
    );
    assert_eq!(dec(w.at_ibkr(stop).3), qty);
    // The strategy named none, and the position's record says so.
    assert_eq!(w.desk.held()[&aapl()].target, None);
    w.finish(0);
}

#[tokio::test]
async fn a_take_profit_that_sells_part_has_the_stop_made_smaller_and_keeps_its_own_size() {
    let (mut w, qty) = World::entered(Some("102"), vec![]).await;
    let [_, target, stop] = w.bracket();
    let whole = w.at_ibkr(target).3;
    w.fill(target, 30.0, None).await;
    assert_eq!(w.held(), qty - d("30"));
    assert_eq!(
        w.at_ibkr(stop).3,
        whole - 30.0,
        "the stop covers what is left"
    );
    assert_eq!(
        w.at_ibkr(target).3,
        whole,
        "the take-profit's own size stays"
    );
    assert_eq!(w.ibkr.with(|b| b.orders.len()), 3);
    assert!(w.ibkr.with(|b| b.cancel_calls.is_empty()));
    // The rest sells at the target and the position is closed.
    w.fill(target, whole - 30.0, None).await;
    assert_eq!(w.held(), Decimal::ZERO);
    assert_eq!(w.at_ibkr(stop).4, K::Cancelled);
    w.finish(0);
}

#[tokio::test]
async fn a_bracket_ibkr_doesnt_take_leaves_no_entry_and_no_money_held() {
    let mut w = World::new(vec![(0, enter("99", Some("102")))]).await;
    // The first leg never arrives.
    w.ibkr
        .with(|b| b.place_fails = Some((b.place_calls + 1, false)));
    w.minute("100").await;
    assert!(w.ibkr.with(|b| b.orders.values().all(|o| !o.live())));
    assert!(w.desk.ledger().reserved_usd().is_zero());
    assert!(w.desk.held().is_empty());
    assert!(
        w.notes
            .iter()
            .any(|n| matches!(n, Note::Ignored { why, .. } if why.starts_with("ENTRY refused"))),
        "{:?}",
        w.notes
    );
    assert!(!w.notes.iter().any(|n| matches!(n, Note::Entered { .. })));
    // All three intents were booked, and each ends refused.
    let refused: Vec<IntentId> = w
        .desk
        .booked()
        .iter()
        .filter_map(|b| match b {
            Booked::Event(e) if e.kind == OrderEventKind::Rejected => Some(e.intent),
            _ => None,
        })
        .collect();
    assert_eq!(refused.len(), 3);
    let purposes: Vec<Purpose> = w
        .desk
        .booked()
        .iter()
        .filter_map(|b| match b {
            Booked::Intent(i) => Some(i.intent.spec.purpose()),
            _ => None,
        })
        .collect();
    assert_eq!(purposes, [Purpose::Entry, Purpose::Target, Purpose::Stop]);
    w.finish(0);
}

#[tokio::test]
async fn the_shadow_simulator_follows_each_order_and_keeps_what_ibkr_did_beside_its_own_fill() {
    let exit = Signal::Exit { reason: "done" };
    let (mut w, qty) = World::entered(Some("102"), vec![(2, exit)]).await;
    let [entry, target, stop] = w.bracket();
    let (entry_i, target_i, stop_i) = (w.intent(entry), w.intent(target), w.intent(stop));
    // The entry has ended at IBKR, and its row is due 5 seconds of market time later, not before.
    w.quote(d("99.99"), d("100.01"), 4).await;
    assert!(w.desk.venue_mut().take_shadow().is_empty(), "not yet");
    w.quote(d("99.99"), d("100.01"), 2).await;
    let rows = w.desk.venue_mut().take_shadow();
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    assert_eq!((row.intent, &row.symbol), (entry_i, &aapl()));
    let actual = row.actual.expect("IBKR filled it");
    assert_eq!((actual.qty, actual.avg_price), (qty, d("100.06")));
    // The simulator had the same order and the same quotes: a buy limit over the ask fills there too.
    let predicted = row.predicted.expect("the simulator filled it");
    assert_eq!(predicted.qty, qty);
    assert!(predicted.avg_price <= d("100.06"), "{predicted:?}");
    assert!(
        w.desk.venue_mut().take_shadow().is_empty(),
        "handed back once"
    );

    // The exit moves the take-profit, in the shadow as at IBKR, and IBKR fills it at 100.
    w.minute("100").await;
    w.minute("100.50").await;
    // A second on the simulator has the new price too, and a quote to sell into.
    w.quote(d("100.49"), d("100.51"), 1).await;
    w.fill(target, w.at_ibkr(target).3, Some(100.0)).await;
    assert_eq!(w.held(), Decimal::ZERO);
    let rows = w.desk.venue_mut().take_all_shadow();
    let by_intent: BTreeMap<IntentId, _> = rows.iter().map(|r| (r.intent, r)).collect();
    assert_eq!(by_intent.len(), 2, "the take-profit and the stop: {rows:?}");
    let sold = by_intent[&target_i].actual.expect("IBKR sold it");
    assert_eq!((sold.qty, sold.avg_price), (qty, d("100")));
    // The simulator's take-profit moved to 100.43 with IBKR's and sold there, at the bid or better.
    let predicted = by_intent[&target_i]
        .predicted
        .expect("the moved order fills in the simulator");
    assert!(predicted.avg_price >= d("100.43"), "{predicted:?}");
    // The stop was cancelled at IBKR with nothing sold.
    assert_eq!(by_intent[&stop_i].actual, None);
    w.finish(0);
}

// ---- The reconciliation's side of the desk (Doc 8, 8.8) ---------------------------------------------------------

#[tokio::test]
async fn a_quiet_check_asks_nothing_of_the_desk() {
    let (mut w, _) = World::entered(Some("102"), vec![]).await;
    let (round, failed) = w.check(Why::Periodic).await;
    assert_eq!(round.outcome, Outcome::Ok, "{:?}", round.differences);
    assert_eq!(round.actions, vec![]);
    assert_eq!(failed, Vec::<String>::new());
    // The desk's open orders are the two children, both confirmed, each tied to its entry.
    let [entry, target, stop] = w.bracket();
    let open = w.desk.open_intents();
    let entry_id = w.intent(entry).to_string();
    let mut ids: Vec<String> = open.iter().map(|i| i.intent_id.clone()).collect();
    ids.sort();
    let mut want = vec![w.intent(target).to_string(), w.intent(stop).to_string()];
    want.sort();
    assert_eq!(ids, want);
    for i in &open {
        assert_eq!(i.state, engine::reconcile::Saved::Working);
        assert_eq!(i.parent.as_deref(), Some(entry_id.as_str()));
        assert_eq!(i.protective_stop, i.intent_id == w.intent(stop).to_string());
    }
    w.finish(0);
}

#[tokio::test]
async fn a_fill_the_desk_never_heard_of_is_booked_by_the_next_check_with_its_commission() {
    let mut w = World::new(vec![(0, enter("99", Some("102")))]).await;
    w.minute("100").await;
    let [entry, target, stop] = w.bracket();
    let qty = w.at_ibkr(entry).3;
    // The entry fills while the link is down for a moment: the fill, its commission and the status are lost.
    w.unheard(|ibkr| ibkr.fill(entry, qty))
        .expect("IBKR fills it");
    w.sync().await;
    assert_eq!(w.held(), Decimal::ZERO, "the desk heard nothing");
    let (round, failed) = w.check(Why::Reconnect).await;
    assert_eq!(failed, Vec::<String>::new());
    assert!(
        round
            .actions
            .iter()
            .any(|a| matches!(a, Action::RecordFill { .. })),
        "{:?}",
        round.actions
    );
    assert_eq!(w.held(), dec(qty));
    assert!(w.desk.ledger().reserved_usd().is_zero());
    assert_eq!(w.desk.ledger().trades()[0].fees_usd, Decimal::ONE);
    assert!(
        w.notes
            .iter()
            .any(|n| matches!(n, Note::Protected { qty: q, .. } if *q == dec(qty))),
        "{:?}",
        w.notes
    );
    assert_eq!(
        w.events(w.intent(entry)).last(),
        Some(&OrderEventKind::Filled)
    );
    // The children are as they went: nothing was placed again.
    assert_eq!(w.ibkr.with(|b| b.orders.len()), 3);
    assert_eq!((w.at_ibkr(target).3, w.at_ibkr(stop).3), (qty, qty));
    // The check after it finds nothing left to do.
    let (round, failed) = w.check(Why::Periodic).await;
    assert_eq!((round.actions, failed), (vec![], vec![]));
    assert_eq!(round.outcome, Outcome::Ok, "{:?}", round.differences);
    w.finish(0);
}

#[tokio::test]
async fn a_stop_ibkr_lost_is_placed_again_by_the_check() {
    let (mut w, qty) = World::entered(Some("102"), vec![]).await;
    let [_, _, stop] = w.bracket();
    w.unheard(|ibkr| ibkr.with(|b| b.end(stop)));
    w.sync().await;
    let (round, failed) = w.check(Why::Periodic).await;
    assert_eq!(failed, Vec::<String>::new());
    assert!(
        round.actions.contains(&Action::PlaceStop {
            symbol: "AAPL".into()
        }),
        "{:?}",
        round.actions
    );
    let ids: Vec<i32> = w.ibkr.with(|b| b.orders.keys().copied().collect());
    assert_eq!(ids.len(), 4, "a new stop: {ids:?}");
    assert_eq!(
        w.at_ibkr(ids[3]),
        (
            "STP".into(),
            None,
            Some(99.0),
            w.at_ibkr(ids[3]).3,
            K::PreSubmitted
        )
    );
    assert_eq!(dec(w.at_ibkr(ids[3]).3), qty);
    assert!(
        w.notes
            .iter()
            .any(|n| matches!(n, Note::StopPlacedAgain { stop, .. } if *stop == d("99"))),
        "{:?}",
        w.notes
    );
    // The new stop is the desk's own order: when it sells, the desk cancels the take-profit itself.
    w.fill(ids[3], w.at_ibkr(ids[3]).3, None).await;
    assert_eq!(w.held(), Decimal::ZERO);
    let [_, target, _] = w.bracket();
    assert_eq!(w.at_ibkr(target).4, K::Cancelled);
    // With the position sold, and the take-profit's cancel heard, a check finds the books and IBKR agree.
    w.sync().await;
    let (round, failed) = w.check(Why::Periodic).await;
    assert_eq!((round.actions, failed), (vec![], vec![]));
    assert_eq!(round.outcome, Outcome::Ok, "{:?}", round.differences);
    w.finish(0);
}

#[tokio::test]
async fn a_bracket_ibkr_never_received_is_marked_never_sent_and_frees_its_money() {
    let mut w = World::new(vec![(0, enter("99", Some("102")))]).await;
    // The bracket leaves, the adapter hears no confirmation, and IBKR turns out never to have had it.
    w.ibkr.with(|b| b.hearing = false);
    w.minute("100").await;
    assert!(!w.desk.ledger().reserved_usd().is_zero());
    w.ibkr.with(|b| {
        b.orders.clear();
        b.hearing = true;
    });
    let (round, failed) = w.check(Why::Startup).await;
    assert_eq!(failed, Vec::<String>::new());
    let never: Vec<&Action> = round
        .actions
        .iter()
        .filter(|a| matches!(a, Action::MarkNeverSent { .. }))
        .collect();
    assert_eq!(never.len(), 3, "{:?}", round.actions);
    assert!(w.desk.ledger().reserved_usd().is_zero());
    assert!(w.desk.held().is_empty());
    // Each order's history ends refused, and the desk keeps the three known in case they turn up.
    let open = w.desk.open_intents();
    assert_eq!(open.len(), 3);
    for i in &open {
        assert_eq!(i.state, engine::reconcile::Saved::NeverSent);
        let id = IntentId::parse(&i.intent_id).unwrap();
        assert_eq!(w.events(id).last(), Some(&OrderEventKind::Rejected));
    }
    // Marked once: the next check has nothing to do.
    let (round, _) = w.check(Why::Periodic).await;
    assert_eq!(round.actions, vec![]);
    w.finish(0);
}

#[tokio::test]
async fn an_order_placed_by_hand_blocks_that_stocks_entries() {
    let mut w = World::new(vec![(1, enter("99", Some("102")))]).await;
    w.minute("100").await;
    assert!(w.ibkr.with(|b| b.orders.is_empty()));
    // Someone places a sell for AAPL in TWS, with no reference of ours.
    w.ibkr.with(|b| b.by_hand(900, "AAPL", 5.0, 150.0));
    let (round, failed) = w.check(Why::Periodic).await;
    assert_eq!(failed, Vec::<String>::new());
    assert!(
        round
            .actions
            .iter()
            .any(|a| matches!(a, Action::BlockStock { symbol, order_id: 900 } if symbol == "AAPL")),
        "{:?}",
        round.actions
    );
    assert!(w.desk.blocks(&aapl()).contains(&Block::ForeignOrder));
    // The strategy's entry at the next bar is refused.
    w.minute("100").await;
    assert_eq!(
        w.ibkr.with(|b| b.orders.len()),
        1,
        "only the order placed by hand"
    );
    assert!(
        w.notes.iter().any(|n| matches!(n, Note::Rejected { .. })),
        "{:?}",
        w.notes
    );
    assert!(!w.notes.iter().any(|n| matches!(n, Note::Entered { .. })));
    w.desk.ledger().check().unwrap();
}

#[tokio::test]
async fn an_entry_spends_no_more_than_the_cash_the_last_check_allowed() {
    let mut w = World::new(vec![
        (0, enter("99", Some("102"))),
        (1, enter("99", Some("102"))),
    ])
    .await;
    // The last check found no cash to spend: IBKR's figure was missing or too old.
    w.desk.set_entry_cash(Some(Decimal::ZERO));
    w.minute("100").await;
    assert!(w.ibkr.with(|b| b.orders.is_empty()));
    assert!(!w.notes.iter().any(|n| matches!(n, Note::Entered { .. })));
    // The next one found 2,000 dollars: the entry is cut to what that buys, not what the books alone allow.
    w.desk.set_entry_cash(Some(d("2000")));
    w.minute("100").await;
    let [entry, _, _] = w.bracket();
    let qty = w.at_ibkr(entry).3;
    assert!(qty > 0.0 && qty * 100.0 <= 2000.0, "{qty}");
    w.desk.ledger().check().unwrap();
}

#[tokio::test]
async fn stops_larger_than_the_shares_held_are_cut_in_place() {
    let mut w = World::new(vec![(0, enter("99", Some("102")))]).await;
    w.minute("100").await;
    let [entry, target, stop] = w.bracket();
    w.fill(entry, 40.0, None).await;
    let whole = w.at_ibkr(stop).3;
    assert!(whole > 40.0);
    let cx = w.cx();
    let cut = Action::CutStop {
        symbol: "AAPL".into(),
    };
    w.desk.apply(&cut, &[], &cx).await.unwrap();
    w.sync().await;
    assert_eq!((w.at_ibkr(target).3, w.at_ibkr(stop).3), (40.0, 40.0));
    assert_eq!(w.ibkr.with(|b| b.orders.len()), 3);
    w.finish(0);
}

#[tokio::test]
async fn what_the_desk_cant_do_for_a_check_comes_back_as_a_line_for_you() {
    let (mut w, _) = World::entered(Some("102"), vec![]).await;
    let cx = w.cx();
    let actions = [
        Action::ReplaceFill {
            old: "0000e0d5.00000001.01.01".into(),
            new: "0000e0d5.00000001.01.02".into(),
        },
        Action::RecordFill {
            exec_id: "nobody.knows.01.01".into(),
        },
        Action::Confirm {
            intent: "not an id".into(),
        },
    ];
    let failed = w.desk.apply_all(&actions, &[], &[], &cx).await;
    assert_eq!(failed.len(), 3, "{failed:?}");
    assert!(
        failed[0].contains("IBKR no longer lists the fill nobody.knows.01.01"),
        "{failed:?}"
    );
    assert!(
        failed[1].contains("a correction isn't booked yet"),
        "{failed:?}"
    );
    assert!(
        failed[2].contains("not one of the desk's order ids"),
        "{failed:?}"
    );
    w.sync().await;
    w.finish(0);
}
