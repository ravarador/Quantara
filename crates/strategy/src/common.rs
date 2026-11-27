//! What every strategy shares: checking parameters against the envelope, and turning a setup into an entry.

use domain::{ParamError, ParamRange, Signal};
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::{Decimal, RoundingStrategy};

/// A price rounded down to the cent.
pub fn floor_cent(x: Decimal) -> Decimal {
    x.round_dp_with_strategy(2, RoundingStrategy::ToNegativeInfinity)
}

/// A price rounded up to the cent.
pub fn ceil_cent(x: Decimal) -> Decimal {
    x.round_dp_with_strategy(2, RoundingStrategy::ToPositiveInfinity)
}

/// Checks each value against its range in the envelope. Every parameter has a range; the tests check that the
/// two lists name the same parameters.
pub fn check_params(
    envelope: &[ParamRange],
    values: &[(&'static str, Decimal)],
) -> Result<(), ParamError> {
    for (name, value) in values {
        let range = envelope
            .iter()
            .find(|r| r.name == *name)
            .ok_or_else(|| ParamError(format!("{name} has no range in the envelope")))?;
        range.check(*value)?;
    }
    Ok(())
}

/// A range from the envelope, as data.
pub fn range(name: &'static str, min: &str, max: &str, step: &str, default: &str) -> ParamRange {
    let d = |s: &str| s.parse::<Decimal>().expect("a decimal literal");
    ParamRange {
        name,
        min: d(min),
        max: d(max),
        step: d(step),
        default: d(default),
        zero_means_off: false,
    }
}

/// An entry at `close` with its stop rounded down to the cent, or nothing when the stop isn't below the price or
/// is further from it than `max_stop_pct` allows. The target, `target_r` times the risk above the price, is rounded
/// down to the cent.
pub fn entry(
    close: Decimal,
    stop: Decimal,
    target_r: Option<Decimal>,
    max_stop_pct: Option<Decimal>,
    reason: &'static str,
) -> Option<Signal> {
    let stop = floor_cent(stop);
    if stop <= Decimal::ZERO || stop >= close {
        return None;
    }
    let risk = close - stop;
    if max_stop_pct.is_some_and(|m| risk * Decimal::ONE_HUNDRED > m * close) {
        return None;
    }
    Some(Signal::Enter {
        stop,
        target: target_r.map(|r| floor_cent(close + r * risk)),
        reason,
    })
}

/// A whole number of minutes or bars from a checked parameter.
pub fn whole(x: Decimal) -> u32 {
    x.trunc().to_u32().unwrap_or(0)
}
