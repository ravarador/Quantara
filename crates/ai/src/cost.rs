//! The cost of one call from its `usage` object, and the worst case checked before a call (AI-6; Doc 6, 6.8).
//! Prices are USD per million tokens from Anthropic's pricing page, read on 26 November 2026; the service seeds the
//! price table in Settings with them.
use rust_decimal::Decimal;
use serde::Deserialize;
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Prices {
    pub input: Decimal,
    pub write_5m: Decimal,
    pub write_1h: Decimal,
    pub read: Decimal,
    pub output: Decimal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ttl {
    FiveMinutes,
    OneHour,
}

fn pr(i: &str, w5: &str, w1: &str, r: &str, o: &str) -> Prices {
    let d = |s: &str| Decimal::from_str(s).expect("price literal");
    Prices {
        input: d(i),
        write_5m: d(w5),
        write_1h: d(w1),
        read: d(r),
        output: d(o),
    }
}

/// The models a request to claude-opus-5-5 is likely to meet, including possible fallbacks.
pub fn price_table() -> Vec<(&'static str, Prices)> {
    vec![
        ("claude-opus-5-5", pr("4", "5", "8", "0.20", "20")),
        ("claude-opus-5", pr("5", "6.25", "10", "0.50", "25")),
        ("claude-opus-4-8", pr("5", "6.25", "10", "0.50", "25")),
        ("claude-sonnet-5-5", pr("2", "2.50", "4", "0.10", "10")),
        ("claude-fable-5-2", pr("8", "10", "16", "0.20", "40")),
        ("claude-fable-5-1", pr("10", "12.50", "20", "0.25", "50")),
        ("claude-fable-5", pr("10", "12.50", "20", "1", "50")),
        (
            "claude-haiku-5-5",
            pr("0.10", "0.125", "0.20", "0.01", "0.50"),
        ),
    ]
}

/// The most expensive price in each column, used for a model the table does not know.
pub fn unknown_model_prices() -> Prices {
    let t = price_table();
    let max = |f: fn(&Prices) -> Decimal| {
        t.iter()
            .map(|(_, p)| f(p))
            .max()
            .expect("table is not empty")
    };
    Prices {
        input: max(|p| p.input),
        write_5m: max(|p| p.write_5m),
        write_1h: max(|p| p.write_1h),
        read: max(|p| p.read),
        output: max(|p| p.output),
    }
}

/// The exact id, or the id followed by an 8-digit date (a dated snapshot id).
pub fn prices_for(model: &str) -> Option<Prices> {
    let dated = |m: &str| {
        model
            .strip_prefix(m)
            .and_then(|rest| rest.strip_prefix('-'))
            .map(|date| date.len() == 8 && date.bytes().all(|b| b.is_ascii_digit()))
            .unwrap_or(false)
    };
    price_table()
        .into_iter()
        .find(|(m, _)| *m == model || dated(m))
        .map(|(_, p)| p)
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct CacheCreation {
    #[serde(default)]
    pub ephemeral_5m_input_tokens: u64,
    #[serde(default)]
    pub ephemeral_1h_input_tokens: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Iteration {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_input_tokens: u64,
    #[serde(default)]
    pub cache_creation_input_tokens: u64,
    #[serde(default)]
    pub cache_creation: Option<CacheCreation>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Usage {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_input_tokens: u64,
    #[serde(default)]
    pub cache_creation_input_tokens: u64,
    #[serde(default)]
    pub cache_creation: Option<CacheCreation>,
    /// Present when server-side fallback ran: one entry per attempt (the billing record).
    #[serde(default)]
    pub iterations: Option<Vec<Iteration>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cost {
    pub usd: Decimal,
    /// True when a model was missing from the table and was charged at the highest prices.
    pub priced_unknown_model: bool,
}

fn per_million(tokens: u64, price: Decimal) -> Decimal {
    Decimal::from(tokens) * price / Decimal::from(1_000_000u64)
}

#[allow(clippy::too_many_arguments)]
fn part(
    p: &Prices,
    input: u64,
    output: u64,
    read: u64,
    created: u64,
    split: Option<&CacheCreation>,
    ttl: Ttl,
) -> Decimal {
    let ttl_price = match ttl {
        Ttl::FiveMinutes => p.write_5m,
        Ttl::OneHour => p.write_1h,
    };
    let writes = match split {
        Some(c) => {
            let known = c.ephemeral_5m_input_tokens + c.ephemeral_1h_input_tokens;
            per_million(c.ephemeral_5m_input_tokens, p.write_5m)
                + per_million(c.ephemeral_1h_input_tokens, p.write_1h)
                + per_million(created.saturating_sub(known), ttl_price)
        }
        None => per_million(created, ttl_price),
    };
    per_million(input, p.input) + per_million(read, p.read) + writes + per_million(output, p.output)
}

/// Cost of one call. With fallback, every attempt in `usage.iterations` is charged at its own
/// model's prices; the top-level counts describe only the attempt that produced the answer.
/// Refusals are charged in full even when Anthropic does not bill them, so the counter errs high.
pub fn call_cost(model_returned: &str, usage: &Usage, ttl: Ttl) -> Cost {
    let mut unknown = false;
    let mut lookup = |m: &str| {
        prices_for(m).unwrap_or_else(|| {
            unknown = true;
            unknown_model_prices()
        })
    };
    let usd = match usage.iterations.as_deref() {
        Some(its) if !its.is_empty() => its
            .iter()
            .map(|it| {
                let p = lookup(it.model.as_deref().unwrap_or(model_returned));
                part(
                    &p,
                    it.input_tokens,
                    it.output_tokens,
                    it.cache_read_input_tokens,
                    it.cache_creation_input_tokens,
                    it.cache_creation.as_ref(),
                    ttl,
                )
            })
            .sum(),
        _ => {
            let p = lookup(model_returned);
            part(
                &p,
                usage.input_tokens,
                usage.output_tokens,
                usage.cache_read_input_tokens,
                usage.cache_creation_input_tokens,
                usage.cache_creation.as_ref(),
                ttl,
            )
        }
    };
    Cost {
        usd: usd.round_dp(6),
        priced_unknown_model: unknown,
    }
}

/// The most a call can cost: every input token at the higher of the input and cache-write
/// prices, and the full `max_tokens` of output (thinking counts as output).
pub fn worst_case(p: &Prices, input_tokens: u64, max_tokens: u64, ttl: Ttl) -> Decimal {
    let write = match ttl {
        Ttl::FiveMinutes => p.write_5m,
        Ttl::OneHour => p.write_1h,
    };
    (per_million(input_tokens, p.input.max(write)) + per_million(max_tokens, p.output)).round_dp(6)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    #[test]
    fn the_documented_usage_example() {
        // usage block from the prompt-caching page: 2,048 input, 1,800 read, 148 + 100 written, 503 output
        let u: Usage = serde_json::from_str(
            r#"{"input_tokens": 2048, "cache_read_input_tokens": 1800, "cache_creation_input_tokens": 248, "output_tokens": 503,
                "cache_creation": {"ephemeral_5m_input_tokens": 148, "ephemeral_1h_input_tokens": 100}}"#,
        )
        .unwrap();
        // 2048*4 + 1800*0.20 + 148*5 + 100*8 + 503*20 = 20,152 per million
        assert_eq!(
            call_cost("claude-opus-5-5", &u, Ttl::OneHour).usd,
            d("0.020152")
        );
    }

    #[test]
    fn fallback_attempts_are_each_charged_at_their_model() {
        // shape of the fallback example on the refusals page, with our model ids
        let u: Usage = serde_json::from_str(
            r#"{"input_tokens": 412, "output_tokens": 264, "iterations": [
                {"type": "message", "model": "claude-opus-5-5", "input_tokens": 535, "output_tokens": 0},
                {"type": "fallback_message", "model": "claude-opus-5", "input_tokens": 412, "output_tokens": 264}]}"#,
        )
        .unwrap();
        // 535*4 + 412*5 + 264*25 = 2,140 + 2,060 + 6,600 = 10,800 per million
        let c = call_cost("claude-opus-5", &u, Ttl::OneHour);
        assert_eq!(c.usd, d("0.0108"));
        assert!(!c.priced_unknown_model);
    }

    #[test]
    fn an_unknown_model_is_charged_at_the_highest_prices() {
        let u = Usage {
            input_tokens: 1_000_000,
            output_tokens: 1_000_000,
            ..Default::default()
        };
        let c = call_cost("claude-new-model-9", &u, Ttl::OneHour);
        assert!(c.priced_unknown_model);
        assert_eq!(c.usd, d("60"), "10 input + 50 output");
        assert_eq!(
            prices_for("claude-opus-5-5-20261001"),
            prices_for("claude-opus-5-5"),
            "dated id"
        );
        assert_eq!(
            prices_for("claude-opus-5-1"),
            None,
            "no false prefix match on claude-opus-5"
        );
    }

    #[test]
    fn worst_case_bounds_the_actual_cost() {
        let p = prices_for("claude-opus-5-5").unwrap();
        // 9,000 input tokens, 16,000 max_tokens: 9,000*8 + 16,000*20 = 392,000 per million
        assert_eq!(worst_case(&p, 9_000, 16_000, Ttl::OneHour), d("0.392"));
        let actual = Usage {
            input_tokens: 4_000,
            cache_creation_input_tokens: 5_000,
            output_tokens: 16_000,
            ..Default::default()
        };
        assert!(
            call_cost("claude-opus-5-5", &actual, Ttl::OneHour).usd
                <= worst_case(&p, 9_000, 16_000, Ttl::OneHour)
        );
    }
}
