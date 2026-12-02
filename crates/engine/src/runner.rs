//! A strategy chosen for a stock, with its parameters and its state, behind one interface (Doc 5, 5.7), so the
//! engine can hold any of the catalogue's strategies the same way.

use domain::{Bar, Features, Horizon, PositionView, Signal, Strategy};
use rust_decimal::Decimal;
use std::collections::BTreeMap;
use strategy::{BreakoutSwing, NoTrade, Orb, TrendPullback, VwapReclaim};

pub trait Step: Send + Sync {
    fn code(&self) -> &'static str;
    fn version(&self) -> u32;
    fn horizon(&self) -> Horizon;
    /// The parameters as `ai.DecisionItem` keeps them.
    fn params_json(&self) -> String;
    fn step(&mut self, bar: &Bar, f: &Features, position: Option<&PositionView>) -> Vec<Signal>;
}

struct Run<S: Strategy> {
    params: S::Params,
    state: S::State,
}

impl<S: Strategy> Step for Run<S> {
    fn code(&self) -> &'static str {
        S::CODE
    }
    fn version(&self) -> u32 {
        S::VERSION
    }
    fn horizon(&self) -> Horizon {
        S::HORIZON
    }
    fn params_json(&self) -> String {
        serde_json::to_string(&self.params).expect("parameters serialize")
    }
    fn step(&mut self, bar: &Bar, f: &Features, position: Option<&PositionView>) -> Vec<Signal> {
        let (state, signals) = S::on_bar(&self.params, &self.state, bar, f, position);
        self.state = state;
        signals
    }
}

fn make<S: Strategy>(params: &BTreeMap<&'static str, Decimal>) -> Result<Box<dyn Step>, String> {
    let mut v = serde_json::to_value(S::default_params()).map_err(|e| e.to_string())?;
    let obj = v
        .as_object_mut()
        .ok_or_else(|| format!("{} parameters are not an object", S::CODE))?;
    for (name, value) in params {
        if !obj.contains_key(*name) {
            return Err(format!("{} has no parameter {name}", S::CODE));
        }
        obj.insert(
            (*name).to_string(),
            serde_json::Value::String(value.to_string()),
        );
    }
    let p: S::Params = serde_json::from_value(v).map_err(|e| format!("{}: {e}", S::CODE))?;
    S::validate(&p).map_err(|e| format!("{}: {e}", S::CODE))?;
    Ok(Box::new(Run::<S> {
        params: p,
        state: S::State::default(),
    }))
}

/// The strategy with this code, its defaults overridden by `params`. The AI's answer has been checked against the
/// envelopes already; the strategy's own check runs again here, so nothing outside its rules is ever run.
pub fn runner(
    code: &str,
    params: &BTreeMap<&'static str, Decimal>,
) -> Result<Box<dyn Step>, String> {
    match code {
        Orb::CODE => make::<Orb>(params),
        VwapReclaim::CODE => make::<VwapReclaim>(params),
        TrendPullback::CODE => make::<TrendPullback>(params),
        BreakoutSwing::CODE => make::<BreakoutSwing>(params),
        NoTrade::CODE => make::<NoTrade>(params),
        other => Err(format!("no strategy {other}")),
    }
}

fn remake<S: Strategy>(params_json: &str) -> Result<Box<dyn Step>, String> {
    let p: S::Params =
        serde_json::from_str(params_json).map_err(|e| format!("{}: {e}", S::CODE))?;
    S::validate(&p).map_err(|e| format!("{}: {e}", S::CODE))?;
    Ok(Box::new(Run::<S> {
        params: p,
        state: S::State::default(),
    }))
}

/// The strategy with this code and exactly the parameters [`Step::params_json`] gave, for a position taken back at
/// a start. Its state begins again: what it had learned from the session's bars so far is not kept.
pub fn runner_from_json(code: &str, params_json: &str) -> Result<Box<dyn Step>, String> {
    match code {
        Orb::CODE => remake::<Orb>(params_json),
        VwapReclaim::CODE => remake::<VwapReclaim>(params_json),
        TrendPullback::CODE => remake::<TrendPullback>(params_json),
        BreakoutSwing::CODE => remake::<BreakoutSwing>(params_json),
        NoTrade::CODE => remake::<NoTrade>(params_json),
        other => Err(format!("no strategy {other}")),
    }
}

/// The days a strategy may hold a position, from its own parameters, against the holding-days limit: a multi-day
/// strategy whose time stop is beyond the limit would be cut short by the limit every time (Stage 5, B23's note).
pub fn max_days(step: &dyn Step) -> Option<u32> {
    let v: serde_json::Value = serde_json::from_str(&step.params_json()).ok()?;
    let n: Decimal = match v.get("max_days")? {
        serde_json::Value::String(s) => s.parse().ok()?,
        other => other.to_string().parse().ok()?,
    };
    if !n.fract().is_zero() {
        return None;
    }
    n.trunc().normalize().to_string().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_catalogue_strategy_runs_with_its_defaults() {
        for info in strategy::catalogue() {
            let r = runner(info.code, &BTreeMap::new()).unwrap();
            assert_eq!(
                (r.code(), r.version(), r.horizon()),
                (info.code, info.version, info.horizon)
            );
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&r.params_json()).unwrap(),
                info.default_params
            );
        }
    }

    #[test]
    fn parameters_override_the_defaults_and_bad_ones_are_refused() {
        let mut p = BTreeMap::new();
        p.insert("target_r", Decimal::new(25, 1));
        let r = runner("ORB", &p).unwrap();
        let v: serde_json::Value = serde_json::from_str(&r.params_json()).unwrap();
        assert_eq!(v["target_r"], "2.5");
        p.insert("nonsense", Decimal::ONE);
        assert!(
            runner("ORB", &p)
                .err()
                .unwrap()
                .contains("no parameter nonsense")
        );
        let mut far = BTreeMap::new();
        far.insert("target_r", Decimal::from(99));
        assert!(runner("ORB", &far).is_err(), "outside the envelope");
        assert!(runner("MOMENTUM", &BTreeMap::new()).is_err());
    }

    #[test]
    fn a_runner_is_made_again_from_its_own_parameters() {
        let mut p = BTreeMap::new();
        p.insert("target_r", Decimal::new(25, 1));
        let r = runner("ORB", &p).unwrap();
        let again = runner_from_json(r.code(), &r.params_json()).unwrap();
        assert_eq!(
            (again.code(), again.params_json()),
            (r.code(), r.params_json())
        );
        assert!(runner_from_json("ORB", "{}").is_err());
        assert!(runner_from_json("MOMENTUM", &r.params_json()).is_err());
    }

    #[test]
    fn only_multi_day_strategies_have_a_holding_limit_of_their_own() {
        for info in strategy::catalogue() {
            let r = runner(info.code, &BTreeMap::new()).unwrap();
            let days = max_days(r.as_ref());
            assert_eq!(
                days.is_some(),
                info.horizon == Horizon::MultiDay,
                "{}",
                info.code
            );
        }
    }
}
