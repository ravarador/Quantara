//! The strategy contract (Doc 5, 5.7): signals, the shared indicators, parameter ranges and the `Strategy` trait.

use crate::market::{Bar, Symbol};
use rust_decimal::Decimal;
use std::fmt;

/// Whether a strategy's positions close the same day.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Horizon {
    Intraday,
    MultiDay,
}

/// What a strategy sees of a position it holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PositionView {
    pub symbol: Symbol,
    pub qty: Decimal,
    pub avg_cost: Decimal,
    pub entry_strategy: &'static str,
    pub entry_version: u32,
    pub stop: Option<Decimal>,
}

/// Indicators the engine works out once per bar and gives to every strategy.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Features {
    pub vwap: Option<Decimal>,
    pub atr14: Option<Decimal>,
    pub sma20: Option<Decimal>,
    pub sma50: Option<Decimal>,
    pub rsi14: Option<Decimal>,
    pub opening_range_high: Option<Decimal>,
    pub opening_range_low: Option<Decimal>,
    pub rel_volume: Option<Decimal>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Signal {
    /// Open a long position with a protective stop (long only in v1).
    Enter {
        stop: Decimal,
        target: Option<Decimal>,
        reason: &'static str,
    },
    Exit {
        reason: &'static str,
    },
    MoveStop {
        stop: Decimal,
        reason: &'static str,
    },
}

/// The allowed values of one numeric parameter: `min` to `max` in steps of `step` from `min`. The AI may only
/// choose inside it (Doc 6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParamRange {
    pub name: &'static str,
    pub min: Decimal,
    pub max: Decimal,
    pub step: Decimal,
    pub default: Decimal,
}

impl ParamRange {
    /// Refuses a value below `min`, above `max`, or off the step grid.
    pub fn check(&self, value: Decimal) -> Result<(), ParamError> {
        if value < self.min || value > self.max {
            return Err(ParamError(format!(
                "{} = {value} is outside {} to {}",
                self.name, self.min, self.max
            )));
        }
        if self.step > Decimal::ZERO && !((value - self.min) % self.step).is_zero() {
            return Err(ParamError(format!(
                "{} = {value} is not {} plus a whole number of steps of {}",
                self.name, self.min, self.step
            )));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParamError(pub String);

impl fmt::Display for ParamError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ParamError {}

/// A deterministic strategy: no I/O, no clock and no randomness, so the same inputs always give the same outputs.
pub trait Strategy: Send + Sync + 'static {
    type Params: Clone + Send + Sync + serde::de::DeserializeOwned + serde::Serialize;
    type State: Clone + Default + Send + Sync;
    const CODE: &'static str;
    const VERSION: u32;
    const HORIZON: Horizon;
    fn envelope() -> Vec<ParamRange>;
    fn validate(params: &Self::Params) -> Result<(), ParamError>;
    fn on_bar(
        params: &Self::Params,
        state: &Self::State,
        bar: &Bar,
        features: &Features,
        position: Option<&PositionView>,
    ) -> (Self::State, Vec<Signal>);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    fn range() -> ParamRange {
        ParamRange {
            name: "atr_mult",
            min: d("1.0"),
            max: d("3.0"),
            step: d("0.5"),
            default: d("2.0"),
        }
    }

    #[test]
    fn a_parameter_on_both_sides_of_each_end_of_its_range() {
        let r = range();
        for ok in ["1.0", "1.5", "2", "3.0"] {
            assert_eq!(r.check(d(ok)), Ok(()), "{ok}");
        }
        for out in ["0.5", "0.99", "3.01", "3.5"] {
            assert!(
                r.check(d(out))
                    .unwrap_err()
                    .0
                    .contains("outside 1.0 to 3.0"),
                "{out}"
            );
        }
    }

    #[test]
    fn a_parameter_off_the_step_grid() {
        let r = range();
        for off in ["1.25", "2.9", "1.0001"] {
            assert!(
                r.check(d(off))
                    .unwrap_err()
                    .0
                    .contains("whole number of steps"),
                "{off}"
            );
        }
        let any = ParamRange {
            step: Decimal::ZERO,
            ..range()
        };
        assert_eq!(
            any.check(d("1.2345")),
            Ok(()),
            "a zero step means any value in range"
        );
        assert_eq!(r.check(r.default), Ok(()));
        let offset = ParamRange {
            min: d("0.3"),
            max: d("2.3"),
            default: d("0.8"),
            ..range()
        };
        assert_eq!(
            offset.check(d("1.3")),
            Ok(()),
            "the grid starts at the minimum"
        );
        assert!(offset.check(d("1.5")).is_err(), "not on 0.3's grid");
    }
}
