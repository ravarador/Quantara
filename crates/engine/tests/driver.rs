//! The loop that drives the engine in the service (RISK-4): a halt on the service's halts closes Virtual's entries at
//! once, cancels what works and writes its rows; lifting it resumes the bot; a halt from before the start applies
//! first; and a halt of another environment leaves Virtual alone.

use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use chrono_tz::America::New_York;
use domain::{AccountId, BotId};
use engine::bot::{State, Trigger};
use engine::driver::{self, Clock, Input, Shown};
use engine::engine::{Answer, Call, Engine, Failure, Settings};
use ops::Millis;
use ops::audit::Actor;
use ops::halts::{Action, Halt, HaltSet, Scope};
use ops::health::{Check, Env, Status};
use risk::Limits;
use rust_decimal::Decimal;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::{mpsc, watch};

type Ai = Box<dyn FnMut(&Call) -> Result<Answer, Failure> + Send>;

fn d(x: &str) -> Decimal {
    Decimal::from_str(x).unwrap()
}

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

fn settings() -> Settings {
    Settings {
        account: AccountId::from_u128(0xA1),
        bot: BotId::from_u128(0xB1),
        starting_cad: Decimal::from(100_000),
        limits: Limits::virtual_defaults(Decimal::from(100_000)),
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
        strategies: ai::catalogue::Catalogue::every(),
    }
}

fn silent() -> Ai {
    Box::new(|c: &Call| panic!("no call expected, got {}", c.purpose.db_name()))
}

/// A clock the test moves: 8:00 ET plus `ms`, and `ms` as the monotonic time.
#[derive(Clone, Default)]
struct TestClock(Arc<AtomicU64>);

impl Clock for TestClock {
    fn now(&self) -> DateTime<Utc> {
        t0() + Duration::milliseconds(i64::try_from(self.mono()).unwrap())
    }
    fn mono(&self) -> Millis {
        self.0.load(Ordering::SeqCst)
    }
}

fn healthy_inputs() -> Vec<Input> {
    vec![
        Input::Report(Check::Database, Status::Healthy),
        Input::Report(Check::MarketData, Status::Healthy),
        Input::Skew(15),
        Input::Disk(d("48")),
    ]
}

struct Driven {
    halts: watch::Sender<HaltSet>,
    inputs: mpsc::Sender<Input>,
    shown: watch::Receiver<Shown>,
    task: tokio::task::JoinHandle<Engine<Ai>>,
}

/// An engine with its checks reported and the bot Running, in the loop, with `start` as the halts when it starts.
async fn driven(start: HaltSet) -> Driven {
    let mut e = Engine::new(settings(), silent(), t0(), 0).unwrap();
    e.report(Check::Database, Status::Healthy, 0);
    e.report(Check::MarketData, Status::Healthy, 0);
    e.report_skew(15, 0);
    e.report_disk(d("48"), 0);
    e.tick(t0(), 0).await;
    assert_eq!(e.bot().state(), State::Running);
    let (halts, line) = watch::channel(start);
    let (inputs, rx) = mpsc::channel(16);
    let (out, shown) = watch::channel(Shown {
        entries_open: false,
        halted: false,
        state: State::Created,
    });
    let task = tokio::spawn(driver::run(e, line, rx, TestClock::default(), out));
    Driven {
        halts,
        inputs,
        shown,
        task,
    }
}

fn halted(scope: Scope, actor: Actor) -> HaltSet {
    let mut s = HaltSet::new();
    s.apply(
        scope,
        Action::Halt,
        Halt {
            actor,
            reason: "test".into(),
            since_utc: Utc::now(),
        },
    );
    s
}

async fn until_shown(d: &mut Driven, f: impl Fn(&Shown) -> bool) -> Shown {
    let s = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        d.shown.wait_for(|s| f(s)),
    )
    .await
    .expect("in time")
    .unwrap();
    *s
}

fn actions(e: &Engine<Ai>) -> Vec<(String, Actor)> {
    e.audit()
        .rows()
        .iter()
        .map(|r| (r.event.action.clone(), r.event.actor))
        .collect()
}

#[tokio::test]
async fn a_halt_closes_entries_at_once_and_its_resume_opens_them_again() {
    let mut d = driven(HaltSet::new()).await;
    until_shown(&mut d, |s| s.entries_open).await;

    d.halts.send_replace(halted(Scope::All, Actor::Telegram));
    let s = until_shown(&mut d, |s| !s.entries_open).await;
    assert!(s.halted);
    let s = until_shown(&mut d, |s| s.state == State::Suspended).await;
    assert!(!s.entries_open);

    // Lifted from the dashboard: the halt is resolved and the bot runs again.
    d.halts.send_replace(HaltSet::new());
    for i in healthy_inputs() {
        d.inputs.send(i).await.unwrap();
    }
    let s = until_shown(&mut d, |s| s.entries_open).await;
    assert_eq!(s.state, State::Running);
    assert!(!s.halted);

    drop(d.inputs);
    let e = d.task.await.unwrap();
    let rows = actions(&e);
    let from: Vec<(&str, Actor)> = rows
        .iter()
        .skip_while(|(a, _)| a != "HALT")
        .map(|(a, actor)| (a.as_str(), *actor))
        .collect();
    assert_eq!(
        from,
        [
            ("HALT", Actor::Telegram),
            ("ENTRIES_SUSPENDED", Actor::System),
            ("TRIGGER_RESOLVED", Actor::User),
            ("RESUME", Actor::User),
            ("ENTRIES_RESUMED", Actor::System),
        ]
    );
    assert!(e.audit().verify().is_whole());
}

#[tokio::test]
async fn the_engine_reads_the_halts_itself_so_entries_close_before_the_loop_comes_round() {
    let mut e = Engine::new(settings(), silent(), t0(), 0).unwrap();
    e.report(Check::Database, Status::Healthy, 0);
    e.report(Check::MarketData, Status::Healthy, 0);
    e.report_skew(15, 0);
    e.report_disk(d("48"), 0);
    e.tick(t0(), 0).await;
    let (tx, line) = watch::channel(HaltSet::new());
    e.follow_halts(line);
    assert!(e.entries_open());
    tx.send_replace(halted(Scope::Env(Env::Virtual), Actor::User));
    // No call on the engine in between: a step still running sees it at its next entry.
    assert!(!e.entries_open());
    assert!(e.halted());
    tx.send_replace(halted(Scope::Env(Env::Paper), Actor::User));
    assert!(e.entries_open(), "Paper's halt isn't Virtual's");
}

#[tokio::test]
async fn a_halt_from_before_the_start_applies_first() {
    let mut d = driven(halted(Scope::Env(Env::Virtual), Actor::User)).await;
    let s = until_shown(&mut d, |s| s.state == State::Suspended).await;
    assert!(s.halted && !s.entries_open);
    drop(d.inputs);
    let e = d.task.await.unwrap();
    assert!(e.bot().triggers().contains(&Trigger::Halt));
    assert!(actions(&e).contains(&("HALT".into(), Actor::User)));
}

#[tokio::test]
async fn another_environment_s_halt_leaves_virtual_trading() {
    let mut d = driven(HaltSet::new()).await;
    until_shown(&mut d, |s| s.entries_open).await;
    d.halts
        .send_replace(halted(Scope::Env(Env::Live), Actor::Telegram));
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(d.shown.borrow().entries_open);
    drop(d.inputs);
    let e = d.task.await.unwrap();
    assert!(!actions(&e).iter().any(|(a, _)| a == "HALT"));
}

/// What the service tells the engine from the database (Stage 5, B54): the approvals, the limits, a stock's history
/// and earnings dates, the corporate actions and today's USD.CAD, each applied between steps, and an observer that
/// sees the engine after every step.
#[tokio::test]
async fn the_database_s_inputs_reach_the_engine_and_the_observer_sees_every_step() {
    use engine::universe::{ActionKind, Approval, CorporateAction};
    let mut e = Engine::new(settings(), silent(), t0(), 0).unwrap();
    e.report(Check::Database, Status::Healthy, 0);
    e.tick(t0(), 0).await;
    let (_halts, line) = watch::channel(HaltSet::new());
    let (inputs, rx) = mpsc::channel(16);
    let (out, _shown) = watch::channel(Shown {
        entries_open: false,
        halted: false,
        state: State::Created,
    });
    let seen = Arc::new(AtomicU64::new(0));
    let s2 = seen.clone();
    let task = tokio::spawn(driver::run_observed(
        e,
        line,
        rx,
        TestClock::default(),
        out,
        move |_: &mut Engine<Ai>| {
            s2.fetch_add(1, Ordering::SeqCst);
        },
    ));
    let aapl = domain::Symbol::new("AAPL").unwrap();
    let msft = domain::Symbol::new("MSFT").unwrap();
    let today = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
    let mut limits = Limits::virtual_defaults(Decimal::from(100_000));
    limits.max_open_positions = 3;
    let day = |s: &str, close: &str| domain::Bar {
        symbol: domain::Symbol::new(s).unwrap(),
        start: t0() - Duration::days(1),
        seconds: 23_400,
        open: d(close),
        high: d(close),
        low: d(close),
        close: d(close),
        volume: d("1000000"),
        label: domain::PriceLabel::Historical,
    };
    let release = calendar::earnings::Release {
        date: NaiveDate::from_ymd_opt(2026, 12, 3).unwrap(),
        timing: calendar::earnings::Timing::Unknown,
        source: calendar::earnings::Source::AlphaVantage,
    };
    for i in [
        Input::Universe(vec![
            Approval::standing(aapl.clone()),
            Approval {
                symbol: msft.clone(),
                day: Some(today),
                can_monitor: true,
                can_trade: false,
            },
        ]),
        Input::Limits(limits.clone()),
        Input::History {
            symbol: aapl.clone(),
            daily: vec![day("AAPL", "190.00")],
            volumes: vec![vec![d("1000"); 390]],
        },
        Input::Earnings(aapl.clone(), vec![release]),
        Input::Actions(vec![CorporateAction {
            id: 7,
            symbol: msft.clone(),
            ex_date: NaiveDate::from_ymd_opt(2026, 12, 10).unwrap(),
            kind: ActionKind::Split { ratio: d("2") },
        }]),
        Input::Fx {
            mid: d("1.4000"),
            ask: d("1.4005"),
        },
    ] {
        inputs.send(i).await.unwrap();
    }
    drop(inputs);
    let e = task.await.unwrap();
    assert_eq!(
        e.approved(),
        [aapl.clone(), msft.clone()].into_iter().collect()
    );
    assert_eq!(e.tradeable(), [aapl.clone()].into_iter().collect());
    assert_eq!(e.desk().limits(), &limits);
    assert_eq!(e.desk().last_close(&aapl), Some(d("190.00")));
    assert_eq!(e.earn_days(&aapl), 2, "1 Dec to 3 Dec is two trading days");
    assert_eq!(e.desk().usd_cad(), d("1.4000"));
    let actions: Vec<&str> = e
        .audit()
        .rows()
        .iter()
        .map(|r| r.event.action.as_str())
        .collect();
    assert!(actions.contains(&"LIMITS_IN_EFFECT"), "{actions:?}");
    assert!(actions.contains(&"APPROVE_STOCK"), "{actions:?}");
    // Once at the start and once after each of the six inputs (the clock may add more).
    assert!(seen.load(Ordering::SeqCst) >= 7);
}
