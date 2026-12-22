//! Each strategy's parameters: the defaults are the envelope's, every value inside the envelope is accepted and
//! anything outside it, or off its grid, is refused, on both sides of each end.
use domain::Strategy;
use rust_decimal::Decimal;
use serde_json::Value;
use std::collections::BTreeSet;
use strategy::*;

fn with<S: Strategy>(name: &str, value: Decimal) -> Result<S::Params, serde_json::Error> {
    let mut v = serde_json::to_value(S::default_params()).unwrap();
    v[name] = Value::String(value.to_string());
    serde_json::from_value(v)
}

fn accepted<S: Strategy>(name: &str, value: Decimal) -> bool {
    S::validate(&with::<S>(name, value).unwrap()).is_ok()
}

fn check<S: Strategy>() -> usize {
    let envelope = S::envelope();
    let defaults = serde_json::to_value(S::default_params()).unwrap();
    let obj = defaults.as_object().unwrap();
    let names: BTreeSet<&str> = envelope.iter().map(|r| r.name).collect();
    assert_eq!(names.len(), envelope.len(), "{}: a name twice", S::CODE);
    assert_eq!(
        names,
        obj.keys().map(|k| k.as_str()).collect(),
        "{}: parameters and envelope differ",
        S::CODE
    );
    assert!(S::validate(&S::default_params()).is_ok(), "{}", S::CODE);
    let mut checked = 0;
    for r in &envelope {
        let default: Decimal = obj[r.name].as_str().unwrap().parse().unwrap();
        assert_eq!(default, r.default, "{} {}", S::CODE, r.name);
        assert!(
            r.min < r.max && r.step > Decimal::ZERO,
            "{} {}",
            S::CODE,
            r.name
        );
        assert!(
            accepted::<S>(r.name, r.min),
            "{} {} at its minimum",
            S::CODE,
            r.name
        );
        assert!(
            accepted::<S>(r.name, r.max),
            "{} {} at its maximum",
            S::CODE,
            r.name
        );
        assert!(
            !accepted::<S>(r.name, r.max + r.step),
            "{} {} a step above",
            S::CODE,
            r.name
        );
        let below = r.min - r.step;
        assert_eq!(
            accepted::<S>(r.name, below),
            r.zero_means_off && below.is_zero(),
            "{} {} a step below",
            S::CODE,
            r.name
        );
        assert!(
            !accepted::<S>(r.name, r.min + r.step / Decimal::TWO),
            "{} {} off the grid",
            S::CODE,
            r.name
        );
        assert_eq!(
            accepted::<S>(r.name, Decimal::ZERO),
            r.zero_means_off || r.min.is_zero(),
            "{} {} at 0",
            S::CODE,
            r.name
        );
        checked += 1;
    }
    // A name the strategy doesn't have, or a missing one, doesn't even parse.
    let mut extra = defaults.clone();
    extra["surprise"] = Value::String("1".into());
    assert!(
        serde_json::from_value::<S::Params>(extra).is_err(),
        "{}",
        S::CODE
    );
    if let Some(first) = envelope.first() {
        let mut missing = defaults.clone();
        missing.as_object_mut().unwrap().remove(first.name);
        assert!(
            serde_json::from_value::<S::Params>(missing).is_err(),
            "{}",
            S::CODE
        );
    }
    checked
}

#[test]
fn every_parameter_of_every_strategy_on_both_sides_of_its_range() {
    let n = check::<Orb>()
        + check::<VwapReclaim>()
        + check::<TrendPullback>()
        + check::<TrendPullbackV2>()
        + check::<BreakoutSwing>()
        + check::<NoTrade>();
    assert_eq!(n, 6 + 6 + 5 + 5 + 7);
}

#[test]
fn the_envelopes_say_what_doc_5_says() {
    let d = |s: &str| s.parse::<Decimal>().unwrap();
    // Doc 5, 5.7's ranges and defaults; deadlines as minutes after 9:30.
    let ranges =
        |e: Vec<domain::ParamRange>| -> Vec<(&'static str, Decimal, Decimal, Decimal, bool)> {
            e.into_iter()
                .map(|r| (r.name, r.min, r.max, r.default, r.zero_means_off))
                .collect()
        };
    assert_eq!(
        ranges(Orb::envelope()),
        [
            ("range_minutes", d("5"), d("30"), d("15"), false),
            ("rel_volume", d("1.0"), d("3.0"), d("1.5"), false),
            ("deadline_minute", d("30"), d("270"), d("120"), false),
            ("stop_at_mid", d("0"), d("1"), d("0"), false),
            ("max_stop_pct", d("0.3"), d("3.0"), d("1.5"), false),
            ("target_r", d("1"), d("4"), d("2"), false),
        ]
    );
    assert_eq!(
        ranges(VwapReclaim::envelope()),
        [
            ("min_minutes_below", d("5"), d("60"), d("15"), false),
            ("rel_volume", d("1.0"), d("3.0"), d("1.2"), false),
            ("lookback_bars", d("5"), d("30"), d("10"), false),
            ("max_stop_pct", d("0.3"), d("3.0"), d("1.0"), false),
            ("target_r", d("1"), d("3"), d("1.5"), false),
            ("deadline_minute", d("90"), d("330"), d("300"), false),
        ]
    );
    assert_eq!(
        ranges(TrendPullback::envelope()),
        [
            ("rsi2_max", d("2"), d("30"), d("10"), false),
            ("atr_mult", d("1.0"), d("3.0"), d("1.5"), false),
            ("target_r", d("1"), d("4"), d("2"), false),
            ("breakeven_r", d("0.5"), d("2"), d("1"), true),
            ("max_days", d("1"), d("10"), d("5"), false),
        ]
    );
    // Close to the settings the history test tried: a hold cut short, or a stop much nearer, lost most of the gain.
    assert_eq!(
        ranges(TrendPullbackV2::envelope()),
        [
            ("rsi2_max", d("3"), d("15"), d("10"), false),
            ("strength_min", d("70"), d("90"), d("80"), false),
            ("atr_mult", d("2.5"), d("4"), d("3"), false),
            ("trail_atr", d("2.5"), d("4"), d("3"), false),
            ("max_days", d("30"), d("60"), d("60"), false),
        ]
    );
    assert_eq!(
        ranges(BreakoutSwing::envelope()),
        [
            ("near_high_pct", d("0.5"), d("5"), d("2"), false),
            ("rel_volume", d("1.0"), d("3.0"), d("1.5"), false),
            ("atr_mult", d("0.5"), d("2.0"), d("1.0"), false),
            ("trail_atr", d("1.5"), d("4"), d("2.5"), false),
            ("target_r", d("2"), d("6"), d("3"), true),
            ("max_days", d("1"), d("10"), d("5"), false),
            ("deadline_minute", d("30"), d("360"), d("330"), false),
        ]
    );
    assert!(NoTrade::envelope().is_empty());
}
