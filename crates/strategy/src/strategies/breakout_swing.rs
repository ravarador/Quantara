//! Breakout Swing v1 (Doc 5, 5.7). Multi-day.
//!
//! When yesterday's close is within `near_high_pct` of the 20-day high and above SMA 50, a bar that closes above
//! the 20-day high, with relative volume of at least `rel_volume`, before the deadline, enters. The stop is the
//! 20-day high less `atr_mult` daily ATRs. The optional target is `target_r` times the risk (0 is none). Once the
//! highest close since the entry is 1R above the cost, the stop trails `trail_atr` ATRs under that highest close,
//! and only ever moves up. At the hold-or-exit time on day `max_days`, counting the entry day as day 1, it exits.
//! One entry a day.

use crate::common::{check_params, entry, floor_cent, range};
use domain::{Bar, Features, Horizon, ParamError, ParamRange, PositionView, Signal, Strategy};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

pub struct BreakoutSwing;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BreakoutSwingParams {
    pub near_high_pct: Decimal,
    pub rel_volume: Decimal,
    pub atr_mult: Decimal,
    pub trail_atr: Decimal,
    /// 0 is no target.
    pub target_r: Decimal,
    pub max_days: Decimal,
    /// Minutes after the open: 30 is 10:00, 330 is 15:00, 360 is 15:30.
    pub deadline_minute: Decimal,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BreakoutSwingState {
    last_minute: u32,
    entered: bool,
    /// Kept across sessions while a position is open.
    highest_close: Option<Decimal>,
    initial_stop: Option<Decimal>,
}

impl BreakoutSwingParams {
    fn values(&self) -> [(&'static str, Decimal); 7] {
        [
            ("near_high_pct", self.near_high_pct),
            ("rel_volume", self.rel_volume),
            ("atr_mult", self.atr_mult),
            ("trail_atr", self.trail_atr),
            ("target_r", self.target_r),
            ("max_days", self.max_days),
            ("deadline_minute", self.deadline_minute),
        ]
    }
}

impl Strategy for BreakoutSwing {
    type Params = BreakoutSwingParams;
    type State = BreakoutSwingState;
    const CODE: &'static str = "BREAKOUT_SWING";
    const VERSION: u32 = 1;
    const HORIZON: Horizon = Horizon::MultiDay;
    const DESCRIPTION: &'static str = "Breakout swing: near the 20-day high and above SMA 50, a close above the 20-day high with volume. Stop below the breakout by a multiple of daily ATR; trailing stop once 1R is reached; optional target; time stop.";

    fn envelope() -> Vec<ParamRange> {
        vec![
            range("near_high_pct", "0.5", "5", "0.5", "2"),
            range("rel_volume", "1.0", "3.0", "0.1", "1.5"),
            range("atr_mult", "0.5", "2.0", "0.1", "1.0"),
            range("trail_atr", "1.5", "4", "0.5", "2.5"),
            ParamRange {
                zero_means_off: true,
                ..range("target_r", "2", "6", "1", "3")
            },
            range("max_days", "1", "10", "1", "5"),
            range("deadline_minute", "30", "360", "15", "330"),
        ]
    }

    fn default_params() -> BreakoutSwingParams {
        let d = |s: &str| s.parse().unwrap();
        BreakoutSwingParams {
            near_high_pct: d("2"),
            rel_volume: d("1.5"),
            atr_mult: d("1.0"),
            trail_atr: d("2.5"),
            target_r: d("3"),
            max_days: d("5"),
            deadline_minute: d("330"),
        }
    }

    fn validate(p: &BreakoutSwingParams) -> Result<(), ParamError> {
        check_params(&Self::envelope(), &p.values())
    }

    fn on_bar(
        p: &BreakoutSwingParams,
        state: &BreakoutSwingState,
        bar: &Bar,
        f: &Features,
        position: Option<&PositionView>,
    ) -> (BreakoutSwingState, Vec<Signal>) {
        let mut s = state.clone();
        if f.minute <= s.last_minute {
            s.entered = false;
        }
        s.last_minute = f.minute;

        if let Some(pos) = position {
            if f.hold_or_exit_due && Decimal::from(pos.days_held) >= p.max_days {
                return (
                    s,
                    vec![Signal::Exit {
                        reason: "TIME_STOP",
                    }],
                );
            }
            let initial = s.initial_stop.or(pos.stop);
            s.initial_stop = initial;
            let highest = s.highest_close.map_or(bar.close, |h| h.max(bar.close));
            s.highest_close = Some(highest);
            if let (Some(initial), Some(current), Some(atr)) = (initial, pos.stop, f.atr14) {
                let risk = pos.avg_cost - initial;
                if risk > Decimal::ZERO && highest - pos.avg_cost >= risk {
                    let trail = floor_cent(highest - p.trail_atr * atr);
                    if trail > current {
                        return (
                            s,
                            vec![Signal::MoveStop {
                                stop: trail,
                                reason: "TRAIL",
                            }],
                        );
                    }
                }
            }
            return (s, vec![]);
        }
        s.highest_close = None;
        s.initial_stop = None;
        if s.entered || Decimal::from(f.minute) >= p.deadline_minute {
            return (s, vec![]);
        }
        let (Some(prev), Some(high20), Some(sma50), Some(atr), Some(rv)) =
            (f.prev_close, f.high20, f.sma50, f.atr14, f.rel_volume)
        else {
            return (s, vec![]);
        };
        let hundred = Decimal::ONE_HUNDRED;
        let near = prev * hundred >= high20 * (hundred - p.near_high_pct);
        if near && prev > sma50 && bar.close > high20 && rv >= p.rel_volume {
            let target = (!p.target_r.is_zero()).then_some(p.target_r);
            if let Some(signal) = entry(
                bar.close,
                high20 - p.atr_mult * atr,
                target,
                None,
                "BREAKOUT",
            ) {
                s.entered = true;
                return (s, vec![signal]);
            }
        }
        (s, vec![])
    }
}
