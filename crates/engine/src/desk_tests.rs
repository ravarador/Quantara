//! The desk on its own: a scripted strategy, quotes and bars made by hand, and the simulator behind the account
//! actor. Every test ends with the three records agreeing: the ledger recomputes from its rows, and the actor's
//! positions and the simulator's fills match it.

use super::*;
use crate::runner::Wants;
use chrono::TimeZone;
use domain::PriceLabel;
use std::str::FromStr;

const OPEN_H: u32 = 14;
const OPEN_M: u32 = 30;

fn d(x: &str) -> Decimal {
    Decimal::from_str(x).unwrap()
}

fn sym(s: &str) -> Symbol {
    Symbol::new(s).unwrap()
}

fn session() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, 1).unwrap()
}

/// Minutes after the open on Tuesday 1 December 2026 (9:30 in New York is 14:30 UTC).
fn at(minute: i64) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 1, OPEN_H, OPEN_M, 0)
        .unwrap()
        + TimeDelta::minutes(minute)
}

/// A strategy that says what it is told, at the bars it is told, and can be made to panic.
struct Script {
    plan: BTreeMap<i64, Vec<Signal>>,
    panic_at: Option<i64>,
    horizon: Horizon,
    version: u32,
}

impl Script {
    fn new(plan: Vec<(i64, Signal)>) -> Box<Script> {
        let mut m: BTreeMap<i64, Vec<Signal>> = BTreeMap::new();
        for (minute, s) in plan {
            m.entry(minute).or_default().push(s);
        }
        Box::new(Script {
            plan: m,
            panic_at: None,
            horizon: Horizon::Intraday,
            version: 1,
        })
    }
}

impl Step for Script {
    fn code(&self) -> &'static str {
        "ORB"
    }
    fn version(&self) -> u32 {
        self.version
    }
    fn horizon(&self) -> Horizon {
        self.horizon
    }
    fn own_exits(&self) -> bool {
        false
    }
    fn params_json(&self) -> String {
        format!("{{\"horizon\":\"{:?}\"}}", self.horizon)
    }
    fn step(
        &mut self,
        bar: &Bar,
        _f: &domain::Features,
        _p: Option<&PositionView>,
        _backdrop: &Backdrop,
    ) -> Wants {
        // The bar that starts at minute m closes at minute m + 1.
        let minute = (bar.start - at(0)).num_minutes();
        if self.panic_at == Some(minute) {
            panic!("a planted strategy panic");
        }
        Wants {
            signals: self.plan.remove(&minute).unwrap_or_default(),
            held_back: None,
        }
    }
}

fn enter(stop: &str, target: Option<&str>) -> Signal {
    Signal::Enter {
        stop: d(stop),
        target: target.map(d),
        reason: "scripted",
    }
}

/// A day that ended where it began, and went a dollar each way.
fn daily_bar(s: &str, start: DateTime<Utc>, close: Decimal) -> Bar {
    Bar {
        symbol: sym(s),
        start,
        seconds: 23_400,
        open: close,
        high: close + Decimal::ONE,
        low: close - Decimal::ONE,
        close,
        volume: Decimal::from(3_900_000),
        label: PriceLabel::Simulated,
    }
}

struct World {
    desk: Desk,
    now: DateTime<Utc>,
    entries_open: bool,
    sending_open: bool,
    universe: BTreeSet<Symbol>,
}

impl World {
    async fn new(symbols: &[&str]) -> World {
        World::after(symbols, |_| vec![d("100"); 30]).await
    }

    /// The session opens after the daily closes that `closes` gives for each stock.
    async fn after(symbols: &[&str], closes: impl Fn(&str) -> Vec<Decimal>) -> World {
        let mut desk = Desk::new(
            AccountId::from_u128(1),
            BotId::from_u128(1),
            Limits::virtual_defaults(Decimal::from(100_000)),
            Decimal::from(100_000),
            at(-600),
        )
        .unwrap();
        desk.set_fx(d("1.4000"), d("1.4005"));
        for s in symbols {
            let closes = closes(s);
            let n = closes.len() as i64;
            let daily: Vec<Bar> = closes
                .into_iter()
                .zip(0..)
                .map(|(c, i)| daily_bar(s, at(0) - TimeDelta::days(n + 1 - i), c))
                .collect();
            desk.seed_history(&sym(s), daily, vec![vec![Decimal::from(10_000); 390]; 30]);
        }
        desk.open(at(0), session()).await;
        World {
            desk,
            now: at(0),
            entries_open: true,
            sending_open: true,
            universe: symbols.iter().map(|s| sym(s)).collect(),
        }
    }

    fn cx(&self) -> Context {
        let equity = self.desk.ledger().equity_cad(self.desk.usd_cad());
        let mut health = risk::Health::all_ok();
        health.db_ok = self.entries_open;
        Context {
            now: self.now,
            session: session(),
            open: at(0),
            close: at(390),
            hold_or_exit: at(380),
            entry_cutoff: at(375),
            last_session: None,
            break_before_next_session: false,
            entries_open: self.entries_open,
            sending_open: self.sending_open,
            manage: true,
            halted: false,
            bot_status: risk::BotStatus::Running,
            health,
            universe: self.universe.clone(),
            watched: self.universe.clone(),
            earnings_before_next_open: BTreeMap::new(),
            start_of_day_equity_cad: Decimal::from(100_000),
            day_trading_pnl_cad: Decimal::ZERO,
            daily_loss_latched: false,
            trading_equity_cad: equity,
            drawdown_peak_cad: Decimal::from(100_000),
            drawdown_latched: false,
        }
    }

    /// The bar that started a minute ago closes at `close`, with a quote a cent either side of it.
    async fn minute(&mut self, s: &str, close: &str) {
        let c = d(close);
        self.minute_quoted(s, close, c - d("0.01"), c + d("0.01"))
            .await;
    }

    /// The same, with the quote that follows the bar given.
    async fn minute_quoted(&mut self, s: &str, close: &str, bid: Decimal, ask: Decimal) {
        self.now += TimeDelta::minutes(1);
        let c = d(close);
        let bar = Bar {
            symbol: sym(s),
            start: self.now - TimeDelta::minutes(1),
            seconds: 60,
            open: c,
            high: c,
            low: c,
            close: c,
            volume: Decimal::from(10_000),
            label: PriceLabel::Simulated,
        };
        let cx = self.cx();
        self.desk.bar(&bar, &cx).await;
        self.quote(s, bid, ask, d("500"), 0).await;
    }

    /// A quote `secs` seconds on. A bid size of 0 makes a quote the simulator won't trade against.
    async fn quote(&mut self, s: &str, bid: Decimal, ask: Decimal, bid_size: Decimal, secs: i64) {
        self.now += TimeDelta::seconds(secs);
        let q = Quote {
            symbol: sym(s),
            bid,
            ask,
            bid_size,
            ask_size: d("500"),
            last: None,
            at: self.now,
            label: PriceLabel::Simulated,
        };
        let cx = self.cx();
        self.desk.quote(&q, &cx).await;
    }

    fn qty(&self, s: &str) -> Decimal {
        self.desk
            .ledger()
            .position(&sym(s))
            .map_or(Decimal::ZERO, |p| p.qty)
    }

    /// What was sent, in order: purpose and price.
    fn sent(&self) -> Vec<(Purpose, Decimal)> {
        self.desk
            .venue
            .actor
            .adapter()
            .sent()
            .iter()
            .map(|i| {
                let price = match i.spec.order_type() {
                    OrderType::Limit { limit } => limit,
                    OrderType::Stop { stop } => stop,
                    _ => Decimal::ZERO,
                };
                (i.spec.purpose(), price)
            })
            .collect()
    }

    fn notes(&mut self) -> Vec<Note> {
        self.desk.take_notes()
    }

    /// The ledger recomputes from its rows, and the actor and the simulator hold what it holds.
    async fn agree(&self) {
        self.desk.ledger().check().unwrap();
        let ledger: BTreeMap<Symbol, Decimal> = self
            .desk
            .ledger()
            .positions()
            .iter()
            .map(|(s, p)| (s.clone(), p.qty))
            .collect();
        let actor: BTreeMap<Symbol, Decimal> = self
            .desk
            .actor_positions()
            .iter()
            .filter(|(_, q)| !q.is_zero())
            .map(|(s, q)| (s.clone(), *q))
            .collect();
        assert_eq!(actor, ledger, "the actor's positions");
        let mut sim: BTreeMap<Symbol, Decimal> = BTreeMap::new();
        let sent = self.desk.venue.actor.adapter().sent();
        for x in self.desk.sim_executions().await {
            let i = sent.iter().find(|i| i.id == x.intent).unwrap();
            let signed = if i.spec.side() == Side::Buy {
                x.qty
            } else {
                -x.qty
            };
            *sim.entry(i.symbol.clone()).or_default() += signed;
        }
        sim.retain(|_, q| !q.is_zero());
        assert_eq!(sim, ledger, "the simulator's fills");
        for q in sim.values() {
            assert!(*q > Decimal::ZERO, "never sold more than held");
        }
    }
}

/// Enters AAPL at minute 1's close (100) with a stop at 99 and a target at 102, and lets it fill.
async fn entered(symbols: &[&str]) -> World {
    let mut w = World::new(symbols).await;
    w.desk.assign(
        &sym("AAPL"),
        Script::new(vec![(0, enter("99", Some("102")))]),
        Some(7),
    );
    w.minute("AAPL", "100").await;
    w.minute("AAPL", "100").await;
    assert!(
        w.qty("AAPL") > Decimal::ZERO,
        "the entry filled: {:?}",
        w.notes()
    );
    w
}

#[tokio::test]
async fn an_entry_is_protected_by_its_target_and_then_its_stop() {
    let mut w = entered(&["AAPL"]).await;
    let sent = w.sent();
    assert_eq!(
        sent.iter().map(|(p, _)| *p).collect::<Vec<_>>(),
        [Purpose::Entry, Purpose::Target, Purpose::Stop],
        "the stop goes last"
    );
    // The entry pays at most the ask plus 5 basis points: 100.01 + 0.05 = 100.06.
    assert_eq!(sent[0].1, d("100.06"));
    assert_eq!(sent[1].1, d("102"));
    assert_eq!(sent[2].1, d("99"));
    let notes = w.notes();
    assert!(
        matches!(
            notes[0],
            Note::Entered {
                strategy: "ORB",
                ..
            }
        ),
        "{notes:?}"
    );
    assert!(
        notes.iter().any(|n| matches!(n, Note::Protected { stop, target: Some(t), .. } if *stop == d("99") && *t == d("102")))
    );
    let held = &w.desk.held()[&sym("AAPL")];
    assert_eq!(
        (held.stop, held.ai_decision, held.entry_reason),
        (d("99"), Some(7), "scripted")
    );
    assert!(
        w.desk.ledger().reserved_usd().is_zero(),
        "the entry's money is no longer reserved"
    );
    let trade = &w.desk.ledger().trades()[0];
    assert_eq!(trade.context.reason, "scripted");
    assert_eq!(trade.context.ai_decision, Some(7));
    w.agree().await;
}

#[tokio::test]
async fn the_target_filling_cancels_the_stop() {
    let mut w = entered(&["AAPL"]).await;
    w.notes();
    w.minute("AAPL", "102.50").await;
    w.minute("AAPL", "102.50").await;
    assert!(w.qty("AAPL").is_zero());
    let notes = w.notes();
    assert!(
        notes.iter().any(|n| matches!(
            n,
            Note::Closed {
                reason: ExitReason::Target,
                ..
            }
        )),
        "{notes:?}"
    );
    // Long after, the price falls through the old stop: nothing more is sold.
    w.minute("AAPL", "95").await;
    w.minute("AAPL", "95").await;
    assert!(w.qty("AAPL").is_zero());
    assert!(w.desk.held().is_empty());
    w.agree().await;
}

#[tokio::test]
async fn the_stop_filling_cancels_the_target() {
    let mut w = entered(&["AAPL"]).await;
    w.notes();
    w.minute("AAPL", "98.50").await;
    w.minute("AAPL", "98.50").await;
    assert!(w.qty("AAPL").is_zero());
    let notes = w.notes();
    assert!(
        notes.iter().any(|n| matches!(
            n,
            Note::Closed {
                reason: ExitReason::Stop,
                ..
            }
        )),
        "{notes:?}"
    );
    w.minute("AAPL", "105").await;
    w.minute("AAPL", "105").await;
    assert!(w.qty("AAPL").is_zero());
    w.agree().await;
}

#[tokio::test]
async fn an_exit_takes_down_the_stop_and_target_before_it_sells() {
    let mut w = entered(&["AAPL"]).await;
    let before = w.sent().len();
    let cx = w.cx();
    w.desk
        .start_exit(&sym("AAPL"), ExitReason::Signal, Purpose::Exit, &cx)
        .await;
    // Nothing sells while either leg may still be working.
    assert!(w.sent()[before..].iter().all(|(p, _)| *p != Purpose::Exit));
    // The cancels arrive, then the exit goes at the bid less 5 basis points.
    w.quote("AAPL", d("99.99"), d("100.01"), d("500"), 1).await;
    w.quote("AAPL", d("99.99"), d("100.01"), d("500"), 1).await;
    let exits: Vec<Decimal> = w.sent()[before..]
        .iter()
        .filter(|(p, _)| *p == Purpose::Exit)
        .map(|(_, x)| *x)
        .collect();
    assert_eq!(exits, [d("99.94")]);
    // The price falls through where the stop was, as the exit fills: the shares are sold once.
    w.minute("AAPL", "97").await;
    w.minute("AAPL", "97").await;
    assert!(w.qty("AAPL").is_zero());
    let notes = w.notes();
    assert!(
        notes.iter().any(|n| matches!(
            n,
            Note::Closed {
                reason: ExitReason::Signal,
                ..
            }
        )),
        "{notes:?}"
    );
    assert!(
        !notes.iter().any(|n| matches!(n, Note::Fault(_))),
        "{notes:?}"
    );
    w.agree().await;
}

#[tokio::test]
async fn an_exit_not_filled_is_priced_again_every_15_seconds_and_from_the_fourth_try_1_percent_under()
 {
    let mut w = entered(&["AAPL"]).await;
    let before = w.sent().len();
    let cx = w.cx();
    w.desk
        .start_exit(&sym("AAPL"), ExitReason::Risk, Purpose::Exit, &cx)
        .await;
    // Quotes with no size on the bid: the simulator can't sell into them, so the exit keeps waiting.
    for _ in 0..14 {
        w.quote("AAPL", d("100.00"), d("100.02"), Decimal::ZERO, 5)
            .await;
    }
    let exits: Vec<Decimal> = w.sent()[before..]
        .iter()
        .filter(|(p, _)| *p == Purpose::Exit)
        .map(|(_, x)| *x)
        .collect();
    assert!(exits.len() >= 4, "{exits:?}");
    // 100.00 less 5 bp is 99.95; 1% under is 99.00.
    assert_eq!(
        &exits[..4],
        [d("99.95"), d("99.95"), d("99.95"), d("99.00")]
    );
    assert!(exits[4..].iter().all(|x| *x == d("99.00")));
    // Never more than one exit order working at a time.
    let working = w.desk.stocks[&sym("AAPL")].exit.as_ref().unwrap();
    assert!(working.order.is_some());
    assert!(w.qty("AAPL") > Decimal::ZERO);
    // The bid comes back: it sells.
    w.quote("AAPL", d("100.00"), d("100.02"), d("500"), 5).await;
    w.quote("AAPL", d("100.00"), d("100.02"), d("500"), 5).await;
    assert!(w.qty("AAPL").is_zero());
    w.agree().await;
}

#[tokio::test]
async fn stops_only_move_up() {
    let mut w = World::new(&["AAPL"]).await;
    let plan = vec![
        (0, enter("99", None)),
        (
            3,
            Signal::MoveStop {
                stop: d("98"),
                reason: "lower",
            },
        ),
        (
            4,
            Signal::MoveStop {
                stop: d("99.50"),
                reason: "higher",
            },
        ),
    ];
    w.desk.assign(&sym("AAPL"), Script::new(plan), None);
    for _ in 0..6 {
        w.minute("AAPL", "100").await;
    }
    let notes = w.notes();
    assert!(
        notes
            .iter()
            .any(|n| matches!(n, Note::Ignored { why, .. } if why.contains("moved down"))),
        "{notes:?}"
    );
    assert!(
        notes.iter().any(|n| matches!(n, Note::StopMoved { from, to, .. } if *from == d("99") && *to == d("99.50"))),
        "{notes:?}"
    );
    let stops: Vec<Decimal> = w
        .sent()
        .iter()
        .filter(|(p, _)| *p == Purpose::Stop)
        .map(|(_, x)| *x)
        .collect();
    assert_eq!(stops, [d("99"), d("99.50")]);
    assert_eq!(w.desk.held()[&sym("AAPL")].stop, d("99.50"));
    assert_eq!(w.desk.stocks[&sym("AAPL")].stop.unwrap().qty, w.qty("AAPL"));
    w.agree().await;
}

#[tokio::test]
async fn an_entry_not_filled_in_60_seconds_is_cancelled_and_its_money_released() {
    let mut w = World::new(&["AAPL"]).await;
    w.desk.assign(
        &sym("AAPL"),
        Script::new(vec![(0, enter("99", None))]),
        None,
    );
    w.minute("AAPL", "100").await;
    assert!(w.desk.ledger().reserved_usd() > Decimal::ZERO);
    // The ask runs away before the entry arrives: its limit of 100.06 never reaches it.
    w.quote("AAPL", d("101.00"), d("101.02"), d("500"), 0).await;
    for _ in 0..13 {
        w.quote("AAPL", d("101.00"), d("101.02"), d("500"), 5).await;
    }
    assert!(w.qty("AAPL").is_zero());
    assert!(w.desk.ledger().reserved_usd().is_zero());
    assert!(w.desk.stocks[&sym("AAPL")].entry.is_none());
    let statuses = ports::ExecutionAdapter::orders(w.desk.venue.actor.adapter())
        .await
        .unwrap();
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].status, BrokerStatus::Cancelled);
    w.agree().await;
}

#[tokio::test]
async fn the_cutoff_cancels_entries_still_working() {
    let mut w = World::new(&["AAPL"]).await;
    w.desk.assign(
        &sym("AAPL"),
        Script::new(vec![(0, enter("99", None))]),
        None,
    );
    w.minute("AAPL", "100").await;
    w.quote("AAPL", d("101.00"), d("101.02"), d("500"), 0).await;
    w.quote("AAPL", d("101.00"), d("101.02"), d("500"), 5).await;
    assert!(w.desk.stocks[&sym("AAPL")].entry.is_some());
    w.desk.cancel_entries().await;
    w.quote("AAPL", d("101.00"), d("101.02"), d("500"), 5).await;
    assert!(w.qty("AAPL").is_zero());
    assert!(w.desk.stocks[&sym("AAPL")].entry.is_none());
    assert!(w.desk.ledger().reserved_usd().is_zero());
    w.agree().await;
}

#[tokio::test]
async fn closed_entries_refuse_new_entries_but_exits_still_go() {
    let mut w = entered(&["AAPL", "MSFT"]).await;
    w.entries_open = false;
    w.desk.assign(
        &sym("MSFT"),
        Script::new(vec![(3, enter("99", None))]),
        None,
    );
    w.minute("MSFT", "100").await;
    w.minute("MSFT", "100").await;
    let notes = w.notes();
    assert!(
        notes.iter().any(|n| matches!(
            n,
            Note::Rejected {
                rule: "R01_SYSTEM_HEALTHY",
                ..
            }
        )),
        "{notes:?}"
    );
    assert!(w.qty("MSFT").is_zero());
    // AAPL's exit still goes.
    let cx = w.cx();
    w.desk
        .start_exit(&sym("AAPL"), ExitReason::Risk, Purpose::Exit, &cx)
        .await;
    for _ in 0..3 {
        w.minute("AAPL", "100").await;
    }
    assert!(w.qty("AAPL").is_zero());
    w.agree().await;
}

#[tokio::test]
async fn with_sending_closed_an_exit_waits_then_goes() {
    let mut w = entered(&["AAPL"]).await;
    w.sending_open = false;
    let before = w.sent().len();
    let cx = w.cx();
    w.desk
        .start_exit(&sym("AAPL"), ExitReason::Risk, Purpose::Exit, &cx)
        .await;
    for _ in 0..3 {
        w.minute("AAPL", "100").await;
    }
    assert_eq!(
        w.sent().len(),
        before,
        "nothing is sent while sending is closed"
    );
    assert!(w.qty("AAPL") > Decimal::ZERO);
    w.sending_open = true;
    for _ in 0..3 {
        w.minute("AAPL", "100").await;
    }
    assert!(w.qty("AAPL").is_zero());
    w.agree().await;
}

#[tokio::test]
async fn a_strategy_that_panics_stops_that_stock_only_until_the_next_session() {
    let mut w = World::new(&["AAPL", "MSFT"]).await;
    let mut bad = Script::new(vec![(1, enter("99", None))]);
    bad.panic_at = Some(0);
    w.desk.assign(&sym("AAPL"), bad, None);
    w.desk.assign(
        &sym("MSFT"),
        Script::new(vec![(0, enter("99", None))]),
        None,
    );
    w.minute("AAPL", "100").await;
    w.now -= TimeDelta::minutes(1);
    w.minute("MSFT", "100").await;
    w.minute("AAPL", "100").await;
    w.now -= TimeDelta::minutes(1);
    w.minute("MSFT", "100").await;
    let notes = w.notes();
    assert!(
        notes.iter().any(
            |n| matches!(n, Note::StrategyFault { message, .. } if message.contains("planted"))
        )
    );
    assert_eq!(w.desk.blocks(&sym("AAPL")), BTreeSet::from([Block::Fault]));
    assert!(w.qty("AAPL").is_zero(), "the panicking stock stops");
    assert!(w.qty("MSFT") > Decimal::ZERO, "the other stock carries on");
    w.desk
        .open(at(24 * 60), session().succ_opt().unwrap())
        .await;
    assert!(
        w.desk.blocks(&sym("AAPL")).is_empty(),
        "cleared at the next session"
    );
    w.agree().await;
}

#[tokio::test]
async fn the_morning_check_places_a_missing_stop_again() {
    let mut w = entered(&["AAPL"]).await;
    w.desk.drop_stop(&sym("AAPL")).await;
    w.quote("AAPL", d("99.99"), d("100.01"), d("500"), 1).await;
    assert!(w.desk.stocks[&sym("AAPL")].stop.is_none());
    w.notes();
    w.desk.check_stops().await;
    let notes = w.notes();
    assert_eq!(
        notes,
        [Note::StopPlacedAgain {
            symbol: sym("AAPL"),
            stop: d("99")
        }]
    );
    let stop = w.desk.stocks[&sym("AAPL")].stop.unwrap();
    assert_eq!((stop.price, stop.qty), (d("99"), w.qty("AAPL")));
    // Run again with the stop in place, it does nothing.
    w.desk.check_stops().await;
    assert!(w.notes().is_empty());
    w.agree().await;
}

#[tokio::test]
async fn a_new_assignment_waits_for_the_open_position_to_close() {
    let mut w = entered(&["AAPL"]).await;
    let mut next = Script::new(Vec::new());
    next.horizon = Horizon::MultiDay;
    assert!(w.desk.assign(&sym("AAPL"), next, Some(9)));
    assert_eq!(w.desk.held()[&sym("AAPL")].strategy, "ORB");
    assert_eq!(
        w.desk.stocks[&sym("AAPL")]
            .runner
            .as_ref()
            .unwrap()
            .horizon(),
        Horizon::Intraday
    );
    w.minute("AAPL", "102.50").await;
    w.minute("AAPL", "102.50").await;
    assert!(w.qty("AAPL").is_zero());
    let st = &w.desk.stocks[&sym("AAPL")];
    assert_eq!(st.runner.as_ref().unwrap().horizon(), Horizon::MultiDay);
    assert_eq!(st.ai_decision, Some(9));
    w.agree().await;
}

#[tokio::test]
async fn an_entry_pays_at_most_a_quarter_percent_over_the_signal_bars_close() {
    let mut w = World::new(&["AAPL"]).await;
    w.desk.assign(
        &sym("AAPL"),
        Script::new(vec![(0, enter("99", Some("102")))]),
        Some(7),
    );
    // The bar closes at 100 but the ask is already 100.40: the ask plus 5 basis points would be 100.45, and the
    // close plus 0.25% is 100.25, the lower of the two.
    w.minute_quoted("AAPL", "100", d("100.39"), d("100.40"))
        .await;
    let sent = w.sent();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0], (Purpose::Entry, d("100.25")));
}

#[tokio::test]
async fn an_exit_takes_down_the_target_too_so_a_jump_through_it_sells_once() {
    let mut w = entered(&["AAPL"]).await;
    let held = w.qty("AAPL");
    let cx = w.cx();
    w.desk
        .start_exit(&sym("AAPL"), ExitReason::Signal, Purpose::Exit, &cx)
        .await;
    // The cancels arrive on quotes the simulator won't trade against, so the exit is sent but can't fill yet.
    w.quote("AAPL", d("99.99"), d("100.01"), Decimal::ZERO, 1)
        .await;
    w.quote("AAPL", d("99.99"), d("100.01"), Decimal::ZERO, 1)
        .await;
    assert!(w.sent().iter().any(|(p, _)| *p == Purpose::Exit));
    assert_eq!(w.qty("AAPL"), held);
    // Then the price jumps through where the target was (102): only the exit may sell.
    w.minute("AAPL", "103").await;
    w.minute("AAPL", "103").await;
    assert!(w.qty("AAPL").is_zero());
    let notes = w.notes();
    assert!(
        !notes.iter().any(|n| matches!(n, Note::Fault(_))),
        "{notes:?}"
    );
    w.agree().await;
}

/// The cancels go out as the price jumps through the target: whichever the simulator does first, the target's fill
/// or its cancel, the shares are sold once, because the exit waits until both legs are known to be gone.
#[tokio::test]
async fn an_exit_racing_a_target_fill_still_sells_once() {
    let mut w = entered(&["AAPL"]).await;
    let cx = w.cx();
    w.desk
        .start_exit(&sym("AAPL"), ExitReason::Signal, Purpose::Exit, &cx)
        .await;
    for _ in 0..3 {
        w.minute("AAPL", "103").await;
    }
    assert!(w.qty("AAPL").is_zero());
    let notes = w.notes();
    assert!(
        !notes.iter().any(|n| matches!(n, Note::Fault(_))),
        "{notes:?}"
    );
    w.agree().await;
}

#[tokio::test]
async fn an_entrys_stop_and_target_are_rounded_down_to_the_cent() {
    let mut w = World::new(&["AAPL"]).await;
    w.desk.assign(
        &sym("AAPL"),
        Script::new(vec![(0, enter("99.019", Some("102.019")))]),
        None,
    );
    w.minute("AAPL", "100").await;
    w.minute("AAPL", "100").await;
    assert_eq!(
        w.sent(),
        [
            (Purpose::Entry, d("100.06")),
            (Purpose::Target, d("102.01")),
            (Purpose::Stop, d("99.01"))
        ]
    );
    let held = &w.desk.held()[&sym("AAPL")];
    assert_eq!((held.stop, held.target), (d("99.01"), Some(d("102.01"))));
    w.agree().await;
}

#[tokio::test]
async fn an_entry_takes_no_more_than_its_share_of_a_minutes_volume() {
    let mut w = World::new(&["AAPL"]).await;
    // 1% of the median minute's 10,000 shares is 100 shares, under what the risk and position limits allow.
    let mut limits = w.desk.limits().clone();
    limits.max_participation_pct = Decimal::ONE;
    w.desk.set_limits(limits);
    w.desk.assign(
        &sym("AAPL"),
        Script::new(vec![(0, enter("99", Some("102")))]),
        None,
    );
    w.minute("AAPL", "100").await;
    let notes = w.notes();
    assert!(
        matches!(&notes[0], Note::Entered { qty, .. } if *qty == d("100")),
        "{notes:?}"
    );
}

#[tokio::test]
async fn the_days_own_cutoff_decides_a_late_entry_not_the_limits_usual_one() {
    // The limits say entries stop 60 minutes before the close; today's calendar says 15 minutes (at 375).
    for (minute, enters) in [(340, true), (374, false)] {
        let mut w = World::new(&["AAPL"]).await;
        let mut limits = w.desk.limits().clone();
        limits.entry_cutoff_minutes = 60;
        w.desk.set_limits(limits);
        w.desk.assign(
            &sym("AAPL"),
            Script::new(vec![(minute, enter("99", Some("102")))]),
            None,
        );
        w.now = at(minute);
        w.minute("AAPL", "100").await;
        let notes = w.notes();
        assert_eq!(
            notes.iter().any(|n| matches!(n, Note::Entered { .. })),
            enters,
            "minute {minute}: {notes:?}"
        );
        if !enters {
            assert!(
                notes
                    .iter()
                    .any(|n| matches!(n, Note::Rejected { rule, .. } if *rule == "R06_SESSION")),
                "{notes:?}"
            );
        }
    }
}

#[tokio::test]
async fn an_entry_too_small_to_size_is_dropped_before_the_risk_check() {
    let mut w = World::new(&["AAPL"]).await;
    // Not one share fits under an order cap of 50 CAD.
    let mut limits = w.desk.limits().clone();
    limits.max_order_value_cad = d("50");
    w.desk.set_limits(limits);
    w.desk.assign(
        &sym("AAPL"),
        Script::new(vec![(0, enter("99", Some("102")))]),
        None,
    );
    w.minute("AAPL", "100").await;
    let notes = w.notes();
    assert_eq!(
        notes,
        [Note::Rejected {
            symbol: sym("AAPL"),
            strategy: "ORB",
            rule: "S02_SIZE_BELOW_ONE_SHARE",
            why: "limited by max order value".into(),
            limit: d("100.06"),
            stop: d("99"),
            target: Some(d("102")),
            at: at(1),
        }]
    );
    assert!(w.sent().is_empty());
    assert!(
        w.desk.booked().is_empty(),
        "sizing's refusal is no risk decision: {:?}",
        w.desk.booked()
    );
}

#[tokio::test]
async fn the_cost_check_counts_on_the_price_plan_in_settings() {
    // 14 shares at 10.02, all that an order of 200 CAD buys, for 8.12 USD at the target. In and out costs 1.06 USD
    // on Tiered, with the spread, and 2.28 USD on Fixed: over a fifth of the profit.
    for plan in [PricePlan::Tiered, PricePlan::Fixed] {
        let mut w = World::new(&["AAPL"]).await;
        let mut limits = w.desk.limits().clone();
        limits.max_order_value_cad = d("200");
        w.desk.set_limits(limits);
        w.desk.set_model(sim::model::Model {
            plan,
            ..Default::default()
        });
        w.desk.assign(
            &sym("AAPL"),
            Script::new(vec![(0, enter("9.70", Some("10.60")))]),
            None,
        );
        w.minute("AAPL", "10").await;
        w.quote("AAPL", d("9.99"), d("10.01"), d("500"), 1).await;
        let notes = w.notes();
        match plan {
            PricePlan::Tiered => {
                assert_eq!(w.qty("AAPL"), d("14"), "{notes:?}");
                // 0.35, then 14 shares at 0.0032 for the exchange and the clearing, and a hundredth of a cent more.
                let fees = w.desk.ledger().trades()[0].fees_usd;
                assert!(fees >= d("0.3948") && fees < d("0.3960"), "{fees}");
            }
            PricePlan::Fixed => {
                assert_eq!(w.qty("AAPL"), Decimal::ZERO);
                let [Note::Rejected { rule, why, .. }] = &notes[..] else {
                    panic!("one refusal: {notes:?}");
                };
                assert_eq!(*rule, "S03_COSTS_TOO_HIGH");
                assert_eq!(
                    why,
                    "getting in and out of 14 costs USD 2.28, over 20% of the planned profit of USD 8.12"
                );
            }
        }
    }
}

#[tokio::test]
async fn a_fill_costs_what_the_price_plan_in_settings_says() {
    // 14 shares at 10.02 again, with a target far enough for both plans. Fixed charges its minimum of a dollar.
    for (plan, from, below) in [
        (PricePlan::Tiered, "0.3948", "0.3960"),
        (PricePlan::Fixed, "1.0000", "1.0010"),
    ] {
        let mut w = World::new(&["AAPL"]).await;
        let mut limits = w.desk.limits().clone();
        limits.max_order_value_cad = d("200");
        w.desk.set_limits(limits);
        w.desk.set_model(sim::model::Model {
            plan,
            ..Default::default()
        });
        w.desk.assign(
            &sym("AAPL"),
            Script::new(vec![(0, enter("9.70", Some("12")))]),
            None,
        );
        w.minute("AAPL", "10").await;
        w.quote("AAPL", d("9.99"), d("10.01"), d("500"), 1).await;
        let notes = w.notes();
        assert_eq!(w.qty("AAPL"), d("14"), "{plan:?}: {notes:?}");
        let fees = w.desk.ledger().trades()[0].fees_usd;
        assert!(fees >= d(from) && fees < d(below), "{plan:?}: {fees}");
    }
}

#[tokio::test]
async fn a_position_is_worth_its_last_regular_price_after_the_close() {
    let mut w = entered(&["AAPL"]).await;
    let qty = w.qty("AAPL");
    w.now = at(388);
    w.minute("AAPL", "101").await;
    assert_eq!(w.desk.ledger().market_value_usd(), qty * d("101"));
    // At the close the last bar's price counts, not the quote after it.
    w.minute_quoted("AAPL", "101.50", d("90"), d("100")).await;
    assert_eq!(w.now, at(390));
    assert_eq!(w.desk.ledger().market_value_usd(), qty * d("101"));
    w.desk.close(at(390)).await;
    let value = qty * d("101.50");
    assert_eq!(w.desk.ledger().market_value_usd(), value, "at the close");
    w.quote("AAPL", d("80"), d("100"), d("500"), 60).await;
    assert_eq!(w.desk.ledger().market_value_usd(), value, "after the close");
    // The next day's quotes before the open change nothing either, and from the open on they count.
    w.now = at(-1);
    w.quote("AAPL", d("89"), d("91"), d("500"), 0).await;
    assert_eq!(w.desk.ledger().market_value_usd(), value, "before the open");
    w.now = at(2);
    w.quote("AAPL", d("99"), d("101"), d("500"), 0).await;
    assert_eq!(w.desk.ledger().market_value_usd(), qty * d("100"));
}

/// Daily closes for the second version of Trend Pullback: a stock that rose for months and fell for three days, and
/// the S&P 500's fund above its 200-day average or under it.
fn pulled_back(market_up: bool) -> impl Fn(&str) -> Vec<Decimal> {
    move |s| match s {
        "SPY" if market_up => (400..605).map(Decimal::from).collect(),
        "SPY" => (400..605).rev().map(Decimal::from).collect(),
        _ => (140..197)
            .map(|half| Decimal::new(half * 5, 1))
            .chain([97, 96, 95].map(Decimal::from))
            .collect(),
    }
}

/// NVDA with version 2 at its defaults, its strength as `day`'s search ranked it, and two closes above VWAP after
/// 10:00.
async fn strong_pullback(market_up: bool, strength: Option<(NaiveDate, &str)>) -> World {
    let mut w = World::after(&["NVDA", "SPY"], pulled_back(market_up)).await;
    if let Some((day, s)) = strength {
        w.desk.set_strengths(day, [(sym("NVDA"), d(s))].into());
    }
    let v2 = crate::runner::runner("TREND_PULLBACK", 2, &BTreeMap::new()).unwrap();
    assert!(w.desk.assign(&sym("NVDA"), v2, Some(7)));
    two_closes_above_vwap(&mut w).await;
    w
}

/// From 10:00: a minute at the day's price so far, already quoted a dollar higher, and two at that dollar.
async fn two_closes_above_vwap(w: &mut World) {
    w.now = at(30);
    w.minute_quoted("NVDA", "95", d("95.99"), d("96.01")).await;
    w.minute("NVDA", "96").await;
    w.minute("NVDA", "96").await;
}

#[tokio::test]
async fn the_longer_hold_buys_a_strong_stock_while_the_market_rises() {
    let mut w = strong_pullback(true, Some((session(), "80.1"))).await;
    let notes = w.notes();
    assert!(
        matches!(&notes[0], Note::Entered { strategy: "TREND_PULLBACK", at: t, .. } if *t == at(32)),
        "{notes:?}"
    );
    // The stop is three times the day's usual two dollars under the close it bought at, and there is no target.
    assert_eq!(
        w.sent(),
        [(Purpose::Entry, d("96.05")), (Purpose::Stop, d("90")),]
    );
    let h = &w.desk.held()[&sym("NVDA")];
    assert_eq!((h.version, h.own_exits, h.target), (2, true, None));
    let t = &w.desk.ledger().trades()[0].context;
    assert_eq!(
        (t.strategy.as_deref(), t.strategy_version, t.reason.as_str()),
        (Some("TREND_PULLBACK"), Some(2), "STRONG_PULLBACK")
    );
    w.agree().await;
}

#[tokio::test]
async fn an_entry_the_market_or_the_stocks_strength_forbids_is_noted_once_a_day() {
    let yesterday = session().pred_opt().unwrap();
    for (market_up, strength, why) in [
        (
            false,
            Some((session(), "95")),
            "the S&P 500 last closed under its 200-day average",
        ),
        (true, None, "its strength isn't known today"),
        (
            true,
            Some((yesterday, "95")),
            "its strength isn't known today",
        ),
        (
            true,
            Some((session(), "80")),
            "its strength is 80, and it must be over 80",
        ),
    ] {
        let mut w = strong_pullback(market_up, strength).await;
        assert_eq!(
            w.notes(),
            [Note::Rejected {
                symbol: sym("NVDA"),
                strategy: "TREND_PULLBACK",
                rule: "E01_NOT_ALLOWED_TODAY",
                why: why.into(),
                limit: d("96.05"),
                stop: d("90"),
                target: None,
                at: at(32),
            }]
        );
        assert!(w.sent().is_empty());
        assert!(w.desk.booked().is_empty(), "no order, so no risk decision");
        // The next session says it again.
        w.desk.open(at(0), session()).await;
        two_closes_above_vwap(&mut w).await;
        assert_eq!(w.notes().len(), 1);
    }
}

#[tokio::test]
async fn a_strategy_that_may_hold_longer_than_the_account_allows_is_refused() {
    let mut w = World::after(&["NVDA", "SPY"], pulled_back(true)).await;
    w.desk
        .set_strengths(session(), [(sym("NVDA"), d("95"))].into());
    let mut limits = w.desk.limits().clone();
    limits.max_holding_days = 59;
    w.desk.set_limits(limits);
    let v2 = crate::runner::runner("TREND_PULLBACK", 2, &BTreeMap::new()).unwrap();
    w.desk.assign(&sym("NVDA"), v2, None);
    two_closes_above_vwap(&mut w).await;
    let notes = w.notes();
    let [Note::Rejected { rule, why, .. }] = &notes[..] else {
        panic!("one refusal: {notes:?}");
    };
    assert_eq!(*rule, "E02_HOLDS_TOO_LONG");
    assert_eq!(
        why,
        "TREND_PULLBACK holds up to 60 days, over the limit of 59"
    );
    assert!(w.sent().is_empty());
}

#[tokio::test]
async fn a_strategy_is_told_what_the_position_risked_and_its_highest_daily_close_since_the_entry() {
    let mut w = strong_pullback(true, Some((session(), "95"))).await;
    let nvda = sym("NVDA");
    let v = w.desk.view(&nvda).unwrap();
    assert_eq!(
        (v.entry_version, v.days_held, v.risk, v.highest_close),
        (2, 1, d("6.05"), None),
        "from the order's limit to its first stop, and no close since the entry yet"
    );
    // Each morning's history has the sessions since, the entry's own first. The days before it don't count.
    let day = |n: i64| at(0) + TimeDelta::days(n);
    let mut daily: Vec<Bar> = vec![daily_bar("NVDA", day(-1), d("120"))];
    for (n, close, highest) in [(0, "97", "97"), (1, "104", "104"), (2, "101", "104")] {
        daily.push(daily_bar("NVDA", day(n), d(close)));
        w.desk
            .seed_history(&nvda, daily.clone(), vec![vec![Decimal::from(10_000); 390]]);
        let next = day(n + 1);
        w.desk.open(next, next.date_naive()).await;
        let v = w.desk.view(&nvda).unwrap();
        assert_eq!(
            (v.days_held, v.risk, v.highest_close),
            (n as u32 + 2, d("6.05"), Some(d(highest)))
        );
    }
}

#[test]
fn a_position_is_kept_with_its_strategys_version() {
    let kept = |version: u32| {
        let step = crate::runner::runner("TREND_PULLBACK", version, &BTreeMap::new()).unwrap();
        let h = Held {
            strategy: "TREND_PULLBACK",
            version,
            horizon: Horizon::MultiDay,
            own_exits: version == 2,
            entry_session: session(),
            sessions: 9,
            stop: d("101.20"),
            target: None,
            one_r: d("6.05"),
            ai_decision: Some(7),
            entry_reason: "STRONG_PULLBACK",
        };
        (format!("{h:?}"), held_json(&h, Some(step.params_json())))
    };
    for version in [1, 2] {
        let (was, json) = kept(version);
        let (h, step) = held_from_json("NVDA", &json).unwrap();
        assert_eq!(format!("{h:?}"), was);
        let step = step.unwrap();
        assert_eq!((step.code(), step.version()), ("TREND_PULLBACK", version));
    }
    // A build from before the second version wrote none down: the first is meant.
    let (was, mut json) = kept(1);
    json.as_object_mut().unwrap().remove("version");
    assert_eq!(
        format!("{:?}", held_from_json("NVDA", &json).unwrap().0),
        was
    );
    json["version"] = 3.into();
    let refused = held_from_json("NVDA", &json).err().unwrap();
    assert_eq!(
        refused,
        "NVDA was entered by TREND_PULLBACK v3, which is no longer a strategy"
    );
}

#[tokio::test]
async fn another_version_of_the_same_strategy_is_another_assignment() {
    let mut w = World::new(&["AAPL"]).await;
    let script = |version: u32| {
        let mut s = Script::new(Vec::new());
        s.version = version;
        s
    };
    let aapl = sym("AAPL");
    assert!(w.desk.assign(&aapl, script(1), Some(1)));
    assert!(!w.desk.assign(&aapl, script(1), Some(2)), "nothing changed");
    assert!(w.desk.assign(&aapl, script(2), Some(3)));
    assert_eq!(w.desk.assignment(&aapl), Some(("ORB", 2)));
}
