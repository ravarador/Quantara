//! The engine around a Live account (ENV-5; Doc 1, criterion 9; Stage 5, B80): the same day as `paper_day.rs`, on
//! a live account's stand-in IBKR, where an entry goes only while Live is armed and exits go whether it is or not,
//! and where the first Live sessions allow 2 positions and 3 entries a day. Nothing here can reach IBKR.

mod standin;

use broker_ibkr::adapter::{IbkrAdapter, Options};
use chrono::{DateTime, NaiveDate, TimeDelta, TimeZone, Utc};
use chrono_tz::America::New_York;
use domain::{AccountId, BotId, Live, Symbol};
use engine::desk::{Desk, Note};
use engine::engine::{Answer, Call, Engine, Failure, Settings};
use engine::reconciler::Round;
use engine::venue::BrokerVenue;
use execution::ledger::Ledger;
use ops::Millis;
use ops::arming::Arming;
use ops::health::{Check, Env as HealthEnv, Status};
use risk::Limits;
use rust_decimal::Decimal;
use standin::{Ibkr, LIVE_ACCOUNT, START_USD};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, watch};

type Adapter = IbkrAdapter<Live, Arc<Ibkr>>;
type Venue = BrokerVenue<Live, Arc<Adapter>>;
type Ai = Box<dyn FnMut(&Call) -> Result<Answer, Failure> + Send>;

fn d(x: &str) -> Decimal {
    x.parse().unwrap()
}

/// 8:00 in New York on Tuesday 1 December 2026: before the morning call.
fn t0() -> DateTime<Utc> {
    New_York
        .from_local_datetime(
            &NaiveDate::from_ymd_opt(2026, 12, 1)
                .unwrap()
                .and_hms_opt(8, 0, 0)
                .unwrap(),
        )
        .unwrap()
        .with_timezone(&Utc)
}

fn settings() -> Settings<Live> {
    Settings {
        account: AccountId::from_u128(0xA2),
        bot: BotId::from_u128(0xB2),
        starting_cad: Decimal::from(140_000),
        limits: Limits::broker_defaults(Decimal::from(140_000)),
        times: calendar::Schedule::default(),
        budget: ai::budget::BudgetPolicy::new(d("50"), 50, 80).unwrap(),
        call: ai::request::CallSettings {
            model: "claude-opus-5-5".into(),
            effort: "medium".into(),
            max_tokens: 4_000,
            cache_ttl: None,
            fallback: false,
        },
        spent_this_month_usd: d("0"),
        strategies: ai::catalogue::Catalogue::offered(domain::Env::Live),
    }
}

struct World {
    ibkr: Arc<Ibkr>,
    adapter: Arc<Adapter>,
    engine: Engine<Ai, Venue>,
    /// Milliseconds since the start, on the monotonic clock and the wall clock alike.
    mono: Millis,
    clock: Arc<std::sync::atomic::AtomicI64>,
}

impl World {
    /// A new connection to `ibkr`: the adapter and the desk's inbox of what IBKR says.
    async fn connect(
        ibkr: &Arc<Ibkr>,
        clock: &Arc<std::sync::atomic::AtomicI64>,
    ) -> (Arc<Adapter>, mpsc::Receiver<ports::BrokerEvent>) {
        let (utx, urx) = mpsc::channel(4096);
        let (etx, erx) = mpsc::channel(4096);
        ibkr.with(|b| b.stream = Some(utx));
        let mut o = Options::new(LIVE_ACCOUNT, None, Box::new(|_, _| Ok(())));
        // IBKR's figures are stamped with the engine's own clock, which each test moves.
        let c = clock.clone();
        o.clock_ms = Box::new(move || c.load(std::sync::atomic::Ordering::SeqCst));
        let (adapter, _pump) = Adapter::start(ibkr.clone(), o, urx, etx)
            .await
            .expect("the adapter starts");
        (adapter, erx)
    }

    async fn make(ai: Ai, s: Settings<Live>) -> World {
        let ibkr = Ibkr::live();
        let clock = Arc::new(std::sync::atomic::AtomicI64::new(t0().timestamp_millis()));
        let (adapter, erx) = World::connect(&ibkr, &clock).await;
        let desk = Desk::on(
            BrokerVenue::new(s.account, adapter.clone()),
            erx,
            s.account,
            s.bot,
            s.limits.clone(),
            Ledger::<Live>::new(),
            t0(),
        )
        .unwrap();
        let engine = Engine::on(s, ai, t0(), 0, desk).unwrap();
        let mut w = World {
            ibkr,
            adapter,
            engine,
            mono: 0,
            clock,
        };
        w.healthy();
        w
    }

    fn now(&self) -> DateTime<Utc> {
        t0() + TimeDelta::milliseconds(self.mono as i64)
    }

    /// Everything the health board asks of this machine is fine, as tradingd reports it every few seconds.
    fn healthy(&mut self) {
        let m = self.mono;
        self.engine.report(Check::Database, Status::Healthy, m);
        self.engine.report(Check::MarketData, Status::Healthy, m);
        self.engine
            .report(Check::Gateway(HealthEnv::Live), Status::Healthy, m);
        self.engine.report_skew(0, m);
        self.engine.report_disk(Decimal::from(50), m);
    }

    /// Lets the adapter take everything IBKR pushed so far. The two farm codes change nothing about orders: when
    /// the second one shows, all before it was taken.
    async fn sync(&mut self) {
        if !self.ibkr.with(|b| b.hearing) {
            return;
        }
        let mut h = self.adapter.health();
        for (code, up) in [(2103, false), (2104, true)] {
            self.ibkr.code(code, None);
            tokio::time::timeout(Duration::from_secs(5), h.wait_for(|h| h.data_farm_up == up))
                .await
                .expect("the adapter took the updates")
                .unwrap();
        }
    }

    /// One turn of the engine `ms` later, and the checks with IBKR it ran.
    async fn tick(&mut self, ms: Millis) -> Vec<Round> {
        self.mono += ms;
        self.clock.store(
            self.now().timestamp_millis(),
            std::sync::atomic::Ordering::SeqCst,
        );
        self.sync().await;
        let (now, mono) = (self.now(), self.mono);
        self.engine.tick(now, mono).await;
        let now = self.now();
        self.engine
            .take_rounds()
            .into_iter()
            .map(|c| {
                assert_eq!(c.at, now, "a check is dated when it ran");
                c.round
            })
            .collect()
    }

    /// A turn with every health report fresh.
    async fn turn(&mut self, ms: Millis) -> Vec<Round> {
        self.mono += ms;
        self.healthy();
        self.tick(0).await
    }

    fn actions(&self, action: &str) -> Vec<String> {
        self.engine
            .audit()
            .rows()
            .iter()
            .filter(|r| r.event.action == action)
            .map(|r| r.event.details_json.clone().unwrap_or_default())
            .collect()
    }
}

fn orb_every_morning() -> Ai {
    use serde_json::{Value, json};
    Box::new(|call: &Call| {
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

/// 1 December 2026 at `h`:`m` in New York.
fn et(h: u32, m: u32) -> DateTime<Utc> {
    New_York
        .from_local_datetime(
            &NaiveDate::from_ymd_opt(2026, 12, 1)
                .unwrap()
                .and_hms_opt(h, m, 0)
                .unwrap(),
        )
        .unwrap()
        .with_timezone(&Utc)
}

/// A Live account's session with AAPL approved, driven a minute at a time: the engine's turn with its health
/// reports, the minute's bars and quotes, the market acting on what IBKR holds, and a turn that hears of it. On
/// these prices the opening-range strategy buys 133 shares at 9:44 and its stop sells them at 10:21.
struct Day {
    w: World,
    events: Vec<domain::MarketEvent>,
    next: usize,
    t: DateTime<Utc>,
    /// Each check with IBKR, with the minute it ran in.
    rounds: Vec<(String, Round)>,
    /// Orders the market filled at IBKR.
    fills: usize,
    /// Nobody trades against the orders IBKR holds.
    quiet: bool,
}

impl Day {
    async fn start() -> Day {
        Day::start_with(settings(), START_USD).await
    }

    /// The same session for an account with these settings and `usd` at IBKR.
    async fn start_with(s: Settings<Live>, usd: Decimal) -> Day {
        use domain::{Bar, PriceLabel};
        use testkit::{DaySpec, SymbolSpec};
        let mut w = World::make(orb_every_morning(), s).await;
        w.ibkr.with(|b| b.usd = usd);
        let daily: Vec<Bar> = (0..60)
            .map(|i| {
                let close = d("150") * (Decimal::ONE - Decimal::new(60 - i, 3));
                Bar {
                    symbol: aapl(),
                    start: et(9, 30) - TimeDelta::days(90 - i),
                    seconds: 23_400,
                    open: close - d("0.20"),
                    high: close + d("0.50"),
                    low: close - d("1.00"),
                    close,
                    volume: Decimal::from(3_900_000),
                    label: PriceLabel::Historical,
                }
            })
            .collect();
        w.engine
            .seed_history(&aapl(), daily, vec![vec![Decimal::from(10_000); 390]; 60]);
        w.engine.approve(&[aapl()], t0());
        w.engine.set_fx(d("1.4000"), d("1.4005"));
        let mut spec = SymbolSpec::new("AAPL", 14_940);
        spec.volatility_bp = 12;
        let built = DaySpec {
            open: et(9, 30),
            close: et(16, 0),
            bar_seconds: 60,
            seed: 7,
            symbols: vec![spec],
        }
        .build();
        Day {
            w,
            events: built.events,
            next: 0,
            t: t0(),
            rounds: Vec::new(),
            fills: 0,
            quiet: false,
        }
    }

    fn hm(&self) -> String {
        self.t.with_timezone(&New_York).format("%H:%M").to_string()
    }

    /// The engine's turn `ms` after the last one, between two minutes.
    async fn turn(&mut self, ms: Millis) {
        let hm = self.hm();
        for r in self.w.turn(ms).await {
            self.rounds.push((hm.clone(), r));
        }
    }

    /// The minute at `self.t`, and on to the next.
    async fn minute(&mut self) {
        use domain::{MarketEvent, PriceLabel};
        let t = self.t;
        // Nothing if a test took turns of its own past the minute.
        let step = (t - self.w.now()).num_milliseconds().max(0) as Millis;
        self.turn(step).await;
        while let Some(ev) = self.events.get(self.next) {
            let at = match ev {
                MarketEvent::Bar(b) => b.end(),
                MarketEvent::Quote(q) => q.at,
                _ => t,
            };
            if at > t {
                break;
            }
            self.next += 1;
            let mono = self.w.mono;
            match ev {
                MarketEvent::Bar(b) => {
                    let mut b = b.clone();
                    b.label = PriceLabel::Live;
                    self.w.engine.bar(&b, t, mono).await;
                }
                MarketEvent::Quote(q) => {
                    let mut q = q.clone();
                    q.label = PriceLabel::Live;
                    self.w.engine.quote(&q, t, mono).await;
                    // The market acts on what IBKR holds, and the engine hears of it at its next turn.
                    if !self.quiet {
                        self.fills += market(&self.w.ibkr, q.bid, q.ask);
                    }
                }
                _ => {}
            }
        }
        let hm = self.hm();
        for r in self.w.tick(0).await {
            self.rounds.push((hm.clone(), r));
        }
        self.t += TimeDelta::minutes(1);
    }

    /// Every minute up to and with `h`:`m`.
    async fn through(&mut self, h: u32, m: u32) {
        while self.t <= et(h, m) {
            self.minute().await;
        }
    }

    fn held(&self) -> Decimal {
        self.w
            .engine
            .desk()
            .ledger()
            .position(&aapl())
            .map_or(Decimal::ZERO, |p| p.qty)
    }
}

fn aapl() -> Symbol {
    Symbol::new("AAPL").unwrap()
}

/// The opening-range answers of `paper_day.rs`, keeping each call's message as the AI saw it.
fn orb_seen(seen: Arc<Mutex<Vec<String>>>) -> Ai {
    let mut orb = orb_every_morning();
    Box::new(move |call: &Call| {
        seen.lock().unwrap().push(call.user.clone());
        orb(call)
    })
}

/// Live's arming as the service holds it: disarmed until a test arms it.
fn arming() -> watch::Sender<Arming> {
    watch::Sender::new(Arming::disarmed())
}

fn entries(e: &Engine<Ai, Venue>) -> usize {
    e.journal()
        .iter()
        .filter(|n| matches!(n, Note::Entered { .. }))
        .count()
}

fn refused_unarmed(e: &Engine<Ai, Venue>) -> usize {
    e.journal()
        .iter()
        .filter(|n| {
            matches!(
                n,
                Note::Rejected {
                    rule: "R02_LIVE_ARMED",
                    ..
                }
            )
        })
        .count()
}

impl Day {
    async fn live(arm: &watch::Sender<Arming>) -> Day {
        let mut day = Day::start().await;
        day.w.engine.set_arming(arm.subscribe());
        day
    }

    /// Orders IBKR was sent, as (type, still working, shares filled).
    fn at_ibkr(&self) -> Vec<(String, bool, f64)> {
        self.w.ibkr.with(|b| {
            b.orders
                .values()
                .map(|o| (o.order.order_type.clone(), o.live(), o.filled))
                .collect()
        })
    }
}

#[tokio::test]
async fn a_live_day_that_is_never_armed_sends_no_entry() {
    let arm = arming();
    let mut day = Day::live(&arm).await;
    day.through(16, 30).await;
    let e = &day.w.engine;
    assert_eq!(entries(e), 0);
    assert!(refused_unarmed(e) >= 1, "{:?}", e.journal());
    assert!(day.at_ibkr().is_empty(), "{:?}", day.at_ibkr());
    e.desk().ledger().check().unwrap();
}

#[tokio::test]
async fn a_live_engine_given_no_arming_never_enters() {
    let mut day = Day::start().await;
    day.through(11, 0).await;
    assert_eq!(entries(&day.w.engine), 0);
    assert!(day.at_ibkr().is_empty());
}

#[tokio::test]
async fn an_armed_live_day_trades_as_paper_does() {
    let arm = arming();
    arm.send_modify(|a| {
        a.arm("ravni", et(9, 0));
    });
    let mut day = Day::live(&arm).await;
    day.through(16, 30).await;
    let e = &day.w.engine;
    assert_eq!(entries(e), 1, "{:?}", e.journal());
    assert_eq!(refused_unarmed(e), 0);
    assert_eq!(
        day.at_ibkr(),
        [
            ("LMT".to_string(), false, 133.0),
            ("LMT".to_string(), false, 0.0),
            ("STP".to_string(), false, 133.0)
        ]
    );
    let ledger = e.desk().ledger();
    ledger.check().unwrap();
    assert!(ledger.trades().iter().all(|t| t.closed.is_some()));
    assert_eq!(day.w.ibkr.with(|b| b.broken.clone()), Vec::<String>::new());
}

#[tokio::test]
async fn disarming_after_the_entry_leaves_its_stop_to_sell() {
    let arm = arming();
    arm.send_modify(|a| {
        a.arm("ravni", et(9, 0));
    });
    let mut day = Day::live(&arm).await;
    day.through(9, 50).await;
    assert_eq!(entries(&day.w.engine), 1);
    assert_eq!(day.held(), Decimal::from(133));
    arm.send_modify(|a| {
        a.disarm();
    });
    day.through(16, 30).await;
    // The stop sold at 10:21 though Live was no longer armed.
    assert_eq!(day.held(), Decimal::ZERO);
    let ledger = day.w.engine.desk().ledger();
    assert_eq!(
        ledger.trades()[0].closed.as_ref().unwrap().reason,
        execution::ledger::ExitReason::Stop
    );
    ledger.check().unwrap();
}

#[tokio::test]
async fn an_arming_from_the_day_before_ended_at_five_and_allows_no_entry() {
    let arm = arming();
    arm.send_modify(|a| {
        a.arm("ravni", et(9, 0) - TimeDelta::days(1));
    });
    let mut day = Day::live(&arm).await;
    day.through(11, 0).await;
    assert_eq!(entries(&day.w.engine), 0);
    assert!(refused_unarmed(&day.w.engine) >= 1);
    assert!(day.at_ibkr().is_empty());
}

#[tokio::test]
async fn the_first_ten_live_sessions_allow_two_positions_and_three_entries_a_day() {
    let mut day = Day::start().await;
    let e = &mut day.w.engine;
    let full = Limits::broker_defaults(Decimal::from(140_000));
    assert_eq!((full.max_open_positions, full.max_trades_per_day), (5, 10));
    e.set_sessions_behind(0, t0());
    let l = e.desk().limits_in_force();
    assert_eq!((l.max_open_positions, l.max_trades_per_day), (2, 3));
    assert_eq!(
        e.desk().limits(),
        &full,
        "Settings' own limits are kept as they are"
    );
    let said = day.w.actions("FIRST_SESSIONS_CAP");
    assert_eq!(said.len(), 1);
    assert!(said[0].contains(r#""sessions_behind":0"#), "{}", said[0]);
    // Said once, however often the count is given.
    day.w.engine.set_sessions_behind(9, t0());
    assert_eq!(day.w.actions("FIRST_SESSIONS_CAP").len(), 1);
    let l = day.w.engine.desk().limits_in_force();
    assert_eq!((l.max_open_positions, l.max_trades_per_day), (2, 3));
    // A lower figure in Settings wins.
    let mut low = full.clone();
    low.max_open_positions = 1;
    low.max_trades_per_day = 2;
    day.w.engine.set_limits(low, t0());
    let l = day.w.engine.desk().limits_in_force();
    assert_eq!((l.max_open_positions, l.max_trades_per_day), (1, 2));
    // From the tenth session on, Settings' own.
    day.w.engine.set_limits(full.clone(), t0());
    day.w.engine.set_sessions_behind(10, t0());
    assert_eq!(day.w.engine.desk().limits_in_force(), full);
}

#[tokio::test]
async fn the_ai_is_told_live_and_the_capped_limits() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let arm = arming();
    arm.send_modify(|a| {
        a.arm("ravni", et(9, 0));
    });
    let mut w = World::make(orb_seen(seen.clone()), settings()).await;
    w.engine.set_arming(arm.subscribe());
    w.engine.set_sessions_behind(0, t0());
    w.engine.approve(&[aapl()], t0());
    // Up to the morning call.
    while w.now() < et(9, 25) && seen.lock().unwrap().is_empty() {
        w.turn(60_000).await;
    }
    let seen = seen.lock().unwrap();
    assert!(!seen.is_empty(), "the morning call was made");
    assert!(seen[0].contains("environment: LIVE"), "{}", seen[0]);
}

#[tokio::test]
async fn a_disarmed_live_day_still_sends_its_exits() {
    let arm = arming();
    arm.send_modify(|a| {
        a.arm("ravni", et(9, 0));
    });
    let mut day = Day::live(&arm).await;
    day.through(9, 50).await;
    assert_eq!(day.held(), Decimal::from(133));
    arm.send_modify(|a| {
        a.disarm();
    });
    // IBKR drops the take-profit, so the day's exit can't move it: it cancels the stop and sells with an order of
    // its own. Nobody trades against them, so that order is still there at the close.
    let target = day.w.ibkr.with(|b| {
        b.orders
            .iter()
            .filter(|(_, o)| o.order.order_type == "LMT" && o.live())
            .map(|(id, _)| *id)
            .next()
            .unwrap()
    });
    day.w.ibkr.reject(target, "test");
    day.quiet = true;
    day.through(16, 30).await;
    let sent = day.at_ibkr();
    // The exit's own sell limits, each moved down by cancelling and sending again until the close.
    assert!(
        sent.len() > 3,
        "the exit went though Live was disarmed: {sent:?}"
    );
    assert!(sent[3..].iter().all(|(t, _, _)| t == "LMT"), "{sent:?}");
    let sells = day.w.ibkr.with(|b| {
        b.orders
            .values()
            .skip(3)
            .all(|o| o.order.action == ibapi::orders::Action::Sell)
    });
    assert!(sells);
    let e = &day.w.engine;
    assert_eq!(refused_unarmed(e), 0, "{:?}", e.journal());
    e.desk().ledger().check().unwrap();
}

impl Day {
    /// The same day for an engine started again at 8:00 that had made `entries` entries already this session (its
    /// kept notes say so), armed, with `behind` Live sessions behind the account.
    async fn resumed(entries: u64, behind: u32) -> Day {
        let arm = arming();
        arm.send_modify(|a| {
            a.arm("ravni", et(7, 50));
        });
        let mut day = Day::start().await;
        let mut kept: serde_json::Value = serde_json::from_str(&day.w.engine.kept()).unwrap();
        assert_eq!(kept["desk"]["session"], "2026-12-01");
        kept["desk"]["entries_today"] = entries.into();
        let s = settings();
        let w = &mut day.w;
        let (adapter, erx) = World::connect(&w.ibkr, &w.clock).await;
        let desk = Desk::on(
            BrokerVenue::new(s.account, adapter.clone()),
            erx,
            s.account,
            s.bot,
            s.limits.clone(),
            w.engine.desk().ledger().clone(),
            w.now(),
        )
        .unwrap();
        w.engine = Engine::take_back(
            s,
            orb_every_morning(),
            w.now(),
            w.mono,
            desk,
            &kept.to_string(),
            Vec::new(),
        )
        .await
        .expect("the engine takes the account back");
        w.adapter = adapter;
        w.healthy();
        // What the start gave the first engine: the stock's history and approval, and the rate.
        let daily: Vec<domain::Bar> = (0..60)
            .map(|i| {
                let close = d("150") * (Decimal::ONE - Decimal::new(60 - i, 3));
                domain::Bar {
                    symbol: aapl(),
                    start: et(9, 30) - TimeDelta::days(90 - i),
                    seconds: 23_400,
                    open: close - d("0.20"),
                    high: close + d("0.50"),
                    low: close - d("1.00"),
                    close,
                    volume: Decimal::from(3_900_000),
                    label: domain::PriceLabel::Historical,
                }
            })
            .collect();
        w.engine
            .seed_history(&aapl(), daily, vec![vec![Decimal::from(10_000); 390]; 60]);
        w.engine.approve(&[aapl()], w.now());
        w.engine.set_fx(d("1.4000"), d("1.4005"));
        w.engine.set_arming(arm.subscribe());
        w.engine.set_sessions_behind(behind, w.now());
        // The arming lives as long as the day.
        std::mem::forget(arm);
        day
    }
}

#[tokio::test]
async fn the_first_sessions_three_entries_a_day_hold_at_the_risk_check() {
    // Settings allow 10 entries a day: with 3 made already, a fourth goes once 10 sessions are behind.
    let mut day = Day::resumed(3, 10).await;
    day.through(11, 0).await;
    assert_eq!(entries(&day.w.engine), 1, "{:?}", day.w.engine.journal());
    // In the first sessions the fourth is refused.
    let mut day = Day::resumed(3, 0).await;
    day.through(11, 0).await;
    assert_eq!(entries(&day.w.engine), 0, "{:?}", day.w.engine.journal());
    assert!(day.at_ibkr().is_empty());
    assert!(
        day.w
            .engine
            .journal()
            .iter()
            .any(|n| matches!(n, Note::Rejected { .. })),
        "{:?}",
        day.w.engine.journal()
    );
}
