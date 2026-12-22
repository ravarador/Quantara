//! Five synthetic Virtual days (Stage 5, B27; criterion 3, offline): a scripted bot trades three stocks against the
//! simulator, every fill goes into the ledger with Virtual's commission and fees, entries buy their USD with CAD as
//! needed, and after each day a recomputation from the rows matches the balances and positions. The run is
//! repeated and gives the same rows (Doc 13: same input, same output).
use calendar::Calendar;
use chrono::{DateTime, NaiveDate, Utc};
use domain::{
    AccountId, BotId, Currency, IntentId, MarketEvent, OrderIntent, OrderSpec, OrderType, Purpose,
    RiskDecisionId, Side, Symbol, TimeInForce, Virtual,
};
use execution::ledger::{
    Budget, DEFAULT_FX_FEE_RATE, EntryContext, EntryKind, ExitReason, Fill, FxQuote, Ledger, Link,
    Reservation, Why,
};
use execution::{BROKER_INBOX, SimAdapter};
use ports::{BrokerEvent, BrokerStatus, ExecutionAdapter};
use rust_decimal::{Decimal, RoundingStrategy};
use sim::costs::{Plan, RegFees, Schedule, Segment, reg_fees};
use sim::engine::Input;
use std::collections::{BTreeMap, HashMap};
use testkit::{DaySpec, SymbolSpec};
use tokio::sync::mpsc;

const ACCT: AccountId<Virtual> = AccountId::from_u128(1);
const QTY: i64 = 20;

struct Order {
    symbol: Symbol,
    purpose: Purpose,
    bot: BotId,
}

struct Bot {
    sim: SimAdapter,
    events: mpsc::Receiver<BrokerEvent>,
    ledger: Ledger<Virtual>,
    orders: HashMap<IntentId, Order>,
    segments: HashMap<IntentId, Segment>,
    next_intent: u128,
    epoch: DateTime<Utc>,
    now: DateTime<Utc>,
    session: NaiveDate,
    usd_cad: Decimal,
    /// Bars seen today and the bar each position was bought at, by stock.
    bars: BTreeMap<Symbol, usize>,
    bought_at: BTreeMap<Symbol, (NaiveDate, usize)>,
    working: BTreeMap<Symbol, IntentId>,
    commissions: Decimal,
}

fn bot_for(s: &Symbol) -> BotId {
    BotId::from_u128(if s.as_str() == "NVDA" { 2 } else { 1 })
}

impl Bot {
    fn new(epoch: DateTime<Utc>) -> Bot {
        let (tx, rx) = mpsc::channel(BROKER_INBOX);
        let mut ledger = Ledger::new();
        ledger
            .deposit(Currency::Cad, Decimal::from(100_000), epoch)
            .unwrap();
        ledger
            .set_allocation(BotId::from_u128(1), Decimal::from(60))
            .unwrap();
        ledger
            .set_allocation(BotId::from_u128(2), Decimal::from(40))
            .unwrap();
        Bot {
            sim: SimAdapter::with_events(tx),
            events: rx,
            ledger,
            orders: HashMap::new(),
            segments: HashMap::new(),
            next_intent: 0,
            epoch,
            now: epoch,
            session: epoch.date_naive(),
            usd_cad: Decimal::ONE,
            bars: BTreeMap::new(),
            bought_at: BTreeMap::new(),
            working: BTreeMap::new(),
            commissions: Decimal::ZERO,
        }
    }

    fn ms(&self, at: DateTime<Utc>) -> i64 {
        (at - self.epoch).num_milliseconds()
    }

    async fn market(&mut self, symbol: &Symbol, input: Input) {
        self.sim.market(symbol, input).await.unwrap();
        self.drain();
    }

    /// What the account actor does with the simulator's news: each fill into the ledger with its costs.
    fn drain(&mut self) {
        while let Ok(e) = self.events.try_recv() {
            match e {
                BrokerEvent::Fill(x) => {
                    let o = &self.orders[&x.intent];
                    let side = o.purpose.side();
                    let seg = self.segments.entry(x.intent).or_default();
                    let sim_side = match side {
                        Side::Buy => sim::engine::Side::Buy,
                        Side::Sell => sim::engine::Side::Sell,
                    };
                    // Commission plus regulatory fees, rounded up to 4 places (Doc 9, 9.5).
                    let commission =
                        (seg.execution(&Schedule::of(Plan::default()), x.qty, x.price)
                            + reg_fees(&RegFees::default(), sim_side, x.qty, x.price))
                        .round_dp_with_strategy(4, RoundingStrategy::ToPositiveInfinity);
                    self.commissions += commission;
                    let why = match o.purpose {
                        Purpose::Entry => Why::Entry(EntryContext {
                            strategy: Some("SCRIPTED".into()),
                            reason: format!("bar {}", self.bars[&o.symbol]),
                            ..EntryContext::default()
                        }),
                        Purpose::Flatten => Why::Exit(ExitReason::Cutoff),
                        _ => Why::Exit(ExitReason::Signal),
                    };
                    let recorded = self
                        .ledger
                        .record_fill(Fill {
                            exec_id: x.exec_id.clone(),
                            intent: Some(x.intent),
                            bot: Some(o.bot),
                            symbol: o.symbol.clone(),
                            side,
                            qty: x.qty,
                            price: x.price,
                            commission,
                            at: self.now,
                            session: self.session,
                            usd_cad: self.usd_cad,
                            why,
                        })
                        .unwrap();
                    assert!(recorded, "{} recorded twice", x.exec_id);
                }
                BrokerEvent::Commission(_) => unreachable!("the simulator sends none"),
                BrokerEvent::Status { intent, status } => {
                    if matches!(status, BrokerStatus::Filled | BrokerStatus::Cancelled) {
                        self.ledger.release(intent);
                        let o = &self.orders[&intent];
                        if self.working.get(&o.symbol) == Some(&intent) {
                            self.working.remove(&o.symbol);
                        }
                    }
                }
            }
        }
    }

    async fn send(
        &mut self,
        symbol: &Symbol,
        purpose: Purpose,
        qty: Decimal,
        order_type: OrderType,
    ) {
        self.next_intent += 1;
        let id = IntentId::from_u128(self.next_intent);
        let intent = OrderIntent {
            id,
            account: ACCT,
            bot: Some(bot_for(symbol)),
            symbol: symbol.clone(),
            spec: OrderSpec::new(purpose, qty, order_type, TimeInForce::Day).unwrap(),
            risk_decision: RiskDecisionId::from_u128(self.next_intent),
        };
        self.orders.insert(
            id,
            Order {
                symbol: symbol.clone(),
                purpose,
                bot: bot_for(symbol),
            },
        );
        self.working.insert(symbol.clone(), id);
        self.sim.submit(&intent).await.unwrap();
        self.drain();
    }

    /// The scripted bot, at each quote: buy 20 shares every 40 bars when flat (until 20 bars before the close), sell
    /// after 25 bars, and flatten 5 bars before the close, which catches the day's last buy. AAPL bought on the first and third days is held overnight and sold at the next day's
    /// tenth bar.
    async fn decide(&mut self, q: &domain::Quote, last_bar: usize, day: usize) {
        let s = q.symbol.clone();
        let i = self.bars[&s];
        let held = self.ledger.position(&s).map(|p| p.qty);
        if self.working.contains_key(&s) {
            return;
        }
        match (held, self.bought_at.get(&s).copied()) {
            (None, _) if i % 40 == 5 && i + 20 < last_bar => {
                let limit = q.ask + Decimal::new(5, 2);
                let qty = Decimal::from(QTY);
                let r = Reservation::new(Some(bot_for(&s)), qty, limit, Decimal::new(105, 2));
                let budget = Budget {
                    equity_cad: self.ledger.equity_cad(self.usd_cad),
                    usd_cad: self.usd_cad,
                };
                let quote = FxQuote {
                    ask: self.usd_cad + Decimal::new(5, 4),
                    at: q.at,
                };
                let id = IntentId::from_u128(self.next_intent + 1);
                self.ledger
                    .reserve_entry(id, r, budget, quote, DEFAULT_FX_FEE_RATE, q.at)
                    .unwrap();
                self.bought_at.insert(s.clone(), (self.session, i));
                self.send(&s, Purpose::Entry, qty, OrderType::Limit { limit })
                    .await;
            }
            (Some(qty), Some((bought, at))) => {
                let overnight = s.as_str() == "AAPL" && (day == 0 || day == 2);
                let sell = if bought == self.session {
                    !overnight && (i >= at + 25 || i + 5 >= last_bar)
                } else {
                    i >= 10
                };
                if sell {
                    let purpose = if i + 5 >= last_bar {
                        Purpose::Flatten
                    } else {
                        Purpose::Exit
                    };
                    self.send(&s, purpose, qty, OrderType::Market).await;
                }
            }
            _ => {}
        }
    }

    async fn day(&mut self, day: usize, spec: &DaySpec, session: NaiveDate) {
        self.session = session;
        self.usd_cad = Decimal::new(13_800 + 10 * day as i64, 4);
        self.bars.clear();
        let built = spec.build();
        let last_bar = built.bars().count() / spec.symbols.len();
        let first = spec.symbols[0].symbol.clone();
        self.now = spec.open;
        self.market(
            &first,
            Input::Open {
                t: self.ms(spec.open),
            },
        )
        .await;
        let mut totals: BTreeMap<Symbol, Decimal> = BTreeMap::new();
        for e in &built.events {
            match e {
                MarketEvent::Bar(b) => {
                    self.now = b.end();
                    let total = totals.entry(b.symbol.clone()).or_default();
                    *total += b.volume;
                    let total = *total;
                    *self.bars.entry(b.symbol.clone()).or_default() += 1;
                    let t = self.ms(b.end());
                    self.market(
                        &b.symbol,
                        Input::Trade {
                            t,
                            price: b.close,
                            size: b.volume,
                            total,
                        },
                    )
                    .await;
                }
                MarketEvent::Quote(q) => {
                    self.now = q.at;
                    let t = self.ms(q.at);
                    self.market(
                        &q.symbol,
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
                    self.ledger.mark(&q.symbol, q.mid());
                    self.decide(q, last_bar, day).await;
                }
                _ => {}
            }
        }
        self.now = spec.close;
        self.market(
            &first,
            Input::Close {
                t: self.ms(spec.close),
            },
        )
        .await;
    }
}

fn days() -> Vec<(DaySpec, NaiveDate)> {
    let cal = Calendar::nyse();
    let mut date = NaiveDate::from_ymd_opt(2026, 11, 30).unwrap();
    let mut out = Vec::new();
    for n in 0..5u64 {
        let s = cal.next_session(date).unwrap().clone();
        date = s.date;
        let spec = DaySpec {
            open: s.open,
            close: s.close,
            bar_seconds: 60,
            seed: 2026_1200 + n,
            symbols: vec![
                SymbolSpec::new("AAPL", 19_000),
                SymbolSpec::new("MSFT", 40_000),
                SymbolSpec::new("NVDA", 14_000),
            ],
        };
        out.push((spec, s.date));
    }
    out
}

/// Runs the five days, checking the ledger after each, and returns it with the simulator's own executions.
async fn five_days() -> (Ledger<Virtual>, Vec<ports::Execution>, Decimal) {
    let days = days();
    let mut bot = Bot::new(days[0].0.open - chrono::TimeDelta::hours(1));
    for (n, (spec, date)) in days.iter().enumerate() {
        bot.day(n, spec, *date).await;
        bot.ledger
            .check()
            .unwrap_or_else(|e| panic!("after day {}: {e:?}", n + 1));
        // Every entry that didn't fill expired at the close: nothing stays reserved overnight.
        assert!(bot.ledger.reservations().is_empty(), "day {}", n + 1);
    }
    let execs = bot.sim.executions().await.unwrap();
    (bot.ledger, execs, bot.commissions)
}

#[tokio::test]
async fn five_synthetic_virtual_days_recompute_to_the_same_balances() {
    let (l, execs, commissions) = five_days().await;
    // The five sessions, from the calendar.
    let sessions: Vec<NaiveDate> = days().iter().map(|(_, d)| *d).collect();
    assert_eq!(
        sessions,
        [
            "2026-12-01",
            "2026-12-02",
            "2026-12-03",
            "2026-12-04",
            "2026-12-07"
        ]
        .map(|s| s.parse::<NaiveDate>().unwrap())
    );

    // Every fill the simulator made is in the ledger once, in order.
    let ids: Vec<&str> = l.executions().iter().map(|f| f.exec_id.as_str()).collect();
    let theirs: Vec<&str> = execs.iter().map(|e| e.exec_id.as_str()).collect();
    assert_eq!(ids, theirs);

    // The recomputation, and the sums straight from the rows.
    let r = l.recompute();
    assert_eq!(
        (r.cad, r.usd),
        (l.cash(Currency::Cad), l.cash(Currency::Usd))
    );
    for c in [Currency::Cad, Currency::Usd] {
        let sum: Decimal = l
            .entries()
            .iter()
            .filter(|e| e.currency == c)
            .map(|e| e.amount)
            .sum();
        assert_eq!(l.cash(c), sum);
    }
    let fees: Decimal = l
        .entries()
        .iter()
        .filter(|e| e.kind == EntryKind::Commission)
        .map(|e| e.amount)
        .sum();
    assert_eq!(-fees, commissions);
    for (s, p) in l.positions() {
        let net: Decimal = l
            .executions()
            .iter()
            .filter(|f| &f.symbol == s)
            .map(|f| match f.side {
                Side::Buy => f.qty,
                Side::Sell => -f.qty,
            })
            .sum();
        assert_eq!(p.qty, net, "{s}");
    }

    // It traded: round trips on every day, some held overnight, USD bought with CAD and no USD left short.
    let closed: Vec<_> = l
        .trades()
        .iter()
        .filter_map(|t| t.closed.as_ref())
        .collect();
    assert!(closed.len() >= 100, "{} closed trades", closed.len());
    assert_eq!(closed.iter().filter(|c| c.held_overnight).count(), 2);
    // Each stock's last buy of the day is flattened, except AAPL's on the two days it is held overnight.
    let cutoff = closed
        .iter()
        .filter(|c| c.reason == ExitReason::Cutoff)
        .count();
    assert_eq!(cutoff, 5 * 3 - 2);
    assert!(closed.iter().any(|c| c.reason == ExitReason::Signal));
    assert!(!l.conversions().is_empty());
    assert!(l.cash(Currency::Usd) >= Decimal::ZERO);
    assert!(l.entries().iter().any(|e| matches!(e.link, Link::Fx(_))));
    let net: Decimal = closed.iter().map(|c| c.net_usd).sum();
    assert_eq!(net, r.closed_net_usd);
}

#[tokio::test]
async fn the_same_five_days_give_the_same_rows() {
    let (a, _, _) = five_days().await;
    let (b, _, _) = five_days().await;
    assert_eq!(a.entries(), b.entries());
    assert_eq!(a.trades(), b.trades());
    assert_eq!(a.positions(), b.positions());
}

/// What a start does with the rows the database kept (Stage 5, B54): the history done again gives the same books.
#[tokio::test]
async fn five_days_done_again_from_their_own_rows_are_the_same_books() {
    let (l, _, _) = five_days().await;
    let again = Ledger::replay(l.past().unwrap()).unwrap();
    assert_eq!(again.entries(), l.entries());
    assert_eq!(again.executions(), l.executions());
    assert_eq!(again.conversions(), l.conversions());
    assert_eq!(again.positions(), l.positions());
    for c in [Currency::Cad, Currency::Usd] {
        assert_eq!(again.cash(c), l.cash(c));
    }
    assert!(again.reservations().is_empty());
    assert!(again.check().is_ok());
    // The journal is the same but for the prices seen between the fills, which no row holds.
    let plain = |l: &Ledger<Virtual>| {
        l.trades()
            .iter()
            .cloned()
            .map(|mut t| {
                (t.low, t.high) = (Decimal::ZERO, Decimal::ZERO);
                if let Some(c) = &mut t.closed {
                    (c.mae_pct, c.mfe_pct) = (Decimal::ZERO, Decimal::ZERO);
                }
                t
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(plain(&again), plain(&l));
    assert!(l.trades().len() > 100);
}
