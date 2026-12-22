//! The simulator's settings (Doc 9, 9.10): the fill model's four settings, the regulatory fee rates and IBKR's price
//! plan, as one part of Virtual's settings (`ops.SettingsVersion`, scope `VIRTUAL`, `$.sim`), versioned and audited
//! like every other part ([`crate::scanner::save_settings_part`]). Until it is set the simulator runs on its built-in
//! defaults, version `sim-2`. Paper's and Live's shadow simulators use the same model, so their predictions are the
//! ones Virtual would have made, and the price plan is the one every environment's cost check counts on.

use crate::{Client, StoreError};
use rust_decimal::Decimal;
use serde_json::{Map, Value, json};
use sim::costs::Plan;
use sim::model::Model;

/// Where the settings live in Virtual's settings.
pub const PATH: &str = "$.sim";
/// The scope they live in.
pub const SCOPE: &str = "VIRTUAL";
/// The audit action of a change.
pub const CHANGED: &str = "SIM_SETTINGS_CHANGED";

/// The settings part for a model. Decimals are text, so none is rounded on the way.
pub fn to_json(m: &Model) -> String {
    let p = &m.params;
    let r = &m.reg;
    json!({
        "arrivalMs": p.arrival_ms,
        "stopMs": p.stop_ms,
        "impactTicks": p.impact_ticks,
        "queueFraction": p.queue_fraction.normalize().to_string(),
        "secRate": r.sec_rate.normalize().to_string(),
        "tafPerShare": r.taf_per_share.normalize().to_string(),
        "tafMax": r.taf_max.map(|t| t.normalize().to_string()),
        "catPerShare": r.cat_per_share.normalize().to_string(),
        "plan": m.plan.code(),
    })
    .to_string()
}

fn int(part: &Map<String, Value>, name: &str) -> Result<Option<i64>, String> {
    match part.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_i64()
            .map(Some)
            .ok_or_else(|| format!("the simulator's {name} {n} is not a whole number")),
        Some(other) => Err(format!("the simulator's {name} {other} is not a number")),
    }
}

fn dec(part: &Map<String, Value>, name: &str) -> Result<Option<Decimal>, String> {
    match part.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => s
            .parse::<Decimal>()
            .map(Some)
            .map_err(|_| format!("the simulator's {name} {s:?} is not a number")),
        Some(other) => Err(format!("the simulator's {name} {other} is not text")),
    }
}

/// The model in a settings part as [`to_json`] writes it. No part is the defaults; a setting the part leaves out
/// keeps its default, except `tafMax`, where null is no cap. A part that can't be read, or holds a value out of
/// range, is an error, never a guess.
pub fn parse(part: Option<&str>) -> Result<Model, String> {
    let mut m = Model::default();
    let Some(text) = part else {
        return Ok(m);
    };
    let v: Value = serde_json::from_str(text)
        .map_err(|e| format!("the simulator's settings aren't JSON: {e}"))?;
    let Some(part) = v.as_object() else {
        return Err(format!("the simulator's settings {v} aren't an object"));
    };
    if let Some(a) = int(part, "arrivalMs")? {
        m.params.arrival_ms = a;
    }
    if let Some(s) = int(part, "stopMs")? {
        m.params.stop_ms = s;
    }
    if let Some(i) = int(part, "impactTicks")? {
        m.params.impact_ticks = u32::try_from(i).map_err(|_| {
            format!("the simulator's impactTicks {i} can't be used: must be 0 to 20 ticks")
        })?;
    }
    if let Some(q) = dec(part, "queueFraction")? {
        m.params.queue_fraction = q;
    }
    if let Some(r) = dec(part, "secRate")? {
        m.reg.sec_rate = r;
    }
    if let Some(t) = dec(part, "tafPerShare")? {
        m.reg.taf_per_share = t;
    }
    if part.contains_key("tafMax") {
        m.reg.taf_max = dec(part, "tafMax")?;
    }
    if let Some(c) = dec(part, "catPerShare")? {
        m.reg.cat_per_share = c;
    }
    match part.get("plan") {
        None | Some(Value::Null) => {}
        Some(v) => {
            m.plan = v.as_str().and_then(Plan::from_code).ok_or_else(|| {
                format!("the simulator's plan {v} can't be used: must be FIXED or TIERED")
            })?;
        }
    }
    match m.problems().first() {
        Some((name, why)) => Err(format!("the simulator's {name} can't be used: {why}")),
        None => Ok(m),
    }
}

/// The model in force: the newest saved settings, or the defaults.
pub async fn model(c: &mut Client) -> Result<Model, StoreError> {
    let part = crate::scanner::settings_part(c, SCOPE, PATH).await?;
    parse(part.as_deref()).map_err(StoreError::Refused)
}

/// Saves a model as a new version of Virtual's settings, in force at once, with its audit row.
pub async fn save(c: &mut Client, username: &str, m: &Model) -> Result<(), StoreError> {
    crate::scanner::save_settings_part(c, username, SCOPE, PATH, &to_json(m), CHANGED).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use sim::engine::Params;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    #[test]
    fn no_part_is_the_defaults_and_a_part_reads_back_as_written() {
        assert_eq!(parse(None).unwrap(), Model::default());
        assert_eq!(parse(Some("{}")).unwrap(), Model::default());
        let mut m = Model {
            params: Params::top_of_book(),
            ..Default::default()
        };
        m.params.arrival_ms = 180;
        m.reg.taf_per_share = d("0.000195");
        m.reg.taf_max = Some(d("9.79"));
        m.plan = Plan::Fixed;
        let back = parse(Some(&to_json(&m))).unwrap();
        assert_eq!(back, m);
        assert_eq!(back.version(), m.version());
        assert_eq!(
            to_json(&Model::default()),
            r#"{"arrivalMs":300,"catPerShare":"0.000003","impactTicks":1,"plan":"TIERED","queueFraction":"1","secRate":"0.0000206","stopMs":250,"tafMax":null,"tafPerShare":"0"}"#
        );
    }

    #[test]
    fn a_part_left_out_keeps_its_default_and_a_null_cap_is_no_cap() {
        let m = parse(Some(r#"{"arrivalMs":120,"tafMax":"8.3"}"#)).unwrap();
        assert_eq!(m.params.arrival_ms, 120);
        assert_eq!(m.params.stop_ms, 250);
        assert_eq!(m.reg.taf_max, Some(d("8.3")));
        let m = parse(Some(r#"{"tafMax":null}"#)).unwrap();
        assert_eq!(m.reg.taf_max, None);
    }

    #[test]
    fn what_cant_be_read_or_is_out_of_range_is_an_error() {
        for (text, says) in [
            ("[1]", "aren't an object"),
            ("not json", "aren't JSON"),
            (
                r#"{"arrivalMs":"300"}"#,
                "arrivalMs \"300\" is not a number",
            ),
            (r#"{"arrivalMs":30.5}"#, "is not a whole number"),
            (r#"{"queueFraction":0.5}"#, "is not text"),
            (r#"{"queueFraction":"half"}"#, "is not a number"),
            (r#"{"queueFraction":"1.5"}"#, "queueFraction can't be used"),
            (r#"{"impactTicks":-1}"#, "impactTicks -1 can't be used"),
            (r#"{"stopMs":20000}"#, "stopMs can't be used"),
            (r#"{"plan":"tiered"}"#, "plan \"tiered\" can't be used"),
            (r#"{"plan":1}"#, "plan 1 can't be used"),
        ] {
            let e = parse(Some(text)).unwrap_err();
            assert!(e.contains(says), "{text}: {e}");
        }
    }
}
