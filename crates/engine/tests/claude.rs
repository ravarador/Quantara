//! The engine's AI calls through the Messages API client, against a stand-in API on 127.0.0.1 (B53): what each
//! `ai.[Call]` record holds for every way a call ends, what the spend counter books, that a call that would pass
//! the cap never reaches the API, and the event call after a late approval.

use ai::client::{Claude as Client, Retry};
use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use chrono_tz::America::New_York;
use domain::{AccountId, BotId, Symbol};
use engine::claude::Claude;
use engine::engine::{Advisor, Answer, Call, Engine, Failure, Settings};
use ops::Millis;
use ops::health::{Check, Status};
use ops::secrets::Secret;
use risk::Limits;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const KEY: &str = "sk-ant-api03-engine-test-key-0000";

fn d(x: &str) -> Decimal {
    Decimal::from_str(x).unwrap()
}

fn day1() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, 1).unwrap()
}

fn et(date: NaiveDate, h: u32, m: u32) -> DateTime<Utc> {
    New_York
        .from_local_datetime(&date.and_hms_opt(h, m, 0).unwrap())
        .unwrap()
        .with_timezone(&Utc)
}

fn settings(cap: &str, spent: &str) -> Settings {
    Settings {
        account: AccountId::from_u128(0xA1),
        bot: BotId::from_u128(0xB1),
        starting_cad: Decimal::from(100_000),
        limits: Limits::virtual_defaults(Decimal::from(100_000)),
        times: calendar::Schedule::default(),
        budget: ai::budget::BudgetPolicy::new(d(cap), 50, 80).unwrap(),
        call: ai::request::CallSettings {
            model: "claude-opus-5-5".into(),
            effort: "medium".into(),
            max_tokens: 16_000,
            cache_ttl: Some(ai::cost::Ttl::OneHour),
            fallback: true,
        },
        spent_this_month_usd: d(spent),
        strategies: ai::catalogue::Catalogue::every(),
    }
}

#[derive(Clone)]
enum Reply {
    Send(u16, String),
    Hang,
}

/// A stand-in API: the next reply in `script` for each request (the last one again when they run out), and every
/// request body it got.
async fn stand_in(script: Vec<Reply>) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    tokio::spawn(async move {
        let mut n = 0usize;
        while let Ok((mut s, _)) = listener.accept().await {
            let reply = script[n.min(script.len() - 1)].clone();
            n += 1;
            let log = log.clone();
            tokio::spawn(async move {
                let mut got = Vec::new();
                let mut buf = vec![0u8; 65536];
                let end = loop {
                    if let Some(i) = got.windows(4).position(|w| w == b"\r\n\r\n") {
                        break i + 4;
                    }
                    let k = s.read(&mut buf).await.unwrap_or(0);
                    if k == 0 {
                        return;
                    }
                    got.extend_from_slice(&buf[..k]);
                };
                let head = String::from_utf8_lossy(&got[..end]).to_ascii_lowercase();
                let len: usize = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .and_then(|v| v.trim().parse().ok())
                    .unwrap_or(0);
                while got.len() < end + len {
                    let k = s.read(&mut buf).await.unwrap_or(0);
                    if k == 0 {
                        break;
                    }
                    got.extend_from_slice(&buf[..k]);
                }
                log.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&got[end..]).to_string());
                match reply {
                    Reply::Send(code, body) => {
                        let r = format!(
                            "HTTP/1.1 {code} X\r\ncontent-type: application/json\r\nrequest-id: req_011CEngine{n:04}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        s.write_all(r.as_bytes()).await.ok();
                        s.shutdown().await.ok();
                    }
                    Reply::Hang => tokio::time::sleep(std::time::Duration::from_secs(30)).await,
                }
            });
        }
    });
    (format!("http://127.0.0.1:{port}"), seen)
}

fn message(stop: &str, text: &str) -> Reply {
    Reply::Send(
        200,
        json!({
            "id": "msg_01", "type": "message", "role": "assistant", "model": "claude-opus-5-5",
            "stop_reason": stop,
            "stop_details": if stop == "refusal" { json!({"type": "refusal", "category": "cyber"}) } else { Value::Null },
            "content": if text.is_empty() { json!([]) } else { json!([{ "type": "text", "text": text }]) },
            "usage": { "input_tokens": 3000, "output_tokens": 2000, "cache_read_input_tokens": 0,
                       "cache_creation_input_tokens": 5000,
                       "cache_creation": { "ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": 5000 } }
        })
        .to_string(),
    )
}

/// 3,000 x 4 + 5,000 x 8 + 2,000 x 20 = 92,000 per million.
const ONE_CALL: &str = "0.092";

fn morning_answer() -> String {
    json!({
        "summary": "Scripted.",
        "assignments": [{"symbol": "AAPL", "strategy": "ORB_V1", "params": [{"name": "range_minutes", "value": 10}],
            "confidence": 0.7, "explanation": "gap +1.2% on 2.1x volume"}],
    })
    .to_string()
}

fn advisor(base: &str, s: &Settings) -> Claude {
    let retry = Retry {
        tries: 2,
        first_wait: std::time::Duration::from_millis(10),
        max_wait: std::time::Duration::from_millis(20),
        max_retry_after: std::time::Duration::from_secs(1),
    };
    let client = Client::at(
        base,
        Secret::new(KEY.into()),
        std::time::Duration::from_millis(800),
        retry,
    )
    .unwrap();
    Claude::new(client, s.call.clone())
}

fn healthy<A: Advisor>(e: &mut Engine<A>, mono: Millis) {
    e.report(Check::Database, Status::Healthy, mono);
    e.report(Check::MarketData, Status::Healthy, mono);
    e.report_skew(15, mono);
    e.report_disk(d("48"), mono);
}

/// Runs the engine minute by minute from `from` to `to`, all checks healthy.
async fn run<A: Advisor>(
    e: &mut Engine<A>,
    t0: DateTime<Utc>,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) {
    let mut t = from;
    while t <= to {
        let mono = (t - t0).num_milliseconds() as Millis;
        healthy(e, mono);
        e.tick(t, mono).await;
        t += Duration::minutes(1);
    }
}

/// An engine at 8:00 ET with AAPL approved and the Messages API at `base`.
fn engine(base: &str, cap: &str, spent: &str) -> (Engine<Claude>, DateTime<Utc>) {
    let s = settings(cap, spent);
    let t0 = et(day1(), 8, 0);
    let mut e = Engine::new(s.clone(), advisor(base, &s), t0, 0).unwrap();
    e.approve(&[Symbol::new("AAPL").unwrap()], t0);
    (e, t0)
}

#[tokio::test]
async fn the_morning_call_goes_as_built_and_its_record_holds_tokens_cost_and_request_id() {
    let (base, seen) = stand_in(vec![message("end_turn", &morning_answer())]).await;
    let (mut e, t0) = engine(&base, "30", "0");
    run(&mut e, t0, t0, et(day1(), 9, 1)).await;
    let calls = e.calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    let c = &calls[0];
    assert_eq!(
        (c.purpose.db_name(), c.outcome, c.attempt),
        ("MORNING", "OK", 1)
    );
    assert_eq!(c.cost_usd, d(ONE_CALL));
    assert_eq!(c.model_requested, "claude-opus-5-5");
    assert_eq!(c.effort, "medium");
    assert_eq!(c.trigger, "the morning evaluation: 1 approved, 0 held");
    assert_eq!(c.at, et(day1(), 9, 0));
    assert_eq!(c.finished, Some(et(day1(), 9, 0)));
    let ex = c.exchange.as_ref().unwrap();
    assert_eq!(ex.request_id.as_deref(), Some("req_011CEngine0001"));
    assert_eq!(ex.input_tokens(), Some(3000));
    assert_eq!(ex.output_tokens(), Some(2000));
    assert_eq!(ex.cache_write_tokens(), Some(5000));
    assert_eq!(ex.http_status, Some(200));
    assert_eq!(ex.stop_reason.as_deref(), Some("end_turn"));
    // What went is what the record keeps, and its hash.
    let sent = seen.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(c.request_json.as_deref(), Some(sent[0].as_str()));
    let hash: [u8; 32] = sha2::Digest::finalize(<sha2::Sha256 as sha2::Digest>::new_with_prefix(
        sent[0].as_bytes(),
    ))
    .into();
    assert_eq!(c.request_hash, hash);
    let body: Value = serde_json::from_str(&sent[0]).unwrap();
    assert_eq!(body["fallbacks"], "default");
    assert_eq!(body["output_config"]["effort"], "medium");
    let user = body["messages"][0]["content"].as_str().unwrap();
    assert!(
        user.starts_with("<context>\npurpose: MORNING\ntime_et: 2026-12-01 09:00\n"),
        "{user}"
    );
    assert_eq!(engine::prompt::symbols_in(user, "stocks"), ["AAPL"]);
    // The assignment was applied.
    assert_eq!(
        e.desk()
            .assignment(&Symbol::new("AAPL").unwrap())
            .map(|(c, _)| c),
        Some("ORB")
    );
}

#[tokio::test]
async fn a_rejected_answer_gets_one_corrective_retry_in_the_same_user_turn() {
    let bad = json!({"summary": "s", "assignments": [{"symbol": "AAPL", "strategy": "ORB_V1",
        "params": [{"name": "range_minutes", "value": 7}], "confidence": 0.7, "explanation": "x"}]})
    .to_string();
    let (base, seen) = stand_in(vec![
        message("end_turn", &bad),
        message("end_turn", &morning_answer()),
    ])
    .await;
    let (mut e, t0) = engine(&base, "30", "0");
    run(&mut e, t0, t0, et(day1(), 9, 1)).await;
    let outcomes: Vec<(&str, u8)> = e.calls().iter().map(|c| (c.outcome, c.attempt)).collect();
    assert_eq!(outcomes, [("INVALID_ENVELOPE", 1), ("OK", 2)]);
    let sent = seen.lock().unwrap().clone();
    let second: Value = serde_json::from_str(&sent[1]).unwrap();
    let content = second["messages"][0]["content"].as_array().unwrap();
    assert_eq!(second["messages"].as_array().unwrap().len(), 1);
    assert_eq!(content.len(), 2);
    assert!(
        content[1]["text"]
            .as_str()
            .unwrap()
            .contains("Your answer was rejected"),
        "{content:?}"
    );
    let total: Decimal = e.calls().iter().map(|c| c.cost_usd).sum();
    assert_eq!(total, d(ONE_CALL) * Decimal::from(2));
}

#[tokio::test]
async fn refusals_errors_and_timeouts_each_get_their_outcome_and_what_they_cost() {
    // A refusal: billed from usage, not retried, the morning keeps no assignment.
    let (base, seen) = stand_in(vec![message("refusal", "")]).await;
    let (mut e, t0) = engine(&base, "30", "0");
    run(&mut e, t0, t0, et(day1(), 9, 1)).await;
    let c = &e.calls()[0];
    assert_eq!((c.outcome, c.cost_usd), ("REFUSAL", d(ONE_CALL)));
    assert_eq!(seen.lock().unwrap().len(), 1, "a refusal isn't asked again");
    assert!(c.note.as_deref().unwrap().contains("cyber"));
    assert!(
        e.alerts()
            .iter()
            .any(|a| a.contains("MORNING call failed (REFUSAL)"))
    );
    assert_eq!(e.desk().assignment(&Symbol::new("AAPL").unwrap()), None);

    // Cut off at max_tokens: billed, INVALID_SCHEMA.
    let (base, _) = stand_in(vec![message("max_tokens", "{\"summary\": \"cut")]).await;
    let (mut e, t0) = engine(&base, "30", "0");
    run(&mut e, t0, t0, et(day1(), 9, 1)).await;
    let c = &e.calls()[0];
    assert_eq!((c.outcome, c.cost_usd), ("INVALID_SCHEMA", d(ONE_CALL)));
    assert_eq!(
        c.exchange.as_ref().unwrap().stop_reason.as_deref(),
        Some("max_tokens")
    );

    // A bad request: nothing billed, HTTP_ERROR, its status kept.
    let err =
        json!({"type": "error", "error": {"type": "invalid_request_error", "message": "bad"}})
            .to_string();
    let (base, _) = stand_in(vec![Reply::Send(400, err)]).await;
    let (mut e, t0) = engine(&base, "30", "0");
    run(&mut e, t0, t0, et(day1(), 9, 1)).await;
    let c = &e.calls()[0];
    assert_eq!((c.outcome, c.cost_usd), ("HTTP_ERROR", Decimal::ZERO));
    assert_eq!(c.exchange.as_ref().unwrap().http_status, Some(400));

    // No answer in time: booked at its worst case, which then counts against the cap.
    let (base, seen) = stand_in(vec![Reply::Hang]).await;
    let (mut e, t0) = engine(&base, "30", "0");
    run(&mut e, t0, t0, et(day1(), 9, 1)).await;
    let c = &e.calls()[0];
    assert_eq!(c.outcome, "TIMEOUT");
    // The worst case: a token for every byte of the body, the overhead allowance, and all 16,000 output tokens.
    let bytes = c.request_json.as_deref().unwrap().len() as u64;
    let prices = ai::cost::prices_for("claude-opus-5-5").unwrap();
    let worst = ai::cost::worst_case(
        &prices,
        bytes + engine::engine::REQUEST_OVERHEAD_TOKENS,
        16_000,
        ai::cost::Ttl::OneHour,
    );
    assert_eq!(c.cost_usd, worst, "the worst case");
    assert!(c.cost_usd > d("0.3"), "the worst case, {}", c.cost_usd);
    assert_eq!(seen.lock().unwrap().len(), 1, "sent once");
}

#[tokio::test]
async fn a_call_that_would_pass_the_cap_is_skipped_before_it_reaches_the_api() {
    let (base, seen) = stand_in(vec![message("end_turn", &morning_answer())]).await;
    // USD 29.80 of 30 spent: the morning call's worst case, over USD 0.32 for 16,000 output tokens, doesn't fit.
    let (mut e, t0) = engine(&base, "30", "29.80");
    run(&mut e, t0, t0, et(day1(), 9, 1)).await;
    assert!(seen.lock().unwrap().is_empty(), "nothing went to the API");
    let c = &e.calls()[0];
    assert_eq!(
        (c.purpose.db_name(), c.outcome),
        ("MORNING", "SKIPPED_BUDGET")
    );
    assert_eq!(c.cost_usd, Decimal::ZERO);
    assert_eq!(c.request_json, None);
    assert_eq!(c.exchange, None);
    assert_eq!(c.finished, None);
    assert_ne!(
        c.request_hash, [0u8; 32],
        "the hash of the body it would have sent"
    );
    assert!(
        c.note
            .as_deref()
            .unwrap()
            .contains("would pass the cap of USD 30")
    );
    assert!(
        e.alerts()
            .iter()
            .any(|a| a.contains("cap of USD 30 is reached"))
    );
}

type Ai = Box<dyn FnMut(&Call) -> Result<Answer, Failure> + Send>;

/// Minute by minute from `from` to `to`, with the advisor's clock following.
async fn step(
    e: &mut Engine<Ai>,
    clock: &Mutex<DateTime<Utc>>,
    t0: DateTime<Utc>,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) {
    let mut t = from;
    while t <= to {
        *clock.lock().unwrap() = t;
        let mono = (t - t0).num_milliseconds() as Millis;
        healthy(e, mono);
        e.tick(t, mono).await;
        t += Duration::minutes(1);
    }
}

/// What the advisor was asked: the purpose, when, and the trigger lines.
type Asked = Arc<Mutex<Vec<(String, DateTime<Utc>, Vec<String>)>>>;

/// An approval after the morning call asks the AI at once, at most once in 15 minutes, and not after 3:30.
#[tokio::test]
async fn a_late_approval_makes_an_event_call_at_most_once_in_15_minutes() {
    let asked: Asked = Arc::default();
    let log = asked.clone();
    let users: Arc<Mutex<Vec<String>>> = Arc::default();
    let sent = users.clone();
    let clock: Arc<Mutex<DateTime<Utc>>> = Arc::new(Mutex::new(et(day1(), 8, 0)));
    let now = clock.clone();
    let ai: Ai = Box::new(move |c: &Call| {
        let stocks = engine::prompt::symbols_in(&c.user, "stocks");
        sent.lock().unwrap().push(c.user.clone());
        log.lock().unwrap().push((
            c.purpose.db_name().to_string(),
            *now.lock().unwrap(),
            stocks.clone(),
        ));
        let answer = match c.purpose {
            ai::Purpose::Morning => {
                json!({"summary": "s", "assignments": stocks.iter().map(|s| json!({
                "symbol": s, "strategy": "NO_TRADE", "params": [], "confidence": 0.5, "explanation": "x"})).collect::<Vec<_>>()})
            }
            ai::Purpose::DailyReview => {
                json!({"summary": "s", "strategy_notes": [], "suggestions": []})
            }
            _ => json!({"summary": "s", "assignments": []}),
        };
        Ok(Answer::new(answer.to_string(), d("0.01")))
    });
    let s = settings("30", "0");
    let t0 = et(day1(), 8, 0);
    let mut e = Engine::new(s, ai, t0, 0).unwrap();
    let sym = |s: &str| Symbol::new(s).unwrap();
    e.approve(&[sym("AAPL")], t0);
    // An approval before the morning call waits for it.
    step(&mut e, &clock, t0, t0, et(day1(), 8, 50)).await;
    e.approve(&[sym("MSFT")], et(day1(), 8, 50));
    step(&mut e, &clock, t0, et(day1(), 8, 51), et(day1(), 9, 40)).await;
    // 9:41: NVDA approved, an event call at once. 9:45: AMD approved inside the gap, nothing yet.
    e.approve(&[sym("NVDA")], et(day1(), 9, 41));
    step(&mut e, &clock, t0, et(day1(), 9, 41), et(day1(), 9, 44)).await;
    e.approve(&[sym("AMD")], et(day1(), 9, 45));
    step(&mut e, &clock, t0, et(day1(), 9, 45), et(day1(), 9, 58)).await;
    // 9:56 is 15 minutes after 9:41: AMD's event call.
    // After the hold-or-exit decision an approval waits for tomorrow's morning call.
    step(&mut e, &clock, t0, et(day1(), 9, 59), et(day1(), 15, 31)).await;
    e.approve(&[sym("META")], et(day1(), 15, 32));
    step(&mut e, &clock, t0, et(day1(), 15, 32), et(day1(), 15, 59)).await;

    let got = asked.lock().unwrap().clone();
    let calls: Vec<(&str, String)> = got
        .iter()
        .map(|(p, t, _)| {
            (
                p.as_str(),
                t.with_timezone(&New_York).format("%H:%M").to_string(),
            )
        })
        .collect();
    assert_eq!(
        calls,
        [
            ("MORNING", "09:00".to_string()),
            ("EVENT", "09:41".to_string()),
            ("EVENT", "09:56".to_string()),
        ],
        "no hourly call: nothing moved and nothing new was approved by then"
    );
    assert_eq!(got[0].2, ["AAPL", "MSFT"]);
    assert_eq!(got[1].2, ["AAPL", "MSFT", "NVDA"]);
    assert_eq!(got[2].2, ["AAPL", "AMD", "MSFT", "NVDA"]);
    // The morning assigned AAPL to NO_TRADE: the event call shows it as the model's own code, NO_TRADE.
    let event = users.lock().unwrap()[1].clone();
    let aapl = event
        .lines()
        .find(|l| l.starts_with("AAPL,"))
        .expect("AAPL's row");
    assert!(aapl.ends_with(",NO_TRADE"), "{aapl}");
    let triggers: Vec<&str> = e
        .calls()
        .iter()
        .filter(|c| c.purpose == ai::Purpose::Event)
        .map(|c| c.trigger.as_str())
        .collect();
    assert_eq!(
        triggers,
        [
            "approved after the morning call: NVDA",
            "approved after the morning call: AMD"
        ]
    );
    assert!(e.calls().iter().all(|c| c.outcome == "OK"));
}

#[test]
fn judge_maps_each_end_to_its_outcome_and_cost() {
    use ai::client::{Ended, Exchange};
    let ex = |ended: Ended, cost: Option<&str>| Exchange {
        ended,
        http_status: None,
        stop_reason: None,
        model_returned: None,
        usage: None,
        cost: cost.map(|c| ai::cost::Cost {
            usd: d(c),
            priced_unknown_model: false,
        }),
        request_id: None,
        response_json: None,
        tries: 1,
        elapsed: std::time::Duration::ZERO,
    };
    let worst = d("0.5");
    let a = engine::claude::judge(
        ex(
            Ended::Answer {
                text: "{}".into(),
                model: "m".into(),
                served_by_fallback: false,
            },
            Some("0.1"),
        ),
        worst,
    )
    .unwrap();
    assert_eq!((a.text.as_str(), a.cost_usd), ("{}", d("0.1")));
    // An answer with no usage is booked at the worst case.
    let a = engine::claude::judge(
        ex(
            Ended::Answer {
                text: "{}".into(),
                model: "m".into(),
                served_by_fallback: false,
            },
            None,
        ),
        worst,
    )
    .unwrap();
    assert_eq!(a.cost_usd, worst);
    let f = |ended, cost| engine::claude::judge(ex(ended, cost), worst).unwrap_err();
    let r = f(Ended::Refusal { category: None }, Some("0.2"));
    assert_eq!((r.outcome, r.cost_usd), ("REFUSAL", Some(d("0.2"))));
    let r = f(Ended::Truncated, Some("0.3"));
    assert_eq!((r.outcome, r.cost_usd), ("INVALID_SCHEMA", Some(d("0.3"))));
    let r = f(Ended::Timeout("slow".into()), None);
    assert_eq!((r.outcome, r.cost_usd), ("TIMEOUT", None));
    let r = f(
        Ended::Http {
            status: Some(529),
            kind: None,
            message: "HTTP 529: Overloaded".into(),
        },
        None,
    );
    assert_eq!((r.outcome, r.cost_usd), ("HTTP_ERROR", Some(Decimal::ZERO)));
    let mut tried = ex(
        Ended::Http {
            status: Some(529),
            kind: None,
            message: "HTTP 529".into(),
        },
        None,
    );
    tried.tries = 3;
    let r = engine::claude::judge(tried, worst).unwrap_err();
    assert_eq!(r.message, "HTTP 529 after 3 attempts");
}
