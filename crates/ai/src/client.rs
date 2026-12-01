//! Plain HTTPS to the Messages API (Doc 6, 6.4; Stage 5, B53). Rust has no official Anthropic SDK, so this is the
//! SDK's part done by hand: the key in `x-api-key`, the version and beta headers, retries that follow
//! `x-should-retry` and `retry-after`, the `request-id` of every answer, and `count_tokens`.
//!
//! * The key never prints: [`Claude`]'s `Debug` hides it, every network error drops the URL and has the key blanked,
//!   and any text that comes back has the key blanked before it is kept.
//! * One [`Claude::send`] is one call as the spend counter sees it. It retries only answers that say nothing was
//!   done (408, 409, 429, 500 and up, and connections that never reached the API), up to [`Retry::tries`] attempts
//!   in all. A request that timed out, or whose connection dropped after it was sent, is never sent again: it may
//!   still be billed, so it is booked at its worst case once ([`Billing::Unknown`]).
//! * A 429 for the monthly spend limit (`enforced_spend_limit_reached`) isn't retried: it fails until the month
//!   turns or you raise the limit in the Console.
//! * Not streamed: one JSON answer, read in full, at most [`MAX_BYTES`].

use crate::cost::{Cost, Ttl, Usage, call_cost};
use crate::json::Json;
use crate::request::{CallSettings, Reply, headers, read_reply};
use ops::secrets::Secret;
use rust_decimal::Decimal;
use serde_json::Value;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Where the API lives. The tests point a client at their own server instead.
pub const API: &str = "https://api.anthropic.com";
/// How long one attempt may take, from connecting to the last byte. A morning call at medium effort with 16,000
/// `max_tokens` writes at most 16,000 tokens; at the slowest rate seen for Opus-class models, about 60 a second,
/// that is under 5 minutes. A call cut off here is booked at its worst case.
pub const TIMEOUT: Duration = Duration::from_secs(300);
/// The largest answer kept. A 16,000-token answer is under 100 KB.
pub const MAX_BYTES: usize = 4 * 1024 * 1024;
/// How much of an answer is kept as `ResponseJson` when it is not JSON, such as a proxy's HTML page.
const KEEP_TEXT: usize = 2000;

/// How a call is retried. The SDKs' default: three attempts in all, `retry-after` when given, else 0.5 s doubling to
/// at most 8 s.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retry {
    pub tries: u32,
    pub first_wait: Duration,
    pub max_wait: Duration,
    /// The longest `retry-after` followed; a longer one ends the call instead.
    pub max_retry_after: Duration,
}

impl Default for Retry {
    fn default() -> Self {
        Retry {
            tries: 3,
            first_wait: Duration::from_millis(500),
            max_wait: Duration::from_secs(8),
            max_retry_after: Duration::from_secs(60),
        }
    }
}

impl Retry {
    /// The wait before attempt `n + 1`, after `n` failed attempts.
    fn backoff(&self, n: u32) -> Duration {
        let factor = 1u32 << n.saturating_sub(1).min(16);
        self.first_wait.saturating_mul(factor).min(self.max_wait)
    }
}

/// How a call ended, before its answer is checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ended {
    /// `stop_reason` end_turn with a text block: the answer to check.
    Answer {
        text: String,
        model: String,
        served_by_fallback: bool,
    },
    /// `stop_reason` refusal (`ai.[Call].Outcome` REFUSAL).
    Refusal { category: Option<String> },
    /// `stop_reason` max_tokens: the JSON may be cut off (INVALID_SCHEMA; Doc 6's open question).
    Truncated,
    /// A 200 that isn't a usable answer: another stop reason, no text, or not JSON (INVALID_SCHEMA).
    Unexpected(String),
    /// No answer in time, or the connection dropped after the request was sent (TIMEOUT). It may still be billed.
    Timeout(String),
    /// An HTTP error status, or a connection that never reached the API (HTTP_ERROR). Not billed.
    Http {
        status: Option<u16>,
        /// The API's error type, such as `overloaded_error`.
        kind: Option<String>,
        message: String,
    },
}

impl Ended {
    /// `ai.[Call].Outcome` for everything but an answer, which is OK only once it passes the validator.
    pub fn outcome(&self) -> &'static str {
        match self {
            Ended::Answer { .. } => "OK",
            Ended::Refusal { .. } => "REFUSAL",
            Ended::Truncated | Ended::Unexpected(_) => "INVALID_SCHEMA",
            Ended::Timeout(_) => "TIMEOUT",
            Ended::Http { .. } => "HTTP_ERROR",
        }
    }
}

/// What the spend counter books for a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Billing {
    /// From `usage`, refusals included.
    Usage(Decimal),
    /// Sent with no `usage` back: booked at the call's worst case.
    Unknown,
    /// Every attempt was refused before it ran: nothing to book.
    Nothing,
}

/// One call to the Messages API, as `ai.[Call]` keeps it.
#[derive(Debug, Clone, PartialEq)]
pub struct Exchange {
    pub ended: Ended,
    /// The last attempt's status; None when no attempt got an answer.
    pub http_status: Option<u16>,
    pub stop_reason: Option<String>,
    pub model_returned: Option<String>,
    pub usage: Option<Usage>,
    pub cost: Option<Cost>,
    /// The last answer's `request-id` header, such as `req_011C…` (`ProviderRequestId`).
    pub request_id: Option<String>,
    /// The last answer as it came, with the key blanked.
    pub response_json: Option<String>,
    pub tries: u32,
    pub elapsed: Duration,
}

impl Exchange {
    pub fn billing(&self) -> Billing {
        match (&self.cost, &self.ended) {
            (Some(c), _) => Billing::Usage(c.usd),
            (None, Ended::Http { .. }) => Billing::Nothing,
            (None, _) => Billing::Unknown,
        }
    }

    /// Input tokens in all: uncached, read from the cache and written to it.
    pub fn input_tokens(&self) -> Option<u64> {
        self.usage.as_ref().map(|u| u.input_tokens)
    }

    pub fn output_tokens(&self) -> Option<u64> {
        self.usage.as_ref().map(|u| u.output_tokens)
    }

    pub fn cache_read_tokens(&self) -> Option<u64> {
        self.usage.as_ref().map(|u| u.cache_read_input_tokens)
    }

    pub fn cache_write_tokens(&self) -> Option<u64> {
        self.usage.as_ref().map(|u| u.cache_creation_input_tokens)
    }
}

/// One key's client.
#[derive(Clone)]
pub struct Claude {
    http: reqwest::Client,
    base: String,
    key: Arc<Secret>,
    retry: Retry,
}

impl std::fmt::Debug for Claude {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Claude {{ base: {:?}, key: ***, retry: {:?} }}",
            self.base, self.retry
        )
    }
}

/// Why a client couldn't be made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientError(pub String);

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Claude API: {}", self.0)
    }
}

impl std::error::Error for ClientError {}

/// One attempt's result.
enum Attempt {
    /// An HTTP answer: its status, headers we read and body.
    Answered {
        status: u16,
        request_id: Option<String>,
        retry_after: Option<Duration>,
        should_retry: Option<bool>,
        body: String,
    },
    /// The request never reached the API: safe to send again.
    NotSent(String),
    /// Sent, and then no whole answer: maybe billed.
    Lost(String),
}

impl Claude {
    /// A client for `key` at the real API.
    pub fn new(key: Secret) -> Result<Claude, ClientError> {
        Claude::at(API, key, TIMEOUT, Retry::default())
    }

    /// A client for `key` at `base`. A loopback `base` (the tests' own server) never goes through a proxy.
    pub fn at(
        base: &str,
        key: Secret,
        timeout: Duration,
        retry: Retry,
    ) -> Result<Claude, ClientError> {
        if key.expose().trim().is_empty() {
            return Err(ClientError("no API key is set".into()));
        }
        if key.expose().bytes().any(|b| !(0x21..=0x7e).contains(&b)) {
            return Err(ClientError(
                "the API key has a space, a line break or a character outside ASCII".into(),
            ));
        }
        let mut b = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(timeout)
            .user_agent(concat!("tradingd/", env!("CARGO_PKG_VERSION")));
        if base.starts_with("http://127.0.0.1") || base.starts_with("http://localhost") {
            b = b.no_proxy();
        }
        let http = b
            .build()
            .map_err(|e| ClientError(e.without_url().to_string()))?;
        Ok(Claude {
            http,
            base: base.trim_end_matches('/').to_string(),
            key: Arc::new(key),
            retry: Retry {
                tries: retry.tries.max(1),
                ..retry
            },
        })
    }

    /// `text` with the key blanked out, in case anything ever echoes it.
    fn blank(&self, text: &str) -> String {
        text.replace(self.key.expose(), "***")
    }

    fn describe(&self, e: &reqwest::Error) -> String {
        let what = if e.is_timeout() {
            "no answer in time".to_string()
        } else if e.is_connect() {
            "couldn't connect".to_string()
        } else {
            let mut s = e.to_string();
            let mut src = std::error::Error::source(e);
            while let Some(inner) = src {
                s.push_str(": ");
                s.push_str(&inner.to_string());
                src = inner.source();
            }
            s
        };
        self.blank(&what)
    }

    async fn attempt(&self, path: &str, s: &CallSettings, text: &str) -> Attempt {
        let mut req = self
            .http
            .post(format!("{}{path}", self.base))
            .header("x-api-key", self.key.expose());
        for (k, v) in headers(s) {
            req = req.header(k, v);
        }
        let mut r = match req.body(text.to_string()).send().await {
            Ok(r) => r,
            Err(e) => {
                let e = e.without_url();
                let msg = self.describe(&e);
                // A failed connect never sent anything; any other failure may have.
                return if e.is_connect() {
                    Attempt::NotSent(msg)
                } else {
                    Attempt::Lost(msg)
                };
            }
        };
        let status = r.status().as_u16();
        let h = r.headers();
        let header = |name: &str| {
            h.get(name)
                .and_then(|v| v.to_str().ok())
                .map(|v| v.trim().to_string())
        };
        let request_id = header("request-id").map(|v| v.chars().take(64).collect());
        let retry_after = header("retry-after")
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map(|v| Duration::from_secs_f64(v.min(86_400.0)));
        let should_retry = match header("x-should-retry").as_deref() {
            Some("true") => Some(true),
            Some("false") => Some(false),
            _ => None,
        };
        let mut body: Vec<u8> = Vec::new();
        loop {
            match r.chunk().await {
                Ok(Some(chunk)) => {
                    if body.len() + chunk.len() > MAX_BYTES {
                        return Attempt::Lost(format!(
                            "HTTP {status}: the answer is over {MAX_BYTES} bytes"
                        ));
                    }
                    body.extend_from_slice(&chunk);
                }
                Ok(None) => break,
                Err(e) => {
                    let e = e.without_url();
                    return Attempt::Lost(format!(
                        "HTTP {status}, then the answer broke off: {}",
                        self.describe(&e)
                    ));
                }
            }
        }
        Attempt::Answered {
            status,
            request_id,
            retry_after,
            should_retry,
            body: self.blank(&String::from_utf8_lossy(&body)),
        }
    }

    /// Sends one request body, retrying what is safe to retry, and says how it ended.
    pub async fn send(&self, s: &CallSettings, body: &Json) -> Exchange {
        let text = body.to_text();
        let ttl = s.cache_ttl.unwrap_or(Ttl::FiveMinutes);
        let started = Instant::now();
        let mut tries = 0u32;
        let mut ex = Exchange {
            ended: Ended::Http {
                status: None,
                kind: None,
                message: "not sent".into(),
            },
            http_status: None,
            stop_reason: None,
            model_returned: None,
            usage: None,
            cost: None,
            request_id: None,
            response_json: None,
            tries: 0,
            elapsed: Duration::ZERO,
        };
        loop {
            tries += 1;
            let wait = match self.attempt("/v1/messages", s, &text).await {
                Attempt::Lost(m) => {
                    ex.ended = Ended::Timeout(m);
                    None
                }
                Attempt::NotSent(m) => {
                    ex.ended = Ended::Http {
                        status: None,
                        kind: None,
                        message: m,
                    };
                    Some(self.retry.backoff(tries))
                }
                Attempt::Answered {
                    status,
                    request_id,
                    retry_after,
                    should_retry,
                    body,
                } => {
                    ex.http_status = Some(status);
                    ex.request_id = request_id;
                    let parsed: Option<Value> = serde_json::from_str(&body).ok();
                    ex.response_json = Some(match &parsed {
                        Some(_) => body.clone(),
                        None => serde_json::to_string(&serde_json::json!({
                            "not_json": body.chars().take(KEEP_TEXT).collect::<String>()
                        }))
                        .expect("a string serializes"),
                    });
                    if status == 200 {
                        self.read_200(&mut ex, parsed, ttl);
                        None
                    } else {
                        let v = parsed.unwrap_or(Value::Null);
                        let kind = v["error"]["type"].as_str().map(str::to_string);
                        let code = v["error"]["details"]["error_code"].as_str();
                        let message = v["error"]["message"]
                            .as_str()
                            .map(str::to_string)
                            .unwrap_or_else(|| body.chars().take(200).collect());
                        let spend_limit = code == Some("enforced_spend_limit_reached");
                        let message = if spend_limit {
                            format!(
                                "the API key's monthly spend limit is reached ({message}); raise it in the Console"
                            )
                        } else {
                            message
                        };
                        ex.ended = Ended::Http {
                            status: Some(status),
                            kind,
                            message: format!("HTTP {status}: {}", message.trim()),
                        };
                        let retryable = match should_retry {
                            Some(r) => r,
                            None => matches!(status, 408 | 409 | 429) || status >= 500,
                        } && !spend_limit;
                        match (retryable, retry_after) {
                            (false, _) => None,
                            (true, Some(after)) if after > self.retry.max_retry_after => None,
                            (true, Some(after)) => Some(after),
                            (true, None) => Some(self.retry.backoff(tries)),
                        }
                    }
                }
            };
            match wait {
                Some(w) if tries < self.retry.tries => tokio::time::sleep(w).await,
                _ => break,
            }
        }
        ex.tries = tries;
        ex.elapsed = started.elapsed();
        ex
    }

    fn read_200(&self, ex: &mut Exchange, parsed: Option<Value>, ttl: Ttl) {
        let Some(v) = parsed else {
            ex.ended = Ended::Unexpected("HTTP 200 with an answer that isn't JSON".into());
            return;
        };
        ex.stop_reason = v["stop_reason"]
            .as_str()
            .map(|s| s.chars().take(24).collect());
        ex.model_returned = v["model"].as_str().map(|s| s.chars().take(64).collect());
        if let Ok(u) = serde_json::from_value::<Usage>(v["usage"].clone())
            && v["usage"].is_object()
        {
            ex.cost = Some(call_cost(
                ex.model_returned.as_deref().unwrap_or_default(),
                &u,
                ttl,
            ));
            ex.usage = Some(u);
        }
        ex.ended = match read_reply(&v) {
            Reply::Answer {
                text,
                model,
                served_by_fallback,
            } => Ended::Answer {
                text,
                model,
                served_by_fallback,
            },
            Reply::Refusal { category } => Ended::Refusal { category },
            Reply::Truncated => Ended::Truncated,
            Reply::Unexpected(m) => Ended::Unexpected(m),
        };
    }

    /// The input tokens a request body would use (`/v1/messages/count_tokens`), which is free. The body is sent
    /// without the fields that endpoint doesn't take.
    pub async fn count_tokens(&self, s: &CallSettings, body: &Json) -> Result<u64, String> {
        let text = crate::request::count_body(body).to_text();
        let mut tries = 0u32;
        loop {
            tries += 1;
            let (wait, err) = match self.attempt("/v1/messages/count_tokens", s, &text).await {
                Attempt::Answered {
                    status: 200, body, ..
                } => {
                    let v: Value = serde_json::from_str(&body)
                        .map_err(|_| "count_tokens: an answer that isn't JSON".to_string())?;
                    return v["input_tokens"]
                        .as_u64()
                        .ok_or_else(|| "count_tokens: no input_tokens in the answer".to_string());
                }
                Attempt::Answered {
                    status,
                    body,
                    retry_after,
                    ..
                } => {
                    let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                    let m = v["error"]["message"]
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| body.chars().take(200).collect());
                    let retry = matches!(status, 408 | 409 | 429) || status >= 500;
                    (
                        retry.then(|| retry_after.unwrap_or(self.retry.backoff(tries))),
                        format!("count_tokens: HTTP {status}: {}", m.trim()),
                    )
                }
                Attempt::NotSent(m) => (
                    Some(self.retry.backoff(tries)),
                    format!("count_tokens: {m}"),
                ),
                Attempt::Lost(m) => (
                    Some(self.retry.backoff(tries)),
                    format!("count_tokens: {m}"),
                ),
            };
            match wait {
                Some(w) if tries < self.retry.tries && w <= self.retry.max_retry_after => {
                    tokio::time::sleep(w).await
                }
                _ => return Err(err),
            }
        }
    }
}
