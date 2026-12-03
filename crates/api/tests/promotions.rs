//! B63's promotion check and record (ENV-6; Doc 12, 12.9) through the API, on the in-memory backend: the verdict
//! lists every blocker at once; a refusal needs no PIN and writes nothing; promoting takes the PIN; the check runs
//! again where the promotion is written; and a bot is promoted once.

mod common;
use api::backend::{BackendError, MemoryBackend};
use api::backups::{self, Backups};
use api::types::{Account, Env};
use axum::Router;
use axum::http::StatusCode;
use chrono::{DateTime, Duration, NaiveDate, Utc};
use common::*;
use serde_json::{Value, json};
use store::backups::{BackupAge, CertificateState, Kind, Reading};
use store::promotion::{BotRow, Facts, HaltRow, TestRunRow, TripRow};
use uuid::Uuid;

const V: u128 = 0x1111_1111_1111_4111_8111_1111_1111_1111;
const P: u128 = 0x2222_2222_2222_4222_8222_2222_2222_2222;
const L: u128 = 0x3333_3333_3333_4333_8333_3333_3333_3333;
const BOT_V: u128 = 0xb111_1111_1111_4111_8111_1111_1111_1111;
const BOT_P: u128 = 0xb222_2222_2222_4222_8222_2222_2222_2222;

fn account(n: u128, env: Env, name: &str) -> Account {
    Account {
        account_id: Uuid::from_u128(n),
        env,
        name: name.into(),
        base_currency: "CAD".into(),
        broker_account_code: None,
        starting_capital: None,
        status: "ACTIVE".into(),
        created_utc: "2026-10-27T14:30:00Z".parse().unwrap(),
    }
}

fn bot(id: u128, name: &str, account: u128, account_name: &str, from: Option<u128>) -> BotRow {
    BotRow {
        bot_id: id,
        name: name.into(),
        status: "RUNNING".into(),
        account_id: account,
        account_name: account_name.into(),
        promoted_from: from,
    }
}

fn day(d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 11, d).unwrap()
}

fn trip(net: &str, exit: &str) -> TripRow {
    TripRow {
        net_cad: Some(net.parse().unwrap()),
        max_qty: "10".parse().unwrap(),
        fx_rate_at_close: Some("1.4".parse().unwrap()),
        held_overnight: false,
        exit_reason: exit.into(),
    }
}

/// Ten whole sessions from 2 to 13 November 2026 and twenty round trips, with nothing in the way.
fn good() -> Facts {
    Facts {
        counted_from: "2026-10-30T00:00:00Z".parse().unwrap(),
        open_recon_diffs: 0,
        ledger_mismatches: 0,
        // The edition on your PC: it passes, by your decision of 2 Dec 2026.
        sql_edition: "Developer Edition (64-bit)".into(),
        drill_ok_utc: Some(Utc::now() - Duration::days(1)),
        trips: (0..20)
            .map(|i| {
                if i % 4 == 0 {
                    trip("-8.00", "STOP")
                } else {
                    trip("12.50", "TARGET")
                }
            })
            .collect(),
        snapshot_days: [2, 3, 4, 5, 6, 9, 10, 11, 12, 13].map(day).to_vec(),
        service_starts: vec!["2026-11-02T12:00:00Z".parse().unwrap()],
        halts: Vec::new(),
        loss_halts: Vec::new(),
        test_runs: Vec::new(),
        entries: 0,
        entries_stopped_in_10s: 0,
    }
}

fn reading(log: Option<i32>, full: Option<i32>) -> Reading {
    let age = |database: &str, kind, age_minutes| BackupAge {
        database: database.into(),
        kind,
        age_minutes,
    };
    Reading {
        ages: vec![
            age("Trading", Kind::Full, full),
            age("master", Kind::Full, Some(300)),
            age("msdb", Kind::Full, Some(300)),
            age("Trading", Kind::Log, log),
        ],
        suspect_pages: 0,
        certificate: Some(CertificateState {
            expiry: "2036-12-31".into(),
            days_left: 3_684,
            exported: true,
        }),
    }
}

struct World {
    b: MemoryBackend,
    st: api::Api<MemoryBackend>,
    app: Router,
    cookie: String,
    _monitor: tokio::task::JoinHandle<()>,
}

impl World {
    /// A Virtual bot with good evidence, a Paper account with no bot, and backups that ran.
    async fn new() -> World {
        World::with(true).await
    }

    async fn with(monitored: bool) -> World {
        let (st, b) = setup();
        {
            let mut m = b.0.lock().unwrap();
            m.accounts
                .insert(Uuid::from_u128(V), account(V, Env::Virtual, "Virtual"));
            m.accounts
                .insert(Uuid::from_u128(P), account(P, Env::Paper, "Paper"));
            m.promotion_bots = vec![(Env::Virtual, bot(BOT_V, "Momentum", V, "Virtual", None))];
            m.promotion_facts = Some(good());
            m.backups = reading(Some(4), Some(300));
        }
        let st = if monitored {
            st.with_backups(
                Backups::default()
                    .monitoring("Trading")
                    .monitor_every(std::time::Duration::from_millis(20)),
            )
        } else {
            st
        };
        let task = tokio::spawn(backups::run_monitor(st.clone()));
        if monitored {
            for _ in 0..150 {
                if st.backups.monitor_view().unwrap().checked_utc.is_some() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            assert!(st.backups.monitor_view().unwrap().checked_utc.is_some());
        }
        let app = app(&st);
        let cookie = signed_in(&app).await;
        World {
            b,
            st,
            app,
            cookie,
            _monitor: task,
        }
    }

    fn facts(&self, change: impl FnOnce(&mut Facts)) {
        let mut m = self.b.0.lock().unwrap();
        let mut f = m.promotion_facts.clone().unwrap();
        change(&mut f);
        m.promotion_facts = Some(f);
    }

    async fn check(&self, query: &str) -> Answer {
        send(
            &self.app,
            browser(
                "GET",
                &format!("/api/v1/promotions/check{query}"),
                Some(&self.cookie),
                "",
            ),
        )
        .await
    }

    async fn promote(&self, body: Value) -> Answer {
        send(
            &self.app,
            browser(
                "POST",
                "/api/v1/promotions",
                Some(&self.cookie),
                &body.to_string(),
            ),
        )
        .await
    }

    fn written(&self) -> usize {
        self.b.0.lock().unwrap().promotions.len()
    }

    fn audits(&self, action: &str) -> usize {
        let m = self.b.0.lock().unwrap();
        m.chain.iter().filter(|r| r.event.action == action).count()
    }
}

fn item<'a>(a: &'a Answer, id: &str) -> &'a Value {
    a.json["items"]
        .as_array()
        .unwrap_or_else(|| panic!("no items in {}", a.text))
        .iter()
        .find(|i| i["id"] == id)
        .unwrap_or_else(|| panic!("no item {id} in {}", a.text))
}

fn failing(a: &Answer) -> Vec<String> {
    a.json["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["hard"] == true && i["passed"] == false)
        .map(|i| i["id"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn the_check_needs_a_session_and_a_step_that_exists() {
    let w = World::new().await;
    let a = send(
        &w.app,
        browser("GET", "/api/v1/promotions/check?from=virtual", None, ""),
    )
    .await;
    assert_eq!(a.status, StatusCode::UNAUTHORIZED, "{}", a.text);
    let a = send(
        &w.app,
        browser(
            "POST",
            "/api/v1/promotions",
            None,
            &json!({ "from": "virtual", "pin": PIN }).to_string(),
        ),
    )
    .await;
    assert_eq!(a.status, StatusCode::UNAUTHORIZED, "{}", a.text);

    for query in [
        "",
        "?from=",
        "?from=live",
        "?from=demo",
        "?from=virtual&botId=7",
    ] {
        let a = w.check(query).await;
        assert_eq!(a.status, StatusCode::BAD_REQUEST, "{query}: {}", a.text);
    }
    let a = w.check("?from=live").await;
    assert!(a.text.contains("Nothing comes after Live"), "{}", a.text);
    for from in ["live", "demo"] {
        let a = w.promote(json!({ "from": from, "pin": PIN })).await;
        assert_eq!(a.status, StatusCode::BAD_REQUEST, "{}", a.text);
    }
    let a = w
        .promote(json!({ "from": "virtual", "pin": PIN, "extra": 1 }))
        .await;
    assert_eq!(a.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", a.text);
    assert_eq!(w.written(), 0);
}

#[tokio::test]
async fn a_bot_with_ten_sessions_and_twenty_trips_passes_virtual_to_paper() {
    let w = World::new().await;
    let a = w.check("?from=virtual").await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json["from"], "virtual");
    assert_eq!(a.json["to"], "paper");
    assert_eq!(a.json["allowed"], true, "{}", a.text);
    assert_eq!(a.json["problems"], json!([]));
    assert_eq!(a.json["bot"]["name"], "Momentum");
    assert_eq!(a.json["bot"]["accountName"], "Virtual");
    assert_eq!(a.json["bots"].as_array().unwrap().len(), 1);
    assert_eq!(
        a.json["targets"],
        json!([{ "accountId": Uuid::from_u128(P), "name": "Paper" }])
    );
    assert_eq!(a.json["countedFromUtc"], "2026-10-30T00:00:00Z");
    let ids: Vec<&str> = a.json["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["C1", "C2", "C3", "C4", "C5", "C6", "V1", "F1", "F2"]);
    assert!(failing(&a).is_empty(), "{}", a.text);
    assert_eq!(
        item(&a, "V1")["detail"],
        "10 sessions running and 20 round trips in Virtual (needs 10 and 20)"
    );
    // The figures that are shown only never block, whatever they say.
    assert_eq!(item(&a, "F1")["hard"], false);
    assert_eq!(item(&a, "F2")["hard"], false);
    // Naming the bot gives the same verdict; a bot that isn't Virtual's is a problem, not a verdict.
    let b = w
        .check(&format!("?from=virtual&botId={}", Uuid::from_u128(BOT_V)))
        .await;
    assert_eq!(b.json["items"], a.json["items"]);
    let c = w
        .check(&format!("?from=virtual&botId={}", Uuid::from_u128(BOT_P)))
        .await;
    assert_eq!(c.json["allowed"], false);
    assert_eq!(
        c.json["problems"],
        json!(["That bot isn't one of Virtual's."])
    );
    assert_eq!(c.json["items"], json!([]));
    // Looking changes nothing.
    assert_eq!(w.written(), 0);
    assert_eq!(w.audits("BOT_PROMOTED"), 0);
}

#[tokio::test]
async fn a_blocked_promotion_lists_every_reason_at_once() {
    let w = World::new().await;
    w.facts(|f| {
        f.open_recon_diffs = 1;
        f.ledger_mismatches = 1;
        f.sql_edition = "  ".into();
        f.drill_ok_utc = Some(Utc::now() - Duration::days(9));
        f.trips.truncate(3);
    });
    // A Critical condition that holds now, as the Alerts page lists it.
    w.st.alerts
        .condition("gateway.paper", None, true, "IB Gateway (Paper) is down");
    let a = w.check("?from=virtual").await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json["allowed"], false);
    assert_eq!(
        failing(&a),
        ["C2", "C3", "C4", "C5", "C6", "V1"],
        "{}",
        a.text
    );
    assert_eq!(item(&a, "C1")["passed"], true);

    // The same answer to a promotion, with no PIN asked and nothing written.
    let p = w.promote(json!({ "from": "virtual" })).await;
    assert_eq!(p.status, StatusCode::CONFLICT, "{}", p.text);
    assert_eq!(failing(&p), ["C2", "C3", "C4", "C5", "C6", "V1"]);
    assert_eq!(p.json["allowed"], false);
    let p = w.promote(json!({ "from": "virtual", "pin": PIN })).await;
    assert_eq!(p.status, StatusCode::CONFLICT, "{}", p.text);
    assert_eq!(w.written(), 0);
    assert_eq!(w.audits("BOT_PROMOTED"), 0);
}

#[tokio::test]
async fn sessions_count_only_when_the_bot_ran_from_the_open_to_the_close() {
    let w = World::new().await;
    // The service started at 11:00 New York on the 4th, and a halt was in force from the 9th's close to the 10th's
    // lunchtime: two of the ten sessions don't count.
    w.facts(|f| {
        f.service_starts
            .push("2026-11-04T16:00:00Z".parse().unwrap());
        f.halts = vec![
            HaltRow {
                at: "2026-11-09T21:30:00Z".parse().unwrap(),
                scope: "ALL".into(),
                halt: true,
            },
            HaltRow {
                at: "2026-11-10T17:00:00Z".parse().unwrap(),
                scope: "ALL".into(),
                halt: false,
            },
        ];
    });
    let a = w.check("?from=virtual").await;
    assert_eq!(failing(&a), ["V1"], "{}", a.text);
    assert_eq!(
        item(&a, "V1")["detail"],
        "8 sessions running and 20 round trips in Virtual (needs 10 and 20)"
    );
    // A halt that was never resumed covers every session after it.
    w.facts(|f| {
        f.halts = vec![HaltRow {
            at: "2026-11-11T21:30:00Z".parse().unwrap(),
            scope: "VIRTUAL".into(),
            halt: true,
        }];
    });
    let a = w.check("?from=virtual").await;
    assert_eq!(
        item(&a, "V1")["detail"],
        "7 sessions running and 20 round trips in Virtual (needs 10 and 20)"
    );
    // A Saturday's snapshot and a day before the count started are not sessions.
    w.facts(|f| {
        f.halts.clear();
        f.service_starts.clear();
        f.snapshot_days = [2, 3, 4, 5, 6, 7, 9, 10, 11, 12, 13].map(day).to_vec();
        f.counted_from = "2026-11-03T00:00:00Z".parse().unwrap();
    });
    let a = w.check("?from=virtual").await;
    assert_eq!(
        item(&a, "V1")["detail"],
        "9 sessions running and 20 round trips in Virtual (needs 10 and 20)"
    );
}

#[tokio::test]
async fn backups_that_nobody_watches_or_that_are_old_block() {
    let w = World::with(false).await;
    let a = w.check("?from=virtual").await;
    assert_eq!(failing(&a), ["C5"], "no backup monitor: {}", a.text);

    let w = World::new().await;
    assert!(failing(&w.check("?from=virtual").await).is_empty());
    // No restore drill ever.
    w.facts(|f| f.drill_ok_utc = None);
    assert_eq!(failing(&w.check("?from=virtual").await), ["C5"]);
}

#[tokio::test]
async fn a_trade_without_a_cad_figure_is_a_problem_not_a_pass() {
    let w = World::new().await;
    w.facts(|f| f.trips[0].net_cad = None);
    let a = w.check("?from=virtual").await;
    assert_eq!(a.json["allowed"], false);
    assert_eq!(
        a.json["problems"],
        json!(["The evidence can't be read: a closed trade has no figure in CAD."])
    );
    let p = w.promote(json!({ "from": "virtual", "pin": PIN })).await;
    assert_eq!(p.status, StatusCode::CONFLICT, "{}", p.text);
    assert_eq!(w.written(), 0);
}

#[tokio::test]
async fn promoting_takes_the_pin_and_records_the_verdict_once() {
    let w = World::new().await;
    let a = w.promote(json!({ "from": "virtual" })).await;
    assert!(a.is(StatusCode::FORBIDDEN, "PIN_REQUIRED"), "{}", a.text);
    let a = w
        .promote(json!({ "from": "virtual", "pin": "000000" }))
        .await;
    assert!(a.is(StatusCode::FORBIDDEN, "PIN_INVALID"), "{}", a.text);
    assert_eq!(w.written(), 0);
    assert_eq!(w.audits("BOT_PROMOTED"), 0);

    let long = "x".repeat(401);
    let a = w
        .promote(json!({ "from": "virtual", "pin": PIN, "note": long }))
        .await;
    assert_eq!(a.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", a.text);
    let a = w
        .promote(json!({ "from": "virtual", "pin": PIN, "botName": "y".repeat(101) }))
        .await;
    assert_eq!(a.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", a.text);
    assert_eq!(w.written(), 0);

    let a = w
        .promote(json!({ "from": "virtual", "pin": PIN, "note": "  ten good sessions  " }))
        .await;
    assert_eq!(a.status, StatusCode::CREATED, "{}", a.text);
    assert_eq!(a.json["from"], "virtual");
    assert_eq!(a.json["to"], "paper");
    assert_eq!(a.json["botName"], "Momentum (Paper)");
    assert_eq!(a.json["toAccountId"], Uuid::from_u128(P).to_string());
    {
        let m = w.b.0.lock().unwrap();
        assert_eq!(m.promotions.len(), 1);
        let p = &m.promotions[0];
        assert_eq!(p.write.username, USER);
        assert_eq!(p.write.bot_id, Uuid::from_u128(BOT_V));
        assert_eq!(p.write.to_account_id, Uuid::from_u128(P));
        assert_eq!(p.write.note.as_deref(), Some("ten good sessions"));
        assert_eq!(p.bot_id.to_string(), a.json["botId"]);
        // The record is the verdict that allowed it.
        let v: Value = serde_json::from_str(&p.gate_json).unwrap();
        assert_eq!(v["step"], "VIRTUAL_TO_PAPER");
        assert_eq!(v["allowed"], true);
        assert_eq!(v["items"].as_array().unwrap().len(), 9);
        let last = m.chain.last().unwrap();
        assert_eq!(last.event.action, "BOT_PROMOTED");
    }
    assert_eq!(w.audits("BOT_PROMOTED"), 1);

    // Once: the check now says so, and a second promotion is refused whatever the PIN.
    let c = w.check("?from=virtual").await;
    assert_eq!(c.json["allowed"], false);
    assert_eq!(
        c.json["problems"],
        json!(["This bot was promoted to Paper already."])
    );
    let a = w.promote(json!({ "from": "virtual", "pin": PIN })).await;
    assert_eq!(a.status, StatusCode::CONFLICT, "{}", a.text);
    assert_eq!(w.written(), 1);

    // The new Paper bot is there to be promoted next; with no Live account and no Paper evidence it is far off.
    let c = w.check("?from=paper").await;
    assert_eq!(c.status, StatusCode::OK, "{}", c.text);
    assert_eq!(c.json["bot"]["name"], "Momentum (Paper)");
    assert_eq!(c.json["allowed"], false);
    assert_eq!(c.json["problems"], json!(["There is no Live account yet."]));
    let f = failing(&c);
    for id in ["L1", "L2", "L3", "L4", "L5", "L6", "L11"] {
        assert!(f.contains(&id.to_string()), "{id} should block: {f:?}");
    }
}

#[tokio::test]
async fn a_name_and_a_target_can_be_chosen() {
    let w = World::new().await;
    let other = 0x4444_4444_4444_4444_8444_4444_4444_4444;
    w.b.0.lock().unwrap().accounts.insert(
        Uuid::from_u128(other),
        account(other, Env::Paper, "Second paper"),
    );
    // Two Paper accounts and no choice: nothing to promote into yet.
    let c = w.check("?from=virtual").await;
    assert_eq!(c.json["allowed"], false, "{}", c.text);
    assert_eq!(
        c.json["problems"],
        json!(["Paper has more than one account: choose which one the bot goes to."])
    );
    assert_eq!(c.json["targets"].as_array().unwrap().len(), 2);
    // Once the account is named, the check is clean.
    let c = w
        .check(&format!(
            "?from=virtual&toAccountId={}",
            Uuid::from_u128(other)
        ))
        .await;
    assert_eq!(c.json["allowed"], true, "{}", c.text);
    assert_eq!(c.json["problems"], json!([]));
    let a = w.promote(json!({ "from": "virtual", "pin": PIN })).await;
    assert_eq!(a.status, StatusCode::CONFLICT, "{}", a.text);
    assert_eq!(
        a.json["problems"],
        json!(["Paper has more than one account: choose which one the bot goes to."])
    );
    // A Virtual account is no target, and the check alone says so.
    let c = w
        .check(&format!("?from=virtual&toAccountId={}", Uuid::from_u128(V)))
        .await;
    assert_eq!(c.json["allowed"], false, "{}", c.text);
    assert_eq!(
        c.json["problems"],
        json!(["That account isn't an active Paper account."])
    );
    let a = w
        .promote(json!({ "from": "virtual", "pin": PIN, "toAccountId": Uuid::from_u128(V) }))
        .await;
    assert_eq!(a.status, StatusCode::CONFLICT, "{}", a.text);
    assert_eq!(
        a.json["problems"],
        json!(["That account isn't an active Paper account."])
    );
    assert_eq!(w.written(), 0);
    let a = w
        .promote(json!({ "from": "virtual", "pin": PIN, "toAccountId": Uuid::from_u128(other), "botName": " Paper one " }))
        .await;
    assert_eq!(a.status, StatusCode::CREATED, "{}", a.text);
    assert_eq!(a.json["botName"], "Paper one");
    assert_eq!(a.json["toAccountId"], Uuid::from_u128(other).to_string());
}

#[tokio::test]
async fn without_a_bot_or_an_account_the_check_says_what_is_missing() {
    let w = World::new().await;
    {
        let mut m = w.b.0.lock().unwrap();
        m.accounts.remove(&Uuid::from_u128(P));
    }
    let a = w.check("?from=virtual").await;
    assert_eq!(a.json["allowed"], false);
    assert_eq!(
        a.json["problems"],
        json!(["There is no Paper account yet: run tradingctl account add-paper first."])
    );
    assert!(
        failing(&a).is_empty(),
        "the gate's own items still pass: {}",
        a.text
    );
    let a = w.check("?from=paper").await;
    assert_eq!(
        a.json["problems"],
        json!([
            "There is no bot in Paper to promote.",
            "There is no Live account yet."
        ])
    );
    assert_eq!(a.json["items"], json!([]));
    w.b.0
        .lock()
        .unwrap()
        .accounts
        .insert(Uuid::from_u128(L), account(L, Env::Live, "Live"));
    w.b.0
        .lock()
        .unwrap()
        .promotion_bots
        .push((Env::Virtual, bot(BOT_P, "Second", V, "Virtual", None)));
    let a = w.check("?from=virtual").await;
    assert!(
        a.json["problems"].as_array().unwrap().contains(&json!(
            "Virtual has more than one bot: choose which one to promote."
        )),
        "{}",
        a.text
    );
}

#[tokio::test]
async fn the_check_runs_again_where_the_promotion_is_written() {
    let w = World::new().await;
    // Everything passes when you look and when the PIN is checked; then a ledger mismatch shows before the write.
    let mut moved = good();
    moved.ledger_mismatches = 1;
    w.b.0.lock().unwrap().promotion_facts_in_tx = Some(moved);
    let a = w.promote(json!({ "from": "virtual", "pin": PIN })).await;
    assert_eq!(a.status, StatusCode::CONFLICT, "{}", a.text);
    assert_eq!(
        failing(&a),
        ["C4"],
        "the verdict the transaction saw: {}",
        a.text
    );
    assert_eq!(
        a.json["problems"],
        json!(["The evidence changed while the promotion was being saved."])
    );
    assert_eq!(w.written(), 0);
    assert_eq!(w.audits("BOT_PROMOTED"), 0);

    // A difference that opens after the check passes is the database's own refusal.
    let mut moved = good();
    moved.open_recon_diffs = 1;
    // The memory backend refuses it as V003's trigger would, after the judge allowed it: make the judge see none.
    w.b.0.lock().unwrap().promotion_facts_in_tx = Some(moved);
    let a = w.promote(json!({ "from": "virtual", "pin": PIN })).await;
    assert_eq!(a.status, StatusCode::CONFLICT, "{}", a.text);
    assert_eq!(w.written(), 0);

    // With nothing moving, it goes through.
    let a = w.promote(json!({ "from": "virtual", "pin": PIN })).await;
    assert_eq!(a.status, StatusCode::CREATED, "{}", a.text);
    assert_eq!(w.written(), 1);
}

#[tokio::test]
async fn a_database_that_is_away_is_said_plainly() {
    let w = World::new().await;
    w.b.0.lock().unwrap().down = Some(BackendError::Unavailable("gone".into()));
    let a = w.check("?from=virtual").await;
    assert!(
        a.is(StatusCode::SERVICE_UNAVAILABLE, "DB_UNAVAILABLE"),
        "{}",
        a.text
    );
    let a = w.promote(json!({ "from": "virtual", "pin": PIN })).await;
    assert!(
        a.is(StatusCode::SERVICE_UNAVAILABLE, "DB_UNAVAILABLE"),
        "{}",
        a.text
    );
}

#[tokio::test]
async fn paper_to_live_reads_the_test_runs_the_entries_and_your_answers() {
    let w = World::new().await;
    let run =
        |kind: &str, n: i32, env: &str, passed: bool, at: &str, flatten: Option<i32>| TestRunRow {
            kind: kind.into(),
            test_no: n,
            env: env.into(),
            passed,
            run_utc: at.parse::<DateTime<Utc>>().unwrap(),
            flatten_ms: flatten,
        };
    {
        let mut m = w.b.0.lock().unwrap();
        m.accounts
            .insert(Uuid::from_u128(L), account(L, Env::Live, "Live"));
        m.promotion_bots.push((
            Env::Paper,
            bot(BOT_P, "Momentum (Paper)", P, "Paper", Some(BOT_V)),
        ));
        m.settings.insert(
            ("GLOBAL".into(), "$.liveAnswers".into()),
            json!({ "marketDataOkForAi": true, "dayTradingRuleConfirmed": true, "liveAccountConfirmed": false }).to_string(),
        );
    }
    w.facts(|f| {
        // 20 sessions: 2 to 27 November without Thanksgiving (26th) is 19, and the 30th makes 20.
        f.snapshot_days = [
            2, 3, 4, 5, 6, 9, 10, 11, 12, 13, 16, 17, 18, 19, 20, 23, 24, 25, 27, 30,
        ]
        .map(day)
        .to_vec();
        f.trips = (0..40)
            .map(|i| {
                if i % 4 == 0 {
                    trip("-8.00", "STOP")
                } else {
                    trip("12.50", "TARGET")
                }
            })
            .collect();
        f.entries = 50;
        f.entries_stopped_in_10s = 49;
        let mut runs = Vec::new();
        for n in 1..=21 {
            // Test 7 failed first and passed on a later day; every latest run passed, over 2 to 20 November.
            if n == 7 {
                runs.push(run(
                    "PAPER_PLAN",
                    7,
                    "PAPER",
                    false,
                    "2026-11-03T15:00:00Z",
                    None,
                ));
            }
            let at = if n == 1 {
                "2026-11-02T15:00:00Z"
            } else {
                "2026-11-20T15:00:00Z"
            };
            runs.push(run(
                "PAPER_PLAN",
                n,
                "PAPER",
                true,
                at,
                (n == 11).then_some(2_400),
            ));
        }
        for n in 1..=20 {
            runs.push(run(
                "KILL_DRILL",
                n,
                "PAPER",
                n != 5,
                "2026-11-18T15:00:00Z",
                None,
            ));
        }
        for n in 1..=16 {
            runs.push(run(
                "PC_CHECK",
                n,
                "LIVE",
                false,
                "2026-11-01T15:00:00Z",
                None,
            ));
            if n != 9 {
                runs.push(run(
                    "PC_CHECK",
                    n,
                    "LIVE",
                    true,
                    "2026-11-19T15:00:00Z",
                    None,
                ));
            }
        }
        // A Virtual run of a plan test number isn't Paper's.
        runs.push(run(
            "PAPER_PLAN",
            2,
            "VIRTUAL",
            false,
            "2026-11-25T15:00:00Z",
            None,
        ));
        f.test_runs = runs;
    });
    let a = w.check("?from=paper").await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json["to"], "live");
    // One entry without its stop in time, one kill that wasn't clean, one PC check not passed, one answer missing.
    assert_eq!(failing(&a), ["L2", "L3", "L5", "L11"], "{}", a.text);
    for id in ["L1", "L4", "L6", "L7", "L8", "L9", "L10"] {
        assert_eq!(item(&a, id)["passed"], true, "{id}: {}", item(&a, id));
    }
    assert_eq!(a.json["allowed"], false);

    w.facts(|f| {
        f.entries_stopped_in_10s = 50;
        for r in &mut f.test_runs {
            if r.kind == "KILL_DRILL" && r.test_no == 5 {
                r.passed = true;
            }
        }
        f.test_runs.push(run(
            "PC_CHECK",
            9,
            "LIVE",
            true,
            "2026-11-21T15:00:00Z",
            None,
        ));
        // A daily-loss halt on the 12th is outside the last 10 sessions; one on the 24th is inside.
        f.loss_halts = vec!["2026-11-12T16:00:00Z".parse().unwrap()];
    });
    w.b.0.lock().unwrap().settings.insert(
        ("GLOBAL".into(), "$.liveAnswers".into()),
        json!({ "marketDataOkForAi": true, "dayTradingRuleConfirmed": true, "liveAccountConfirmed": true }).to_string(),
    );
    let a = w.check("?from=paper").await;
    assert!(failing(&a).is_empty(), "{}", a.text);
    assert_eq!(a.json["allowed"], true);
    w.facts(|f| f.loss_halts.push("2026-11-24T16:00:00Z".parse().unwrap()));
    assert_eq!(failing(&w.check("?from=paper").await), ["L10"]);
}

#[tokio::test]
async fn a_broken_audit_chain_blocks_and_a_suspended_account_is_no_target() {
    let w = World::new().await;
    // Something to break: the sign-in wrote the chain's first rows.
    assert_eq!(item(&w.check("?from=virtual").await, "C1")["passed"], true);
    w.b.tamper_audit(1);
    let a = w.check("?from=virtual").await;
    assert_eq!(a.json["allowed"], false, "{}", a.text);
    assert_eq!(item(&a, "C1")["passed"], false, "{}", a.text);
    let p = w.promote(json!({ "from": "virtual", "pin": PIN })).await;
    assert_eq!(p.status, StatusCode::CONFLICT, "{}", p.text);
    assert_eq!(w.written(), 0);

    let w = World::new().await;
    w.b.0
        .lock()
        .unwrap()
        .accounts
        .get_mut(&Uuid::from_u128(P))
        .unwrap()
        .status = "SUSPENDED".into();
    let a = w.check("?from=virtual").await;
    assert_eq!(a.json["allowed"], false, "{}", a.text);
    assert_eq!(a.json["targets"], json!([]));
    assert_eq!(
        a.json["problems"],
        json!(["There is no Paper account yet: run tradingctl account add-paper first."])
    );
}

#[tokio::test]
async fn c3_counts_the_critical_alerts_that_need_you_now_not_the_ones_that_cleared() {
    let w = World::new().await;
    // IB Gateway down: a Critical condition, on the Alerts page while it holds.
    w.st.alerts
        .condition("gateway.paper", None, true, "IB Gateway (Paper) is down");
    let a = w.check("?from=virtual").await;
    assert_eq!(failing(&a), ["C3"], "{}", a.text);
    assert!(
        item(&a, "C3")["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("1 open Critical alerts"),
        "{}",
        a.text
    );
    // Gateway back: the condition cleared, and ops.AlertLog still holds its row unacknowledged, which is what
    // blocked C3 on the PC on 3 Dec.
    w.st.alerts.condition("gateway.paper", None, false, "");
    let a = w.check("?from=virtual").await;
    assert_eq!(failing(&a), Vec::<String>::new(), "{}", a.text);
    // A Warning holding doesn't count either.
    w.st.alerts
        .condition("feed.paper", None, true, "Market data is down");
    let a = w.check("?from=virtual").await;
    assert_eq!(failing(&a), Vec::<String>::new(), "{}", a.text);
}
