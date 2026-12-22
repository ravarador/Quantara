//! The AI guardrail acceptance test (Stage 5, B28; criterion 6): 10,000 random answers, well formed and malformed,
//! in range and out, with unknown strategies, stocks and parameters, never produce an assignment outside the rules.
//! Each answer is checked four ways:
//!   1. the validator and an independent checker, which does its arithmetic on the number's text and reads the
//!      envelopes straight from the strategy crate, agree on whether it is accepted;
//!   2. every accepted assignment is on today's list, with a strategy from the catalogue and every parameter;
//!   3. every accepted assignment's parameters pass the strategy's own checks: each range's `check`, and the
//!      strategy's `validate` on its own parameter type, read from the JSON the assignment would be stored as;
//!   4. every accepted answer, with its letter case normalised, matches the schema that is sent.
use ai::Purpose;
use ai::catalogue::{Catalogue, NO_TRADE};
use ai::schema::answer_schema;
use ai::validate::{Assignment, Context, Rejection, validate};
use domain::{ParamRange, Strategy as TradingStrategy};
use proptest::prelude::*;
use proptest::test_runner::{Config, RngAlgorithm, TestRng, TestRunner};
use serde_json::{Map, Value, json};
use std::cell::Cell;
use std::collections::BTreeSet;
use strategy::{BreakoutSwing, Orb, TrendPullback, VwapReclaim};

const UNIVERSE: [&str; 4] = ["AAPL", "MSFT", "NVDA", "BRK.B"];
const HELD: [&str; 2] = ["MSFT", "TSLA"];

// ------------------------------------------------------------------ the independent checker

/// The envelope of a model code such as "ORB_V1", from the strategy crate itself.
fn envelope_of(code: &str) -> Option<Vec<ParamRange>> {
    strategy::catalogue()
        .into_iter()
        .filter(|i| i.code != NO_TRADE)
        .find(|i| format!("{}_V{}", i.code, i.version) == code)
        .map(|i| i.envelope)
}

/// The number's exact value from its text: (digits, scale). None for exponent forms and absurd lengths.
fn exact(n: &Value) -> Option<(i128, u32)> {
    let s = n.as_number()?.to_string();
    if s.contains(['e', 'E']) {
        return None;
    }
    let (neg, body) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s.as_str()),
    };
    let (int, frac) = body.split_once('.').unwrap_or((body, ""));
    if int.len() + frac.len() > 30 {
        return None;
    }
    let digits: i128 = format!("{int}{frac}").parse().ok()?;
    Some((if neg { -digits } else { digits }, frac.len() as u32))
}

/// value × 10^dp, rounded half away from zero.
fn scaled_round(m: i128, scale: u32, dp: u32) -> i128 {
    if scale <= dp {
        return m * 10i128.pow(dp - scale);
    }
    let div = 10i128.pow(scale - dp);
    let (q, r) = (m / div, (m % div).abs());
    if r * 2 >= div { q + m.signum() } else { q }
}

fn hundredths(d: rust_decimal::Decimal) -> i128 {
    let h = d * rust_decimal::Decimal::ONE_HUNDRED;
    assert!(h.fract().is_zero(), "{d} has more than 2 places");
    h.trunc().to_string().parse().unwrap()
}

fn keys_exactly(o: &Map<String, Value>, keys: &[&str]) -> bool {
    o.len() == keys.len() && keys.iter().all(|k| o.contains_key(*k))
}

fn text_ok(v: &Value) -> bool {
    v.as_str().is_some_and(|s| !s.trim().is_empty())
}

fn confidence_ok(v: &Value) -> bool {
    match exact(v) {
        Some((m, scale)) => m >= 0 && m <= 10i128.pow(scale),
        None => false,
    }
}

/// Whole numbers (whole step and ends) must be exact; others are rounded to the cent. Then 0 where 0 is off, or
/// inside the range and on the grid from the minimum.
fn param_ok(env: &[ParamRange], name: &str, value: &Value) -> bool {
    let Some(r) = env.iter().find(|r| r.name == name) else {
        return false;
    };
    let Some((m, scale)) = exact(value) else {
        return false;
    };
    let (lo, hi, step) = (hundredths(r.min), hundredths(r.max), hundredths(r.step));
    let whole = lo % 100 == 0 && hi % 100 == 0 && step % 100 == 0;
    let v = if whole {
        let div = 10i128.pow(scale);
        if m % div != 0 {
            return false;
        }
        m / div * 100
    } else {
        scaled_round(m, scale, 2)
    };
    (r.zero_means_off && v == 0) || (lo <= v && v <= hi && (v - lo) % step == 0)
}

fn oracle(answer: &Value, purpose: Purpose, universe: &[&str], held: &[&str]) -> bool {
    let Some(o) = answer.as_object() else {
        return false;
    };
    let want_assign = purpose != Purpose::HoldExit && !universe.is_empty();
    let want_pos = !held.is_empty();
    let mut keys = vec!["summary"];
    if want_assign {
        keys.push("assignments");
    }
    if want_pos {
        keys.push("positions");
    }
    if !keys_exactly(o, &keys) || !o["summary"].is_string() {
        return false;
    }
    if want_assign {
        let Some(list) = o["assignments"].as_array() else {
            return false;
        };
        let mut seen = BTreeSet::new();
        for a in list {
            let Some(a) = a.as_object() else { return false };
            if !keys_exactly(
                a,
                &["symbol", "strategy", "params", "confidence", "explanation"],
            ) {
                return false;
            }
            let (Some(sym), Some(code), Some(params)) = (
                a["symbol"].as_str(),
                a["strategy"].as_str(),
                a["params"].as_array(),
            ) else {
                return false;
            };
            if !a["confidence"].is_number() || !a["explanation"].is_string() {
                return false;
            }
            for p in params {
                let Some(p) = p.as_object() else { return false };
                if !keys_exactly(p, &["name", "value"])
                    || !p["name"].is_string()
                    || !p["value"].is_number()
                {
                    return false;
                }
            }
            let sym = sym.trim().to_ascii_uppercase();
            if !universe.contains(&sym.as_str()) || !seen.insert(sym) {
                return false;
            }
            let code = code.trim().to_ascii_uppercase();
            if code == NO_TRADE {
                if !params.is_empty() {
                    return false;
                }
            } else {
                let Some(env) = envelope_of(&code) else {
                    return false;
                };
                let mut names = BTreeSet::new();
                for p in params {
                    let name = p["name"].as_str().unwrap().trim().to_ascii_lowercase();
                    if !param_ok(&env, &name, &p["value"]) || !names.insert(name) {
                        return false;
                    }
                }
            }
            if !confidence_ok(&a["confidence"]) || !text_ok(&a["explanation"]) {
                return false;
            }
        }
        if purpose == Purpose::Morning && seen.len() != universe.len() {
            return false;
        }
    }
    if want_pos {
        let Some(list) = o["positions"].as_array() else {
            return false;
        };
        let mut seen = BTreeSet::new();
        for p in list {
            let Some(p) = p.as_object() else { return false };
            if !keys_exactly(p, &["symbol", "action", "confidence", "explanation"]) {
                return false;
            }
            let (Some(sym), Some(action)) = (p["symbol"].as_str(), p["action"].as_str()) else {
                return false;
            };
            if !p["confidence"].is_number() || !p["explanation"].is_string() {
                return false;
            }
            let sym = sym.trim().to_ascii_uppercase();
            if !held.contains(&sym.as_str()) || !seen.insert(sym) {
                return false;
            }
            if !["HOLD", "EXIT"].contains(&action.trim().to_ascii_uppercase().as_str()) {
                return false;
            }
            if !confidence_ok(&p["confidence"]) || !text_ok(&p["explanation"]) {
                return false;
            }
        }
        if matches!(purpose, Purpose::Morning | Purpose::HoldExit) && seen.len() != held.len() {
            return false;
        }
    }
    true
}

/// The strategy's own check on its own parameter type, from the JSON the assignment would be stored as.
fn the_strategy_accepts(a: &Assignment) -> Result<(), String> {
    fn check<S: TradingStrategy>(json: Value) -> Result<(), String> {
        let params: S::Params = serde_json::from_value(json).map_err(|e| e.to_string())?;
        S::validate(&params).map_err(|e| e.to_string())
    }
    let json = a.params_json();
    match a.strategy.map(|c| (c.code, c.version)) {
        Some(("ORB", 1)) => check::<Orb>(json),
        Some(("VWAP_RECLAIM", 1)) => check::<VwapReclaim>(json),
        Some(("TREND_PULLBACK", 1)) => check::<TrendPullback>(json),
        Some(("BREAKOUT_SWING", 1)) => check::<BreakoutSwing>(json),
        other => Err(format!("no such strategy {other:?}")),
    }
}

// ------------------------------------------------------------------ generators

fn nice_number() -> impl Strategy<Value = f64> {
    prop_oneof![
        6 => (-200i64..2_000).prop_map(|x| x as f64 / 100.0),
        2 => (0i64..40).prop_map(|x| x as f64),
        1 => (0i64..400).prop_map(|x| x as f64),
        1 => prop::sample::select(vec![0.0, 0.5, 2.0, 2.005, 3.004, 3.005, 4.005, 6.0, 12.5, 1e30]),
    ]
}

/// A value on the parameter's grid, or 0 where 0 is off: always valid.
fn on_grid(r: &ParamRange) -> BoxedStrategy<f64> {
    let (lo, hi, step) = (hundredths(r.min), hundredths(r.max), hundredths(r.step));
    let n = (hi - lo) / step;
    let grid = (0..=n as i64).prop_map(move |k| (lo + k as i128 * step) as f64 / 100.0);
    if r.zero_means_off {
        prop_oneof![9 => grid, 1 => Just(0.0)].boxed()
    } else {
        grid.boxed()
    }
}

/// A value near the grid: a cent or a fraction of one off, which may round back onto it.
fn near_grid(r: &ParamRange) -> BoxedStrategy<f64> {
    let nudge = prop::sample::select(vec![-0.01, 0.01, 0.004, -0.004, 0.005, -0.005, 0.0049]);
    (on_grid(r), nudge).prop_map(|(v, d)| v + d).boxed()
}

/// A grid point one or two steps past either end, or an end itself: valid only at the ends (and at 0 where 0 is off).
fn past_the_ends(r: &ParamRange) -> BoxedStrategy<f64> {
    let (lo, hi, step) = (hundredths(r.min), hundredths(r.max), hundredths(r.step));
    let points: Vec<f64> = [lo - 2 * step, lo - step, lo, hi, hi + step, hi + 2 * step]
        .into_iter()
        .map(|c| c as f64 / 100.0)
        .collect();
    prop::sample::select(points).boxed()
}

/// Distinct parameters of the strategy, mostly valid; sometimes a duplicate, one from another strategy, a value off
/// the grid, at an end or a step or two past one, or a string instead of a number.
fn params_for(code: &'static str) -> BoxedStrategy<Vec<Value>> {
    let Some(env) = envelope_of(code) else {
        return prop::collection::vec(
            (prop::sample::select(vec!["target_r", "foo"]), nice_number())
                .prop_map(|(n, v)| json!({ "name": n, "value": v })),
            0..3,
        )
        .boxed();
    };
    let max_pick = env.len().min(3);
    prop::sample::subsequence(env, 0..=max_pick)
        .prop_flat_map(|picked| {
            let values: Vec<BoxedStrategy<Value>> = picked
                .into_iter()
                .map(|r| {
                    let name = r.name;
                    prop_oneof![
                        19 => on_grid(&r).prop_map(move |v| json!({ "name": name, "value": v })),
                        2 => near_grid(&r).prop_map(move |v| json!({ "name": name, "value": v })),
                        1 => past_the_ends(&r).prop_map(move |v| json!({ "name": name, "value": v })),
                        1 => nice_number().prop_map(move |v| json!({ "name": name, "value": v })),
                        1 => Just(json!({ "name": name, "value": "2" })),
                    ]
                    .boxed()
                })
                .collect();
            let extra = prop_oneof![
                14 => Just(None),
                1 => (prop::sample::select(vec!["rsi2_max", "trail_atr", "foo", "Target_R", "RANGE_MINUTES", "DUP"]), nice_number())
                    .prop_map(|(n, v)| Some((n, v))),
            ];
            (values, extra)
        })
        .prop_map(|(mut list, extra)| {
            if let Some((name, value)) = extra {
                if name == "DUP" {
                    if let Some(first) = list.first().cloned() {
                        list.push(first);
                    }
                } else {
                    list.push(json!({ "name": name, "value": value }));
                }
            }
            list
        })
        .boxed()
}

fn confidence() -> impl Strategy<Value = Value> {
    prop_oneof![
        10 => (0i64..=1_000).prop_map(|x| json!(x as f64 / 1000.0)),
        1 => prop::sample::select(vec![json!(1.5), json!(-0.2), json!(1), json!(0), json!("high"), json!(null)]),
    ]
}

fn explanation() -> impl Strategy<Value = Value> {
    prop_oneof![
        18 => "[a-z0-9.%+][a-z0-9 .%+]{0,59}".prop_map(Value::from),
        1 => Just(json!("   ")),
        1 => Just(json!("x".repeat(500))),
    ]
}

fn assignment(symbol: BoxedStrategy<String>) -> BoxedStrategy<Value> {
    let codes = vec![
        "ORB_V1",
        "VWAP_RECLAIM_V1",
        "TREND_PULLBACK_V1",
        "BREAKOUT_SWING_V1",
        NO_TRADE,
    ];
    let code = prop_oneof![
        18 => prop::sample::select(codes),
        1 => Just("trend_pullback_v1"),
        1 => prop::sample::select(vec!["MOMENTUM_V9", "ORB", "ORB_V2"]),
    ];
    (symbol, code)
        .prop_flat_map(|(sym, code)| {
            let upper: &'static str = match code.to_ascii_uppercase().as_str() {
                "ORB_V1" => "ORB_V1",
                "VWAP_RECLAIM_V1" => "VWAP_RECLAIM_V1",
                "TREND_PULLBACK_V1" => "TREND_PULLBACK_V1",
                "BREAKOUT_SWING_V1" => "BREAKOUT_SWING_V1",
                "NO_TRADE" => NO_TRADE,
                _ => "UNKNOWN",
            };
            let params = if upper == NO_TRADE {
                prop_oneof![9 => Just(vec![]), 1 => Just(vec![json!({ "name": "target_r", "value": 2 })])].boxed()
            } else {
                params_for(upper)
            };
            (Just(sym), Just(code), params, confidence(), explanation(), 0u8..40)
        })
        .prop_map(|(sym, code, params, conf, expl, mutation)| {
            let mut o = json!({ "symbol": sym, "strategy": code, "params": params, "confidence": conf, "explanation": expl });
            match mutation {
                0 => {
                    o.as_object_mut().unwrap().remove("explanation");
                }
                1 => o["extra"] = json!(1),
                2 => o["params"] = json!({ "target_r": 2 }),
                _ => {}
            }
            o
        })
        .boxed()
}

fn position(symbol: BoxedStrategy<String>) -> BoxedStrategy<Value> {
    let action = prop_oneof![9 => prop::sample::select(vec!["HOLD", "EXIT"]), 1 => prop::sample::select(vec!["hold", "SELL", "Exit"])];
    (symbol, action, confidence(), explanation(), 0u8..40)
        .prop_map(|(sym, action, conf, expl, mutation)| {
            let mut o =
                json!({ "symbol": sym, "action": action, "confidence": conf, "explanation": expl });
            if mutation == 0 {
                o.as_object_mut().unwrap().remove("confidence");
            }
            o
        })
        .boxed()
}

fn any_symbol(
    base: &'static [&'static str],
    strangers: &'static [&'static str],
) -> BoxedStrategy<String> {
    prop_oneof![
        12 => prop::sample::select(base.to_vec()).prop_map(String::from),
        1 => prop::sample::select(base.to_vec()).prop_map(|s| format!(" {} ", s.to_ascii_lowercase())),
        1 => prop::sample::select(strangers.to_vec()).prop_map(String::from),
    ]
    .boxed()
}

#[derive(Debug, Clone)]
struct Case {
    purpose: Purpose,
    universe: Vec<&'static str>,
    held: Vec<&'static str>,
    answer: Value,
}

fn case() -> impl Strategy<Value = Case> {
    let purpose = prop::sample::select(vec![
        Purpose::Morning,
        Purpose::Hourly,
        Purpose::Event,
        Purpose::HoldExit,
    ]);
    let universe = prop_oneof![9 => Just(UNIVERSE.to_vec()), 1 => Just(vec![])];
    let held = prop_oneof![4 => Just(HELD.to_vec()), 1 => Just(vec![])];
    (purpose, universe, held, any::<bool>(), 0u8..30)
        .prop_flat_map(|(purpose, universe, held, complete, field_mutation)| {
            let a_sym = any_symbol(&UNIVERSE, &["ZZZZ", "TSLA", ""]);
            let p_sym = any_symbol(&HELD, &["AAPL", "XOM"]);
            let assignments: BoxedStrategy<Vec<Value>> = if complete {
                // One item per approved stock, so morning answers can pass.
                prop::collection::vec(assignment(Just(String::new()).boxed()), UNIVERSE.len())
                    .prop_map(|mut items| {
                        for (item, sym) in items.iter_mut().zip(UNIVERSE) {
                            item["symbol"] = json!(sym);
                        }
                        items
                    })
                    .boxed()
            } else {
                prop::collection::vec(assignment(a_sym), 0..5).boxed()
            };
            let positions: BoxedStrategy<Vec<Value>> = if complete {
                prop::collection::vec(position(Just(String::new()).boxed()), HELD.len())
                    .prop_map(|mut items| {
                        for (item, sym) in items.iter_mut().zip(HELD) {
                            item["symbol"] = json!(sym);
                        }
                        items
                    })
                    .boxed()
            } else {
                prop::collection::vec(position(p_sym), 0..4).boxed()
            };
            (
                Just(purpose),
                Just(universe),
                Just(held),
                assignments,
                positions,
                Just(field_mutation),
            )
        })
        .prop_map(
            |(purpose, universe, held, assignments, positions, field_mutation)| {
                let mut answer = json!({ "summary": "Index futures firm." });
                let want_assign = purpose != Purpose::HoldExit && !universe.is_empty();
                let want_pos = !held.is_empty();
                // Mostly the right lists; sometimes one missing, one too many, or one that is null.
                if want_assign != (field_mutation == 0) {
                    answer["assignments"] = json!(assignments);
                }
                if want_pos != (field_mutation == 1) {
                    answer["positions"] = json!(positions);
                }
                match field_mutation {
                    2 => answer["reasoning"] = json!("step 1"),
                    3 => answer["summary"] = json!(42),
                    4 if want_assign => answer["assignments"] = Value::Null,
                    _ => {}
                }
                Case {
                    purpose,
                    universe,
                    held,
                    answer,
                }
            },
        )
}

/// Letter case as the schema has it; the validator takes any case (Anthropic doesn't guarantee enum casing).
fn case_normalised(answer: &Value) -> Value {
    let mut a = answer.clone();
    if let Some(list) = a.get_mut("assignments").and_then(Value::as_array_mut) {
        for item in list {
            for k in ["symbol", "strategy"] {
                let s = item[k].as_str().unwrap().trim().to_ascii_uppercase();
                item[k] = json!(s);
            }
            for p in item["params"].as_array_mut().unwrap() {
                let s = p["name"].as_str().unwrap().trim().to_ascii_lowercase();
                p["name"] = json!(s);
            }
        }
    }
    if let Some(list) = a.get_mut("positions").and_then(Value::as_array_mut) {
        for item in list {
            for k in ["symbol", "action"] {
                let s = item[k].as_str().unwrap().trim().to_ascii_uppercase();
                item[k] = json!(s);
            }
        }
    }
    a
}

#[test]
fn ten_thousand_random_answers_never_break_the_rules() {
    let cat = Catalogue::every();
    let (accepted, schema_rejected, envelope_rejected, assignments_applied, changed) = (
        Cell::new(0u32),
        Cell::new(0u32),
        Cell::new(0u32),
        Cell::new(0u32),
        Cell::new(0u32),
    );
    let mut runner = TestRunner::new_with_rng(
        Config {
            cases: 10_000,
            failure_persistence: None,
            ..Config::default()
        },
        TestRng::deterministic_rng(RngAlgorithm::ChaCha),
    );
    runner
        .run(&case(), |c| {
            let universe: Vec<String> = c.universe.iter().map(|s| s.to_string()).collect();
            let held: Vec<String> = c.held.iter().map(|s| s.to_string()).collect();
            let cx = Context {
                purpose: c.purpose,
                catalogue: &cat,
                universe: &universe,
                held: &held,
            };
            let text = serde_json::to_string(&c.answer).unwrap();
            let result = validate(&text, &cx);
            let expected = oracle(&c.answer, c.purpose, &c.universe, &c.held);
            prop_assert_eq!(
                result.is_ok(),
                expected,
                "the validator and the checker disagree on {} ({:?}): {:?}",
                text,
                c.purpose,
                result
            );
            match result {
                Ok(d) => {
                    accepted.set(accepted.get() + 1);
                    for a in &d.assignments {
                        // 2. On today's list, from the catalogue, with every parameter.
                        prop_assert!(universe.contains(&a.symbol));
                        prop_assert!(a.confidence >= rust_decimal::Decimal::ZERO);
                        prop_assert!(a.confidence <= rust_decimal::Decimal::ONE);
                        match a.strategy {
                            None => prop_assert!(a.params.is_empty()),
                            Some(chosen) => {
                                assignments_applied.set(assignments_applied.get() + 1);
                                let env =
                                    envelope_of(&format!("{}_V{}", chosen.code, chosen.version))
                                        .unwrap();
                                if env.iter().any(|r| a.params[r.name] != r.default) {
                                    changed.set(changed.get() + 1);
                                }
                                let names: Vec<&str> = a.params.keys().copied().collect();
                                let mut want: Vec<&str> = env.iter().map(|r| r.name).collect();
                                want.sort_unstable();
                                prop_assert_eq!(names, want);
                                // 3. The strategy's own checks.
                                for r in &env {
                                    prop_assert!(
                                        r.check(a.params[r.name]).is_ok(),
                                        "{:?} {} = {}",
                                        chosen,
                                        r.name,
                                        a.params[r.name]
                                    );
                                }
                                if let Err(e) = the_strategy_accepts(a) {
                                    prop_assert!(
                                        false,
                                        "{:?} refuses {:?}: {}",
                                        chosen,
                                        a.params_json(),
                                        e
                                    );
                                }
                            }
                        }
                    }
                    for p in &d.positions {
                        prop_assert!(held.contains(&p.symbol));
                    }
                    // 4. What is accepted matches the schema that is sent.
                    let schema =
                        answer_schema(&cat, &universe, &held, c.purpose == Purpose::HoldExit)
                            .to_value();
                    let validator = jsonschema::validator_for(&schema).unwrap();
                    prop_assert!(
                        validator.is_valid(&case_normalised(&c.answer)),
                        "the schema refuses an accepted answer: {}",
                        text
                    );
                }
                Err(Rejection::Schema(_)) => schema_rejected.set(schema_rejected.get() + 1),
                Err(Rejection::Envelope(v)) => {
                    prop_assert!(!v.is_empty());
                    envelope_rejected.set(envelope_rejected.get() + 1)
                }
            }
            Ok(())
        })
        .unwrap();
    let (a, s, e) = (
        accepted.get(),
        schema_rejected.get(),
        envelope_rejected.get(),
    );
    println!(
        "accepted {a} ({} strategy assignments, {} with changed parameters), rejected for shape {s}, rejected for rules {e}",
        assignments_applied.get(),
        changed.get()
    );
    assert_eq!(a + s + e, 10_000);
    assert!(
        a >= 1_000 && s >= 1_000 && e >= 1_000,
        "every outcome must be well represented: {a} {s} {e}"
    );
    // The run is the same every time (a fixed seed), so these are floors under what it does, not chances.
    assert!(
        assignments_applied.get() >= 1_000,
        "{}",
        assignments_applied.get()
    );
    assert!(changed.get() >= 500, "{}", changed.get());
}

#[test]
fn every_schema_sent_is_valid_json_schema() {
    let cat = Catalogue::every();
    let u: Vec<String> = UNIVERSE.iter().map(|s| s.to_string()).collect();
    let h: Vec<String> = HELD.iter().map(|s| s.to_string()).collect();
    for schema in [
        answer_schema(&cat, &u, &h, false),
        answer_schema(&cat, &u, &[], false),
        answer_schema(&cat, &[], &h, true),
        ai::schema::review_schema(&cat),
    ] {
        assert!(jsonschema::meta::is_valid(&schema.to_value()));
    }
}

#[test]
fn the_checker_is_not_vacuous() {
    // The independent checker must refuse what the rules refuse, or agreement proves nothing.
    let ok = json!({ "summary": "s", "assignments": [
        { "symbol": "AAPL", "strategy": "ORB_V1", "params": [{ "name": "target_r", "value": 2.5 }], "confidence": 0.5, "explanation": "y" }
    ] });
    assert!(oracle(&ok, Purpose::Hourly, &UNIVERSE, &[]));
    for (name, value) in [
        ("target_r", json!(2.6)),
        ("target_r", json!(4.5)),
        ("range_minutes", json!(12)),
        ("range_minutes", json!(10.5)),
        ("rsi2_max", json!(5)),
    ] {
        let mut bad = ok.clone();
        bad["assignments"][0]["params"][0] = json!({ "name": name, "value": value });
        assert!(
            !oracle(&bad, Purpose::Hourly, &UNIVERSE, &[]),
            "{name} = {value}"
        );
    }
    let mut zero = ok.clone();
    zero["assignments"][0]["strategy"] = json!("BREAKOUT_SWING_V1");
    zero["assignments"][0]["params"][0] = json!({ "name": "target_r", "value": 0 });
    assert!(
        oracle(&zero, Purpose::Hourly, &UNIVERSE, &[]),
        "0 is no target"
    );
}
