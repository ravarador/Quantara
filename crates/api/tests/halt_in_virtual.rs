//! Stage 5's B43: "/halt stops Virtual entries within 1 second" (the halt in Doc 1's criterion 11, in Virtual).
//!
//! The whole path runs as in the service: `/halt` typed in your chat reaches the fake Bot API on 127.0.0.1, the
//! service's Telegram loop reads it with `getUpdates`, the halts apply, and the loop driving the Virtual engine on the
//! simulator closes its entries. The time is from the message arriving at the Bot API to the engine showing entries
//! closed. Telegram's own delivery from your phone to its servers isn't in it: that part only your PC can time.
mod common;

use axum::http::StatusCode;
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use chrono_tz::America::New_York;
use common::service::*;
use common::*;
use domain::{AccountId, BotId};
use engine::bot::{State, Trigger};
use engine::driver::{self, Clock, Input, Shown};
use engine::engine::{Answer, Call, Engine, Failure, Settings};
use ops::Millis;
use ops::audit::Actor;
use ops::health::{Check, Status};
use rust_decimal::Decimal;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

type Ai = Box<dyn FnMut(&Call) -> Result<Answer, Failure> + Send>;

/// 8:00 ET on a session day.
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

/// The engine's clocks: 8:00 ET plus the real time since the start.
struct SinceStart(tokio::time::Instant);

impl Clock for SinceStart {
    fn now(&self) -> DateTime<Utc> {
        t0() + chrono::Duration::milliseconds(i64::try_from(self.mono()).unwrap())
    }
    fn mono(&self) -> Millis {
        Millis::try_from(self.0.elapsed().as_millis()).unwrap()
    }
}

fn settings() -> Settings {
    Settings {
        account: AccountId::from_u128(0xA1),
        bot: BotId::from_u128(0xB1),
        starting_cad: Decimal::from(100_000),
        limits: risk::Limits::virtual_defaults(Decimal::from(100_000)),
        times: calendar::Schedule::default(),
        budget: ai::budget::BudgetPolicy::new(Decimal::from(50), 50, 80).unwrap(),
        call: ai::request::CallSettings {
            model: "claude-opus-5-5".into(),
            effort: "medium".into(),
            max_tokens: 4_000,
            cache_ttl: None,
            fallback: false,
        },
        spent_this_month_usd: Decimal::ZERO,
        strategies: ai::catalogue::Catalogue::every(),
    }
}

async fn healthy(inputs: &mpsc::Sender<Input>) {
    for i in [
        Input::Report(Check::Database, Status::Healthy),
        Input::Report(Check::MarketData, Status::Healthy),
        Input::Skew(15),
        Input::Disk(Decimal::from(48)),
    ] {
        inputs.send(i).await.unwrap();
    }
}

async fn wait(shown: &mut watch::Receiver<Shown>, secs: u64, f: impl Fn(&Shown) -> bool) -> Shown {
    *tokio::time::timeout(Duration::from_secs(secs), shown.wait_for(|s| f(s)))
        .await
        .expect("in time")
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn halt_on_telegram_stops_virtual_entries_within_one_second_and_the_pin_resumes_them() {
    let s = service(true, true).await;
    let cookie = signed_in(&s.app).await;
    ready(&s, &cookie).await;

    // The Virtual engine on the simulator, its checks up and the bot Running, in the loop that follows the halts.
    let ai: Ai = Box::new(|c: &Call| panic!("no AI call expected, got {}", c.purpose.db_name()));
    let mut e = Engine::new(settings(), ai, t0(), 0).unwrap();
    e.report(Check::Database, Status::Healthy, 0);
    e.report(Check::MarketData, Status::Healthy, 0);
    e.report_skew(15, 0);
    e.report_disk(Decimal::from(48), 0);
    e.tick(t0(), 0).await;
    assert_eq!(e.bot().state(), State::Running);
    let (inputs, rx) = mpsc::channel(64);
    let (out, mut shown) = watch::channel(Shown {
        entries_open: false,
        halted: false,
        state: State::Created,
    });
    let engine = tokio::spawn(driver::run(
        e,
        s.st.halts.subscribe(),
        rx,
        SinceStart(tokio::time::Instant::now()),
        out,
    ));
    wait(&mut shown, 5, |x| x.entries_open).await;

    let mut took = Vec::new();
    for round in 0..5 {
        let typed = Instant::now();
        s.tg.says(ME, "trader", "/halt");
        wait(&mut shown, 1, |x| !x.entries_open).await;
        took.push(typed.elapsed());
        let x = wait(&mut shown, 5, |x| x.state == State::Suspended).await;
        assert!(x.halted, "round {round}");
        s.tg.wait_sent(ME, "Halted every environment", 5).await;

        // Resumed from the dashboard with the PIN: entries open again once the checks allow them.
        let r = send(
            &s.app,
            browser(
                "POST",
                "/api/v1/halts/resume",
                Some(&cookie),
                &serde_json::json!({ "scope": "all", "pin": PIN }).to_string(),
            ),
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        healthy(&inputs).await;
        let x = wait(&mut shown, 5, |x| x.entries_open).await;
        assert_eq!(x.state, State::Running, "round {round}");
    }
    let worst = took.iter().max().unwrap();
    println!("/halt to Virtual entries closed, 5 rounds: {took:?}");
    assert!(*worst < Duration::from_secs(1), "{took:?}");

    // The service's rows: 5 halts by Telegram, 5 resumes by you, in turn.
    let rows = s.b.0.lock().unwrap().halts.clone();
    assert_eq!(rows.len(), 10);
    for (i, r) in rows.iter().enumerate() {
        let want = if i % 2 == 0 {
            (ops::halts::Action::Halt, Actor::Telegram)
        } else {
            (ops::halts::Action::Resume, Actor::User)
        };
        assert_eq!((r.action, r.actor), want, "row {i}");
    }
    // The engine's own rows: each halt by Telegram, each resolved by you.
    drop(inputs);
    let e = engine.await.unwrap();
    assert!(!e.bot().triggers().contains(&Trigger::Halt));
    let rows = e.audit().rows();
    let halts = rows
        .iter()
        .filter(|r| r.event.action == "HALT")
        .collect::<Vec<_>>();
    assert_eq!(halts.len(), 5);
    assert!(halts.iter().all(|r| r.event.actor == Actor::Telegram));
    let resolved = rows
        .iter()
        .filter(|r| r.event.action == "TRIGGER_RESOLVED")
        .collect::<Vec<_>>();
    assert_eq!(resolved.len(), 5);
    assert!(resolved.iter().all(|r| r.event.actor == Actor::User));
    assert!(e.audit().verify().is_whole());
}
