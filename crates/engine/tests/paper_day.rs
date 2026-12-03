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
        let ibkr = Ibkr::new();
        let (utx, urx) = mpsc::channel(4096);
        let (etx, erx) = mpsc::channel(4096);
        ibkr.with(|b| b.stream = Some(utx));
        let mut o = Options::new(PAPER_ACCOUNT, None, Box::new(|_, _| Ok(())));
        // IBKR's figures are stamped with the engine's own clock, which each test moves.
        let clock = Arc::new(std::sync::atomic::AtomicI64::new(t0().timestamp_millis()));
        let c = clock.clone();
        o.clock_ms = Box::new(move || c.load(std::sync::atomic::Ordering::SeqCst));
        let (adapter, _pump) = Adapter::start(ibkr.clone(), o, urx, etx)
            .await
            .expect("the adapter starts");
        let s = settings();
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
        // No answer from the AI in these days: a call that is made fails, which the engine takes in its stride.
        let ai: Ai = Box::new(|_: &Call| Err(Failure::timeout("no AI in this test")));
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
            .report(Check::Gateway(HealthEnv::Paper), Status::Healthy, m);
        self.engine.report_skew(0, m);
        self.engine.report_disk(Decimal::from(50), m);
    }

    /// Lets the adapter take everything IBKR pushed so far. The two farm codes change nothing about orders: when
    /// the second one shows, all before it was taken.
    async fn sync(&mut self) {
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
