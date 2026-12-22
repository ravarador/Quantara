//! The Messages API request the service sends, and how it reads the reply (Doc 6, 6.4 and 6.7). Rust has no
//! official Anthropic SDK, so this is the plain HTTP body; [`crate::client`] sends it.

use crate::catalogue::Catalogue;
use crate::cost::Ttl;
use crate::json::Json;
use serde_json::Value;
use sha2::{Digest, Sha256};

pub const MESSAGES_URL: &str = "https://api.anthropic.com/v1/messages";
pub const COUNT_TOKENS_URL: &str = "https://api.anthropic.com/v1/messages/count_tokens";
pub const API_VERSION: &str = "2026-10-21";
pub const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";

#[derive(Debug, Clone)]
pub struct CallSettings {
    pub model: String,
    pub effort: String,
    pub max_tokens: u32,
    pub cache_ttl: Option<Ttl>,
    pub fallback: bool,
}

impl CallSettings {
    /// Doc 6's settings: Claude Opus 5.5 at medium effort, 16,000 `max_tokens`, server-side fallback on a refusal,
    /// and no prompt caching until the calls are close enough together for a cache read to repay the write.
    pub fn doc6() -> CallSettings {
        CallSettings {
            model: "claude-opus-5-5".into(),
            effort: "medium".into(),
            max_tokens: 16_000,
            cache_ttl: None,
            fallback: true,
        }
    }
}

const RULES: &str = "You choose trading strategies for one automated, long-only US stock bot. Code you cannot see sizes every order, checks every risk limit and places the orders. Your part: for each approved stock, pick the strategy from the catalogue that fits today's conditions, or NO_TRADE, and say whether open positions should be held or exited.

Rules
- Choose only from the catalogue. Keep every parameter inside its range and on its steps, and leave out parameters you would keep at the default.
- NO_TRADE is always acceptable. Prefer it when the data is thin, conflicting or stale, or when earnings are due within two trading days (earn_days 0 to 2).
- Long only: no short selling, no options, no trading outside regular hours.
- You do not set position sizes, limits, capital or the stock list. Those belong to the owner.
- Confidence is a number from 0 to 1. The bot uses it to rank entries when its limits allow only some of them.
- Each explanation is at most 200 characters and names the features that decided it, for example: gap +2.1% on 2.4x volume, above VWAP, regime TREND_UP. Do not write out step-by-step workings.
- MORNING: give every approved stock exactly one assignment and every open position whose exits_by is you exactly one HOLD or EXIT.
- HOURLY and EVENT: list only the stocks whose assignment should change and only the positions you want to exit. Empty lists mean no change.
- HOLD_EXIT: list every open position whose exits_by is you once, the ones to keep first, most wanted first. Anything you hold must still fit the overnight exposure limit; the bot exits the lowest-ranked holds if it does not.

Stock features (from closed bars; percentages are percent, not fractions)
last: last price in USD. chg_pct: change from the previous close. gap_pct: today's open, or the pre-market price before the open, against the previous close. rvol: volume against the same minutes over the last 10 sessions. atr_pct: 14-day ATR as a percent of price. rsi2, rsi14: RSI over 2 and 14 days. vwap_dist_pct: distance from today's VWAP. ma20_dist_pct, ma50_dist_pct: distance from the 20- and 50-day averages. high20_dist_pct: distance from the 20-day high. strength: where the stock's gain over the last six months ranks in this morning's search of the most traded US stocks, in percent, 100 being the strongest; blank when the search didn't rank it. earn_days: trading days to the next earnings date, -1 if unknown. spread_bps: bid-ask spread in basis points. min_target_pct, widest_stop_pct: see Costs. current: the strategy assigned now. A blank field is not known yet: before the open there is no VWAP, relative volume or open, and a new stock may lack the history.

Costs
The account is small, so fees decide which setups are worth taking. min_target_pct: the smallest profit target, in percent of the price, that keeps this stock's fees and spread within a fifth of the planned profit at the size the bot would buy; before the open the spread isn't counted. Code refuses an entry planned for less. The planned profit is target_r times the stop distance, or twice the stop distance for a strategy with no target. Choose a strategy and parameters that can reach min_target_pct with a target the stock can plausibly reach in the time the strategy holds: atr_pct is about one day's move. If none can, choose NO_TRADE. A min_target_pct of none means the bot can't buy even one share. widest_stop_pct: the widest stop, in percent of the price, at which one share stays within the risk of a trade; code refuses a wider one. Code also refuses an entry whose max_days is over max_holding_days in the limits.

Positions
days_held: sessions held, the entry day as 1. unrealized_r: the gain from the average cost in units of the entry's initial risk. stop_dist_pct, target_dist_pct: the stop and the target from the last price. pct_of_equity: the position's value against the account's equity. exits_by: you when you decide whether the position is held or sold; code when its strategy does all its own selling, and then it is listed so that you know it is held and needs no answer.

Performance: each strategy's last closed trades in this environment. win_pct: the share that made money after costs. avg_return_pct: the average net result as a percent of the money put in.

Market (set by code from SPY, the S&P 500's fund, QQQ, the Nasdaq-100's, and the approved stocks)
regime: the first of these that holds. UNKNOWN: SPY's or QQQ's prices or history are missing or out of date. RISK_OFF: SPY is down 1.5% or more and fewer than 20% of the approved stocks are above VWAP. HIGH_VOL: SPY's vol30_pct is 30 or more, or its range_x is 2 or more. TREND_UP: SPY is above VWAP and above a rising 20-day average. TREND_DOWN: SPY is below VWAP and below a falling 20-day average. RANGE: none of these. Before the open there is no VWAP, so the label goes by the pre-market price, the daily averages and the last session's range.
breadth: how many of the approved stocks are above VWAP, or before the open above their last close. ma20_slope_pct: the 20-day average against itself five sessions ago. ma200_dist_pct: distance from the 200-day average. vol30_pct: volatility over the last 30 minutes, as a yearly rate. range_x: today's range so far, or before the open the last session's, against the average of the 20 sessions before it.
The bot only buys, so a falling or violent market works against every entry. In TREND_DOWN, HIGH_VOL and RISK_OFF, enter only on strong evidence from the stock itself, and otherwise choose NO_TRADE. In UNKNOWN, judge each stock on its own figures.
";

/// Recorded at the top of every system prompt, so each stored request shows which prompt it used.
pub const PROMPT_VERSION: &str = "prompt-v4";

/// The stable part of the prompt. It changes only with the catalogue or the prompt version, so it is where a
/// cache breakpoint goes when caching is turned on.
pub fn system_prompt(cat: &Catalogue) -> String {
    format!(
        "Prompt version: {PROMPT_VERSION}\n\n{RULES}\n{}",
        cat.prompt_text()
    )
}

/// The request body. The schema goes in `output_config.format`; thinking is left at its default (adaptive, always
/// on for this model) and no sampling parameters are sent, because API version 2026-10-21 rejects temperature,
/// top_p and top_k.
pub fn body(s: &CallSettings, system: &str, user: &str, schema: &Json) -> Json {
    body_with(s, system, user, None, schema)
}

/// The request body, with the one corrective retry's message after the day's facts when there is one. Both go in
/// the one user turn, as two text blocks: the rejected answer isn't sent back, so the history holds no assistant
/// turn to replay (and no thinking blocks the API would have to check).
pub fn body_with(
    s: &CallSettings,
    system: &str,
    user: &str,
    correction: Option<&str>,
    schema: &Json,
) -> Json {
    let content = match correction {
        None => Json::from(user),
        Some(fix) => Json::Array(vec![
            Json::object([("type", Json::from("text")), ("text", Json::from(user))]),
            Json::object([("type", Json::from("text")), ("text", Json::from(fix))]),
        ]),
    };
    let mut system_block =
        Json::object([("type", Json::from("text")), ("text", Json::from(system))]);
    match s.cache_ttl {
        Some(Ttl::OneHour) => system_block.set(
            "cache_control",
            Json::object([("type", Json::from("ephemeral")), ("ttl", Json::from("1h"))]),
        ),
        Some(Ttl::FiveMinutes) => system_block.set(
            "cache_control",
            Json::object([("type", Json::from("ephemeral"))]),
        ),
        None => {}
    }
    let mut b = Json::object([
        ("model", Json::from(s.model.as_str())),
        ("max_tokens", Json::from(s.max_tokens)),
        ("system", Json::Array(vec![system_block])),
        (
            "messages",
            Json::Array(vec![Json::object([
                ("role", Json::from("user")),
                ("content", content),
            ])]),
        ),
        (
            "output_config",
            Json::object([
                ("effort", Json::from(s.effort.as_str())),
                (
                    "format",
                    Json::object([
                        ("type", Json::from("json_schema")),
                        ("schema", schema.clone()),
                    ]),
                ),
            ]),
        ),
    ]);
    if s.fallback {
        b.set("fallbacks", Json::from("default"));
    }
    b
}

/// The same request for `/v1/messages/count_tokens`, which takes neither `max_tokens` nor `fallbacks`.
pub fn count_body(body: &Json) -> Json {
    let mut b = body.clone();
    b.remove("max_tokens");
    b.remove("fallbacks");
    b
}

/// Header names and values; the API key is added when the request is sent, from the encrypted secrets file.
pub fn headers(s: &CallSettings) -> Vec<(&'static str, &'static str)> {
    let mut h = vec![
        ("anthropic-version", API_VERSION),
        ("content-type", "application/json"),
    ];
    if s.fallback {
        h.push(("anthropic-beta", FALLBACK_BETA));
    }
    h
}

/// SHA-256 of the body's text as sent (`ai.[Call].RequestHash`).
pub fn request_hash(body: &Json) -> [u8; 32] {
    Sha256::digest(body.to_text().as_bytes()).into()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    Answer {
        text: String,
        model: String,
        served_by_fallback: bool,
    },
    Refusal {
        category: Option<String>,
    },
    /// `stop_reason` max_tokens: the JSON may be cut off.
    Truncated,
    Unexpected(String),
}

/// Reads a 200 response: `stop_reason` first, then the text after the last fallback marker. Thinking blocks are
/// ignored (they arrive empty with display omitted).
pub fn read_reply(resp: &Value) -> Reply {
    let stop = resp["stop_reason"].as_str().unwrap_or_default();
    match stop {
        "refusal" => {
            return Reply::Refusal {
                category: resp["stop_details"]["category"]
                    .as_str()
                    .map(str::to_string),
            };
        }
        "max_tokens" => return Reply::Truncated,
        "end_turn" => {}
        other => return Reply::Unexpected(format!("stop_reason {other:?}")),
    }
    let blocks = resp["content"].as_array().cloned().unwrap_or_default();
    let start = blocks
        .iter()
        .rposition(|b| b["type"] == "fallback")
        .map_or(0, |i| i + 1);
    let text: String = blocks[start..]
        .iter()
        .filter(|b| b["type"] == "text")
        .filter_map(|b| b["text"].as_str())
        .collect();
    if text.trim().is_empty() {
        return Reply::Unexpected("no text block".into());
    }
    let served_by_fallback = resp["usage"]["iterations"]
        .as_array()
        .is_some_and(|its| its.iter().any(|i| i["type"] == "fallback_message"));
    Reply::Answer {
        text,
        model: resp["model"].as_str().unwrap_or_default().to_string(),
        served_by_fallback,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::{answer_schema, lint};
    use serde_json::json;

    fn settings(fallback: bool) -> CallSettings {
        CallSettings {
            model: "claude-opus-5-5".into(),
            effort: "medium".into(),
            max_tokens: 16_000,
            cache_ttl: Some(Ttl::OneHour),
            fallback,
        }
    }

    #[test]
    fn the_body_has_the_documented_shape() {
        let cat = Catalogue::every();
        let schema = answer_schema(&cat, &["AAPL".to_string()], &[], false);
        let b = body(
            &settings(true),
            &system_prompt(&cat),
            "<context>…</context>",
            &schema,
        )
        .to_value();
        assert_eq!(b["output_config"]["format"]["type"], "json_schema");
        assert_eq!(b["output_config"]["effort"], "medium");
        assert_eq!(b["max_tokens"], 16_000);
        assert_eq!(
            b["system"][0]["cache_control"],
            json!({ "type": "ephemeral", "ttl": "1h" })
        );
        assert_eq!(b["fallbacks"], "default");
        for banned in ["temperature", "top_p", "top_k", "thinking"] {
            assert!(b.get(banned).is_none(), "{banned} must not be sent");
        }
        assert!(headers(&settings(true)).contains(&("anthropic-beta", FALLBACK_BETA)));
        assert!(
            !headers(&settings(false))
                .iter()
                .any(|(k, _)| *k == "anthropic-beta")
        );
        assert!(
            body(&settings(false), "s", "u", &schema)
                .get("fallbacks")
                .is_none()
        );
        assert!(lint(&b["output_config"]["format"]["schema"]).ok());
        let mut five = settings(false);
        five.cache_ttl = Some(Ttl::FiveMinutes);
        assert_eq!(
            body(&five, "s", "u", &schema)["system"][0]["cache_control"].to_value(),
            json!({ "type": "ephemeral" })
        );
        five.cache_ttl = None;
        assert_eq!(
            body(&five, "s", "u", &schema)["system"][0].keys(),
            ["type", "text"]
        );
    }

    #[test]
    fn the_body_keeps_the_schemas_order_and_hashes_the_same() {
        let cat = Catalogue::every();
        let schema = answer_schema(&cat, &["AAPL".to_string()], &["MSFT".to_string()], false);
        let b = body(&settings(false), "s", "u", &schema);
        let item = &b["output_config"]["format"]["schema"]["properties"]["assignments"]["items"]["properties"];
        assert_eq!(
            item.keys(),
            ["symbol", "strategy", "params", "confidence", "explanation"]
        );
        let text = b.to_text();
        assert!(text.find("\"summary\"").unwrap() < text.find("\"assignments\"").unwrap());
        assert!(text.find("\"symbol\"").unwrap() < text.find("\"explanation\"").unwrap());
        assert_eq!(
            request_hash(&b),
            request_hash(&body(&settings(false), "s", "u", &schema)),
            "same input, same hash"
        );
        assert_ne!(
            request_hash(&b),
            request_hash(&body(&settings(false), "s", "v", &schema))
        );
        let sent: [u8; 32] = Sha256::digest(text.as_bytes()).into();
        assert_eq!(request_hash(&b), sent, "the hash of the text as sent");
    }

    #[test]
    fn the_system_prompt_never_asks_for_reasoning() {
        let p = system_prompt(&Catalogue::every()).to_ascii_lowercase();
        for w in [
            "reasoning",
            "thinking",
            "scratchpad",
            "step by step",
            "chain of thought",
        ] {
            assert!(!p.contains(w), "{w}");
        }
        assert!(p.contains("orb_v1") && p.contains("breakeven_r: 0.5 to 2 in steps of 0.5 or 0"));
        assert!(p.starts_with("prompt version: prompt-v4"));
    }

    #[test]
    fn replies_are_read_by_stop_reason_and_block_type() {
        let ok = json!({ "model": "claude-opus-5-5", "stop_reason": "end_turn",
            "content": [{ "type": "thinking", "thinking": "", "signature": "x" }, { "type": "text", "text": "{\"summary\":\"s\"}" }],
            "usage": { "input_tokens": 10, "output_tokens": 5 } });
        assert_eq!(
            read_reply(&ok),
            Reply::Answer {
                text: "{\"summary\":\"s\"}".into(),
                model: "claude-opus-5-5".into(),
                served_by_fallback: false
            }
        );
        let fallback = json!({ "model": "claude-opus-5", "stop_reason": "end_turn",
            "content": [{ "type": "text", "text": "ignored" },
                        { "type": "fallback", "from": { "model": "claude-opus-5-5" }, "to": { "model": "claude-opus-5" }, "trigger": { "type": "refusal", "category": "general_harms" } },
                        { "type": "text", "text": "{}" }],
            "usage": { "iterations": [{ "type": "message" }, { "type": "fallback_message" }] } });
        assert_eq!(
            read_reply(&fallback),
            Reply::Answer {
                text: "{}".into(),
                model: "claude-opus-5".into(),
                served_by_fallback: true
            }
        );
        let refusal = json!({ "stop_reason": "refusal", "content": [], "stop_details": { "type": "refusal", "category": "cyber" } });
        assert_eq!(
            read_reply(&refusal),
            Reply::Refusal {
                category: Some("cyber".into())
            }
        );
        assert_eq!(
            read_reply(&json!({ "stop_reason": "max_tokens", "content": [] })),
            Reply::Truncated
        );
        assert_eq!(
            read_reply(
                &json!({ "stop_reason": "end_turn", "content": [{ "type": "thinking", "thinking": "" }] })
            ),
            Reply::Unexpected("no text block".into())
        );
        assert!(matches!(
            read_reply(&json!({ "stop_reason": "pause_turn", "content": [] })),
            Reply::Unexpected(_)
        ));
    }
}
