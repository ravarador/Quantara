//! Trend Pullback's second version on a Paper account, over six synthetic sessions from Tuesday 1 December 2026,
//! against the stand-in IBKR of [`standin`]. It is bought through IBKR with its stop and a take-profit too far away to
//! fill, held without the AI being asked, and sold by the stop that IBKR holds, which was raised in place as the
//! price rose. A start in the middle of the hold changes nothing. Nothing here can reach IBKR.

mod standin;

use broker_ibkr::adapter::{IbkrAdapter, Options};
use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use chrono_tz::America::New_York;
use domain::{AccountId, Bar, BotId, Currency, Env, Paper, PriceLabel, Quote, Symbol};
use engine::desk::{Booked, Desk, FAR_TARGET_R, Note};
use engine::engine::{Answer, Call, Engine, Failure, Settings};
use engine::venue::BrokerVenue;
use execution::ledger::{ExitReason, Ledger};
use ops::Millis;
use ops::health::{Check, Env as HealthEnv, Status};
use risk::Limits;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use standin::support::PAPER_ACCOUNT;
use standin::{Ibkr, dec};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

type Adapter = IbkrAdapter<Paper, Arc<Ibkr>>;
type Venue = BrokerVenue<Paper, Arc<Adapter>>;
type Ai = Box<dyn FnMut(&Call) -> Result<Answer, Failure> + Send>;
type Asked = Arc<Mutex<Vec<Call>>>;

const SESSIONS: usize = 6;
const FUNDS: [&str; 2] = ["SPY", "QQQ"];

fn d(x: &str) -> Decimal {
    x.parse().unwrap()
}

fn sym(s: &str) -> Symbol {
    Symbol::new(s).unwrap()
}

/// The one stock the stand-in knows.
fn aapl() -> Symbol {
    sym("AAPL")
}

fn session(day: usize) -> NaiveDate {
    let dates: [u32; SESSIONS] = [1, 2, 3, 4, 7, 8];
    NaiveDate::from_ymd_opt(2026, 12, dates[day]).unwrap()
}

fn et(date: NaiveDate, h: u32, m: u32) -> DateTime<Utc> {
    New_York
        .from_local_datetime(&date.and_hms_opt(h, m, 0).unwrap())
        .unwrap()
        .with_timezone(&Utc)
}

fn t0() -> DateTime<Utc> {
    et(session(0), 8, 0)
}

/// What AAPL costs. It is bought at 96 with its stop at 90 and closes 7 up on the third day, from when its stop
/// trails. The fifth day's higher close raises it again, and on the sixth it falls through it.
fn price(day: usize, minute: i64) -> Decimal {
    d(match (day, minute) {
        (0, ..35) => "95",
        (0, _) => "96",
        (1, _) => "99",
        (2, _) => "103",
        (3, _) => "102",
        (4, _) => "110",
        (5, ..90) => "108",
        _ => "99",
    })
}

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
        label: PriceLabel::Live,
    }
}

/// Months of a rise and three days down for the stock, and the funds above their 200-day averages.
fn history(s: &str) -> Vec<Bar> {
    let closes: Vec<Decimal> = if FUNDS.contains(&s) {
        (400..605).map(Decimal::from).collect()
    } else {
        (140..197)
            .map(|half| Decimal::new(half * 5, 1))
            .chain([97, 96, 95].map(Decimal::from))
            .collect()
    };
    let n = closes.len() as i64;
    closes
        .into_iter()
        .zip(0..)
        .map(|(c, i)| daily_bar(s, et(session(0), 9, 30) - Duration::days(n - i), c))
        .collect()
}

/// The AI: Trend Pullback's second version for each stock, and HOLD for a position it is asked about.
fn advisor(asked: Asked) -> Ai {
    Box::new(move |call: &Call| {
        asked.lock().unwrap().push(call.clone());
        let mut answer = json!({ "summary": "Scripted." });
        match call.purpose.db_name() {
            "MORNING" => {
                answer["assignments"] = engine::prompt::symbols_in(&call.user, "stocks")
                    .iter()
                    .map(|s| {
                        json!({"symbol": s, "strategy": "TREND_PULLBACK_V2", "params": [], "confidence": 0.7,
                               "explanation": "a pullback in an uptrend"})
                    })
                    .collect::<Vec<Value>>()
                    .into();
            }
            "DAILY_REVIEW" => {
                answer = json!({"summary": "Reviewed.", "strategy_notes": [], "suggestions": []});
            }
            _ => answer["assignments"] = json!([]),
        }
        Ok(Answer::new(answer.to_string(), Decimal::ZERO))
    })
}

/// Paper's own list of strategies and its own limits, with the longest hold at `max_holding_days`.
fn settings(max_holding_days: u32) -> Settings<Paper> {
    let equity = Decimal::from(140_000);
    Settings {
        account: AccountId::from_u128(0xA2),
        bot: BotId::from_u128(0xB2),
        starting_cad: equity,
        limits: Limits {
            max_holding_days,
            ..Limits::broker_defaults(equity)
        },
        times: calendar::Schedule::default(),
        budget: ai::budget::BudgetPolicy::new(d("50"), 50, 80).unwrap(),
        call: ai::request::CallSettings::doc6(),
        spent_this_month_usd: Decimal::ZERO,
        strategies: ai::catalogue::Catalogue::offered(Env::Paper),
    }
}

struct World {
    ibkr: Arc<Ibkr>,
    adapter: Arc<Adapter>,
    engine: Engine<Ai, Venue>,
    settings: Settings<Paper>,
    asked: Asked,
    clock: Arc<AtomicI64>,
    /// What the engines before this one booked, which the database keeps.
    saved: Vec<Booked<Paper>>,
}

async fn connect(
    ibkr: &Arc<Ibkr>,
    clock: &Arc<AtomicI64>,
) -> (Arc<Adapter>, mpsc::Receiver<ports::BrokerEvent>) {
    let (utx, urx) = mpsc::channel(4096);
    let (etx, erx) = mpsc::channel(4096);
    ibkr.with(|b| b.stream = Some(utx));
    let mut o = Options::new(PAPER_ACCOUNT, None, Box::new(|_, _| Ok(())));
    let c = clock.clone();
    o.clock_ms = Box::new(move || c.load(Ordering::SeqCst));
    let (adapter, _pump) = Adapter::start(ibkr.clone(), o, urx, etx)
        .await
        .expect("the adapter starts");
    (adapter, erx)
}

fn desk_on(
    s: &Settings<Paper>,
    adapter: &Arc<Adapter>,
    events: mpsc::Receiver<ports::BrokerEvent>,
    ledger: Ledger<Paper>,
    now: DateTime<Utc>,
) -> Desk<Venue> {
    Desk::on(
        BrokerVenue::new(s.account, adapter.clone()),
        events,
        s.account,
        s.bot,
        s.limits.clone(),
        ledger,
        now,
    )
    .unwrap()
}

impl World {
    /// The engine at 8:00 on the first day, with AAPL approved.
    async fn new(settings: Settings<Paper>) -> World {
        let ibkr = Ibkr::new();
        let clock = Arc::new(AtomicI64::new(t0().timestamp_millis()));
        let (adapter, events) = connect(&ibkr, &clock).await;
        let desk = desk_on(&settings, &adapter, events, Ledger::new(), t0());
        let asked = Asked::default();
        let mut engine =
            Engine::on(settings.clone(), advisor(asked.clone()), t0(), 0, desk).unwrap();
        engine.set_fx(d("1.3950"), d("1.3955"));
        for s in ["AAPL"].into_iter().chain(FUNDS) {
            let volumes = vec![vec![Decimal::from(10_000); 390]; 20];
            engine.seed_history(&sym(s), history(s), volumes);
        }
        engine.approve(&[aapl()], t0());
        World {
            ibkr,
            adapter,
            engine,
            settings,
            asked,
            clock,
            saved: Vec::new(),
        }
    }

    /// The service stops and starts at `now`: a new connection to the same IBKR, and an engine that takes the
    /// account back from its books, its notes and the orders not ended.
    async fn restart(&mut self, now: DateTime<Utc>) {
        let old = &self.engine;
        let (kept, ledger) = (old.kept(), old.desk().ledger().clone());
        self.saved.extend_from_slice(old.desk().booked());
        let open = standin::desk::open_orders(&self.saved);
        let histories: Vec<_> = ["AAPL"]
            .into_iter()
            .chain(FUNDS)
            .map(|s| {
                let h = old.desk().history(&sym(s)).unwrap();
                (sym(s), h.daily.to_vec(), h.volumes.to_vec())
            })
            .collect();
        self.clock.store(now.timestamp_millis(), Ordering::SeqCst);
        let (adapter, events) = connect(&self.ibkr, &self.clock).await;
        let desk = desk_on(&self.settings, &adapter, events, ledger, now);
        let mono = (now - t0()).num_milliseconds() as Millis;
        let ai = advisor(self.asked.clone());
        self.engine = Engine::take_back(self.settings.clone(), ai, now, mono, desk, &kept, open)
            .await
            .expect("the engine takes the account back");
        self.adapter = adapter;
        self.engine.set_fx(d("1.3950"), d("1.3955"));
        for (s, daily, volumes) in histories {
            self.engine.seed_history(&s, daily, volumes);
        }
        self.engine.approve(&[aapl()], now);
    }

    /// Lets the adapter take everything IBKR pushed so far.
    async fn sync(&mut self) {
        let mut h = self.adapter.health();
        for (code, up) in [(2103, false), (2104, true)] {
            self.ibkr.code(code, None);
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                h.wait_for(|h| h.data_farm_up == up),
            )
            .await
            .expect("the adapter took the updates")
            .unwrap();
        }
    }

    async fn tick(&mut self, t: DateTime<Utc>, mono: Millis) {
        self.sync().await;
        self.engine.tick(t, mono).await;
    }

    /// One session from `from` to `until` minutes after the open, with AAPL ranked 93rd in a hundred before.
    async fn day(&mut self, day: usize, from: i64, until: i64) {
        self.engine
            .set_strengths(session(day), [(aapl(), d("93"))].into());
        let open = et(session(day), 9, 30);
        for minute in from..=until {
            let t = open + Duration::minutes(minute);
            let mono = (t - t0()).num_milliseconds() as Millis;
            self.clock.store(t.timestamp_millis(), Ordering::SeqCst);
            let e = &mut self.engine;
            e.report(Check::Database, Status::Healthy, mono);
            e.report(Check::MarketData, Status::Healthy, mono);
            e.report(Check::Gateway(HealthEnv::Paper), Status::Healthy, mono);
            e.report_skew(15, mono);
            e.report_disk(d("48"), mono);
            self.tick(t, mono).await;
            if !(1..=390).contains(&minute) {
                continue;
            }
            for s in ["AAPL"].into_iter().chain(FUNDS) {
                let p = if FUNDS.contains(&s) {
                    d("604")
                } else {
                    price(day, minute - 1)
                };
                let bar = Bar {
                    start: t - Duration::minutes(1),
                    seconds: 60,
                    volume: Decimal::from(10_000),
                    ..daily_bar(s, t, p)
                };
                let quote = Quote {
                    symbol: sym(s),
                    bid: p - d("0.01"),
                    ask: p + d("0.01"),
                    bid_size: Decimal::from(500),
                    ask_size: Decimal::from(500),
                    last: None,
                    at: t,
                    label: PriceLabel::Live,
                };
                self.engine.bar(&bar, t, mono).await;
                self.engine.quote(&quote, t, mono).await;
            }
            // The market acts on what IBKR holds, and the engine hears of it.
            let p = price(day, minute - 1);
            self.market(p - d("0.01"), p + d("0.01"));
            self.tick(t, mono).await;
        }
    }

    async fn whole_day(&mut self, day: usize) {
        self.day(day, -90, 460).await;
    }

    fn market(&self, bid: Decimal, ask: Decimal) {
        for (id, buy, limit, stop) in self.live() {
            let hit = match (buy, limit, stop) {
                (true, Some(l), _) => l >= ask,
                (false, Some(l), _) => l <= bid,
                (false, None, Some(s)) => s >= bid,
                _ => false,
            };
            if hit {
                self.ibkr.fill_at(id, 1e9, None);
            }
        }
    }

    /// The orders working at IBKR: its number, whether it buys, its limit and its stop.
    fn live(&self) -> Vec<(i32, bool, Option<Decimal>, Option<Decimal>)> {
        self.ibkr.with(|b| {
            b.orders
                .iter()
                .filter(|(_, o)| o.transmitted && o.live())
                .map(|(id, o)| {
                    let buy = o.order.action == ibapi::orders::Action::Buy;
                    let of = |x: Option<f64>| x.map(dec);
                    (*id, buy, of(o.order.limit_price), of(o.order.aux_price))
                })
                .collect()
        })
    }

    /// The stop IBKR holds, with its order number.
    fn stop_at_ibkr(&self) -> Option<(i32, Decimal)> {
        self.live()
            .into_iter()
            .find_map(|(id, _, _, stop)| stop.map(|s| (id, s)))
    }

    fn calls(&self, purpose: &str) -> usize {
        let all = self.asked.lock().unwrap();
        all.iter()
            .filter(|c| c.purpose.db_name() == purpose)
            .count()
    }
}

/// The hold from its entry to its sale, with a start before each of `starts`: what the stop at IBKR was at the end
/// of each session, and how it closed.
async fn hold(starts: &[usize]) -> (Vec<Decimal>, Decimal) {
    let mut w = World::new(settings(60)).await;
    let mut stops = Vec::new();
    let mut number = None;
    for day in 0..SESSIONS - 1 {
        if starts.contains(&day) {
            w.restart(et(session(day), 7, 55)).await;
        }
        w.whole_day(day).await;
        let held = w.engine.desk().held();
        let h = held.get(&aapl()).unwrap_or_else(|| {
            panic!("held on day {day}: {:?}", w.engine.journal());
        });
        assert_eq!(
            (h.strategy, h.version, h.own_exits, h.one_r),
            ("TREND_PULLBACK", 2, true, d("6.05")),
            "day {day}"
        );
        // IBKR holds two orders, the same two all along: the stop, and a take-profit 20 times the risk away.
        let live = w.live();
        assert_eq!(live.len(), 2, "day {day}: {live:?}");
        let take = live.iter().find_map(|(_, _, limit, _)| *limit).unwrap();
        assert!(take > d("96") + (FAR_TARGET_R - Decimal::ONE) * d("6"));
        let (id, stop) = w.stop_at_ibkr().unwrap();
        assert_eq!(*number.get_or_insert(id), id, "raised in place");
        assert_eq!(stop, h.stop, "the desk's stop is IBKR's");
        stops.push(stop);
    }
    w.whole_day(SESSIONS - 1).await;

    let ledger = w.engine.desk().ledger();
    let [trade] = ledger.trades() else {
        panic!("one trade: {:?}", ledger.trades());
    };
    assert_eq!(trade.context.strategy_version, Some(2));
    let closed = trade.closed.as_ref().expect("the stop sold it");
    assert_eq!(closed.reason, ExitReason::Stop);
    assert_eq!(closed.at.date_naive(), session(SESSIONS - 1));
    ledger.check().unwrap();
    assert_eq!(ledger.cash(Currency::Usd), w.ibkr.with(|b| b.usd));
    assert!(w.live().is_empty(), "nothing is left working at IBKR");
    // The AI chose it each morning and was never asked whether to sell it.
    assert_eq!(w.calls("MORNING"), SESSIONS);
    assert_eq!((w.calls("HOLD_EXIT"), w.calls("HOURLY")), (0, 0));
    assert_eq!(w.ibkr.with(|b| b.broken.clone()), Vec::<String>::new());
    // The stand-in charges a dollar an order, which is all there is to tell.
    let alerts = w.engine.alerts();
    assert!(alerts.iter().all(|a| a.starts_with("Fees:")), "{alerts:?}");
    (stops, closed.avg_exit)
}

#[tokio::test]
async fn paper_holds_it_for_days_and_ibkrs_own_stop_sells_it() {
    let (stops, sold) = hold(&[]).await;
    // It stays where it was until a close 1R up, then follows the highest close and never goes down.
    assert_eq!(stops, ["90", "90", "96.37", "96.37", "102.86"].map(d));
    assert_eq!(sold, d("102.86"), "with a profit");
}

#[tokio::test]
async fn a_start_in_the_middle_of_the_hold_changes_nothing_at_ibkr() {
    assert_eq!(hold(&[2, 4]).await, hold(&[]).await);
}

#[tokio::test]
async fn papers_usual_limit_on_days_refuses_it_and_says_so() {
    let mut w = World::new(settings(5)).await;
    w.whole_day(0).await;
    assert!(w.engine.desk().held().is_empty());
    assert!(w.live().is_empty());
    let entered = |n: &Note| matches!(n, Note::Entered { .. });
    assert!(!w.engine.journal().iter().any(entered));
    let alerts = w.engine.alerts();
    assert!(
        alerts
            .iter()
            .any(|a| a.starts_with("TREND_PULLBACK_V2 can't buy") && a.contains("limit is 5")),
        "{alerts:?}"
    );
}
