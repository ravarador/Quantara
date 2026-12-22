//! Checks an AI answer (AI-3; Doc 6, 6.6). The answer's text is parsed strictly, then every value is checked
//! against today's lists and the strategies' own envelopes. Any problem rejects the whole answer, and every problem
//! found is listed, so one corrective retry can name them all.
//!
//! Numbers are read as the text the model wrote, so 3.005 is 3.005 and rounds to 3.01, whatever a binary float
//! would make of it.

use crate::Purpose;
use crate::catalogue::{Catalogue, NO_TRADE, Param};
use crate::schema::{REVIEW_TOPICS, normalise_symbols};
use rust_decimal::{Decimal, RoundingStrategy};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;
use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;

/// Explanations are kept to this many characters; the column holds 1,000.
pub const MAX_EXPLANATION_CHARS: usize = 400;
/// The summary is kept to this many characters (`ai.Decision.Summary`).
pub const MAX_SUMMARY_CHARS: usize = 2000;

/// What the answer is checked against.
pub struct Context<'a> {
    pub purpose: Purpose,
    pub catalogue: &'a Catalogue,
    /// The approved stocks the bot may enter today.
    pub universe: &'a [String],
    /// The stocks with an open position.
    pub held: &'a [String],
}

impl Context<'_> {
    pub fn expects_assignments(&self) -> bool {
        !matches!(self.purpose, Purpose::HoldExit | Purpose::DailyReview)
            && !self.universe.is_empty()
    }

    pub fn expects_positions(&self) -> bool {
        self.purpose != Purpose::DailyReview && !self.held.is_empty()
    }
}

/// A list that is there, as opposed to one left out: `null` is refused, as the schema refuses it.
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAnswer {
    summary: String,
    #[serde(default, deserialize_with = "present")]
    assignments: Option<Vec<RawAssignment>>,
    #[serde(default, deserialize_with = "present")]
    positions: Option<Vec<RawPosition>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAssignment {
    symbol: String,
    strategy: String,
    params: Vec<RawParam>,
    confidence: Box<RawValue>,
    explanation: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawParam {
    name: String,
    value: Box<RawValue>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPosition {
    symbol: String,
    action: String,
    confidence: Box<RawValue>,
    explanation: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawReview {
    summary: String,
    strategy_notes: Vec<RawNote>,
    suggestions: Vec<RawSuggestion>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawNote {
    strategy: String,
    explanation: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSuggestion {
    topic: String,
    text: String,
}

/// A strategy version from the catalogue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Chosen {
    /// The strategy crate's code, for example "ORB".
    pub code: &'static str,
    pub version: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Assignment {
    pub symbol: String,
    /// None is NO_TRADE.
    pub strategy: Option<Chosen>,
    /// Every parameter of the strategy: the defaults, with the model's changes. Empty for NO_TRADE.
    pub params: BTreeMap<&'static str, Decimal>,
    /// 0 to 1, to 3 places (`ai.DecisionItem.Confidence`).
    pub confidence: Decimal,
    pub explanation: String,
}

impl Assignment {
    /// The parameters as `ParamsJson` keeps them and the strategy reads them, decimals as strings.
    pub fn params_json(&self) -> serde_json::Value {
        serde_json::to_value(&self.params).expect("decimals serialize")
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PositionCall {
    pub symbol: String,
    pub exit: bool,
    /// 1 for the hold the model wants most, then 2, 3 and so on; None for an exit.
    pub hold_rank: Option<usize>,
    pub confidence: Decimal,
    pub explanation: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    pub summary: String,
    pub assignments: Vec<Assignment>,
    pub positions: Vec<PositionCall>,
}

/// The after-close review: shown to you, never applied (AI-5).
#[derive(Debug, Clone, PartialEq)]
pub struct Review {
    pub summary: String,
    pub strategy_notes: Vec<(Chosen, String)>,
    /// A topic from [`REVIEW_TOPICS`] and the suggestion.
    pub suggestions: Vec<(&'static str, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    /// Where in the answer, for example `assignments[2].params[0]`.
    pub at: String,
    /// The rule's code from Doc 6, 6.6.
    pub rule: &'static str,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rejection {
    /// The text isn't JSON of the expected shape (`ai.[Call].Outcome` INVALID_SCHEMA).
    Schema(String),
    /// The shape is right but values break rules (INVALID_ENVELOPE).
    Envelope(Vec<Violation>),
}

impl Rejection {
    /// `ai.[Call].Outcome`.
    pub fn outcome(&self) -> &'static str {
        match self {
            Rejection::Schema(_) => "INVALID_SCHEMA",
            Rejection::Envelope(_) => "INVALID_ENVELOPE",
        }
    }
}

fn clip(s: &str, max: usize) -> String {
    s.trim().chars().take(max).collect()
}

/// The raw text, when it is a JSON number; JSON's grammar starts a number with a digit or a minus.
fn number_text(raw: &RawValue) -> Option<&str> {
    let t = raw.get();
    t.starts_with(|c: char| c == '-' || c.is_ascii_digit())
        .then_some(t)
}

/// A JSON number as a decimal, exactly as written. None when it doesn't fit a decimal (1e30, say).
fn to_decimal(text: &str) -> Option<Decimal> {
    if text.contains(['e', 'E']) {
        Decimal::from_scientific(text).ok()
    } else {
        Decimal::from_str(text).ok()
    }
}

struct Checks {
    found: Vec<Violation>,
}

impl Checks {
    fn add(&mut self, at: &str, rule: &'static str, detail: String) {
        self.found.push(Violation {
            at: at.to_string(),
            rule,
            detail,
        });
    }

    fn confidence(&mut self, text: &str, at: &str) -> Decimal {
        match to_decimal(text) {
            Some(c) if c >= Decimal::ZERO && c <= Decimal::ONE => c
                .round_dp_with_strategy(3, RoundingStrategy::MidpointAwayFromZero)
                .normalize(),
            _ => {
                self.add(
                    at,
                    "C01_CONFIDENCE_RANGE",
                    format!("{text} is not between 0 and 1"),
                );
                Decimal::ZERO
            }
        }
    }

    fn explanation(&mut self, s: &str, at: &str) -> String {
        let e = clip(s, MAX_EXPLANATION_CHARS);
        if e.is_empty() {
            self.add(
                at,
                "C02_EMPTY_EXPLANATION",
                "an explanation is required (AI-2)".into(),
            );
        }
        e
    }

    /// One parameter value against its envelope: whole numbers exact, decimals rounded to 2 places, then inside
    /// the range or 0 where 0 means off, and on the step grid from the minimum (Doc 6, A08, A10 and A11).
    fn param(&mut self, p: &Param, text: &str, at: &str) -> Option<Decimal> {
        let r = &p.range;
        let name = r.name;
        let Some(raw) = to_decimal(text) else {
            self.add(
                at,
                "A10_OUT_OF_RANGE",
                format!("{name} = {text} is not a usable number"),
            );
            return None;
        };
        let value = if p.whole {
            if !raw.fract().is_zero() {
                self.add(
                    at,
                    "A08_NOT_WHOLE",
                    format!("{name} must be a whole number, got {text}"),
                );
                return None;
            }
            raw
        } else {
            raw.round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero)
        };
        if r.zero_means_off && value.is_zero() {
            return Some(Decimal::ZERO);
        }
        if value < r.min || value > r.max {
            let off = if r.zero_means_off {
                ", or 0 for off"
            } else {
                ""
            };
            self.add(
                at,
                "A10_OUT_OF_RANGE",
                format!("{name} = {value} is outside {} to {}{off}", r.min, r.max),
            );
            return None;
        }
        if r.step > Decimal::ZERO && !((value - r.min) % r.step).is_zero() {
            self.add(
                at,
                "A11_OFF_STEP",
                format!(
                    "{name} = {value} is not in steps of {} from {}",
                    r.step, r.min
                ),
            );
            return None;
        }
        Some(value.normalize())
    }
}

/// Every number in the answer must be a JSON number before any rule is checked: anything else is a shape error.
fn numbers_are_numbers(raw: &RawAnswer) -> Result<(), Rejection> {
    let not_number = |at: String| Err(Rejection::Schema(format!("{at}: expected a number")));
    for (i, a) in raw.assignments.iter().flatten().enumerate() {
        if number_text(&a.confidence).is_none() {
            return not_number(format!("assignments[{i}].confidence"));
        }
        for (j, p) in a.params.iter().enumerate() {
            if number_text(&p.value).is_none() {
                return not_number(format!("assignments[{i}].params[{j}].value"));
            }
        }
    }
    for (i, p) in raw.positions.iter().flatten().enumerate() {
        if number_text(&p.confidence).is_none() {
            return not_number(format!("positions[{i}].confidence"));
        }
    }
    Ok(())
}

/// Parses and checks a MORNING, HOURLY, EVENT or HOLD_EXIT answer. Ok only when every rule holds.
pub fn validate(text: &str, cx: &Context) -> Result<Decision, Rejection> {
    if cx.purpose == Purpose::DailyReview {
        return Err(Rejection::Schema(
            "the daily review is read with validate_review".into(),
        ));
    }
    let raw: RawAnswer =
        serde_json::from_str(text).map_err(|e| Rejection::Schema(e.to_string()))?;
    if raw.assignments.is_some() != cx.expects_assignments() {
        return Err(Rejection::Schema(format!(
            "assignments list present: {}, expected: {}",
            raw.assignments.is_some(),
            cx.expects_assignments()
        )));
    }
    if raw.positions.is_some() != cx.expects_positions() {
        return Err(Rejection::Schema(format!(
            "positions list present: {}, expected: {}",
            raw.positions.is_some(),
            cx.expects_positions()
        )));
    }
    numbers_are_numbers(&raw)?;

    let universe: BTreeSet<String> = normalise_symbols(cx.universe).into_iter().collect();
    let held: BTreeSet<String> = normalise_symbols(cx.held).into_iter().collect();
    let mut c = Checks { found: Vec::new() };

    let mut assignments = Vec::new();
    let mut seen = BTreeSet::new();
    for (i, a) in raw.assignments.unwrap_or_default().into_iter().enumerate() {
        let at = format!("assignments[{i}]");
        let symbol = a.symbol.trim().to_ascii_uppercase();
        if !universe.contains(&symbol) {
            c.add(
                &at,
                "A01_UNKNOWN_SYMBOL",
                format!("{symbol} is not an approved stock today"),
            );
        }
        if !seen.insert(symbol.clone()) {
            c.add(
                &at,
                "A02_DUPLICATE_SYMBOL",
                format!("{symbol} appears more than once"),
            );
        }
        let code = a.strategy.trim().to_ascii_uppercase();
        let mut params = BTreeMap::new();
        let strategy = if code == NO_TRADE {
            if !a.params.is_empty() {
                c.add(
                    &at,
                    "A04_PARAMS_ON_NO_TRADE",
                    "NO_TRADE takes no parameters".into(),
                );
            }
            None
        } else if let Some(spec) = cx.catalogue.find(&code) {
            for p in &spec.params {
                params.insert(p.name(), p.range.default);
            }
            let mut given = BTreeSet::new();
            for (j, rp) in a.params.iter().enumerate() {
                let pat = format!("{at}.params[{j}]");
                let name = rp.name.trim().to_ascii_lowercase();
                let Some(p) = spec.param(&name) else {
                    c.add(
                        &pat,
                        "A05_PARAM_NOT_IN_STRATEGY",
                        format!("{name} is not a parameter of {code}"),
                    );
                    continue;
                };
                if !given.insert(p.name()) {
                    c.add(
                        &pat,
                        "A06_DUPLICATE_PARAM",
                        format!("{name} is given more than once"),
                    );
                }
                let text = number_text(&rp.value).expect("checked above");
                if let Some(v) = c.param(p, text, &pat) {
                    params.insert(p.name(), v);
                }
            }
            Some(Chosen {
                code: spec.code,
                version: spec.version,
            })
        } else {
            c.add(
                &at,
                "A03_UNKNOWN_STRATEGY",
                format!("{code} is not in the catalogue"),
            );
            None
        };
        let confidence = c.confidence(number_text(&a.confidence).expect("checked above"), &at);
        let explanation = c.explanation(&a.explanation, &at);
        assignments.push(Assignment {
            symbol,
            strategy,
            params,
            confidence,
            explanation,
        });
    }
    if cx.purpose == Purpose::Morning {
        for s in universe.difference(&seen) {
            c.add(
                "assignments",
                "A13_MISSING_SYMBOL",
                format!("the morning answer must cover {s}"),
            );
        }
    }

    let mut positions = Vec::new();
    let mut seen = BTreeSet::new();
    let mut next_rank = 1;
    for (i, p) in raw.positions.unwrap_or_default().into_iter().enumerate() {
        let at = format!("positions[{i}]");
        let symbol = p.symbol.trim().to_ascii_uppercase();
        if !held.contains(&symbol) {
            c.add(
                &at,
                "P01_NOT_HELD",
                format!("there is no open position in {symbol}"),
            );
        }
        if !seen.insert(symbol.clone()) {
            c.add(
                &at,
                "P02_DUPLICATE_POSITION",
                format!("{symbol} appears more than once"),
            );
        }
        let exit = match p.action.trim().to_ascii_uppercase().as_str() {
            "EXIT" => true,
            "HOLD" => false,
            other => {
                c.add(
                    &at,
                    "P03_UNKNOWN_ACTION",
                    format!("{other} is not HOLD or EXIT"),
                );
                false
            }
        };
        let hold_rank = if exit {
            None
        } else {
            next_rank += 1;
            Some(next_rank - 1)
        };
        let confidence = c.confidence(number_text(&p.confidence).expect("checked above"), &at);
        let explanation = c.explanation(&p.explanation, &at);
        positions.push(PositionCall {
            symbol,
            exit,
            hold_rank,
            confidence,
            explanation,
        });
    }
    if matches!(cx.purpose, Purpose::Morning | Purpose::HoldExit) {
        for s in held.difference(&seen) {
            c.add(
                "positions",
                "P04_MISSING_POSITION",
                format!("this answer must cover the open position in {s}"),
            );
        }
    }

    if c.found.is_empty() {
        Ok(Decision {
            summary: clip(&raw.summary, MAX_SUMMARY_CHARS),
            assignments,
            positions,
        })
    } else {
        Err(Rejection::Envelope(c.found))
    }
}

/// Parses and checks the after-close review: strategies from the catalogue, topics from the list, text in every
/// note and suggestion.
pub fn validate_review(text: &str, cat: &Catalogue) -> Result<Review, Rejection> {
    let raw: RawReview =
        serde_json::from_str(text).map_err(|e| Rejection::Schema(e.to_string()))?;
    let mut c = Checks { found: Vec::new() };
    let mut notes = Vec::new();
    for (i, n) in raw.strategy_notes.iter().enumerate() {
        let at = format!("strategy_notes[{i}]");
        let code = n.strategy.trim().to_ascii_uppercase();
        let explanation = c.explanation(&n.explanation, &at);
        match cat.find(&code) {
            Some(spec) => notes.push((
                Chosen {
                    code: spec.code,
                    version: spec.version,
                },
                explanation,
            )),
            None => c.add(
                &at,
                "A03_UNKNOWN_STRATEGY",
                format!("{code} is not in the catalogue"),
            ),
        }
    }
    let mut suggestions = Vec::new();
    for (i, s) in raw.suggestions.iter().enumerate() {
        let at = format!("suggestions[{i}]");
        let topic = s.topic.trim().to_ascii_uppercase();
        let text = c.explanation(&s.text, &at);
        match REVIEW_TOPICS.iter().find(|t| **t == topic) {
            Some(t) => suggestions.push((*t, text)),
            None => c.add(
                &at,
                "R01_UNKNOWN_TOPIC",
                format!("{topic} is not one of {}", REVIEW_TOPICS.join(", ")),
            ),
        }
    }
    if c.found.is_empty() {
        Ok(Review {
            summary: clip(&raw.summary, MAX_SUMMARY_CHARS),
            strategy_notes: notes,
            suggestions,
        })
    } else {
        Err(Rejection::Envelope(c.found))
    }
}

/// A checked picks answer: the picks in the order given (most wanted first), and the candidates passed over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picks {
    pub summary: String,
    /// Symbol and explanation, most wanted first.
    pub picked: Vec<(String, String)>,
    /// Symbol and explanation.
    pub passed: Vec<(String, String)>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPicks {
    summary: String,
    picks: Vec<RawPick>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPick {
    symbol: String,
    verdict: String,
    explanation: String,
}

/// Parses and checks the picks answer: only today's candidates, each exactly once, PICK or PASS, at most
/// `max_picks` picks, and an explanation for each. Any problem rejects the whole answer.
pub fn validate_picks(
    text: &str,
    candidates: &[String],
    max_picks: usize,
) -> Result<Picks, Rejection> {
    let raw: RawPicks = serde_json::from_str(text).map_err(|e| Rejection::Schema(e.to_string()))?;
    let known: BTreeSet<String> = normalise_symbols(candidates).into_iter().collect();
    let mut c = Checks { found: Vec::new() };
    let mut seen = BTreeSet::new();
    let (mut picked, mut passed) = (Vec::new(), Vec::new());
    for (i, p) in raw.picks.iter().enumerate() {
        let at = format!("picks[{i}]");
        let symbol = p.symbol.trim().to_ascii_uppercase();
        let explanation = c.explanation(&p.explanation, &at);
        if !known.contains(&symbol) {
            c.add(
                &at,
                "P01_UNKNOWN_SYMBOL",
                format!("{symbol} is not one of today's candidates"),
            );
            continue;
        }
        if !seen.insert(symbol.clone()) {
            c.add(
                &at,
                "P02_DUPLICATE_SYMBOL",
                format!("{symbol} is listed more than once"),
            );
            continue;
        }
        match p.verdict.trim().to_ascii_uppercase().as_str() {
            "PICK" => picked.push((symbol, explanation)),
            "PASS" => passed.push((symbol, explanation)),
            other => c.add(
                &at,
                "P03_UNKNOWN_VERDICT",
                format!("{other} is not PICK or PASS"),
            ),
        }
    }
    let missing: Vec<&String> = known.iter().filter(|s| !seen.contains(*s)).collect();
    if !missing.is_empty() {
        c.add(
            "picks",
            "P04_MISSING_CANDIDATE",
            format!(
                "every candidate needs a verdict; missing: {}",
                missing
                    .iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        );
    }
    if picked.len() > max_picks {
        c.add(
            "picks",
            "P05_TOO_MANY_PICKS",
            format!(
                "{} picks, but at most {max_picks} are allowed today",
                picked.len()
            ),
        );
    }
    if c.found.is_empty() {
        Ok(Picks {
            summary: clip(&raw.summary, MAX_SUMMARY_CHARS),
            picked,
            passed,
        })
    } else {
        Err(Rejection::Envelope(c.found))
    }
}

/// The message for the one corrective retry: what failed, in plain words.
pub fn corrective_message(violations: &[Violation]) -> String {
    let mut s = String::from(
        "Your answer was rejected and nothing was applied. Fix these problems and send the complete answer again:\n",
    );
    for x in violations.iter().take(50) {
        s.push_str(&format!("- {}: {}\n", x.at, x.detail));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn syms(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn rules<T: std::fmt::Debug>(r: Result<T, Rejection>) -> Vec<&'static str> {
        match r {
            Err(Rejection::Envelope(v)) => v.into_iter().map(|x| x.rule).collect(),
            other => panic!("expected an envelope rejection, got {other:?}"),
        }
    }

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    const PICKS_OK: &str = r#"{
      "summary": "Mixed open; favour liquid leaders in an uptrend.",
      "picks": [
        {"symbol": "nvda", "verdict": "PICK", "explanation": "above both averages, 1.3% from the 20-day high"},
        {"symbol": "AAPL", "verdict": "PICK", "explanation": "RSI(14) 55, steady trend, tight spread"},
        {"symbol": "XYZ", "verdict": "PASS", "explanation": "earnings in 1 day"}
      ]
    }"#;

    #[test]
    fn picks_keep_the_order_and_split_the_verdicts() {
        let p = validate_picks(PICKS_OK, &syms(&["AAPL", "NVDA", "xyz"]), 2).expect("valid");
        assert_eq!(
            p.picked.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(),
            ["NVDA", "AAPL"]
        );
        assert_eq!(p.passed.len(), 1);
        assert_eq!(p.passed[0].0, "XYZ");
        assert!(p.summary.starts_with("Mixed open"));
    }

    #[test]
    fn picks_refuse_each_broken_rule() {
        // One pick too many.
        assert_eq!(
            rules(validate_picks(PICKS_OK, &syms(&["AAPL", "NVDA", "XYZ"]), 1)),
            ["P05_TOO_MANY_PICKS"]
        );
        // A candidate left out, and one that isn't a candidate.
        assert_eq!(
            rules(validate_picks(
                PICKS_OK,
                &syms(&["AAPL", "NVDA", "MSFT"]),
                5
            )),
            ["P01_UNKNOWN_SYMBOL", "P04_MISSING_CANDIDATE"]
        );
        let twice = r#"{"summary": "s", "picks": [
            {"symbol": "AAPL", "verdict": "PICK", "explanation": "a"},
            {"symbol": "AAPL", "verdict": "PASS", "explanation": "b"},
            {"symbol": "NVDA", "verdict": "MAYBE", "explanation": ""}]}"#;
        assert_eq!(
            rules(validate_picks(twice, &syms(&["AAPL", "NVDA"]), 5)),
            [
                "P02_DUPLICATE_SYMBOL",
                "C02_EMPTY_EXPLANATION",
                "P03_UNKNOWN_VERDICT"
            ]
        );
        // Not the right shape at all.
        assert!(matches!(
            validate_picks(r#"{"summary": "s"}"#, &syms(&["AAPL"]), 5),
            Err(Rejection::Schema(_))
        ));
        assert!(matches!(
            validate_picks(
                r#"{"summary": "s", "picks": [], "extra": 1}"#,
                &syms(&["AAPL"]),
                5
            ),
            Err(Rejection::Schema(_))
        ));
    }

    const MORNING_OK: &str = r#"{
      "summary": "Index futures firm; trend day likely.",
      "assignments": [
        {"symbol": "AAPL", "strategy": "ORB_V1", "params": [{"name": "range_minutes", "value": 10}, {"name": "target_r", "value": 2.5}], "confidence": 0.72, "explanation": "gap +1.1% on 2.3x volume, above VWAP"},
        {"symbol": "nvda", "strategy": "trend_pullback_v1", "params": [{"name": "breakeven_r", "value": 0}], "confidence": 0.6, "explanation": "RSI(2) 6 in an uptrend"},
        {"symbol": "BRK.B", "strategy": "NO_TRADE", "params": [], "confidence": 0.8, "explanation": "range-bound, volume thin"}
      ],
      "positions": [
        {"symbol": "TSLA", "action": "HOLD", "confidence": 0.55, "explanation": "trend intact, +0.8R"},
        {"symbol": "MSFT", "action": "EXIT", "confidence": 0.7, "explanation": "lost the 20-day average"}
      ]
    }"#;

    fn cx<'a>(
        purpose: Purpose,
        cat: &'a Catalogue,
        u: &'a [String],
        h: &'a [String],
    ) -> Context<'a> {
        Context {
            purpose,
            catalogue: cat,
            universe: u,
            held: h,
        }
    }

    #[test]
    fn a_good_morning_answer_passes_and_is_normalised() {
        let cat = Catalogue::every();
        let (u, h) = (syms(&["AAPL", "NVDA", "BRK.B"]), syms(&["MSFT", "TSLA"]));
        let d0 = validate(MORNING_OK, &cx(Purpose::Morning, &cat, &u, &h)).expect("valid");
        let a = &d0.assignments[0];
        assert_eq!(
            a.strategy,
            Some(Chosen {
                code: "ORB",
                version: 1
            })
        );
        assert_eq!(a.params["range_minutes"], d("10"));
        assert_eq!(a.params["target_r"], d("2.5"));
        assert_eq!(a.params["rel_volume"], d("1.5"), "defaults fill the rest");
        assert_eq!(a.params.len(), 6);
        assert_eq!(a.confidence, d("0.72"));
        assert_eq!(
            a.params_json()["target_r"],
            serde_json::json!("2.5"),
            "as ParamsJson keeps it"
        );
        assert_eq!(d0.assignments[1].symbol, "NVDA");
        assert_eq!(
            d0.assignments[1].strategy.unwrap().code,
            "TREND_PULLBACK",
            "matched without regard to case"
        );
        assert_eq!(
            d0.assignments[1].params["breakeven_r"],
            Decimal::ZERO,
            "0 is off"
        );
        assert_eq!(d0.assignments[2].strategy, None);
        assert!(d0.assignments[2].params.is_empty());
        assert_eq!(d0.positions[0].hold_rank, Some(1));
        assert_eq!(d0.positions[1].hold_rank, None);
        assert!(d0.positions[1].exit);
    }

    #[test]
    fn the_morning_answer_must_cover_everything() {
        let cat = Catalogue::every();
        let (u, h) = (
            syms(&["AAPL", "NVDA", "BRK.B", "AMD"]),
            syms(&["MSFT", "TSLA", "META"]),
        );
        let r = rules(validate(MORNING_OK, &cx(Purpose::Morning, &cat, &u, &h)));
        assert_eq!(r, ["A13_MISSING_SYMBOL", "P04_MISSING_POSITION"]);
        // The same answer is fine hourly, which lists only changes.
        assert!(validate(MORNING_OK, &cx(Purpose::Hourly, &cat, &u, &h)).is_ok());
    }

    #[test]
    fn every_problem_is_reported() {
        let cat = Catalogue::every();
        let (u, h) = (syms(&["AAPL", "NVDA"]), syms(&["MSFT"]));
        let text = r#"{
          "summary": "x",
          "assignments": [
            {"symbol": "AAPL", "strategy": "ORB_V1", "params": [{"name": "range_minutes", "value": 12.5}, {"name": "target_r", "value": 4.01}, {"name": "rel_volume", "value": 1.55}, {"name": "rsi2_max", "value": 5}], "confidence": 1.2, "explanation": "  "},
            {"symbol": "AAPL", "strategy": "MOMENTUM_V9", "params": [], "confidence": 0.5, "explanation": "y"},
            {"symbol": "ZZZZ", "strategy": "NO_TRADE", "params": [{"name": "target_r", "value": 2}], "confidence": 0.5, "explanation": "y"},
            {"symbol": "NVDA", "strategy": "ORB_V1", "params": [{"name": "target_r", "value": 2}, {"name": "TARGET_R", "value": 3}], "confidence": 0.5, "explanation": "y"}
          ],
          "positions": [
            {"symbol": "MSFT", "action": "SELL", "confidence": -0.1, "explanation": "y"},
            {"symbol": "MSFT", "action": "HOLD", "confidence": 0.5, "explanation": "y"},
            {"symbol": "AMZN", "action": "EXIT", "confidence": 0.5, "explanation": "y"}
          ]
        }"#;
        let r = rules(validate(text, &cx(Purpose::Event, &cat, &u, &h)));
        assert_eq!(
            r,
            [
                "A08_NOT_WHOLE",
                "A10_OUT_OF_RANGE",
                "A11_OFF_STEP",
                "A05_PARAM_NOT_IN_STRATEGY",
                "C01_CONFIDENCE_RANGE",
                "C02_EMPTY_EXPLANATION",
                "A02_DUPLICATE_SYMBOL",
                "A03_UNKNOWN_STRATEGY",
                "A01_UNKNOWN_SYMBOL",
                "A04_PARAMS_ON_NO_TRADE",
                "A06_DUPLICATE_PARAM",
                "P03_UNKNOWN_ACTION",
                "C01_CONFIDENCE_RANGE",
                "P02_DUPLICATE_POSITION",
                "P01_NOT_HELD",
            ]
        );
    }

    #[test]
    fn shape_errors_are_schema_rejections() {
        let cat = Catalogue::every();
        let (u, h) = (syms(&["AAPL"]), syms(&[]));
        let c = cx(Purpose::Hourly, &cat, &u, &h);
        for text in [
            "not json",
            r#"{"summary": "x"}"#,
            r#"{"summary": "x", "assignments": null}"#,
            r#"{"summary": "x", "assignments": [], "reasoning": "..."}"#,
            r#"{"summary": "x", "assignments": [], "positions": []}"#,
            r#"{"summary": "x", "assignments": [{"symbol": "AAPL", "strategy": "ORB_V1", "params": [], "confidence": "high", "explanation": "y"}]}"#,
            r#"{"summary": "x", "assignments": [{"symbol": "AAPL", "strategy": "ORB_V1", "params": [{"name": "target_r", "value": "2"}], "confidence": 0.5, "explanation": "y"}]}"#,
            r#"{"summary": "x", "assignments": [{"symbol": "AAPL", "strategy": "ORB_V1", "params": [], "confidence": null, "explanation": "y"}]}"#,
            r#"{"summary": "x", "assignments": [{"symbol": "AAPL", "strategy": "ORB_V1", "params": [], "confidence": 0.5}]}"#,
            r#"{"summary": "x", "assignments": [{"symbol": "AAPL", "strategy": "ORB_V1", "params": {}, "confidence": 0.5, "explanation": "y"}]}"#,
            r#"{"summary": "x", "assignments": [] "#,
        ] {
            let r = validate(text, &c);
            assert!(matches!(r, Err(Rejection::Schema(_))), "{text}: {r:?}");
            assert_eq!(r.unwrap_err().outcome(), "INVALID_SCHEMA");
        }
        assert!(matches!(
            validate("{}", &cx(Purpose::DailyReview, &cat, &u, &h)),
            Err(Rejection::Schema(_))
        ));
        // A null list is refused even where no list is expected.
        let held = syms(&["MSFT"]);
        let hold_exit = cx(Purpose::HoldExit, &cat, &u, &held);
        let null = r#"{"summary": "x", "assignments": null, "positions": [{"symbol": "MSFT", "action": "HOLD", "confidence": 0.5, "explanation": "y"}]}"#;
        assert!(matches!(
            validate(null, &hold_exit),
            Err(Rejection::Schema(_))
        ));
        assert!(validate(&null.replace(r#""assignments": null, "#, ""), &hold_exit).is_ok());
    }

    #[test]
    fn the_grid_starts_at_the_minimum() {
        // No v1 minimum is off its own step's grid from 0, so a catalogue where one is shows which grid is used.
        let mut infos = strategy::catalogue();
        let target = infos[0]
            .envelope
            .iter_mut()
            .find(|r| r.name == "target_r")
            .unwrap();
        target.min = d("1.25");
        target.default = d("2.25");
        let cat = Catalogue::from_strategies(&infos).unwrap();
        let (u, h) = (syms(&["AAPL"]), syms(&[]));
        let c = cx(Purpose::Hourly, &cat, &u, &h);
        let one = |v: &str| {
            let t = format!(
                r#"{{"summary": "s", "assignments": [{{"symbol": "AAPL", "strategy": "ORB_V1", "params": [{{"name": "target_r", "value": {v}}}], "confidence": 0.5, "explanation": "y"}}]}}"#
            );
            validate(&t, &c).map(|d| d.assignments[0].params["target_r"])
        };
        assert_eq!(one("1.75"), Ok(d("1.75")));
        assert_eq!(rules(one("2")), ["A11_OFF_STEP"]);
    }

    #[test]
    fn numbers_are_read_as_written() {
        let cat = Catalogue::every();
        let (u, h) = (syms(&["AAPL"]), syms(&[]));
        let c = cx(Purpose::Hourly, &cat, &u, &h);
        let one = |v: &str| {
            format!(
                r#"{{"summary": "s", "assignments": [{{"symbol": "AAPL", "strategy": "VWAP_RECLAIM_V1", "params": [{{"name": "target_r", "value": {v}}}], "confidence": 0.5, "explanation": "y"}}]}}"#
            )
        };
        let target = |v: &str| validate(&one(v), &c).map(|d| d.assignments[0].params["target_r"]);
        assert_eq!(target("2.004"), Ok(d("2")), "rounded, then on the grid");
        assert_eq!(target("2.5e0"), Ok(d("2.5")));
        assert_eq!(target("2.50000000000000000001"), Ok(d("2.5")));
        assert_eq!(
            rules(target("3.005")),
            ["A10_OUT_OF_RANGE"],
            "3.005 rounds to 3.01"
        );
        assert_eq!(target("3.004"), Ok(d("3")));
        assert_eq!(
            rules(target("2.005")),
            ["A11_OFF_STEP"],
            "2.01 is off the grid"
        );
        assert_eq!(
            rules(target("0")),
            ["A10_OUT_OF_RANGE"],
            "no off value here"
        );
        assert_eq!(
            rules(target("1e30")),
            ["A10_OUT_OF_RANGE"],
            "not a usable number"
        );
        // Confidence to 3 places.
        let conf = |v: &str| {
            let t = format!(
                r#"{{"summary": "s", "assignments": [{{"symbol": "AAPL", "strategy": "NO_TRADE", "params": [], "confidence": {v}, "explanation": "y"}}]}}"#
            );
            validate(&t, &c).map(|d| d.assignments[0].confidence)
        };
        assert_eq!(conf("0.6665"), Ok(d("0.667")));
        assert_eq!(conf("1"), Ok(d("1")));
        assert_eq!(conf("0"), Ok(d("0")));
        assert_eq!(rules(conf("1.0001")), ["C01_CONFIDENCE_RANGE"]);
        assert_eq!(conf("-0"), Ok(d("0")));
        assert_eq!(rules(conf("-0.001")), ["C01_CONFIDENCE_RANGE"]);
    }

    #[test]
    fn whole_numbers_are_exact() {
        let cat = Catalogue::every();
        let (u, h) = (syms(&["AAPL"]), syms(&[]));
        let c = cx(Purpose::Hourly, &cat, &u, &h);
        let one = |code: &str, name: &str, v: &str| {
            let t = format!(
                r#"{{"summary": "s", "assignments": [{{"symbol": "AAPL", "strategy": "{code}", "params": [{{"name": "{name}", "value": {v}}}], "confidence": 0.5, "explanation": "y"}}]}}"#
            );
            validate(&t, &c).map(|d| d.assignments[0].params[name])
        };
        assert_eq!(one("ORB_V1", "range_minutes", "10"), Ok(d("10")));
        assert_eq!(one("ORB_V1", "range_minutes", "10.0"), Ok(d("10")));
        assert_eq!(
            rules(one("ORB_V1", "range_minutes", "10.001")),
            ["A08_NOT_WHOLE"]
        );
        assert_eq!(
            rules(one("ORB_V1", "range_minutes", "12")),
            ["A11_OFF_STEP"]
        );
        assert_eq!(one("ORB_V1", "deadline_minute", "270"), Ok(d("270")));
        assert_eq!(
            rules(one("ORB_V1", "deadline_minute", "285")),
            ["A10_OUT_OF_RANGE"]
        );
        assert_eq!(
            rules(one("ORB_V1", "deadline_minute", "100")),
            ["A11_OFF_STEP"]
        );
        // Breakout's target is whole and may be 0 for none.
        assert_eq!(one("BREAKOUT_SWING_V1", "target_r", "0"), Ok(d("0")));
        assert_eq!(
            rules(one("BREAKOUT_SWING_V1", "target_r", "2.5")),
            ["A08_NOT_WHOLE"]
        );
        assert_eq!(
            rules(one("BREAKOUT_SWING_V1", "target_r", "1")),
            ["A10_OUT_OF_RANGE"]
        );
    }

    #[test]
    fn long_text_is_clipped_not_rejected() {
        let cat = Catalogue::every();
        let (u, h) = (syms(&["AAPL"]), syms(&[]));
        let long = "é".repeat(450);
        let text = format!(
            r#"{{"summary": "{}", "assignments": [{{"symbol": "AAPL", "strategy": "NO_TRADE", "params": [], "confidence": 0.5, "explanation": "{long}"}}]}}"#,
            "s".repeat(2500)
        );
        let d0 = validate(&text, &cx(Purpose::Hourly, &cat, &u, &h)).unwrap();
        assert_eq!(
            d0.assignments[0].explanation.chars().count(),
            MAX_EXPLANATION_CHARS
        );
        assert_eq!(d0.summary.len(), MAX_SUMMARY_CHARS);
    }

    #[test]
    fn hold_exit_ranks_follow_the_list_order() {
        let cat = Catalogue::every();
        let (u, h) = (syms(&["AAPL"]), syms(&["MSFT", "TSLA", "META"]));
        let text = r#"{"summary": "s", "positions": [
            {"symbol": "META", "action": "HOLD", "confidence": 0.8, "explanation": "y"},
            {"symbol": "MSFT", "action": "EXIT", "confidence": 0.6, "explanation": "y"},
            {"symbol": "TSLA", "action": "hold", "confidence": 0.5, "explanation": "y"}]}"#;
        let d0 = validate(text, &cx(Purpose::HoldExit, &cat, &u, &h)).unwrap();
        let ranks: Vec<_> = d0
            .positions
            .iter()
            .map(|p| (p.symbol.as_str(), p.hold_rank))
            .collect();
        assert_eq!(
            ranks,
            [("META", Some(1)), ("MSFT", None), ("TSLA", Some(2))]
        );
        // No assignments at the hold-or-exit check.
        let with_assign = r#"{"summary": "s", "assignments": [], "positions": []}"#;
        assert!(matches!(
            validate(with_assign, &cx(Purpose::HoldExit, &cat, &u, &h)),
            Err(Rejection::Schema(_))
        ));
    }

    #[test]
    fn the_review_names_known_strategies_and_topics() {
        let cat = Catalogue::every();
        let ok = r#"{"summary": "Quiet day.", "strategy_notes": [{"strategy": "orb_v1", "explanation": "two stops on fades"}],
            "suggestions": [{"topic": "parameters", "text": "try a 20-minute range on AAPL"}]}"#;
        let r = validate_review(ok, &cat).unwrap();
        assert_eq!(r.strategy_notes[0].0.code, "ORB");
        assert_eq!(
            r.suggestions,
            [("PARAMETERS", "try a 20-minute range on AAPL".to_string())]
        );
        let bad = r#"{"summary": "s", "strategy_notes": [{"strategy": "NO_TRADE", "explanation": " "}],
            "suggestions": [{"topic": "MONEY", "text": "buy more"}]}"#;
        assert_eq!(
            rules(validate_review(bad, &cat)),
            [
                "C02_EMPTY_EXPLANATION",
                "A03_UNKNOWN_STRATEGY",
                "R01_UNKNOWN_TOPIC"
            ]
        );
        assert!(matches!(
            validate_review(r#"{"summary": "s", "strategy_notes": []}"#, &cat),
            Err(Rejection::Schema(_))
        ));
    }

    #[test]
    fn the_corrective_message_lists_the_problems() {
        let v = vec![Violation {
            at: "assignments[0].params[1]".into(),
            rule: "A10_OUT_OF_RANGE",
            detail: "target_r = 4.01 is outside 1 to 4".into(),
        }];
        let m = corrective_message(&v);
        assert!(m.contains("- assignments[0].params[1]: target_r = 4.01 is outside 1 to 4\n"));
        assert!(!m.to_ascii_lowercase().contains("reasoning"));
    }
}
