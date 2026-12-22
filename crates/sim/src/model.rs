//! The simulator's settings as one model, and the version its fills are written down under (Doc 9, 9.10).
//!
//! The settings you tune from the calibration report are the fill model's four ([`Params`]: arrival, stop, impact
//! and queue) and the regulatory fee rates ([`RegFees`]), which change during the year. Beside them is the price
//! plan your IBKR account is on ([`Plan`]). The plans' own prices and the automatic conversion's cost are published
//! prices, not tuned, so they stay built in.
//!
//! The built-in defaults are version `sim-2`. `sim-1` is the same settings on IBKR's Fixed plan: the only plan there
//! was, and the version every fill was written under, before the plan could be picked. Any other set of values is
//! `sim-` and eight hex digits of a hash of the values, so the same values always give the same version, and saving
//! them again starts no new one.

use crate::costs::{Plan, RegFees};
use crate::engine::Params;
use rust_decimal::Decimal;

/// The version of the built-in defaults.
pub const DEFAULT_VERSION: &str = "sim-2";
/// The version of the built-in defaults on IBKR's Fixed plan.
pub const FIXED_VERSION: &str = "sim-1";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Model {
    pub params: Params,
    pub reg: RegFees,
    pub plan: Plan,
}

/// The highest value each setting takes. Each is far above anything IBKR's pages or a calibration report could
/// suggest, so a typing slip is caught and a real value never is.
pub const MAX_LATENCY_MS: i64 = 10_000;
pub const MAX_IMPACT_TICKS: u32 = 20;
pub const MAX_SEC_RATE: Decimal = Decimal::from_parts(1, 0, 0, false, 3);
pub const MAX_PER_SHARE: Decimal = Decimal::from_parts(1, 0, 0, false, 2);
pub const MAX_TAF: Decimal = Decimal::from_parts(100, 0, 0, false, 0);

impl Model {
    /// The model's version, for `trd.Execution.SimModelVersion` and `trd.SimShadow`: 16 characters at most.
    pub fn version(&self) -> String {
        let built_in = Model::default();
        if self.params == built_in.params && self.reg == built_in.reg {
            return match self.plan {
                Plan::Fixed => FIXED_VERSION,
                Plan::Tiered => DEFAULT_VERSION,
            }
            .to_string();
        }
        format!("sim-{:08x}", fnv1a(self.canonical().as_bytes()) as u32)
    }

    /// The values in one fixed order and form, with each decimal normalized, so equal models read the same. The
    /// plan is named only when it isn't Fixed, so settings saved before there was a choice keep their version.
    fn canonical(&self) -> String {
        let p = &self.params;
        let r = &self.reg;
        format!(
            "arrival={};stop={};impact={};queue={};tick={};sec={};taf={};taf_max={};cat={}{}",
            p.arrival_ms,
            p.stop_ms,
            p.impact_ticks,
            p.queue_fraction.normalize(),
            p.tick.normalize(),
            r.sec_rate.normalize(),
            r.taf_per_share.normalize(),
            r.taf_max
                .map_or("none".to_string(), |m| m.normalize().to_string()),
            r.cat_per_share.normalize(),
            match self.plan {
                Plan::Fixed => "",
                Plan::Tiered => ";plan=TIERED",
            },
        )
    }

    /// What is out of range, by setting, in words; empty when the model can be used.
    pub fn problems(&self) -> Vec<(&'static str, String)> {
        let mut out = Vec::new();
        let p = &self.params;
        let r = &self.reg;
        for (name, v) in [("arrivalMs", p.arrival_ms), ("stopMs", p.stop_ms)] {
            if !(0..=MAX_LATENCY_MS).contains(&v) {
                out.push((name, format!("must be 0 to {MAX_LATENCY_MS} milliseconds")));
            }
        }
        if p.impact_ticks > MAX_IMPACT_TICKS {
            out.push((
                "impactTicks",
                format!("must be 0 to {MAX_IMPACT_TICKS} ticks"),
            ));
        }
        if p.queue_fraction < Decimal::ZERO || p.queue_fraction > Decimal::ONE {
            out.push(("queueFraction", "must be 0 to 1".to_string()));
        }
        if r.sec_rate < Decimal::ZERO || r.sec_rate > MAX_SEC_RATE {
            out.push(("secRate", format!("must be 0 to {MAX_SEC_RATE}")));
        }
        for (name, v) in [
            ("tafPerShare", r.taf_per_share),
            ("catPerShare", r.cat_per_share),
        ] {
            if v < Decimal::ZERO || v > MAX_PER_SHARE {
                out.push((name, format!("must be 0 to {MAX_PER_SHARE} USD a share")));
            }
        }
        if let Some(m) = r.taf_max
            && (m < Decimal::ZERO || m > MAX_TAF)
        {
            out.push(("tafMax", format!("must be 0 to {MAX_TAF} USD, or none")));
        }
        out
    }
}

/// FNV-1a, 64 bits: small, fixed and the same on every machine.
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    #[test]
    fn the_defaults_are_sim_2_and_any_change_is_a_version_of_its_own() {
        let m = Model::default();
        assert_eq!(m.version(), "sim-2");
        assert!(m.problems().is_empty());
        let mut paper_like = m.clone();
        paper_like.params = Params::top_of_book();
        let v = paper_like.version();
        assert!(v.starts_with("sim-") && v.len() == 12, "{v}");
        assert_ne!(v, "sim-2");
        // The same values, however they are written, are the same version.
        let mut again = paper_like.clone();
        again.params.queue_fraction = d("0.000");
        assert_eq!(again.version(), v);
        let mut slower = m.clone();
        slower.params.arrival_ms = 301;
        assert_ne!(slower.version(), v);
        assert_ne!(slower.version(), "sim-2");
        let mut fee = m.clone();
        fee.reg.taf_max = Some(d("8.30"));
        assert_ne!(fee.version(), "sim-2");
        assert_ne!(fee.version(), slower.version());
        assert!(fee.version().len() <= 16);
    }

    /// Fills are already written down under these versions, so the values they stand for must never change.
    #[test]
    fn what_was_saved_on_the_fixed_plan_keeps_its_version() {
        let mut m = Model {
            plan: Plan::Fixed,
            ..Model::default()
        };
        assert_eq!(m.version(), "sim-1");
        assert_eq!(
            m.canonical(),
            "arrival=300;stop=250;impact=1;queue=1;tick=0.01;sec=0.0000206;taf=0;taf_max=none;cat=0.000003"
        );
        m.params = Params::top_of_book();
        assert_eq!(m.version(), "sim-de0a6771");
        let fixed = m.version();
        m.plan = Plan::Tiered;
        assert_ne!(m.version(), fixed);
    }

    #[test]
    fn a_change_to_any_one_setting_is_a_version_of_its_own() {
        let base = Model::default();
        let changes: [fn(&mut Model); 10] = [
            |m| m.plan = Plan::Fixed,
            |m| m.params.arrival_ms += 1,
            |m| m.params.stop_ms += 1,
            |m| m.params.impact_ticks += 1,
            |m| m.params.queue_fraction = d("0.5"),
            |m| m.params.tick = d("0.0001"),
            |m| m.reg.sec_rate = d("0.0000278"),
            |m| m.reg.taf_per_share = d("0.000195"),
            |m| m.reg.taf_max = Some(d("9.79")),
            |m| m.reg.cat_per_share = d("0.000035"),
        ];
        let mut seen = std::collections::BTreeSet::from([base.version()]);
        for change in changes {
            let mut m = base.clone();
            change(&mut m);
            assert!(seen.insert(m.version()), "{m:?} has a version already seen");
            // And the values the version is made of differ from the defaults' too.
            assert_ne!(m.canonical(), base.canonical(), "{m:?}");
        }
    }

    #[test]
    fn each_setting_has_its_range() {
        let mut m = Model::default();
        m.params.arrival_ms = -1;
        m.params.stop_ms = 10_001;
        m.params.impact_ticks = 21;
        m.params.queue_fraction = d("1.01");
        m.reg.sec_rate = d("0.0011");
        m.reg.taf_per_share = d("-0.001");
        m.reg.cat_per_share = d("0.02");
        m.reg.taf_max = Some(d("101"));
        let names: Vec<&str> = m.problems().iter().map(|p| p.0).collect();
        assert_eq!(
            names,
            [
                "arrivalMs",
                "stopMs",
                "impactTicks",
                "queueFraction",
                "secRate",
                "tafPerShare",
                "catPerShare",
                "tafMax"
            ]
        );
        let mut edge = Model::default();
        edge.params.arrival_ms = 10_000;
        edge.params.stop_ms = 0;
        edge.params.impact_ticks = 20;
        edge.params.queue_fraction = Decimal::ZERO;
        edge.reg.sec_rate = d("0.001");
        edge.reg.taf_per_share = d("0.01");
        edge.reg.taf_max = Some(d("100"));
        assert!(edge.problems().is_empty(), "{:?}", edge.problems());
    }
}
