//! The engine around a Paper account (Doc 8, 8.8; PORT-2; CAP-4): the checks with IBKR run on their timetable
//! inside the trading day, against the stand-in IBKR of [`standin`]. What a check asks of the desk is tested in
//! `paper_desk.rs`; here it is when a check runs, what it reports to the health board, and what it does to the
//! account's entries. Nothing here can reach IBKR.

mod standin;

use broker_ibkr::adapter::{IbkrAdapter, Options};
use chrono::{DateTime, NaiveDate, TimeDelta, TimeZone, Utc};
use chrono_tz::America::New_York;
use domain::{AccountId, BotId, Currency, Paper, Symbol};
use engine::bot::{State, Trigger};
use engine::desk::{Block, Desk};
use engine::engine::{Answer, Call, Engine, Failure, Settings};
use engine::reconciler::{Outcome, PERIOD_MS, Round, SECOND_LOOK_MS, Why};
use engine::venue::BrokerVenue;
use execution::ledger::Ledger;
use ops::Millis;
use ops::health::{Check, Env as HealthEnv, Status};
use risk::Limits;
use rust_decimal::Decimal;
use standin::support::PAPER_ACCOUNT;
use standin::{Ibkr, START_USD};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

type Adapter = IbkrAdapter<Paper, Arc<Ibkr>>;
type Venue = BrokerVenue<Paper, Arc<Adapter>>;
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

fn settings() -> Settings<Paper> {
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
        strategies: ai::catalogue::Catalogue::offered(domain::Env::Paper),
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
    /// A Paper account with 100,000 USD at IBKR and books that hold nothing yet.
    async fn new() -> World {
        // No answer from the AI in these days: a call that is made fails, which the engine takes in its stride.
        World::with(Box::new(|_: &Call| {
            Err(Failure::timeout("no AI in this test"))
        }))
        .await
    }

    /// The same account with `ai` answering the engine's calls.
    async fn with(ai: Ai) -> World {
        World::make(ai, settings()).await
    }

    /// A new connection to `ibkr`: the adapter and the desk's inbox of what IBKR says.
    async fn connect(
        ibkr: &Arc<Ibkr>,
        clock: &Arc<std::sync::atomic::AtomicI64>,
    ) -> (Arc<Adapter>, mpsc::Receiver<ports::BrokerEvent>) {
        let (utx, urx) = mpsc::channel(4096);
        let (etx, erx) = mpsc::channel(4096);
        ibkr.with(|b| b.stream = Some(utx));
        let mut o = Options::new(PAPER_ACCOUNT, None, Box::new(|_, _| Ok(())));
        // IBKR's figures are stamped with the engine's own clock, which each test moves.
        let c = clock.clone();
        o.clock_ms = Box::new(move || c.load(std::sync::atomic::Ordering::SeqCst));
        let (adapter, _pump) = Adapter::start(ibkr.clone(), o, urx, etx)
            .await
            .expect("the adapter starts");
        (adapter, erx)
    }

    async fn make(ai: Ai, s: Settings<Paper>) -> World {
        let ibkr = Ibkr::new();
        let clock = Arc::new(std::sync::atomic::AtomicI64::new(t0().timestamp_millis()));
        let (adapter, erx) = World::connect(&ibkr, &clock).await;
        let desk = Desk::on(
            BrokerVenue::new(s.account, adapter.clone()),
            erx,
            s.account,
            s.bot,
            s.limits.clone(),
            Ledger::<Paper>::new(),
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

    /// The service stops and starts again: a new connection to the same IBKR, and an engine that takes the
    /// account back from what the database would hold if every step so far was saved: the books, the engine's
    /// notes and the orders not ended. Whatever IBKR said in between is lost.
    async fn restart(&mut self, ai: Ai, s: Settings<Paper>) {
        let kept = self.engine.kept();
        let ledger = self.engine.desk().ledger().clone();
        let open = standin::desk::open_orders(self.engine.desk().booked());
        let now = self.now();
        let (adapter, erx) = World::connect(&self.ibkr, &self.clock).await;
        let desk = Desk::on(
            BrokerVenue::new(s.account, adapter.clone()),
            erx,
            s.account,
            s.bot,
            s.limits.clone(),
            ledger,
            now,
        )
        .unwrap();
        self.engine = Engine::take_back(s, ai, now, self.mono, desk, &kept, open)
            .await
            .expect("the engine takes the account back");
        self.adapter = adapter;
        self.healthy();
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
            .report(Check::Gateway(HealthEnv::Paper), Status::Healthy, m);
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

    fn reconciled(&self) -> Option<Status> {
        self.engine
            .health_of(Check::Reconciled(HealthEnv::Paper))
            .map(|(s, _)| s)
    }
}

fn whys(rounds: &[Round]) -> Vec<Why> {
    rounds.iter().map(|r| r.why).collect()
}

fn aapl() -> Symbol {
    Symbol::new("AAPL").unwrap()
}

#[tokio::test]
async fn the_first_check_books_ibkrs_balance_and_reports_the_account_reconciled() {
    let mut w = World::new().await;
    assert!(w.engine.desk().ledger().entries().is_empty());
    assert_eq!(w.reconciled(), None);
    // Before the first check with IBKR nothing may be spent.
    assert_eq!(w.engine.desk().entry_cash(), Some(Decimal::ZERO));
    let rounds = w.turn(1_000).await;
    assert_eq!(whys(&rounds), vec![Why::Startup]);
    assert_eq!(rounds[0].outcome, Outcome::Ok, "{:?}", rounds[0]);
    // The books started empty, so IBKR's own balance is their first entry, and the audit says so once.
    assert_eq!(w.engine.desk().ledger().cash(Currency::Usd), START_USD);
    assert_eq!(w.actions("BROKER_SYNC").len(), 1);
    assert!(w.actions("BROKER_SYNC")[0].contains("100000"));
    assert_eq!(w.reconciled(), Some(Status::Healthy));
    assert_eq!(w.engine.desk().entry_cash(), Some(START_USD));
    assert!(!w.engine.bot().triggers().contains(&Trigger::Unexpected));
    // A round is handed over once.
    assert!(w.engine.take_rounds().is_empty());
    // Nothing more is booked at the next check.
    let rounds = w.turn(PERIOD_MS).await;
    assert_eq!(whys(&rounds), vec![Why::Periodic]);
    assert_eq!(w.actions("BROKER_SYNC").len(), 1);
    assert_eq!(w.engine.desk().ledger().entries().len(), 1);
    w.engine.desk().ledger().check().unwrap();
    assert_eq!(w.engine.alerts(), &[] as &[String]);
}

#[tokio::test]
async fn checks_run_every_five_minutes_and_when_you_ask() {
    let mut w = World::new().await;
    assert_eq!(whys(&w.turn(1_000).await), vec![Why::Startup]);
    assert_eq!(whys(&w.turn(60_000).await), vec![]);
    assert_eq!(whys(&w.turn(PERIOD_MS - 60_001).await), vec![]);
    assert_eq!(whys(&w.turn(1).await), vec![Why::Periodic]);
    assert_eq!(whys(&w.turn(1_000).await), vec![]);
    // The reconciliation screen's button.
    w.engine.ask_for_check();
    assert_eq!(whys(&w.turn(1_000).await), vec![Why::Manual]);
    assert_eq!(whys(&w.turn(1_000).await), vec![]);
    // The period counts from the last check, whatever it was for.
    assert_eq!(whys(&w.turn(PERIOD_MS - 1_001).await), vec![]);
    assert_eq!(whys(&w.turn(1).await), vec![Why::Periodic]);
}

#[tokio::test]
async fn no_check_runs_while_the_link_is_down_and_one_runs_when_it_is_back() {
    let mut w = World::new().await;
    assert_eq!(whys(&w.turn(1_000).await), vec![Why::Startup]);
    w.ibkr.code(1100, None);
    w.ibkr.with(|b| b.link_up = false);
    assert_eq!(whys(&w.turn(PERIOD_MS).await), vec![]);
    assert_eq!(whys(&w.turn(PERIOD_MS).await), vec![]);
    w.ibkr.with(|b| b.link_up = true);
    w.ibkr.code(1101, None);
    assert_eq!(whys(&w.turn(1_000).await), vec![Why::Reconnect]);
    assert_eq!(whys(&w.turn(1_000).await), vec![]);
    assert_eq!(w.reconciled(), Some(Status::Healthy));
}

#[tokio::test]
async fn no_check_runs_while_the_database_is_down_and_one_runs_when_it_is_back() {
    let mut w = World::new().await;
    assert_eq!(whys(&w.turn(1_000).await), vec![Why::Startup]);
    w.mono += PERIOD_MS;
    w.healthy();
    let m = w.mono;
    w.engine
        .report(Check::Database, Status::Down("unreachable".into()), m);
    assert_eq!(whys(&w.tick(0).await), vec![]);
    // Back: the check is the one after the database recovers, not the periodic one that is also due.
    assert_eq!(whys(&w.turn(1_000).await), vec![Why::DatabaseBack]);
    assert_eq!(whys(&w.turn(1_000).await), vec![]);
}

#[tokio::test]
async fn shares_the_bot_never_bought_raise_the_unexpected_position_trigger_at_the_second_look() {
    let mut w = World::new().await;
    assert_eq!(whys(&w.turn(1_000).await), vec![Why::Startup]);
    w.ibkr.with(|b| b.shares = 50.0);
    let rounds = w.turn(PERIOD_MS).await;
    assert_eq!(whys(&rounds), vec![Why::Periodic]);
    // Seen once: it could be a fill on its way, so nothing is raised yet and a second look is booked.
    assert!(rounds[0].look_again, "{:?}", rounds[0]);
    assert!(!w.engine.bot().triggers().contains(&Trigger::Unexpected));
    assert_eq!(whys(&w.turn(SECOND_LOOK_MS - 1).await), vec![]);
    let rounds = w.turn(1).await;
    assert_eq!(whys(&rounds), vec![Why::Periodic]);
    assert_eq!(rounds[0].outcome, Outcome::Mismatch);
    assert!(w.engine.bot().triggers().contains(&Trigger::Unexpected));
    assert_eq!(w.engine.bot().state(), State::Suspended);
    assert_eq!(w.actions("TRIGGER_RAISED").len(), 1);
    let kept = w.actions("RECONCILED");
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert!(
        kept[0].contains("PERIODIC") && kept[0].contains("AAPL"),
        "{kept:?}"
    );
    assert!(
        w.engine.alerts().iter().any(|a| a.contains("AAPL")),
        "{:?}",
        w.engine.alerts()
    );
    // Still there five minutes on: the trigger is raised once, not again.
    w.turn(PERIOD_MS).await;
    assert_eq!(w.actions("TRIGGER_RAISED").len(), 1);
    // You mark the 50 shares as yours: the next check finds nothing unexpected.
    w.engine
        .set_yours(BTreeMap::from([(aapl(), Decimal::from(50))]));
    w.engine.ask_for_check();
    let rounds = w.turn(1_000).await;
    assert_eq!(whys(&rounds), vec![Why::Manual]);
    assert_eq!(rounds[0].unexpected(), None, "{:?}", rounds[0]);
}

#[tokio::test]
async fn an_order_placed_by_hand_blocks_that_stock_from_the_next_check() {
    let mut w = World::new().await;
    assert_eq!(whys(&w.turn(1_000).await), vec![Why::Startup]);
    assert!(w.engine.desk().blocks(&aapl()).is_empty());
    w.ibkr.with(|b| b.by_hand(900, "AAPL", 5.0, 150.0));
    w.turn(PERIOD_MS).await;
    assert!(
        w.engine
            .desk()
            .blocks(&aapl())
            .contains(&Block::ForeignOrder)
    );
}

#[tokio::test]
async fn entries_may_spend_no_more_than_the_lower_of_the_books_and_ibkrs_cash() {
    let mut w = World::new().await;
    w.turn(1_000).await;
    assert_eq!(w.engine.desk().entry_cash(), Some(START_USD));
    // IBKR shows 10 dollars less: inside the tolerance, so no difference, but the lower figure is the cap.
    w.ibkr.with(|b| b.usd -= Decimal::from(10));
    let rounds = w.turn(PERIOD_MS).await;
    assert_eq!(rounds[0].outcome, Outcome::Ok, "{:?}", rounds[0]);
    assert_eq!(
        w.engine.desk().entry_cash(),
        Some(START_USD - Decimal::from(10))
    );
    // IBKR stops answering though no one said the link fell: the check fails, nothing may be spent until one
    // succeeds, and it is tried again five seconds on instead of at every turn.
    w.ibkr.with(|b| b.link_up = false);
    let rounds = w.turn(PERIOD_MS).await;
    assert_eq!(rounds.len(), 1);
    assert!(
        matches!(rounds[0].outcome, Outcome::Failed(_)),
        "{:?}",
        rounds[0]
    );
    assert_eq!(w.engine.desk().entry_cash(), Some(Decimal::ZERO));
    assert_eq!(whys(&w.turn(SECOND_LOOK_MS - 1).await), vec![]);
    w.ibkr.with(|b| b.link_up = true);
    let rounds = w.turn(1).await;
    assert_eq!(whys(&rounds), vec![Why::Periodic]);
    assert_eq!(rounds[0].outcome, Outcome::Ok, "{:?}", rounds[0]);
    assert_eq!(
        w.engine.desk().entry_cash(),
        Some(START_USD - Decimal::from(10))
    );
}

#[tokio::test]
async fn the_check_after_the_close_is_kept_in_the_audit_even_when_all_agrees() {
    let mut w = World::new().await;
    assert_eq!(whys(&w.turn(1_000).await), vec![Why::Startup]);
    assert_eq!(w.actions("RECONCILED").len(), 0);
    // 16:00:01 in New York, with nothing in between: the session has closed.
    let rounds = w.turn(8 * 3_600_000).await;
    assert_eq!(whys(&rounds), vec![Why::Close]);
    assert_eq!(rounds[0].outcome, Outcome::Ok, "{:?}", rounds[0]);
    let kept = w.actions("RECONCILED");
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert!(kept[0].contains("EOD"), "{kept:?}");
    // Once for the session: five minutes on it is a periodic check again, and that one isn't kept.
    assert_eq!(whys(&w.turn(PERIOD_MS).await), vec![Why::Periodic]);
    assert_eq!(
        w.actions("RECONCILED").len(),
        1,
        "{:?}",
        w.actions("RECONCILED")
    );
}

#[tokio::test]
async fn the_days_close_does_not_report_the_account_reconciled_over_a_difference_with_ibkr() {
    let mut w = World::new().await;
    w.turn(1_000).await;
    // IBKR's cash is 1,000 dollars short of the books at two checks in a row: a difference, shown as not
    // reconciled.
    w.ibkr.with(|b| b.usd -= Decimal::from(1_000));
    w.turn(PERIOD_MS).await;
    w.turn(PERIOD_MS).await;
    let before = w.reconciled();
    // The close: the books add up on their own, which says nothing about IBKR.
    let rounds = w.turn(8 * 3_600_000).await;
    assert_eq!(whys(&rounds), vec![Why::Close]);
    assert_eq!(w.engine.snapshots().len(), 1, "the day was closed");
    assert_eq!(w.reconciled(), rounds[0].status());
    assert!(
        matches!(before, Some(Status::Down(_))) && matches!(w.reconciled(), Some(Status::Down(_))),
        "{before:?} then {:?}",
        w.reconciled()
    );
}

// ---- In the service's loop (RISK-4) -------------------------------------------------------------------------------

/// The loop's clock: the wall clock the test moves, and the milliseconds since the start as the monotonic time.
#[derive(Clone)]
struct LoopClock(Arc<std::sync::atomic::AtomicI64>);

impl engine::driver::Clock for LoopClock {
    fn now(&self) -> DateTime<Utc> {
        Utc.timestamp_millis_opt(self.0.load(std::sync::atomic::Ordering::SeqCst))
            .unwrap()
    }
    fn mono(&self) -> Millis {
        (self.now() - t0()).num_milliseconds() as Millis
    }
}

#[tokio::test]
async fn the_loop_follows_papers_halts_only_and_hands_each_check_to_the_service() {
    use engine::driver::{self, Input, Shown};
    use ops::audit::Actor;
    use ops::halts::{Action, Halt, HaltSet, Scope};
    use tokio::sync::watch;

    let mut w = World::new().await;
    // The first check, so the account may trade.
    assert_eq!(whys(&w.turn(1_000).await), vec![Why::Startup]);
    assert_eq!(w.engine.bot().state(), State::Running);
    // The reconciliation screen's button, pressed before the loop's first turn.
    w.engine.ask_for_check();
    let asked = w.now();
    let World {
        ibkr,
        engine,
        clock,
        ..
    } = w;
    let (halts, line) = watch::channel(HaltSet::new());
    let (inputs, rx) = mpsc::channel(64);
    let (out, mut shown) = watch::channel(Shown {
        entries_open: false,
        halted: false,
        state: State::Created,
    });
    type Seen = Arc<std::sync::Mutex<Vec<(DateTime<Utc>, Why)>>>;
    let seen: Seen = Arc::default();
    let s2 = seen.clone();
    let task = tokio::spawn(driver::run_observed(
        engine,
        line,
        rx,
        LoopClock(clock.clone()),
        out,
        move |e: &mut Engine<Ai, Venue>| {
            let rounds = e.take_rounds();
            s2.lock()
                .unwrap()
                .extend(rounds.iter().map(|c| (c.at, c.round.why)));
            assert!(e.take_shadow(false).is_empty(), "no order was sent");
        },
    ));
    let healthy = || {
        vec![
            Input::Report(Check::Database, Status::Healthy),
            Input::Report(Check::MarketData, Status::Healthy),
            Input::Report(Check::Gateway(HealthEnv::Paper), Status::Healthy),
            Input::Skew(0),
            Input::Disk(Decimal::from(50)),
        ]
    };
    for i in healthy() {
        inputs.send(i).await.unwrap();
    }
    let until = |shown: &mut watch::Receiver<Shown>, want: bool| {
        let mut shown = shown.clone();
        async move {
            *tokio::time::timeout(
                Duration::from_secs(5),
                shown.wait_for(|s| s.entries_open == want),
            )
            .await
            .expect("in time")
            .unwrap()
        }
    };
    until(&mut shown, true).await;
    let halt = |scope| {
        let mut s = HaltSet::new();
        s.apply(
            scope,
            Action::Halt,
            Halt {
                actor: Actor::Telegram,
                reason: "test".into(),
                since_utc: Utc::now(),
            },
        );
        s
    };

    // Virtual's halt is not Paper's.
    halts.send_replace(halt(Scope::Env(HealthEnv::Virtual)));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(shown.borrow().entries_open);
    // Paper's is.
    halts.send_replace(halt(Scope::Env(HealthEnv::Paper)));
    let s = until(&mut shown, false).await;
    assert!(s.halted);
    halts.send_replace(HaltSet::new());
    for i in healthy() {
        inputs.send(i).await.unwrap();
    }
    let s = until(&mut shown, true).await;
    assert_eq!((s.state, s.halted), (State::Running, false));

    drop(inputs);
    let e = task.await.unwrap();
    // The check you asked for ran in the loop, dated by the loop's clock, and the service got it once.
    assert_eq!(*seen.lock().unwrap(), [(asked, Why::Manual)]);
    let rows: Vec<(String, Actor)> = e
        .audit()
        .rows()
        .iter()
        .map(|r| (r.event.action.clone(), r.event.actor))
        .filter(|(a, _)| a == "HALT" || a == "RESUME")
        .collect();
    assert_eq!(
        rows,
        [
            ("HALT".to_string(), Actor::Telegram),
            ("RESUME".to_string(), Actor::User)
        ]
    );
    assert_eq!(ibkr.with(|b| b.broken.clone()), Vec::<String>::new());
}

// ---- A traded day (Doc 5, 5.5) ------------------------------------------------------------------------------------

/// The AI for a traded day: the morning call gives every stock the opening-range strategy, and nothing else changes.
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

/// A Paper account's session with AAPL approved, driven a minute at a time: the engine's turn with its health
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
    async fn start_with(s: Settings<Paper>, usd: Decimal) -> Day {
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

    /// Checks that found a difference.
    fn differing(&self) -> Vec<&(String, Round)> {
        self.rounds
            .iter()
            .filter(|(_, r)| r.outcome != Outcome::Ok || !r.differences.is_empty())
            .collect()
    }
}

#[tokio::test]
async fn a_paper_day_is_traded_through_ibkr_and_every_check_agrees_with_the_books() {
    use engine::desk::Note;
    let mut day = Day::start().await;
    day.through(16, 30).await;
    let Day {
        mut w,
        rounds,
        fills,
        ..
    } = day;

    let e = &mut w.engine;
    let entered = e
        .journal()
        .iter()
        .filter(|n| matches!(n, Note::Entered { .. }))
        .count();
    assert!(entered >= 1, "{:?}", e.journal());
    assert!(fills >= 2, "an entry and its exit filled at IBKR: {fills}");
    let ledger = e.desk().ledger();
    assert!(!ledger.trades().is_empty());
    assert!(
        ledger.trades().iter().all(|t| t.closed.is_some()),
        "an intraday strategy is flat at the close: {:?}",
        ledger.trades()
    );
    ledger.check().unwrap();
    // The books and IBKR hold the same cash to the cent, commissions and all.
    assert_eq!(ledger.cash(Currency::Usd), w.ibkr.with(|b| b.usd));
    // One entry, stopped out: IBKR sold the stop and cancelled the take-profit.
    let stopped = ledger.trades()[0].closed.as_ref().unwrap();
    assert_eq!(stopped.reason, execution::ledger::ExitReason::Stop);
    assert_eq!(
        w.ibkr.with(|b| b
            .orders
            .values()
            .map(|o| (o.order.order_type.clone(), o.live(), o.filled))
            .collect::<Vec<_>>()),
        [
            ("LMT".to_string(), false, 133.0),
            ("LMT".to_string(), false, 0.0),
            ("STP".to_string(), false, 133.0)
        ]
    );

    // The checks: one at the start, one every 5 minutes through the fills, and one for the close, at the close.
    // None found a difference or had anything to put right, and none was told to you.
    let named = |why: Why| -> Vec<&str> {
        rounds
            .iter()
            .filter(|(_, r)| r.why == why)
            .map(|(hm, _)| hm.as_str())
            .collect()
    };
    assert_eq!(named(Why::Startup), ["08:00"]);
    assert_eq!(named(Why::Close), ["16:00"]);
    assert_eq!(named(Why::Periodic).len(), 8 * 12 + 6 - 1);
    for (hm, r) in &rounds {
        assert_eq!(
            (
                &r.outcome,
                r.differences.len(),
                r.actions.len(),
                r.alerts.len()
            ),
            (&Outcome::Ok, 0, 0, 0),
            "{hm}: {r:?}"
        );
    }
    assert_eq!(
        e.health_of(Check::Reconciled(HealthEnv::Paper))
            .map(|(s, _)| s),
        Some(Status::Healthy)
    );
    // The day has no prices for the S&P 500's fund, and Paper's usual limit on days is too short for the longer hold.
    // You are told those two things and nothing else.
    let told = |start: &str| e.alerts().iter().filter(|a| a.starts_with(start)).count();
    assert_eq!(e.alerts().len(), 2, "{:?}", e.alerts());
    assert_eq!(
        told("Market: Claude is told that the market's direction is unknown"),
        1
    );
    assert_eq!(told("TREND_PULLBACK_V2 can't buy"), 1);
    assert_eq!(e.bot().state(), State::Running);

    // The simulator followed all three orders: its rows are handed on once, with what IBKR did beside its own.
    let rows = e.take_shadow(true);
    assert_eq!(rows.len(), 3, "{rows:?}");
    let filled: Vec<(bool, bool)> = rows
        .iter()
        .map(|r| (r.predicted.is_some(), r.actual.is_some()))
        .collect();
    assert_eq!(filled, [(true, true), (false, false), (true, true)]);
    assert_eq!(rows[0].actual.unwrap().qty, Decimal::from(133));
    assert!(e.take_shadow(true).is_empty());
    assert_eq!(w.ibkr.with(|b| b.broken.clone()), Vec::<String>::new());
}

#[tokio::test]
async fn a_figure_from_ibkr_that_a_fill_explains_is_not_a_difference() {
    let mut day = Day::start().await;
    day.through(9, 43).await;
    // Ten shares more at IBKR than the books hold, seen by a check a moment before the entry fills: a first look.
    day.w.ibkr.with(|b| b.shares += 10.0);
    day.w.engine.ask_for_check();
    day.minute().await;
    assert_eq!(day.held(), Decimal::from(133), "the entry filled at 9:44");
    let first = &day.rounds.last().unwrap().1;
    assert_eq!((first.why, first.look_again), (Why::Manual, true));
    // The second look comes after the fill. The stock traded in between, so the two looks say nothing yet.
    day.minute().await;
    let second = &day.rounds.last().unwrap().1;
    assert_eq!(
        (
            second.report.as_ref().map(|r| r.position_mismatches.len()),
            second.differences.len()
        ),
        (Some(1), 0),
        "{second:?}"
    );
    day.w.ibkr.with(|b| b.shares -= 10.0);
    day.through(10, 15).await;
    assert_eq!(day.differing(), Vec::<&(String, Round)>::new());
    let before = day.rounds.len();

    // IBKR's cash figure is 500 USD off at a check at 10:20 and still at one at 10:22, and the stop sold in
    // between: cash moved, so the two figures are not compared.
    day.through(10, 19).await;
    day.w.ibkr.with(|b| b.usd += Decimal::from(500));
    day.w.engine.ask_for_check();
    day.minute().await;
    assert_eq!(day.held(), Decimal::from(133));
    day.minute().await;
    assert_eq!(day.held(), Decimal::ZERO, "the stop sold at 10:21");
    day.w.engine.ask_for_check();
    day.minute().await;
    let checks: Vec<(&str, Why)> = day.rounds[before..]
        .iter()
        .map(|(hm, r)| (hm.as_str(), r.why))
        .filter(|(hm, _)| *hm >= "10:20")
        .collect();
    assert_eq!(checks, [("10:20", Why::Manual), ("10:22", Why::Manual)]);
    day.w.ibkr.with(|b| b.usd -= Decimal::from(500));
    day.through(10, 40).await;
    assert_eq!(day.differing(), Vec::<&(String, Round)>::new());
    assert!(
        day.rounds[before..]
            .iter()
            .all(|(_, r)| r.actions.is_empty() && r.alerts.is_empty()),
        "{:?}",
        &day.rounds[before..]
    );
    let e = &day.w.engine;
    assert_eq!(e.bot().state(), State::Running);
    assert_eq!(e.bot().triggers().len(), 0, "{:?}", e.bot().triggers());
    assert_eq!(
        e.health_of(Check::Reconciled(HealthEnv::Paper))
            .map(|(s, _)| s),
        Some(Status::Healthy)
    );
    // The same figure at two checks with nothing traded between them is a difference.
    day.w.ibkr.with(|b| b.usd += Decimal::from(500));
    day.w.engine.ask_for_check();
    day.minute().await;
    assert_eq!(day.differing(), Vec::<&(String, Round)>::new());
    day.w.engine.ask_for_check();
    day.minute().await;
    let differing = day.differing();
    assert_eq!(differing.len(), 1, "{differing:?}");
    assert_eq!(
        differing[0].1.differences[0].kind,
        engine::reconciler::Kind::Cash
    );
}

#[tokio::test]
async fn an_order_sent_a_moment_ago_is_left_for_the_next_check_while_the_session_is_open() {
    let mut day = Day::start().await;
    day.through(9, 43).await;
    // The entry's bracket is sent at 9:44. IBKR's word that it has the orders is lost on the way, and for a while
    // IBKR doesn't list them either. Nobody sells to the entry yet.
    day.quiet = true;
    day.w.ibkr.with(|b| b.hearing = false);
    day.minute().await;
    day.w.ibkr.with(|b| b.hearing = true);
    let sent = day.w.ibkr.with(|b| std::mem::take(&mut b.orders));
    assert_eq!(sent.len(), 3);
    let unconfirmed = |day: &Day| {
        day.w
            .engine
            .desk()
            .open_intents()
            .iter()
            .filter(|i| i.state == engine::reconcile::Saved::Unconfirmed)
            .count()
    };
    assert_eq!(unconfirmed(&day), 3);
    // A check half a minute on: the session is open and the orders are that fresh, so they may be on their way.
    // Nothing is decided about them.
    day.w.engine.ask_for_check();
    day.turn(30_000).await;
    let (_, half) = day.rounds.last().unwrap();
    assert_eq!(
        (
            half.why,
            &half.outcome,
            half.actions.len(),
            half.alerts.len()
        ),
        (Why::Manual, &Outcome::Ok, 0, 0),
        "{half:?}"
    );
    assert_eq!(unconfirmed(&day), 3);
    // By the next check IBKR lists them: they did arrive.
    day.w.ibkr.with(|b| b.orders = sent);
    day.w.engine.ask_for_check();
    day.turn(30_001).await;
    let (_, full) = day.rounds.last().unwrap();
    assert_eq!(
        full.actions
            .iter()
            .filter(|a| matches!(a, engine::reconciler::Action::Confirm { .. }))
            .count(),
        3,
        "{full:?}"
    );
    assert_eq!((&full.outcome, full.differences.len()), (&Outcome::Ok, 0));
    assert_eq!(unconfirmed(&day), 0);
    // Nobody sold to the entry in its 60 seconds, so the desk cancels it, with its stop and take-profit.
    day.quiet = false;
    day.through(10, 0).await;
    assert_eq!(day.differing(), Vec::<&(String, Round)>::new());
    assert_eq!(
        day.w.ibkr.with(|b| b
            .orders
            .values()
            .map(|o| (o.live(), o.filled))
            .collect::<Vec<_>>()),
        [(false, 0.0); 3]
    );
    assert_eq!(day.held(), Decimal::ZERO);
    assert!(day.w.engine.desk().open_intents().is_empty());
    assert_eq!(day.w.ibkr.with(|b| b.broken.clone()), Vec::<String>::new());
}

// ---- A start after a stop (the Paper desk stage, part 4) ----------------------------------------------------------

#[tokio::test]
async fn an_engine_stopped_with_a_position_open_takes_the_account_back_and_carries_the_day_on() {
    let mut day = Day::start().await;
    day.through(9, 50).await;
    assert_eq!(day.held(), Decimal::from(133));
    let before = serde_json::from_str::<serde_json::Value>(&day.w.engine.kept()).unwrap();
    let placed = day.w.ibkr.with(|b| b.place_calls);
    let checks = day.rounds.len();

    // Ten minutes down. The account comes back as it was, and nothing is sent to IBKR again.
    day.t += TimeDelta::minutes(10);
    day.w.mono += 600_000;
    day.w.restart(orb_every_morning(), settings()).await;
    // The prices of the minutes it was down are gone for good.
    while day.events.get(day.next).is_some_and(|ev| match ev {
        domain::MarketEvent::Bar(b) => b.end() < day.t,
        domain::MarketEvent::Quote(q) => q.at < day.t,
        _ => true,
    }) {
        day.next += 1;
    }
    let e = &day.w.engine;
    assert_eq!(day.held(), Decimal::from(133));
    assert_eq!(
        e.desk().open_intents().len(),
        2,
        "the take-profit and the stop"
    );
    assert_eq!(day.w.ibkr.with(|b| b.place_calls), placed);
    // The engine's own notes came back with it.
    let after = serde_json::from_str::<serde_json::Value>(&e.kept()).unwrap();
    for k in [
        "last_session",
        "next_decision",
        "peak_base",
        "actions_done",
        "dividends_due",
    ] {
        assert_eq!(after[k], before[k], "{k}");
    }
    assert_eq!(after["last_session"], "2026-12-01");
    assert_eq!(
        e.desk().entry_cash(),
        Some(Decimal::ZERO),
        "nothing is spent before the first check"
    );

    // Its first check is the one for a start, and it agrees with IBKR. The stop sells at 10:21 as on any day.
    day.through(10, 30).await;
    let new: Vec<Why> = day.rounds[checks..].iter().map(|(_, r)| r.why).collect();
    assert_eq!(new[0], Why::Startup, "{new:?}");
    assert_eq!(day.differing(), Vec::<&(String, Round)>::new());
    let e = &day.w.engine;
    let ledger = e.desk().ledger();
    assert_eq!((day.held(), ledger.trades().len()), (Decimal::ZERO, 1));
    assert_eq!(
        ledger.trades()[0].closed.as_ref().map(|c| c.reason),
        Some(execution::ledger::ExitReason::Stop)
    );
    assert_eq!(ledger.cash(Currency::Usd), day.w.ibkr.with(|b| b.usd));
    assert_eq!(day.w.ibkr.with(|b| b.place_calls), placed);
    assert_eq!(e.bot().state(), State::Running);
    // The session it was stopped in is still the one that closes at 16:00: one check for the close, then.
    day.through(16, 5).await;
    let closes: Vec<&str> = day
        .rounds
        .iter()
        .filter(|(_, r)| r.why == Why::Close)
        .map(|(hm, _)| hm.as_str())
        .collect();
    assert_eq!(closes, ["16:00"]);
    assert_eq!(day.w.ibkr.with(|b| b.broken.clone()), Vec::<String>::new());

    // Notes of another version, or books that don't add up, give no engine at all.
    let kept = day.w.engine.kept().replace("\"v\":", "\"v\":9");
    let (adapter, erx) = World::connect(&day.w.ibkr, &day.w.clock).await;
    let s = settings();
    let desk = Desk::on(
        BrokerVenue::new(s.account, adapter),
        erx,
        s.account,
        s.bot,
        s.limits.clone(),
        day.w.engine.desk().ledger().clone(),
        day.w.now(),
    )
    .unwrap();
    let refused = Engine::take_back(
        s,
        orb_every_morning(),
        day.w.now(),
        day.w.mono,
        desk,
        &kept,
        vec![],
    )
    .await;
    assert_eq!(
        refused.err().as_deref(),
        Some("the kept state is of another version")
    );
}

#[tokio::test]
async fn a_paper_accounts_first_day_measures_its_loss_against_the_balance_it_was_opened_with() {
    use engine::desk::Note;
    // The account was set up as one of 140,000 CAD, and IBKR holds 20,000 USD: 28,000 CAD at 1.40. The entry is
    // 26 shares with a stop 0.75 USD under it: 27 CAD to lose. With the day's loss limit at 0.05% of the equity
    // at the start of the day, that is over the limit of the real balance (14 CAD) and would be under the
    // other's (70 CAD).
    let mut s = settings();
    s.limits.max_daily_loss_pct = d("0.05");
    let mut day = Day::start_with(s, Decimal::from(20_000)).await;
    day.through(10, 0).await;
    assert_eq!(day.held(), Decimal::ZERO);
    let refused: Vec<&str> = day
        .w
        .engine
        .journal()
        .iter()
        .filter_map(|n| match n {
            Note::Rejected { rule, .. } => Some(*rule),
            _ => None,
        })
        .collect();
    assert_eq!(refused, ["R05_DAILY_LOSS"], "{:?}", day.w.engine.journal());
    assert_eq!(day.w.ibkr.with(|b| b.place_calls), 0);

    // With the limit at 0.2%, 56 CAD, the same entry is taken, sized to the real balance.
    let mut s = settings();
    s.limits.max_daily_loss_pct = d("0.2");
    let mut day = Day::start_with(s, Decimal::from(20_000)).await;
    day.through(10, 0).await;
    assert_eq!(
        day.held(),
        Decimal::from(26),
        "{:?}",
        day.w.engine.journal()
    );
}

/// The stand-in charges a dollar a fill, as IBKR's Fixed plan does for a small order, and Settings has Tiered: you
/// are told once, with what to change, and the rest of the day's entries count on Fixed.
#[tokio::test]
async fn a_fee_over_the_plan_in_settings_is_told_once() {
    let mut s = settings();
    s.limits.max_position_pct = Decimal::ONE_HUNDRED;
    s.limits.max_strategy_share_pct = Decimal::ONE_HUNDRED;
    s.limits.risk_per_trade_pct = d("2");
    let mut day = Day::start_with(s, Decimal::from(1_800)).await;
    day.through(10, 0).await;
    let held = day.held();
    assert!(
        held > Decimal::ONE && held < Decimal::from(20),
        "{held}: {:?}",
        day.w.engine.journal()
    );
    let told: Vec<&String> = day
        .w
        .engine
        .alerts()
        .iter()
        .filter(|a| a.starts_with("Fees: "))
        .collect();
    assert_eq!(told.len(), 1, "{:?}", day.w.engine.alerts());
    assert!(
        told[0].starts_with(&format!(
            "Fees: IBKR charged USD 1.00 for {held} AAPL, and its Tiered plan costs at most USD 0.3"
        )),
        "{}",
        told[0]
    );
    let rows = day.w.actions("FEES_ABOVE_PLAN");
    assert_eq!(rows.len(), 1);
    assert!(rows[0].contains("\"plan\":\"TIERED\""), "{}", rows[0]);
    assert_eq!(day.w.engine.desk().plan(), sim::costs::Plan::Fixed);
}

// ---- What you do on the reconciliation screen (the Paper desk stage, part 5) -----------------------------------------

#[tokio::test]
async fn taking_ibkrs_cash_figure_books_the_gap_and_the_next_check_is_clean() {
    let mut w = World::new().await;
    assert_eq!(whys(&w.turn(1_000).await), vec![Why::Startup]);
    // Asked for before there is anything to take: nothing is booked.
    w.engine.take_broker_cash("ravni");
    let rounds = w.turn(1_000).await;
    assert_eq!(whys(&rounds), vec![Why::Manual]);
    assert_eq!(w.actions("BROKER_SYNC").len(), 1);
    assert_eq!(w.engine.desk().ledger().entries().len(), 1);
    // IBKR's cash is 1,000 dollars short of the books at two checks in a row: a difference.
    w.ibkr.with(|b| b.usd -= Decimal::from(1_000));
    w.turn(PERIOD_MS).await;
    let rounds = w.turn(PERIOD_MS).await;
    assert_eq!(rounds[0].outcome, Outcome::Mismatch, "{:?}", rounds[0]);
    assert!(matches!(w.reconciled(), Some(Status::Down(_))));
    assert_eq!(w.engine.desk().ledger().cash(Currency::Usd), START_USD);
    // You take IBKR's figure: the check that follows at once books the gap first, and finds no difference.
    w.engine.take_broker_cash("ravni");
    let rounds = w.turn(1_000).await;
    assert_eq!(whys(&rounds), vec![Why::Manual]);
    assert_eq!(rounds[0].outcome, Outcome::Ok, "{:?}", rounds[0]);
    assert_eq!(
        w.engine.desk().ledger().cash(Currency::Usd),
        START_USD - Decimal::from(1_000)
    );
    assert_eq!(
        w.engine.desk().ledger().cash(Currency::Usd),
        w.ibkr.with(|b| b.usd)
    );
    w.engine.desk().ledger().check().unwrap();
    let synced = w.actions("BROKER_SYNC");
    assert_eq!(synced.len(), 2, "{synced:?}");
    assert!(
        synced[1].contains("\"change_usd\":\"-1000\"") && synced[1].contains("\"by\":\"ravni\""),
        "{}",
        synced[1]
    );
    assert_eq!(w.reconciled(), Some(Status::Healthy));
    // It is taken once: the next check books nothing more.
    w.turn(PERIOD_MS).await;
    assert_eq!(w.actions("BROKER_SYNC").len(), 2);
    assert_eq!(w.engine.desk().ledger().entries().len(), 2);
    // The one alert is the difference's own, from before.
    assert_eq!(w.engine.alerts().len(), 1, "{:?}", w.engine.alerts());
}

#[tokio::test]
async fn shares_marked_as_yours_let_the_bot_run_again_and_unmarked_ones_stop_it_again() {
    let mut w = World::new().await;
    assert_eq!(whys(&w.turn(1_000).await), vec![Why::Startup]);
    w.ibkr.with(|b| b.shares = 50.0);
    w.turn(PERIOD_MS).await;
    w.turn(SECOND_LOOK_MS).await;
    assert!(w.engine.bot().triggers().contains(&Trigger::Unexpected));
    assert_eq!(w.engine.bot().state(), State::Suspended);

    // Resumed without dealing with the shares: the check that follows finds them and stops the bot again.
    let (now, mono) = (w.now(), w.mono);
    w.engine
        .resolve(Trigger::Unexpected, now, mono)
        .await
        .unwrap();
    w.engine.resume(now).unwrap();
    assert_eq!(w.engine.bot().state(), State::Running);
    w.turn(PERIOD_MS).await;
    w.turn(SECOND_LOOK_MS).await;
    assert!(w.engine.bot().triggers().contains(&Trigger::Unexpected));
    assert_eq!(w.actions("TRIGGER_RAISED").len(), 2);

    // Marked as yours: a check runs at once without being asked for, and it is clean. The trigger waits for you.
    w.engine
        .set_yours(BTreeMap::from([(aapl(), Decimal::from(50))]));
    let rounds = w.turn(1_000).await;
    assert_eq!(whys(&rounds), vec![Why::Manual]);
    assert_eq!(rounds[0].outcome, Outcome::Ok, "{:?}", rounds[0]);
    assert_eq!(w.engine.yours().get(&aapl()), Some(&Decimal::from(50)));
    let marked = w.actions("YOUR_SHARES");
    assert_eq!(marked.len(), 1);
    assert!(marked[0].contains("\"AAPL\":\"50\""), "{}", marked[0]);
    assert!(w.engine.bot().triggers().contains(&Trigger::Unexpected));
    // The same holdings read again change nothing and ask for no check.
    w.engine
        .set_yours(BTreeMap::from([(aapl(), Decimal::from(50))]));
    assert_eq!(whys(&w.turn(1_000).await), vec![]);
    assert_eq!(w.actions("YOUR_SHARES").len(), 1);

    let (now, mono) = (w.now(), w.mono);
    w.engine
        .resolve(Trigger::Unexpected, now, mono)
        .await
        .unwrap();
    w.engine.resume(now).unwrap();
    w.turn(PERIOD_MS).await;
    w.turn(SECOND_LOOK_MS).await;
    assert!(!w.engine.bot().triggers().contains(&Trigger::Unexpected));
    assert_eq!(w.engine.bot().state(), State::Running);
    assert_eq!(w.reconciled(), Some(Status::Healthy));
}

#[tokio::test]
async fn a_cleared_order_block_stays_cleared_only_once_your_order_is_gone() {
    let mut w = World::new().await;
    assert_eq!(whys(&w.turn(1_000).await), vec![Why::Startup]);
    assert!(w.engine.blocked_by_your_orders().is_empty());
    assert!(
        !w.engine.clear_order_block(&aapl(), "ravni"),
        "nothing to clear"
    );
    w.ibkr.with(|b| b.by_hand(900, "AAPL", 5.0, 150.0));
    w.turn(PERIOD_MS).await;
    assert_eq!(w.engine.blocked_by_your_orders(), vec![aapl()]);

    // Cleared while your order is still at IBKR: the check that follows at once blocks the stock again.
    assert!(w.engine.clear_order_block(&aapl(), "ravni"));
    assert!(w.engine.blocked_by_your_orders().is_empty());
    let rounds = w.turn(1_000).await;
    assert_eq!(whys(&rounds), vec![Why::Manual]);
    assert_eq!(w.engine.blocked_by_your_orders(), vec![aapl()]);

    // You cancel the order in TWS, then clear the block: it stays cleared.
    w.ibkr.with(|b| b.end(900));
    assert!(w.engine.clear_order_block(&aapl(), "ravni"));
    w.turn(1_000).await;
    w.turn(PERIOD_MS).await;
    assert!(w.engine.blocked_by_your_orders().is_empty());
    let cleared = w.actions("ORDER_BLOCK_CLEARED");
    assert_eq!(cleared.len(), 2);
    assert!(
        cleared[0].contains("\"symbol\":\"AAPL\"") && cleared[0].contains("\"by\":\"ravni\""),
        "{}",
        cleared[0]
    );
}

/// ORD-5 through the engine: IBKR holds the 9:44 entry's stop but never reports it. At the next tick past 10
/// seconds the account's entries halt with STOP_UNCONFIRMED, the desk finds the stop working and sends nothing, you
/// are told, and the hold panel's clear runs the bot again. The stop still sells at 10:21.
#[tokio::test]
async fn a_stop_ibkr_never_reported_halts_the_entries_until_you_clear_it() {
    let mut day = Day::start().await;
    day.w.ibkr.with(|b| b.quiet_stops = 1);
    day.through(9, 46).await;
    assert_eq!(
        day.held(),
        Decimal::from(133),
        "{:?}",
        day.w.engine.journal()
    );
    let e = &mut day.w.engine;
    assert!(e.bot().triggers().contains(&Trigger::StopUnconfirmed));
    assert_eq!(e.bot().state(), State::Suspended);
    let rows: Vec<serde_json::Value> = e
        .audit()
        .rows()
        .iter()
        .filter(|r| r.event.action == "STOP_UNCONFIRMED")
        .map(|r| serde_json::from_str(r.event.details_json.as_deref().unwrap()).unwrap())
        .collect();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["symbol"], "AAPL");
    assert_eq!(rows[0]["action"], "ALREADY_PROTECTED");
    assert!(rows[0]["waited_ms"].as_u64().unwrap() >= 10_000);
    assert!(
        e.alerts().iter().any(
            |a| a.contains("IBKR didn't confirm AAPL's stop within 10 seconds")
                && a.contains("only its report was late")
        ),
        "{:?}",
        e.alerts()
    );
    assert_eq!(day.w.ibkr.with(|b| b.orders.len()), 3, "nothing more went");

    // You check the stop in the IBKR app and clear the hold.
    let (t, mono) = (day.w.now(), day.w.mono);
    day.w
        .engine
        .clear_hold(Trigger::StopUnconfirmed, "ravni", t, mono)
        .await
        .unwrap();
    assert_eq!(day.w.engine.bot().state(), State::Running);
    day.through(10, 30).await;
    assert_eq!(day.held(), Decimal::ZERO, "the stop sold");
    let stopped = &day.w.engine.desk().ledger().trades()[0];
    assert_eq!(
        stopped.closed.as_ref().unwrap().reason,
        execution::ledger::ExitReason::Stop
    );
    assert_eq!(day.w.ibkr.with(|b| b.broken.clone()), Vec::<String>::new());
}
