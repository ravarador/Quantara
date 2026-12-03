//! The cash plan's Settings amount (Doc 5, 5.11; Doc 8, 8.10): the USD a Paper or Live account should hold
//! before the open. It is one part of the environment's settings (`ops.SettingsVersion`, `$.cash`), versioned and
//! audited like every other part ([`crate::scanner::save_settings_part`]). Until it is set it is zero, and zero
//! means the cash plan sends no USD.CAD order.

use crate::{Client, StoreError};
use rust_decimal::Decimal;

/// Where the amount lives in an environment's settings.
pub const PATH: &str = "$.cash";
/// The audit action of a change.
pub const CHANGED: &str = "CASH_PLAN_CHANGED";
/// The largest amount Settings takes: far above any conversion this account makes, and small enough that a
/// slip of a few zeros is refused.
pub const MAX_USD: i64 = 10_000_000;

/// What is wrong with an amount, if anything: it is whole dollars from 0 to [`MAX_USD`].
pub fn problem(usd: Decimal) -> Option<String> {
    if usd < Decimal::ZERO {
        Some("the amount can't be negative; 0 turns the cash plan off".into())
    } else if usd > Decimal::from(MAX_USD) {
        Some(format!("the amount can't be more than USD {MAX_USD}"))
    } else if usd.fract() != Decimal::ZERO {
        Some("the amount is in whole dollars".into())
    } else {
        None
    }
}

/// The settings part for an amount.
pub fn to_json(usd: Decimal) -> String {
    serde_json::json!({ "usdAmount": usd.normalize().to_string() }).to_string()
}

/// The amount in a settings part as [`to_json`] writes it. No part is no amount: zero. A part that can't be read,
/// or holds an amount Settings would refuse, is an error, never a guess.
pub fn parse(part: Option<&str>) -> Result<Decimal, String> {
    let Some(text) = part else {
        return Ok(Decimal::ZERO);
    };
    let v: serde_json::Value =
        serde_json::from_str(text).map_err(|e| format!("the cash settings aren't JSON: {e}"))?;
    let Some(part) = v.as_object() else {
        return Err(format!("the cash settings {v} aren't an object"));
    };
    let usd = match part.get("usdAmount").unwrap_or(&serde_json::Value::Null) {
        serde_json::Value::Null => return Ok(Decimal::ZERO),
        serde_json::Value::String(s) => s
            .parse::<Decimal>()
            .map_err(|_| format!("the cash plan's amount {s:?} is not a number"))?,
        other => return Err(format!("the cash plan's amount {other} is not text")),
    };
    match problem(usd) {
        Some(p) => Err(format!("the cash plan's amount {usd} can't be used: {p}")),
        None => Ok(usd),
    }
}

/// The amount in force for `scope` (`PAPER` or `LIVE`).
pub async fn usd_amount(c: &mut Client, scope: &str) -> Result<Decimal, StoreError> {
    let part = crate::scanner::settings_part(c, scope, PATH).await?;
    parse(part.as_deref()).map_err(StoreError::Refused)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    #[test]
    fn an_amount_is_whole_dollars_from_nothing_to_ten_million() {
        assert_eq!(problem(d("0")), None);
        assert_eq!(problem(d("30000")), None);
        assert_eq!(problem(d("30000.00")), None);
        assert_eq!(problem(d("10000000")), None);
        assert!(problem(d("10000001")).unwrap().contains("more than"));
        assert!(problem(d("-1")).unwrap().contains("negative"));
        assert!(problem(d("30000.5")).unwrap().contains("whole dollars"));
    }

    #[test]
    fn an_amount_is_read_back_as_it_was_written() {
        assert_eq!(to_json(d("30000")), r#"{"usdAmount":"30000"}"#);
        assert_eq!(to_json(d("30000.00")), r#"{"usdAmount":"30000"}"#);
        for usd in ["0", "1", "25000", "10000000"] {
            assert_eq!(parse(Some(&to_json(d(usd)))), Ok(d(usd)));
        }
    }

    #[test]
    fn no_setting_is_no_amount_and_a_bad_one_is_an_error() {
        assert_eq!(parse(None), Ok(d("0")));
        assert_eq!(parse(Some("{}")), Ok(d("0")));
        assert_eq!(parse(Some(r#"{"usdAmount":null}"#)), Ok(d("0")));
        for bad in [
            "",
            "30000",
            r#"{"usdAmount":30000}"#,
            r#"{"usdAmount":"lots"}"#,
            r#"{"usdAmount":"-5"}"#,
            r#"{"usdAmount":"30000.5"}"#,
            r#"{"usdAmount":"10000001"}"#,
            r#"{"usdAmount":true}"#,
        ] {
            assert!(parse(Some(bad)).is_err(), "{bad}");
        }
    }
}
