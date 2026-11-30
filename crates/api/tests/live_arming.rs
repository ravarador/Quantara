//! Live arming (Stage 5, B44; ENV-5; Doc 4, 4.3; Doc 1, criterion 9): Live can't open a position until you arm it
//! with `ARM LIVE` and your PIN, arming ends at 5:00 PM in New York, and Live comes back disarmed after every
//! restart. Live's orders go to `testkit::ScriptedBroker<Live>`, a stand-in for the IBKR adapter, so nothing here can
//! reach IBKR.
mod common;

use api::arming::{LiveArming, NOT_ARMED};
use api::backend::{BackendError, MemoryBackend};
use axum::Router;
use axum::http::StatusCode;
use chrono::{DateTime, TimeDelta, TimeZone, Utc};
use chrono_tz::America::New_York;
use common::*;
use domain::{
    AccountId, Env, IntentId, Live, OrderIntent, OrderSpec, OrderType, Purpose, RiskDecisionId,
    Symbol, TimeInForce,
};
use engine::live::{EntryCheck, LiveDesk, Refused};
use execution::AccountActor;
use ops::audit::Actor;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use testkit::{Reply, ScriptedBroker};

const ACCOUNT: AccountId<Live> = AccountId::from_u128(77);

fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}

/// A clock the test moves by hand, starting on Tuesday 1 Dec 2026 at 11:00 in New York.
#[derive(Clone)]
struct TestClock(Arc<AtomicI64>);

impl TestClock {
    fn new() -> TestClock {
        TestClock(Arc::new(AtomicI64::new(ny(11, 0).timestamp_millis())))
    }
    fn now(&self) -> DateTime<Utc> {
        DateTime::from_timestamp_millis(self.0.load(Ordering::SeqCst)).unwrap()
    }
    fn set(&self, t: DateTime<Utc>) {
        self.0.store(t.timestamp_millis(), Ordering::SeqCst);
    }
    fn arming(&self) -> LiveArming {
        let c = self.clone();
        LiveArming::with_clock(Arc::new(move || c.now()))
    }
}

/// 1 Dec 2026 in New York.
fn ny(h: u32, m: u32) -> DateTime<Utc> {
    New_York
        .with_ymd_and_hms(2026, 12, 1, h, m, 0)
        .single()
        .unwrap()
        .with_timezone(&Utc)
}

/// The service as it is after a start: the API on `backend`, with Live's arming new, so disarmed.
fn start(backend: &MemoryBackend, clock: &TestClock) -> (api::Api<MemoryBackend>, Router) {
    let st = api::Api::new(backend.clone(), config()).with_arming(clock.arming());
    let app = app(&st);
    (st, app)
}

fn arm_body(confirm: &str, pin: Option<&str>) -> String {
    json!({ "confirm": confirm, "pin": pin }).to_string()
}

async fn arming(app: &Router, cookie: &str) -> Value {
    let a = send(
        app,
        browser("GET", "/api/v1/env/live/arming", Some(cookie), ""),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    a.json
}

/// Live's entries gate on the health page: (open, reasons).
async fn live_gate(app: &Router, cookie: &str) -> (bool, Vec<String>) {
    let a = send(app, browser("GET", "/api/v1/status", Some(cookie), "")).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    let g = a.json["environments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["env"] == "live")
        .unwrap()
        .clone();
    let reasons = g["entries"]["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r.as_str().unwrap().to_string())
        .collect();
    (g["entries"]["open"].as_bool().unwrap(), reasons)
}

/// The audit rows about arming: (action, actor, details).
fn arming_rows(b: &MemoryBackend) -> Vec<(String, Actor, Value)> {
    b.0.lock()
        .unwrap()
        .chain
        .iter()
        .filter(|r| r.event.action.starts_with("LIVE_"))
        .map(|r| {
            assert_eq!(r.event.env, Some(ops::health::Env::Live));
            assert_eq!(r.event.entity_type.as_deref(), Some("LiveArming"));
            (
                r.event.action.clone(),
                r.event.actor,
                serde_json::from_str(r.event.details_json.as_deref().unwrap()).unwrap(),
            )
        })
        .collect()
}

fn failed_pins(b: &MemoryBackend) -> i32 {
    b.0.lock().unwrap().user.as_ref().unwrap().failed_pins
}

#[tokio::test]
async fn arming_takes_a_session_arm_live_typed_exactly_and_the_pin() {
    let clock = TestClock::new();
    let (_, b) = setup();
    let (st, app) = start(&b, &clock);
    for (m, uri, body) in [
        ("GET", "/api/v1/env/live/arming", String::new()),
        (
            "POST",
            "/api/v1/env/live/arm",
            arm_body("ARM LIVE", Some(PIN)),
        ),
        ("POST", "/api/v1/env/live/disarm", String::new()),
    ] {
        assert!(
            send(&app, browser(m, uri, None, &body))
                .await
                .is(StatusCode::UNAUTHORIZED, "AUTH_REQUIRED"),
            "{m} {uri}"
        );
    }
    let cookie = signed_in(&app).await;
    let a = arming(&app, &cookie).await;
    assert_eq!(a["armed"], false, "every start is disarmed");
    assert_eq!(
        (&a["by"], &a["sinceUtc"], &a["untilUtc"]),
        (&Value::Null, &Value::Null, &Value::Null)
    );
    assert_eq!(a["saved"], true);

    // Anything but ARM LIVE is refused before the PIN is looked at, so a typo never costs a PIN try.
    for typed in [
        "",
        "arm live",
        "Arm Live",
        "ARM  LIVE",
        " ARM LIVE",
        "ARM LIVE.",
        "ARMLIVE",
    ] {
        let a = send(
            &app,
            browser(
                "POST",
                "/api/v1/env/live/arm",
                Some(&cookie),
                &arm_body(typed, Some("000000")),
            ),
        )
        .await;
        assert!(
            a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
            "{typed:?}: {}",
            a.text
        );
        assert_eq!(a.json["fields"], json!(["confirm"]), "{typed:?}");
    }
    assert_eq!(failed_pins(&b), 0);
    // A missing confirmation or an unknown field is refused too.
    for bad in [
        r#"{"pin":"482913"}"#,
        r#"{"confirm":"ARM LIVE","pin":"482913","until":"2027-01-01T00:00:00Z"}"#,
    ] {
        assert!(
            send(
                &app,
                browser("POST", "/api/v1/env/live/arm", Some(&cookie), bad)
            )
            .await
            .is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
            "{bad}"
        );
    }

    // The PIN: missing, then wrong.
    let a = send(
        &app,
        browser(
            "POST",
            "/api/v1/env/live/arm",
            Some(&cookie),
            &arm_body("ARM LIVE", None),
        ),
    )
    .await;
    assert!(a.is(StatusCode::FORBIDDEN, "PIN_REQUIRED"), "{}", a.text);
    let a = send(
        &app,
        browser(
            "POST",
            "/api/v1/env/live/arm",
            Some(&cookie),
            &arm_body("ARM LIVE", Some("000000")),
        ),
    )
    .await;
    assert!(a.is(StatusCode::FORBIDDEN, "PIN_INVALID"), "{}", a.text);
    assert_eq!(failed_pins(&b), 1);
    assert!(!st.arming.is_armed(clock.now()));
    assert!(arming_rows(&b).is_empty(), "nothing armed, nothing written");

    // Right: armed until 5:00 PM in New York, with its audit row, and whatever trades Live hears it at once.
    let mut watch = st.arming.subscribe();
    let a = send(
        &app,
        browser(
            "POST",
            "/api/v1/env/live/arm",
            Some(&cookie),
            &arm_body("ARM LIVE", Some(PIN)),
        ),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json["armed"], true);
    assert_eq!(a.json["by"], USER);
    assert_eq!(a.json["sinceUtc"], "2026-12-01T16:00:00Z");
    assert_eq!(a.json["untilUtc"], "2026-12-01T22:00:00Z");
    assert_eq!(failed_pins(&b), 0, "a right PIN starts the count again");
    assert!(watch.has_changed().unwrap());
    assert!(watch.borrow_and_update().is_armed(clock.now()));
    let rows = arming_rows(&b);
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].0.as_str(), rows[0].1), ("LIVE_ARMED", Actor::User));
    assert_eq!(
        rows[0].2,
        json!({ "username": USER, "via": "dashboard", "untilUtc": "2026-12-01T22:00:00.000Z" })
    );
    assert_eq!(b.audit().last().unwrap().1.as_deref(), Some(USER));
}

#[tokio::test]
async fn a_locked_pin_refuses_arming_but_disarming_still_works() {
    let clock = TestClock::new();
    let (_, b) = setup();
    let (st, app) = start(&b, &clock);
    let cookie = signed_in(&app).await;
    let ok = send(
        &app,
        browser(
            "POST",
            "/api/v1/env/live/arm",
            Some(&cookie),
            &arm_body("ARM LIVE", Some(PIN)),
        ),
    )
    .await;
    assert_eq!(ok.status, StatusCode::OK, "{}", ok.text);
    for _ in 0..5 {
        send(
            &app,
            browser(
                "POST",
                "/api/v1/env/live/arm",
                Some(&cookie),
                &arm_body("ARM LIVE", Some("000000")),
            ),
        )
        .await;
    }
    let a = send(
        &app,
        browser(
            "POST",
            "/api/v1/env/live/arm",
            Some(&cookie),
            &arm_body("ARM LIVE", Some(PIN)),
        ),
    )
    .await;
    assert!(a.is(StatusCode::LOCKED, "PIN_LOCKED"), "{}", a.text);
    // Wrong PINs never disarm, and never arm again: Live stays as it was, armed, until you disarm it.
    assert!(st.arming.is_armed(clock.now()));
    let a = send(
        &app,
        browser("POST", "/api/v1/env/live/disarm", Some(&cookie), ""),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json["armed"], false);
    assert!(!st.arming.is_armed(clock.now()));
    let rows = arming_rows(&b);
    assert_eq!(
        rows.iter().map(|r| (r.0.as_str(), r.1)).collect::<Vec<_>>(),
        [("LIVE_ARMED", Actor::User), ("LIVE_DISARMED", Actor::User)]
    );
    assert_eq!(
        rows[1].2,
        json!({ "username": USER, "via": "dashboard", "reason": "disarmed from the dashboard" })
    );
    // Disarming what isn't armed changes nothing and writes nothing.
    send(
        &app,
        browser("POST", "/api/v1/env/live/disarm", Some(&cookie), ""),
    )
    .await;
    assert_eq!(arming_rows(&b).len(), 2);
}

#[tokio::test]
async fn disarming_applies_with_the_database_away_and_is_saved_before_the_next_arming() {
    let clock = TestClock::new();
    let (_, b) = setup();
    let (st, app) = start(&b, &clock);
    let cookie = signed_in(&app).await;
    let arm = || {
        browser(
            "POST",
            "/api/v1/env/live/arm",
            Some(&cookie),
            &arm_body("ARM LIVE", Some(PIN)),
        )
    };
    assert_eq!(send(&app, arm()).await.status, StatusCode::OK);
    b.0.lock().unwrap().down = Some(BackendError::Unavailable("SQL Server stopped".into()));
    let a = send(
        &app,
        browser("POST", "/api/v1/env/live/disarm", Some(&cookie), ""),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(
        (a.json["armed"].clone(), a.json["saved"].clone()),
        (json!(false), json!(false))
    );
    assert!(!st.arming.is_armed(clock.now()), "it applies at once");
    // Arming needs the database: the PIN can't even be checked.
    assert!(
        send(&app, arm())
            .await
            .is(StatusCode::SERVICE_UNAVAILABLE, "DB_UNAVAILABLE")
    );
    assert!(!st.arming.is_armed(clock.now()));

    b.0.lock().unwrap().down = None;
    let a = send(&app, arm()).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(
        (a.json["armed"].clone(), a.json["saved"].clone()),
        (json!(true), json!(true))
    );
    assert_eq!(
        arming_rows(&b)
            .iter()
            .map(|r| r.0.as_str())
            .collect::<Vec<_>>(),
        ["LIVE_ARMED", "LIVE_DISARMED", "LIVE_ARMED"],
        "the waiting disarm is saved before the new arming"
    );
}

#[tokio::test]
async fn the_live_entries_gate_is_closed_until_live_is_armed_and_after_five_pm() {
    let clock = TestClock::new();
    let (_, b) = setup();
    let (st, app) = start(&b, &clock);
    let cookie = signed_in(&app).await;
    let (open, reasons) = live_gate(&app, &cookie).await;
    assert!(!open);
    assert!(reasons.iter().any(|r| r == NOT_ARMED), "{reasons:?}");
    // Virtual and Paper never say it.
    let a = send(&app, browser("GET", "/api/v1/status", Some(&cookie), "")).await;
    for g in a.json["environments"].as_array().unwrap() {
        if g["env"] != "live" {
            assert!(
                !g["entries"]["reasons"].to_string().contains(NOT_ARMED),
                "{g}"
            );
        }
    }

    let ok = send(
        &app,
        browser(
            "POST",
            "/api/v1/env/live/arm",
            Some(&cookie),
            &arm_body("ARM LIVE", Some(PIN)),
        ),
    )
    .await;
    assert_eq!(ok.status, StatusCode::OK, "{}", ok.text);
    let (_, reasons) = live_gate(&app, &cookie).await;
    assert!(!reasons.iter().any(|r| r == NOT_ARMED), "{reasons:?}");

    // A second before 5:00 PM it is armed; at 5:00 PM it isn't, before the service's loop has looked.
    clock.set(ny(16, 59) + TimeDelta::seconds(59));
    assert_eq!(arming(&app, &cookie).await["armed"], true);
    clock.set(ny(17, 0));
    assert_eq!(arming(&app, &cookie).await["armed"], false);
    let (_, reasons) = live_gate(&app, &cookie).await;
    assert!(reasons.iter().any(|r| r == NOT_ARMED), "{reasons:?}");
    assert_eq!(arming_rows(&b).len(), 1, "nothing written yet");

    // The loop writes the service's disarm, once.
    let lp = tokio::spawn(api::arming::run(
        st.clone(),
        std::time::Duration::from_millis(10),
    ));
    for _ in 0..200 {
        if arming_rows(&b).len() == 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    lp.abort();
    let rows = arming_rows(&b);
    assert_eq!(
        rows.iter().map(|r| (r.0.as_str(), r.1)).collect::<Vec<_>>(),
        [
            ("LIVE_ARMED", Actor::User),
            ("LIVE_DISARMED", Actor::System)
        ]
    );
    assert_eq!(rows[1].2, json!({ "reason": "5:00 PM in New York" }));
    assert!(
        st.arming.current().expired(clock.now()).is_none(),
        "disarmed, not just expired"
    );

    // Arming after 5:00 PM lasts until tomorrow's.
    let a = send(
        &app,
        browser(
            "POST",
            "/api/v1/env/live/arm",
            Some(&cookie),
            &arm_body("ARM LIVE", Some(PIN)),
        ),
    )
    .await;
    assert_eq!(a.json["untilUtc"], "2026-12-02T22:00:00Z");
}

// ------------------------------------------------------------------ criterion 9, against a stand-in Live adapter

fn intent(n: u128, purpose: Purpose, qty: &str) -> OrderIntent<Live> {
    let order_type = match purpose {
        Purpose::Stop => OrderType::Stop { stop: d("98") },
        _ => OrderType::Limit { limit: d("100") },
    };
    let tif = match purpose {
        Purpose::Stop => TimeInForce::Gtc,
        _ => TimeInForce::Day,
    };
    OrderIntent {
        id: IntentId::from_u128(n),
        account: ACCOUNT,
        bot: None,
        symbol: Symbol::new("AAPL").unwrap(),
        spec: OrderSpec::new(purpose, d(qty), order_type, tif).unwrap(),
        risk_decision: RiskDecisionId::from_u128(n + 1000),
    }
}

/// One healthy Live entry that passes every rule but R02: 10 shares at USD 100, stop at 98, at 11:00 in New York.
struct Fixture {
    entry: risk::Entry,
    account: risk::Account,
    stock: risk::Stock,
    session: risk::Session,
    limits: risk::Limits,
    settings: risk::Settings,
}

impl Fixture {
    fn new(now: DateTime<Utc>) -> Fixture {
        Fixture {
            entry: risk::Entry {
                env: Env::Live,
                qty: d("10"),
                limit_usd: d("100"),
                stop_usd: d("98"),
                horizon: risk::Horizon::Intraday,
                entry_commission_usd: d("1"),
            },
            account: risk::Account {
                env: Env::Live,
                // What the caller says never counts: the desk asks the arming itself.
                live_armed: true,
                halted: false,
                bot_status: risk::BotStatus::Running,
                health: risk::Health::all_ok(),
                equity_cad: d("100000"),
                start_of_day_equity_cad: d("100000"),
                day_trading_pnl_cad: d("0"),
                daily_loss_latched: false,
                trading_equity_cad: d("100000"),
                drawdown_peak_cad: d("100000"),
                drawdown_latched: false,
                open_positions: 0,
                working_entries: 0,
                entries_today: 0,
                actions_last_60s: 0,
                strategy_exposure_cad: d("0"),
                overnight_exposure_cad: d("0"),
                available_usd: d("50000"),
                usd_cad: d("1.40"),
            },
            stock: risk::Stock {
                approved_today: true,
                owned_by_bot: true,
                blocked: false,
                has_position: false,
                has_working_entry: false,
                entered_today: false,
                earnings_before_next_open: Some(false),
                median_1m_volume: d("50000"),
                quote: Some(risk::Quote {
                    bid: d("99.98"),
                    ask: d("100.00"),
                    at: now - TimeDelta::seconds(1),
                }),
            },
            session: risk::Session {
                open: ny(9, 30),
                close: ny(16, 0),
                hold_decision_at: ny(15, 30),
                break_before_next_session: false,
            },
            limits: risk::Limits::broker_defaults(d("100000")),
            settings: risk::Settings::default(),
        }
    }

    fn check(&self) -> EntryCheck<'_> {
        EntryCheck {
            entry: &self.entry,
            account: &self.account,
            stock: &self.stock,
            session: Some(&self.session),
            limits: &self.limits,
            settings: &self.settings,
        }
    }

    fn exit(&self, qty: &str) -> risk::Exit {
        risk::Exit {
            env: Env::Live,
            qty: d(qty),
            position_qty: d("10"),
            other_working_sells: d("0"),
            stop_change: None,
        }
    }
}

/// The Live account's actor on the stand-in adapter, behind the service's arming.
fn live_desk(
    st: &api::Api<MemoryBackend>,
) -> (
    LiveDesk<Arc<ScriptedBroker<Live>>>,
    Arc<ScriptedBroker<Live>>,
) {
    let broker = Arc::new(ScriptedBroker::<Live>::new("U0000001"));
    let actor = AccountActor::new(ACCOUNT, Arc::clone(&broker));
    (LiveDesk::new(actor, st.arming.subscribe()), broker)
}

fn sent(b: &ScriptedBroker<Live>) -> Vec<(u128, Purpose)> {
    b.sent()
        .iter()
        .map(|i| (i.id.as_u128(), i.spec.purpose()))
        .collect()
}

#[tokio::test]
async fn criterion_9_live_opens_nothing_until_armed_and_comes_back_disarmed_after_a_restart() {
    let clock = TestClock::new();
    let (_, b) = setup();
    let f = Fixture::new(clock.now());

    // The first start: disarmed. The entry is refused by R02 and never reaches the broker.
    let (st, app) = start(&b, &clock);
    let cookie = signed_in(&app).await;
    let (mut desk, broker) = live_desk(&st);
    let r = desk
        .enter(&intent(1, Purpose::Entry, "10"), &f.check(), clock.now())
        .await;
    assert_eq!(r, Err(Refused::Risk("R02_LIVE_ARMED")));
    assert!(broker.sent().is_empty(), "nothing reached the broker");
    // A disarmed Live still protects and exits what it holds.
    broker.reply(Reply::Ack).reply(Reply::Ack);
    desk.exit(&intent(2, Purpose::Stop, "10"), &f.exit("10"), &f.account)
        .await
        .unwrap();
    desk.exit(&intent(3, Purpose::Exit, "10"), &f.exit("10"), &f.account)
        .await
        .unwrap();
    assert_eq!(sent(&broker), [(2, Purpose::Stop), (3, Purpose::Exit)]);
    // Entries and exits each go their own way only.
    assert_eq!(
        desk.exit(&intent(4, Purpose::Entry, "10"), &f.exit("10"), &f.account)
            .await,
        Err(Refused::WrongPurpose(Purpose::Entry))
    );
    assert_eq!(
        desk.enter(&intent(5, Purpose::Exit, "10"), &f.check(), clock.now())
            .await,
        Err(Refused::WrongPurpose(Purpose::Exit))
    );

    // Armed from the dashboard: the same entry goes.
    let a = send(
        &app,
        browser(
            "POST",
            "/api/v1/env/live/arm",
            Some(&cookie),
            &arm_body("ARM LIVE", Some(PIN)),
        ),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    broker.reply(Reply::Ack);
    desk.enter(&intent(6, Purpose::Entry, "10"), &f.check(), clock.now())
        .await
        .unwrap();
    assert_eq!(sent(&broker).last(), Some(&(6, Purpose::Entry)));

    // Disarmed from the dashboard: the next entry is refused at once.
    send(
        &app,
        browser("POST", "/api/v1/env/live/disarm", Some(&cookie), ""),
    )
    .await;
    let before = broker.sent().len();
    assert_eq!(
        desk.enter(&intent(7, Purpose::Entry, "10"), &f.check(), clock.now())
            .await,
        Err(Refused::Risk("R02_LIVE_ARMED"))
    );
    assert_eq!(broker.sent().len(), before);

    // Armed again, then the service restarts: the new start is disarmed, though the log's last word is an arming.
    let a = send(
        &app,
        browser(
            "POST",
            "/api/v1/env/live/arm",
            Some(&cookie),
            &arm_body("ARM LIVE", Some(PIN)),
        ),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert!(desk.armed(clock.now()));
    assert_eq!(arming_rows(&b).last().unwrap().0, "LIVE_ARMED");
    drop((desk, st, app));

    let (st, app) = start(&b, &clock);
    let cookie = signed_in(&app).await;
    assert_eq!(arming(&app, &cookie).await["armed"], false);
    let (open, reasons) = live_gate(&app, &cookie).await;
    assert!(
        !open && reasons.iter().any(|r| r == NOT_ARMED),
        "{reasons:?}"
    );
    let (mut desk, broker) = live_desk(&st);
    assert_eq!(
        desk.enter(&intent(8, Purpose::Entry, "10"), &f.check(), clock.now())
            .await,
        Err(Refused::Risk("R02_LIVE_ARMED"))
    );
    assert!(broker.sent().is_empty());

    // Armed after the restart, it opens again until 5:00 PM, then not.
    let a = send(
        &app,
        browser(
            "POST",
            "/api/v1/env/live/arm",
            Some(&cookie),
            &arm_body("ARM LIVE", Some(PIN)),
        ),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    broker.reply(Reply::Ack);
    desk.enter(&intent(9, Purpose::Entry, "10"), &f.check(), clock.now())
        .await
        .unwrap();
    clock.set(ny(17, 0));
    let mut late = Fixture::new(clock.now());
    late.session.close = ny(18, 0);
    late.session.hold_decision_at = ny(17, 30);
    assert_eq!(
        desk.enter(
            &intent(10, Purpose::Entry, "10"),
            &late.check(),
            clock.now()
        )
        .await,
        Err(Refused::Risk("R02_LIVE_ARMED"))
    );
    assert_eq!(sent(&broker), [(9, Purpose::Entry)]);
}

#[tokio::test]
async fn twenty_restarts_each_come_back_disarmed() {
    let clock = TestClock::new();
    let (_, b) = setup();
    let f = Fixture::new(clock.now());
    for round in 0..20 {
        let (st, app) = start(&b, &clock);
        let cookie = signed_in(&app).await;
        let (mut desk, broker) = live_desk(&st);
        assert_eq!(arming(&app, &cookie).await["armed"], false, "round {round}");
        assert_eq!(
            desk.enter(
                &intent(100 + round, Purpose::Entry, "10"),
                &f.check(),
                clock.now()
            )
            .await,
            Err(Refused::Risk("R02_LIVE_ARMED")),
            "round {round}"
        );
        assert!(broker.sent().is_empty(), "round {round}");
        let a = send(
            &app,
            browser(
                "POST",
                "/api/v1/env/live/arm",
                Some(&cookie),
                &arm_body("ARM LIVE", Some(PIN)),
            ),
        )
        .await;
        assert_eq!(a.status, StatusCode::OK, "round {round}: {}", a.text);
        assert!(desk.armed(clock.now()));
    }
    assert_eq!(arming_rows(&b).len(), 20);
}
