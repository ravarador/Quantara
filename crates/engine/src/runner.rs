//! A strategy chosen for a stock, with its parameters and its state, behind one interface (Doc 5, 5.7), so the
//! engine can hold any version in the catalogue the same way.

use domain::{Backdrop, Bar, Features, Horizon, PositionView, Signal, Strategy};
use rust_decimal::Decimal;
use std::collections::BTreeMap;
use strategy::{BreakoutSwing, NoTrade, Orb, TrendPullback, TrendPullbackV2, VwapReclaim};

/// What a strategy wants once a bar has closed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Wants {
    pub signals: Vec<Signal>,
    /// An entry it had on this bar that the day's backdrop doesn't allow, and why. The strategy goes on as if the bar
    /// had brought nothing, so the entry can still come today, should a figure that wasn't known come in.
    pub held_back: Option<(Signal, String)>,
}

pub trait Step: Send + Sync {
    fn code(&self) -> &'static str;
    fn version(&self) -> u32;
    fn horizon(&self) -> Horizon;
    /// Its own stop and last day do all its selling ([`Strategy::OWN_EXITS`]).
    fn own_exits(&self) -> bool;
    /// The parameters as `ai.DecisionItem` keeps them.
    fn params_json(&self) -> String;
    fn step(
        &mut self,
        bar: &Bar,
        f: &Features,
        position: Option<&PositionView>,
        backdrop: &Backdrop,
    ) -> Wants;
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
    fn own_exits(&self) -> bool {
        S::OWN_EXITS
    }
    fn params_json(&self) -> String {
        serde_json::to_string(&self.params).expect("parameters serialize")
    }
    fn step(
        &mut self,
        bar: &Bar,
        f: &Features,
        position: Option<&PositionView>,
        backdrop: &Backdrop,
    ) -> Wants {
        let (state, signals) = S::on_bar(&self.params, &self.state, bar, f, position);
        let entry = signals.iter().find(|g| matches!(g, Signal::Enter { .. }));
        if let Some(entry) = entry
            && let Err(why) = S::may_enter(&self.params, backdrop)
        {
            return Wants {
                held_back: Some((entry.clone(), why)),
                ..Wants::default()
            };
        }
        self.state = state;
        Wants {
            signals,
            held_back: None,
        }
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

/// The strategy version with this code, its defaults overridden by `params`. The AI's answer has been checked against
/// the envelopes already; the strategy's own check runs again here, so nothing outside its rules is ever run.
pub fn runner(
    code: &str,
    version: u32,
    params: &BTreeMap<&'static str, Decimal>,
) -> Result<Box<dyn Step>, String> {
    match (code, version) {
        (Orb::CODE, Orb::VERSION) => make::<Orb>(params),
        (VwapReclaim::CODE, VwapReclaim::VERSION) => make::<VwapReclaim>(params),
        (TrendPullback::CODE, TrendPullback::VERSION) => make::<TrendPullback>(params),
        (TrendPullbackV2::CODE, TrendPullbackV2::VERSION) => make::<TrendPullbackV2>(params),
        (BreakoutSwing::CODE, BreakoutSwing::VERSION) => make::<BreakoutSwing>(params),
        (NoTrade::CODE, NoTrade::VERSION) => make::<NoTrade>(params),
        _ => Err(format!("no strategy {code} v{version}")),
    }
}

/// No new entries in a stock: the strategy that never signals.
pub fn no_trade() -> Box<dyn Step> {
    Box::new(Run::<NoTrade> {
        params: NoTrade::default_params(),
        state: Default::default(),
    })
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

/// The strategy version with this code and exactly the parameters [`Step::params_json`] gave, for a position taken
/// back at a start. Its state begins again: what it had learned from the session's bars so far is not kept.
pub fn runner_from_json(
    code: &str,
    version: u32,
    params_json: &str,
) -> Result<Box<dyn Step>, String> {
    match (code, version) {
        (Orb::CODE, Orb::VERSION) => remake::<Orb>(params_json),
        (VwapReclaim::CODE, VwapReclaim::VERSION) => remake::<VwapReclaim>(params_json),
        (TrendPullback::CODE, TrendPullback::VERSION) => remake::<TrendPullback>(params_json),
        (TrendPullbackV2::CODE, TrendPullbackV2::VERSION) => remake::<TrendPullbackV2>(params_json),
        (BreakoutSwing::CODE, BreakoutSwing::VERSION) => remake::<BreakoutSwing>(params_json),
        (NoTrade::CODE, NoTrade::VERSION) => remake::<NoTrade>(params_json),
        _ => Err(format!("no strategy {code} v{version}")),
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
    fn every_version_in_the_catalogue_runs_with_its_defaults() {
        for info in strategy::catalogue() {
            let r = runner(info.code, info.version, &BTreeMap::new()).unwrap();
            assert_eq!(
                (r.code(), r.version(), r.horizon(), r.own_exits()),
                (info.code, info.version, info.horizon, info.own_exits)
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
        let r = runner("ORB", 1, &p).unwrap();
        let v: serde_json::Value = serde_json::from_str(&r.params_json()).unwrap();
        assert_eq!(v["target_r"], "2.5");
        p.insert("nonsense", Decimal::ONE);
        assert!(
            runner("ORB", 1, &p)
                .err()
                .unwrap()
                .contains("no parameter nonsense")
        );
        let mut far = BTreeMap::new();
        far.insert("target_r", Decimal::from(99));
        assert!(runner("ORB", 1, &far).is_err(), "outside the envelope");
        let no = |code, version| runner(code, version, &BTreeMap::new()).err().unwrap();
        assert_eq!(no("MOMENTUM", 1), "no strategy MOMENTUM v1");
        assert_eq!(no("TREND_PULLBACK", 3), "no strategy TREND_PULLBACK v3");
        assert_eq!(no_trade().code(), "NO_TRADE");
    }

    #[test]
    fn an_entry_the_backdrop_doesnt_allow_is_held_back_and_can_still_come_that_day() {
        let d = |s: &str| s.parse::<Decimal>().unwrap();
        let mut r = runner("TREND_PULLBACK", 2, &BTreeMap::new()).unwrap();
        let bar = Bar {
            symbol: domain::Symbol::new("AAPL").unwrap(),
            start: "2026-12-01T15:01:00Z".parse().unwrap(),
            seconds: 60,
            open: d("111"),
            high: d("111"),
            low: d("111"),
            close: d("111"),
            volume: d("1000"),
            label: domain::PriceLabel::Simulated,
        };
        let f = |minute| Features {
            minute,
            prev_close: Some(d("101")),
            sma20: Some(d("101")),
            sma50: Some(d("100")),
            rsi2: Some(d("5")),
            atr14: Some(d("2")),
            vwap: Some(d("110")),
            ..Features::default()
        };
        let backdrop = |strength: Option<&str>| Backdrop {
            strength: strength.map(d),
            market_up: Some(true),
        };
        let entry = Signal::Enter {
            stop: d("105.00"),
            target: None,
            reason: "STRONG_PULLBACK",
        };
        assert_eq!(
            r.step(&bar, &f(32), None, &backdrop(None)),
            Wants {
                signals: vec![],
                held_back: Some((entry.clone(), "its strength isn't known today".into()))
            }
        );
        let taken = Wants {
            signals: vec![entry],
            held_back: None,
        };
        assert_eq!(r.step(&bar, &f(33), None, &backdrop(Some("95"))), taken);
        // Taken now, so not again today, whatever the backdrop says.
        assert_eq!(
            r.step(&bar, &f(34), None, &backdrop(Some("95"))),
            Wants::default()
        );
        assert_eq!(
            r.step(&bar, &f(35), None, &backdrop(None)),
            Wants::default()
        );
        // Version 1 asks nothing of the backdrop.
        let mut v1 = runner("TREND_PULLBACK", 1, &BTreeMap::new()).unwrap();
        let w = v1.step(&bar, &f(32), None, &Backdrop::default());
        assert_eq!((w.signals.len(), w.held_back), (1, None));
    }

    #[test]
    fn a_runner_is_made_again_from_its_own_parameters() {
        let mut p = BTreeMap::new();
        p.insert("target_r", Decimal::new(25, 1));
        let r = runner("ORB", 1, &p).unwrap();
        let again = runner_from_json(r.code(), r.version(), &r.params_json()).unwrap();
        assert_eq!(
            (again.code(), again.version(), again.params_json()),
            (r.code(), r.version(), r.params_json())
        );
        assert!(runner_from_json("ORB", 1, "{}").is_err());
        assert!(runner_from_json("MOMENTUM", 1, &r.params_json()).is_err());
        // One version's parameters are never read as another's.
        let v2 = runner("TREND_PULLBACK", 2, &BTreeMap::new()).unwrap();
        let again = runner_from_json("TREND_PULLBACK", 2, &v2.params_json()).unwrap();
        assert_eq!(
            (again.version(), again.params_json()),
            (2, v2.params_json())
        );
        assert!(runner_from_json("TREND_PULLBACK", 1, &v2.params_json()).is_err());
    }

    #[test]
    fn only_multi_day_strategies_have_a_holding_limit_of_their_own() {
        for info in strategy::catalogue() {
            let r = runner(info.code, info.version, &BTreeMap::new()).unwrap();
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
