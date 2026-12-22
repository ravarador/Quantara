//! The Messages API client against a stand-in API on 127.0.0.1: what it sends, how it reads each kind of answer,
//! what it retries and what it doesn't, and that the key never comes back out (B53).

use ai::catalogue::Catalogue;
use ai::client::{Billing, Claude, Ended, Retry};
use ai::cost::Ttl;
use ai::json::Json;
use ai::request::{self, CallSettings, FALLBACK_BETA};
use ai::schema::answer_schema;
use ops::secrets::Secret;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const KEY: &str = "sk-ant-api03-test-key-for-the-stand-in-0000";

/// What the stand-in does with one request.
#[derive(Clone)]
enum Reply {
    /// Status, extra headers, body.
    Send(u16, Vec<(&'static str, String)>, String),
    /// Reads the request and never answers.
    Hang,
    /// Reads the request and closes the connection.
    Drop,
}

fn ok(body: Value) -> Reply {
    Reply::Send(
        200,
        vec![("request-id", "req_011CTestRequestId0001".into())],
        body.to_string(),
    )
}

fn status(code: u16, body: Value) -> Reply {
    Reply::Send(code, vec![], body.to_string())
}

/// One request as the stand-in saw it.
#[derive(Debug, Clone)]
struct Seen {
    line: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// A stand-in API that answers each request with the next reply in `script` (the last one again when they run out).
async fn stand_in(script: Vec<Reply>) -> (String, Arc<Mutex<Vec<Seen>>>) {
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
                let head_end = loop {
                    if let Some(i) = got.windows(4).position(|w| w == b"\r\n\r\n") {
                        break i + 4;
                    }
                    let k = s.read(&mut buf).await.unwrap_or(0);
                    if k == 0 {
                        return;
                    }
                    got.extend_from_slice(&buf[..k]);
                };
                let head = String::from_utf8_lossy(&got[..head_end]).to_string();
                let mut lines = head.split("\r\n");
                let line = lines.next().unwrap_or_default().to_string();
                let headers: Vec<(String, String)> = lines
                    .filter_map(|l| l.split_once(':'))
                    .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
                    .collect();
                let len: usize = headers
                    .iter()
                    .find(|(k, _)| k == "content-length")
                    .and_then(|(_, v)| v.parse().ok())
                    .unwrap_or(0);
                while got.len() < head_end + len {
                    let k = s.read(&mut buf).await.unwrap_or(0);
                    if k == 0 {
                        break;
                    }
                    got.extend_from_slice(&buf[..k]);
                }
                let body = String::from_utf8_lossy(&got[head_end..]).to_string();
                log.lock().unwrap().push(Seen {
                    line,
                    headers,
                    body,
                });
                match reply {
                    Reply::Send(code, extra, body) => {
                        let mut r = format!(
                            "HTTP/1.1 {code} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n",
                            body.len()
                        );
                        for (k, v) in extra {
                            r.push_str(&format!("{k}: {v}\r\n"));
                        }
                        r.push_str("\r\n");
                        r.push_str(&body);
                        s.write_all(r.as_bytes()).await.ok();
                        s.shutdown().await.ok();
                    }
                    Reply::Hang => {
                        tokio::time::sleep(Duration::from_secs(30)).await;
                    }
                    Reply::Drop => drop(s),
                }
            });
        }
    });
    (format!("http://127.0.0.1:{port}"), seen)
}

fn quick() -> Retry {
    Retry {
        tries: 3,
        first_wait: Duration::from_millis(10),
        max_wait: Duration::from_millis(40),
        max_retry_after: Duration::from_secs(2),
    }
}

fn client(base: &str) -> Claude {
    Claude::at(
        base,
        Secret::new(KEY.into()),
        Duration::from_secs(5),
        quick(),
    )
    .unwrap()
}

fn settings(fallback: bool) -> CallSettings {
    CallSettings {
        model: "claude-opus-5-5".into(),
        effort: "medium".into(),
        max_tokens: 16_000,
        cache_ttl: Some(Ttl::OneHour),
        fallback,
    }
}

fn body(s: &CallSettings) -> Json {
    let cat = Catalogue::every();
    let schema = answer_schema(&cat, &["AAPL".to_string()], &[], false);
    request::body(s, &request::system_prompt(&cat), "{\"stocks\":[]}", &schema)
}

const ANSWER: &str = r#"{"summary":"Quiet open.","assignments":[{"symbol":"AAPL","strategy":"NO_TRADE","params":[],"confidence":0.5,"explanation":"thin volume"}]}"#;

fn message(stop: &str) -> Value {
    json!({
        "id": "msg_01Test", "type": "message", "role": "assistant", "model": "claude-opus-5-5",
        "stop_reason": stop,
        "content": [{ "type": "thinking", "thinking": "", "signature": "sig" }, { "type": "text", "text": ANSWER }],
        "usage": { "input_tokens": 2000, "output_tokens": 1500, "cache_read_input_tokens": 0,
                   "cache_creation_input_tokens": 6000,
                   "cache_creation": { "ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": 6000 } }
    })
}

fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}

#[tokio::test]
async fn sends_the_body_as_built_with_the_key_and_headers_and_reads_the_answer() {
    let (base, seen) = stand_in(vec![ok(message("end_turn"))]).await;
    let s = settings(true);
    let b = body(&s);
    let ex = client(&base).send(&s, &b).await;
    assert_eq!(
        ex.ended,
        Ended::Answer {
            text: ANSWER.into(),
            model: "claude-opus-5-5".into(),
            served_by_fallback: false
        }
    );
    assert_eq!(ex.ended.outcome(), "OK");
    assert_eq!(ex.http_status, Some(200));
    assert_eq!(ex.stop_reason.as_deref(), Some("end_turn"));
    assert_eq!(ex.model_returned.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(ex.request_id.as_deref(), Some("req_011CTestRequestId0001"));
    assert_eq!(ex.tries, 1);
    assert_eq!(ex.input_tokens(), Some(2000));
    assert_eq!(ex.output_tokens(), Some(1500));
    assert_eq!(ex.cache_write_tokens(), Some(6000));
    assert_eq!(ex.cache_read_tokens(), Some(0));
    // 2,000 x 4 + 6,000 x 8 (1-hour writes) + 1,500 x 20 = 86,000 per million
    assert_eq!(ex.billing(), Billing::Usage(d("0.086")));
    let got: Value = serde_json::from_str(ex.response_json.as_deref().unwrap()).unwrap();
    assert_eq!(got["id"], "msg_01Test");

    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    let r = &seen[0];
    assert!(
        r.line.starts_with("POST /v1/messages HTTP/1.1"),
        "{}",
        r.line
    );
    assert_eq!(r.header("x-api-key"), Some(KEY));
    assert_eq!(r.header("anthropic-version"), Some(request::API_VERSION));
    assert_eq!(r.header("anthropic-beta"), Some(FALLBACK_BETA));
    assert_eq!(r.header("content-type"), Some("application/json"));
    assert_eq!(r.body, b.to_text(), "the body goes as built, keys in order");
    assert_eq!(
        request::request_hash(&b),
        <[u8; 32]>::from(Sha256::digest(r.body.as_bytes())),
        "RequestHash is the hash of the bytes that went"
    );
}

#[tokio::test]
async fn without_fallback_there_is_no_beta_header() {
    let (base, seen) = stand_in(vec![ok(message("end_turn"))]).await;
    let s = settings(false);
    client(&base).send(&s, &body(&s)).await;
    let seen = seen.lock().unwrap();
    assert_eq!(seen[0].header("anthropic-beta"), None);
    let sent: Value = serde_json::from_str(&seen[0].body).unwrap();
    assert!(sent.get("fallbacks").is_none());
}

#[tokio::test]
async fn overloaded_and_rate_limited_answers_are_retried_and_the_answer_after_them_counts() {
    let overloaded = status(
        529,
        json!({"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}}),
    );
    let limited = Reply::Send(
        429,
        vec![("retry-after", "0".into())],
        json!({"type": "error", "error": {"type": "rate_limit_error", "message": "slow down"}})
            .to_string(),
    );
    let (base, seen) = stand_in(vec![overloaded, limited, ok(message("end_turn"))]).await;
    let s = settings(false);
    let ex = client(&base).send(&s, &body(&s)).await;
    assert_eq!(ex.ended.outcome(), "OK");
    assert_eq!(ex.tries, 3);
    assert_eq!(seen.lock().unwrap().len(), 3);
    assert!(matches!(ex.billing(), Billing::Usage(_)));
}

#[tokio::test]
async fn a_retry_waits_as_long_as_retry_after_says() {
    // The backoff alone would wait 10 ms; retry-after says 0.6 s.
    let limited = Reply::Send(
        429,
        vec![("retry-after", "0.6".into())],
        json!({"type": "error", "error": {"type": "rate_limit_error", "message": "slow down"}})
            .to_string(),
    );
    let (base, seen) = stand_in(vec![limited, ok(message("end_turn"))]).await;
    let s = settings(false);
    let ex = client(&base).send(&s, &body(&s)).await;
    assert_eq!((ex.ended.outcome(), ex.tries), ("OK", 2));
    assert_eq!(seen.lock().unwrap().len(), 2);
    assert!(
        ex.elapsed >= Duration::from_millis(600),
        "waited {:?}",
        ex.elapsed
    );
}

#[tokio::test]
async fn retries_stop_after_three_attempts_and_nothing_is_billed() {
    let (base, seen) = stand_in(vec![status(
        500,
        json!({"type": "error", "error": {"type": "api_error", "message": "Internal"}}),
    )])
    .await;
    let s = settings(false);
    let ex = client(&base).send(&s, &body(&s)).await;
    assert_eq!(ex.tries, 3);
    assert_eq!(seen.lock().unwrap().len(), 3);
    assert_eq!(ex.ended.outcome(), "HTTP_ERROR");
    assert_eq!(ex.http_status, Some(500));
    match &ex.ended {
        Ended::Http {
            status,
            kind,
            message,
        } => {
            assert_eq!(*status, Some(500));
            assert_eq!(kind.as_deref(), Some("api_error"));
            assert!(message.contains("Internal"), "{message}");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(ex.billing(), Billing::Nothing);
}

#[tokio::test]
async fn what_the_api_says_not_to_retry_is_not_retried() {
    let s = settings(false);
    // x-should-retry: false wins over the status.
    let (base, seen) = stand_in(vec![Reply::Send(
        500,
        vec![("x-should-retry", "false".into())],
        "{}".into(),
    )])
    .await;
    let ex = client(&base).send(&s, &body(&s)).await;
    assert_eq!((ex.tries, seen.lock().unwrap().len()), (1, 1));
    // A bad request is never retried.
    let (base, seen) = stand_in(vec![status(
        400,
        json!({"type": "error", "error": {"type": "invalid_request_error", "message": "max_tokens: too large"}}),
    )])
    .await;
    let ex = client(&base).send(&s, &body(&s)).await;
    assert_eq!((ex.tries, seen.lock().unwrap().len()), (1, 1));
    assert_eq!(ex.ended.outcome(), "HTTP_ERROR");
    // x-should-retry: true on a 400 is followed.
    let (base, seen) = stand_in(vec![
        Reply::Send(400, vec![("x-should-retry", "true".into())], "{}".into()),
        ok(message("end_turn")),
    ])
    .await;
    let ex = client(&base).send(&s, &body(&s)).await;
    assert_eq!((ex.tries, seen.lock().unwrap().len()), (2, 2));
    // A retry-after longer than the client waits ends the call.
    let (base, seen) = stand_in(vec![Reply::Send(
        429,
        vec![("retry-after", "600".into())],
        "{}".into(),
    )])
    .await;
    let ex = client(&base).send(&s, &body(&s)).await;
    assert_eq!((ex.tries, seen.lock().unwrap().len()), (1, 1));
}

#[tokio::test]
async fn the_monthly_spend_limit_is_not_retried_and_says_so() {
    let (base, seen) = stand_in(vec![status(
        429,
        json!({"type": "error", "error": {"type": "rate_limit_error", "message": "You have reached your specified API usage limits.",
               "details": {"error_code": "enforced_spend_limit_reached"}}}),
    )])
    .await;
    let s = settings(false);
    let ex = client(&base).send(&s, &body(&s)).await;
    assert_eq!((ex.tries, seen.lock().unwrap().len()), (1, 1));
    match &ex.ended {
        Ended::Http { message, .. } => assert!(message.contains("spend limit"), "{message}"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_call_that_times_out_is_sent_once_and_booked_at_its_worst_case() {
    let (base, seen) = stand_in(vec![Reply::Hang, ok(message("end_turn"))]).await;
    let s = settings(false);
    let c = Claude::at(
        &base,
        Secret::new(KEY.into()),
        Duration::from_millis(300),
        quick(),
    )
    .unwrap();
    let ex = c.send(&s, &body(&s)).await;
    assert_eq!(ex.ended.outcome(), "TIMEOUT");
    assert_eq!(ex.tries, 1);
    assert_eq!(seen.lock().unwrap().len(), 1, "never sent twice");
    assert_eq!(ex.billing(), Billing::Unknown);
    assert_eq!(ex.http_status, None);
}

#[tokio::test]
async fn a_connection_dropped_after_sending_is_not_sent_again() {
    let (base, seen) = stand_in(vec![Reply::Drop, ok(message("end_turn"))]).await;
    let s = settings(false);
    let ex = client(&base).send(&s, &body(&s)).await;
    assert_eq!(ex.ended.outcome(), "TIMEOUT");
    assert_eq!(seen.lock().unwrap().len(), 1);
    assert_eq!(ex.billing(), Billing::Unknown);
}

#[tokio::test]
async fn a_connection_that_never_opens_is_retried_and_costs_nothing() {
    // Nothing listens on port 9.
    let s = settings(false);
    let ex = client("http://127.0.0.1:9").send(&s, &body(&s)).await;
    assert_eq!(ex.tries, 3);
    assert_eq!(ex.ended.outcome(), "HTTP_ERROR");
    assert_eq!(ex.billing(), Billing::Nothing);
    assert_eq!(ex.http_status, None);
}

#[tokio::test]
async fn refusals_and_cut_off_answers_are_billed_and_not_answers() {
    let s = settings(false);
    let mut refusal = message("refusal");
    refusal["content"] = json!([]);
    refusal["stop_details"] = json!({ "type": "refusal", "category": "cyber" });
    let (base, _) = stand_in(vec![ok(refusal)]).await;
    let ex = client(&base).send(&s, &body(&s)).await;
    assert_eq!(
        ex.ended,
        Ended::Refusal {
            category: Some("cyber".into())
        }
    );
    assert_eq!(ex.ended.outcome(), "REFUSAL");
    assert!(matches!(ex.billing(), Billing::Usage(u) if u > Decimal::ZERO));

    let (base, _) = stand_in(vec![ok(message("max_tokens"))]).await;
    let ex = client(&base).send(&s, &body(&s)).await;
    assert_eq!(ex.ended, Ended::Truncated);
    assert_eq!(ex.ended.outcome(), "INVALID_SCHEMA");
    assert_eq!(ex.stop_reason.as_deref(), Some("max_tokens"));
    assert!(matches!(ex.billing(), Billing::Usage(_)));
}

#[tokio::test]
async fn a_200_that_isnt_json_is_kept_as_text_and_booked_at_its_worst_case() {
    let (base, _) = stand_in(vec![Reply::Send(
        200,
        vec![],
        "<html>proxy says hello</html>".into(),
    )])
    .await;
    let s = settings(false);
    let ex = client(&base).send(&s, &body(&s)).await;
    assert_eq!(ex.ended.outcome(), "INVALID_SCHEMA");
    assert_eq!(ex.billing(), Billing::Unknown);
    let kept: Value = serde_json::from_str(ex.response_json.as_deref().unwrap()).unwrap();
    assert_eq!(kept["not_json"], "<html>proxy says hello</html>");
}

#[tokio::test]
async fn the_key_never_comes_back_out() {
    let echo = format!(
        "{{\"type\":\"error\",\"error\":{{\"type\":\"authentication_error\",\"message\":\"invalid x-api-key {KEY}\"}}}}"
    );
    let (base, _) = stand_in(vec![Reply::Send(401, vec![], echo)]).await;
    let s = settings(false);
    let c = client(&base);
    let ex = c.send(&s, &body(&s)).await;
    let all = format!("{ex:?} {c:?}");
    assert!(!all.contains(KEY), "{all}");
    assert!(all.contains("invalid x-api-key ***"), "{all}");
    assert_eq!(ex.ended.outcome(), "HTTP_ERROR");
    // No key, or a key with a line break, makes no client.
    for bad in ["", "  ", "sk-ant-1\r\nx-evil: 1", "sk ant"] {
        let e = Claude::at(
            &base,
            Secret::new(bad.into()),
            Duration::from_secs(1),
            quick(),
        )
        .unwrap_err();
        assert!(!e.to_string().contains("evil"), "{e}");
    }
}

#[tokio::test]
async fn an_answer_too_large_to_be_one_is_not_kept() {
    let big = format!("{{\"pad\":\"{}\"}}", "x".repeat(ai::client::MAX_BYTES));
    let (base, _) = stand_in(vec![Reply::Send(200, vec![], big)]).await;
    let s = settings(false);
    let ex = client(&base).send(&s, &body(&s)).await;
    assert_eq!(ex.ended.outcome(), "TIMEOUT");
    assert!(ex.response_json.is_none());
}

#[tokio::test]
async fn count_tokens_sends_the_request_without_max_tokens_or_fallbacks() {
    let (base, seen) = stand_in(vec![
        status(
            529,
            json!({"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}}),
        ),
        ok(json!({ "input_tokens": 8123 })),
    ])
    .await;
    let s = settings(true);
    let b = body(&s);
    let n = client(&base).count_tokens(&s, &b).await.unwrap();
    assert_eq!(n, 8123);
    let sent: Value = {
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert!(seen[1].line.starts_with("POST /v1/messages/count_tokens "));
        serde_json::from_str(&seen[1].body).unwrap()
    };
    assert!(sent.get("max_tokens").is_none() && sent.get("fallbacks").is_none());
    assert_eq!(sent["output_config"], b.to_value()["output_config"]);
    assert_eq!(sent["system"], b.to_value()["system"]);
    assert_eq!(sent["messages"], b.to_value()["messages"]);
    assert_eq!(sent["model"], "claude-opus-5-5");

    let (base, _) = stand_in(vec![status(
        400,
        json!({"type": "error", "error": {"type": "invalid_request_error", "message": "output_config: not here"}}),
    )])
    .await;
    let e = client(&base).count_tokens(&s, &b).await.unwrap_err();
    assert!(
        e.contains("HTTP 400") && e.contains("output_config: not here"),
        "{e}"
    );
}

#[test]
fn a_correction_goes_after_the_facts_in_the_same_user_turn() {
    let s = settings(false);
    let cat = Catalogue::every();
    let schema = answer_schema(&cat, &["AAPL".to_string()], &[], false);
    let plain = request::body(&s, "sys", "facts", &schema);
    assert_eq!(
        request::body_with(&s, "sys", "facts", None, &schema),
        plain,
        "no correction, the body of B28"
    );
    let fixed = request::body_with(&s, "sys", "facts", Some("fix these"), &schema).to_value();
    assert_eq!(fixed["messages"].as_array().unwrap().len(), 1);
    assert_eq!(fixed["messages"][0]["role"], "user");
    assert_eq!(
        fixed["messages"][0]["content"],
        json!([{ "type": "text", "text": "facts" }, { "type": "text", "text": "fix these" }])
    );
}
