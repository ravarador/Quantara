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
    /// The working protective stop.
    pub stop: Option<Decimal>,
    /// Sessions held, counting the entry day as day 1 (Doc 5, 5.7).
    pub days_held: u32,
    /// What one share risked at the entry: the order's limit less its first stop (1R).
    pub risk: Decimal,
    /// The highest daily close from the entry day's on, up to the last session. None on the entry day.
    pub highest_close: Option<Decimal>,
}

/// What a stock's own bars don't show, as it stood before the session opened. None means that it isn't known, and a
/// strategy that needs it then doesn't enter.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Backdrop {
    /// Where the stock's six-month gain ranks in the day's wide search, in percent: 100 is the strongest.
    pub strength: Option<Decimal>,
    /// Whether the S&P 500's fund last closed above its 200-day average.
    pub market_up: Option<bool>,
}

/// What the engine works out once per bar and gives to every strategy (Doc 5, 5.7). The daily figures come from
/// earlier sessions only, so nothing a strategy sees is from the future. `None` means not enough history, and a
/// strategy then doesn't enter.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Features {
    /// Minutes from the session's open to this bar's close: 1 for the first 1-minute bar, 30 for the bar that
    /// closes at 10:00 New York time.
    pub minute: u32,
    /// Whether this bar closes at the hold-or-exit time, when multi-day strategies apply their time stop.
    pub hold_or_exit_due: bool,
    /// The session's volume-weighted average price so far, from each bar's (high + low + close) / 3.
    pub vwap: Option<Decimal>,
    /// This bar's volume against the average for the same minute over the last 10 sessions.
    pub rel_volume: Option<Decimal>,
    /// Yesterday's close.
    pub prev_close: Option<Decimal>,
    /// Wilder's average true range over 14 daily bars.
    pub atr14: Option<Decimal>,
    pub sma5: Option<Decimal>,
    pub sma20: Option<Decimal>,
    pub sma50: Option<Decimal>,
    /// Wilder's RSI over 2 daily closes.
    pub rsi2: Option<Decimal>,
    /// The highest daily high of the last 20 sessions.
    pub high20: Option<Decimal>,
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
/// choose inside it (Doc 6). It serializes as `ref.Strategy.EnvelopeJson` has it, with decimals as strings.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ParamRange {
    pub name: &'static str,
    pub min: Decimal,
    pub max: Decimal,
    pub step: Decimal,
    pub default: Decimal,
    /// 0 is also allowed, and turns the feature off, as for "break-even at 0.5 to 2 R or off".
    pub zero_means_off: bool,
}

impl ParamRange {
    /// Refuses a value below `min`, above `max`, or off the step grid.
    pub fn check(&self, value: Decimal) -> Result<(), ParamError> {
        if self.zero_means_off && value.is_zero() {
            return Ok(());
        }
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
    /// `ref.Strategy.Code`, at most 32 characters.
    const CODE: &'static str;
    /// Goes up with every change to what the strategy does; results are always reported per version.
    const VERSION: u32;
    const HORIZON: Horizon;
    /// `ref.Strategy.Description`, at most 400 characters.
    const DESCRIPTION: &'static str;
    /// Whether its own stop and last day do all its selling: the AI isn't asked about its positions then, and an
    /// EXIT it gives anyway isn't acted on.
    const OWN_EXITS: bool = false;
    fn envelope() -> Vec<ParamRange>;
    /// The envelope's defaults.
    fn default_params() -> Self::Params;
    fn validate(params: &Self::Params) -> Result<(), ParamError>;
    /// Whether it may open a position against this backdrop, or why not. Most strategies go by the stock's own bars
    /// alone and always may.
    fn may_enter(_params: &Self::Params, _backdrop: &Backdrop) -> Result<(), String> {
        Ok(())
    }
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
            zero_means_off: false,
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
        assert!(
            r.check(Decimal::ZERO).is_err(),
            "0 is outside unless it means off"
        );
        let off = ParamRange {
            zero_means_off: true,
            ..range()
        };
        assert_eq!(off.check(Decimal::ZERO), Ok(()));
        assert!(off.check(d("0.5")).is_err(), "only 0 itself is let through");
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
