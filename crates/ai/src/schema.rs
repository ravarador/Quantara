//! The JSON schemas sent as `output_config.format` (Doc 6, 6.5), built from the catalogue and today's lists, and a
//! linter for the limits Anthropic documents for structured output.

use crate::Purpose;
use crate::catalogue::Catalogue;
use crate::json::Json;
use serde_json::Value;

/// An object whose every property is required and which allows no other keys.
fn strict_object(props: Vec<(&str, Json)>) -> Json {
    let required = Json::strings(props.iter().map(|(k, _)| *k));
    Json::object([
        ("type", Json::from("object")),
        ("properties", Json::object(props)),
        ("required", required),
        ("additionalProperties", Json::from(false)),
    ])
}

fn typed(kind: &str) -> Json {
    Json::object([("type", Json::from(kind))])
}

fn described(kind: &str, description: &str) -> Json {
    Json::object([
        ("type", Json::from(kind)),
        ("description", Json::from(description)),
    ])
}

fn one_of<S: AsRef<str>>(values: impl IntoIterator<Item = S>) -> Json {
    Json::object([
        ("type", Json::from("string")),
        ("enum", Json::strings(values)),
    ])
}

fn list(items: Json, description: Option<&str>) -> Json {
    let mut l = Json::object([("type", Json::from("array")), ("items", items)]);
    if let Some(d) = description {
        l.set("description", Json::from(d));
    }
    l
}

fn explanation() -> Json {
    described(
        "string",
        "At most 200 characters: the features that decided this, in plain words.",
    )
}

fn confidence() -> Json {
    described(
        "number",
        "From 0 to 1. Used to rank entries when the limits allow only some of them.",
    )
}

fn summary() -> Json {
    described(
        "string",
        "Two or three sentences on the market and the plan.",
    )
}

/// Upper case, trimmed, sorted, without repeats.
pub fn normalise_symbols(symbols: &[String]) -> Vec<String> {
    let mut v: Vec<String> = symbols
        .iter()
        .map(|s| s.trim().to_ascii_uppercase())
        .collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// The schema for a call of `purpose`: the answer schema, or the review's.
pub fn schema_for(
    cat: &Catalogue,
    purpose: Purpose,
    assignable: &[String],
    held: &[String],
) -> Json {
    match purpose {
        Purpose::DailyReview => review_schema(cat),
        _ => answer_schema(cat, assignable, held, purpose == Purpose::HoldExit),
    }
}

/// The answer schema for MORNING, HOURLY, EVENT and HOLD_EXIT calls. `assignable` is the approved list and `held`
/// the stocks with an open position. The hold-or-exit check never carries assignments. A list whose symbol enum
/// would be empty is left out, because an empty enum isn't a valid schema: the same rule as
/// `Context::expects_assignments` and `Context::expects_positions`.
pub fn answer_schema(
    cat: &Catalogue,
    assignable: &[String],
    held: &[String],
    hold_exit: bool,
) -> Json {
    let assignable = normalise_symbols(assignable);
    let held = normalise_symbols(held);
    let mut props = vec![("summary", summary())];
    if !hold_exit && !assignable.is_empty() {
        let param = strict_object(vec![
            ("name", one_of(cat.param_names())),
            ("value", typed("number")),
        ]);
        let assignment = strict_object(vec![
            ("symbol", one_of(&assignable)),
            ("strategy", one_of(cat.codes())),
            (
                "params",
                list(
                    param,
                    Some("Only the parameters that differ from the defaults. Empty for NO_TRADE."),
                ),
            ),
            ("confidence", confidence()),
            ("explanation", explanation()),
        ]);
        props.push(("assignments", list(assignment, None)));
    }
    if !held.is_empty() {
        let description = if hold_exit {
            "Every open position once. List the ones to keep first, most wanted first."
        } else {
            "Positions you want to change. EXIT closes the position now through the normal order path."
        };
        let position = strict_object(vec![
            ("symbol", one_of(&held)),
            ("action", one_of(["HOLD", "EXIT"])),
            ("confidence", confidence()),
            ("explanation", explanation()),
        ]);
        props.push(("positions", list(position, Some(description))));
    }
    strict_object(props)
}

/// The two verdicts of the picks call.
pub const PICK_VERDICTS: [&str; 2] = ["PICK", "PASS"];

/// The schema for the picks call: every candidate once, PICK or PASS, picks first and most wanted first.
/// `candidates` must not be empty, because an empty enum isn't a valid schema.
pub fn picks_schema(candidates: &[String]) -> Json {
    strict_object(vec![
        ("summary", summary()),
        (
            "picks",
            list(
                strict_object(vec![
                    ("symbol", one_of(normalise_symbols(candidates))),
                    ("verdict", one_of(PICK_VERDICTS)),
                    ("explanation", explanation()),
                ]),
                Some("Every candidate exactly once. PICK first, most wanted first; then PASS."),
            ),
        ),
    ])
}

/// The topics of the review's suggestions.
pub const REVIEW_TOPICS: [&str; 5] = ["UNIVERSE", "PARAMETERS", "LIMITS", "STRATEGY", "OTHER"];

/// The schema for the after-close review. It changes nothing by itself; the dashboard shows it to you (AI-5).
pub fn review_schema(cat: &Catalogue) -> Json {
    let codes: Vec<&str> = cat.specs().iter().map(|s| s.model_code.as_str()).collect();
    strict_object(vec![
        ("summary", summary()),
        (
            "strategy_notes",
            list(
                strict_object(vec![
                    ("strategy", one_of(codes)),
                    ("explanation", explanation()),
                ]),
                None,
            ),
        ),
        (
            "suggestions",
            list(
                strict_object(vec![
                    ("topic", one_of(REVIEW_TOPICS)),
                    (
                        "text",
                        described(
                            "string",
                            "One suggestion for the owner, at most 300 characters.",
                        ),
                    ),
                ]),
                None,
            ),
        ),
    ])
}

#[derive(Debug, Default)]
pub struct LintReport {
    pub optional_params: usize,
    pub union_params: usize,
    pub enum_values: usize,
    pub problems: Vec<String>,
}

impl LintReport {
    pub fn ok(&self) -> bool {
        self.problems.is_empty() && self.optional_params <= 24 && self.union_params <= 16
    }
}

/// Keywords the structured-output grammar doesn't support (Anthropic's documented list).
const UNSUPPORTED: &[&str] = &[
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "multipleOf",
    "minLength",
    "maxLength",
    "oneOf",
    "not",
    "uniqueItems",
    "maxItems",
    "contains",
    "patternProperties",
    "propertyNames",
    "if",
    "then",
    "else",
    "dependentRequired",
    "dependentSchemas",
    "unevaluatedProperties",
    "prefixItems",
];

/// Property names that ask for the model's reasoning and can cause a `reasoning_extraction` refusal.
const REASONING_WORDS: &[&str] = &[
    "reasoning",
    "thinking",
    "thought",
    "trace",
    "scratchpad",
    "chain_of",
];

/// Checks a schema against the documented limits: unsupported keywords, `additionalProperties` false on every
/// object, the counts of optional and union parameters, enum values, and property names that ask for reasoning.
pub fn lint(schema: &Value) -> LintReport {
    let mut r = LintReport::default();
    walk(schema, "$", &mut r);
    if r.optional_params > 24 {
        r.problems.push(format!(
            "{} optional parameters; the documented limit is 24",
            r.optional_params
        ));
    }
    if r.union_params > 16 {
        r.problems.push(format!(
            "{} union parameters; the documented limit is 16",
            r.union_params
        ));
    }
    r
}

fn walk(v: &Value, at: &str, r: &mut LintReport) {
    let Some(obj) = v.as_object() else { return };
    for key in obj.keys() {
        if UNSUPPORTED.contains(&key.as_str()) {
            r.problems.push(format!("{at}: unsupported keyword {key}"));
        }
    }
    if let Some(n) = obj.get("minItems").and_then(Value::as_u64)
        && n > 1
    {
        r.problems
            .push(format!("{at}: minItems {n}; only 0 and 1 are supported"));
    }
    if obj.contains_key("anyOf") || obj.get("type").is_some_and(Value::is_array) {
        r.union_params += 1;
    }
    if let Some(reference) = obj.get("$ref").and_then(Value::as_str)
        && !reference.starts_with('#')
    {
        r.problems.push(format!("{at}: external $ref {reference}"));
    }
    if let Some(values) = obj.get("enum") {
        match values.as_array() {
            Some(list) if list.is_empty() => r.problems.push(format!("{at}: empty enum")),
            Some(list) => {
                let mut seen: Vec<String> = Vec::new();
                for item in list {
                    if item.is_object() || item.is_array() {
                        r.problems.push(format!("{at}: complex value in an enum"));
                    }
                    if let Some(s) = item.as_str() {
                        if s.contains(' ') {
                            r.problems.push(format!(
                                "{at}: enum value {s:?} has a space; casing is not guaranteed after spaces"
                            ));
                        }
                        let folded = s.to_ascii_lowercase();
                        if seen.contains(&folded) {
                            r.problems
                                .push(format!("{at}: enum values differ only in case: {s:?}"));
                        }
                        seen.push(folded);
                    }
                    r.enum_values += 1;
                }
            }
            None => r.problems.push(format!("{at}: enum is not a list")),
        }
    }
    if obj.get("type").and_then(Value::as_str) == Some("object") {
        if obj.get("additionalProperties") != Some(&Value::Bool(false)) {
            r.problems
                .push(format!("{at}: additionalProperties must be false"));
        }
        let required: Vec<&str> = obj
            .get("required")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        if let Some(props) = obj.get("properties").and_then(Value::as_object) {
            for (name, sub) in props {
                if !required.contains(&name.as_str()) {
                    r.optional_params += 1;
                }
                let lower = name.to_ascii_lowercase();
                if REASONING_WORDS.iter().any(|w| lower.contains(w)) {
                    r.problems.push(format!(
                        "{at}.{name}: the property name asks for reasoning; ask for a short explanation instead"
                    ));
                }
                walk(sub, &format!("{at}.{name}"), r);
            }
        } else {
            r.problems.push(format!(
                "{at}: object without properties can only return {{}}"
            ));
        }
    }
    if let Some(items) = obj.get("items") {
        walk(items, &format!("{at}[]"), r);
    }
    for key in ["anyOf", "allOf"] {
        if let Some(list) = obj.get(key).and_then(Value::as_array) {
            for (i, sub) in list.iter().enumerate() {
                walk(sub, &format!("{at}.{key}[{i}]"), r);
            }
        }
    }
    for key in ["$defs", "definitions"] {
        if let Some(defs) = obj.get(key).and_then(Value::as_object) {
            for (name, sub) in defs {
                walk(sub, &format!("{at}.{key}.{name}"), r);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn syms(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn our_schemas_pass_the_lint() {
        let cat = Catalogue::every();
        let universe: Vec<String> = (0..45).map(|i| format!("S{i:02}")).collect();
        let held = syms(&["S03", "TSLA"]);
        for schema in [
            answer_schema(&cat, &universe, &held, false),
            answer_schema(&cat, &[], &held, true),
            answer_schema(&cat, &universe, &[], false),
            review_schema(&cat),
            picks_schema(&(0..87).map(|i| format!("P{i:02}")).collect::<Vec<_>>()),
        ] {
            let r = lint(&schema.to_value());
            assert!(r.ok(), "{:?}", r.problems);
            assert_eq!(r.optional_params, 0);
            assert_eq!(r.union_params, 0);
        }
    }

    #[test]
    fn lists_with_nothing_to_list_are_left_out() {
        let cat = Catalogue::every();
        for universe in [vec![], syms(&["AAPL"])] {
            let s = answer_schema(&cat, &universe, &syms(&["MSFT"]), true);
            assert_eq!(
                s["properties"].keys(),
                ["summary", "positions"],
                "hold-or-exit never carries assignments"
            );
        }
        let s = answer_schema(&cat, &syms(&["msft", "AAPL", " MSFT"]), &[], false);
        assert_eq!(
            s["properties"]["assignments"]["items"]["properties"]["symbol"]["enum"],
            Json::strings(["AAPL", "MSFT"])
        );
        assert_eq!(s["properties"].keys(), ["summary", "assignments"]);
        assert_eq!(
            schema_for(&cat, Purpose::DailyReview, &[], &[]),
            review_schema(&cat)
        );
    }

    #[test]
    fn properties_are_in_the_order_the_model_should_write_them() {
        let cat = Catalogue::every();
        let s = answer_schema(&cat, &syms(&["AAPL"]), &syms(&["MSFT"]), false);
        assert_eq!(
            s.keys(),
            ["type", "properties", "required", "additionalProperties"]
        );
        assert_eq!(
            s["properties"].keys(),
            ["summary", "assignments", "positions"]
        );
        assert_eq!(
            s["properties"]["assignments"]["items"]["properties"].keys(),
            ["symbol", "strategy", "params", "confidence", "explanation"]
        );
        assert_eq!(
            s["properties"]["positions"]["items"]["properties"].keys(),
            ["symbol", "action", "confidence", "explanation"]
        );
        // And in the text that is sent.
        let text = s.to_text();
        let at = |k: &str| text.find(&format!("\"{k}\"")).unwrap();
        assert!(at("summary") < at("assignments") && at("assignments") < at("positions"));
        assert!(at("symbol") < at("strategy") && at("strategy") < at("explanation"));
    }

    #[test]
    fn lint_catches_what_the_api_would_reject() {
        let bad = json!({
            "type": "object",
            "properties": {
                "qty": { "type": "integer", "minimum": 1 },
                "reasoning": { "type": "string" },
                "note": { "type": ["string", "null"] },
                "side": { "type": "string", "enum": ["Buy", "buy", "Sell short"] },
                "list": { "type": "array", "minItems": 2, "items": { "type": "object", "properties": { "a": { "type": "string" } } } }
            },
            "required": ["qty"],
            "additionalProperties": false
        });
        let r = lint(&bad);
        let text = r.problems.join("\n");
        assert!(text.contains("unsupported keyword minimum"), "{text}");
        assert!(text.contains("asks for reasoning"), "{text}");
        assert!(text.contains("differ only in case"), "{text}");
        assert!(text.contains("has a space"), "{text}");
        assert!(text.contains("minItems 2"), "{text}");
        assert!(
            text.contains("additionalProperties must be false"),
            "{text}"
        );
        assert_eq!(
            r.optional_params, 5,
            "four top-level properties plus the nested one are optional"
        );
        assert_eq!(r.union_params, 1);
        assert!(!r.ok());
        assert!(lint(&json!({"type": "string", "enum": []})).problems[0].contains("empty enum"));
    }
}
