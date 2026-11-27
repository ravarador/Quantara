//! ORB v1, the opening range breakout (Doc 5, 5.7). Intraday.
//!
//! The opening range is the high and low of the first `range_minutes` 1-minute bars. After it, the first bar that
//! closes above the range's high, above VWAP, with relative volume of at least `rel_volume`, and before the
//! deadline, enters. The stop is the range's low, or its midpoint; the entry is skipped if that is more than
//! `max_stop_pct` below the price. The target is `target_r` times the risk. One entry a day. A range with a
//! missing bar (a halt, or a start after the open) allows no entry that day.

use crate::common::{check_params, entry, range, whole};
use domain::{Bar, Features, Horizon, ParamError, ParamRange, PositionView, Signal, Strategy};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

pub struct Orb;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrbParams {
    pub range_minutes: Decimal,
    pub rel_volume: Decimal,
    /// Minutes after the open: 30 is 10:00, 120 is 11:30, 270 is 14:00.
    pub deadline_minute: Decimal,
    /// 0 puts the stop at the range's low, 1 at its midpoint.
    pub stop_at_mid: Decimal,
    pub max_stop_pct: Decimal,
    pub target_r: Decimal,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OrbState {
    last_minute: u32,
    range_bars: u32,
    high: Option<Decimal>,
    low: Option<Decimal>,
    entered: bool,
}

impl OrbParams {
    fn values(&self) -> [(&'static str, Decimal); 6] {
        [
            ("range_minutes", self.range_minutes),
            ("rel_volume", self.rel_volume),
            ("deadline_minute", self.deadline_minute),
            ("stop_at_mid", self.stop_at_mid),
            ("max_stop_pct", self.max_stop_pct),
            ("target_r", self.target_r),
        ]
    }
}

impl Strategy for Orb {
    type Params = OrbParams;
    type State = OrbState;
    const CODE: &'static str = "ORB";
    const VERSION: u32 = 1;
    const HORIZON: Horizon = Horizon::Intraday;
    const DESCRIPTION: &'static str = "Opening range breakout: the first close above the opening range's high, above VWAP, with volume, before the deadline. Stop at the range's low or midpoint; target a multiple of the risk.";

    fn envelope() -> Vec<ParamRange> {
        vec![
            range("range_minutes", "5", "30", "5", "15"),
            range("rel_volume", "1.0", "3.0", "0.1", "1.5"),
            range("deadline_minute", "30", "270", "15", "120"),
            range("stop_at_mid", "0", "1", "1", "0"),
            range("max_stop_pct", "0.3", "3.0", "0.1", "1.5"),
            range("target_r", "1", "4", "0.5", "2"),
        ]
    }

    fn default_params() -> OrbParams {
        let d = |s: &str| s.parse().unwrap();
        OrbParams {
            range_minutes: d("15"),
            rel_volume: d("1.5"),
            deadline_minute: d("120"),
            stop_at_mid: d("0"),
            max_stop_pct: d("1.5"),
            target_r: d("2"),
        }
    }

    fn validate(p: &OrbParams) -> Result<(), ParamError> {
        check_params(&Self::envelope(), &p.values())
    }

    fn on_bar(
        p: &OrbParams,
        state: &OrbState,
        bar: &Bar,
        f: &Features,
        position: Option<&PositionView>,
    ) -> (OrbState, Vec<Signal>) {
        // A minute at or before the last one seen is a new session.
        let mut s = if f.minute <= state.last_minute {
            OrbState::default()
        } else {
            state.clone()
        };
        s.last_minute = f.minute;
        let range_minutes = whole(p.range_minutes);
        if f.minute <= range_minutes {
            s.range_bars += 1;
            s.high = Some(s.high.map_or(bar.high, |h| h.max(bar.high)));
            s.low = Some(s.low.map_or(bar.low, |l| l.min(bar.low)));
            return (s, vec![]);
        }
        if position.is_some() || s.entered || s.range_bars != range_minutes {
            return (s, vec![]);
        }
        let (Some(high), Some(low), Some(vwap), Some(rv)) = (s.high, s.low, f.vwap, f.rel_volume)
        else {
            return (s, vec![]);
        };
        if Decimal::from(f.minute) >= p.deadline_minute {
            return (s, vec![]);
        }
        if bar.close > high && bar.close > vwap && rv >= p.rel_volume {
            let stop = if p.stop_at_mid.is_zero() {
                low
            } else {
                (high + low) / Decimal::TWO
            };
            if let Some(signal) = entry(
                bar.close,
                stop,
                Some(p.target_r),
                Some(p.max_stop_pct),
                "ORB_BREAKOUT",
            ) {
                s.entered = true;
                return (s, vec![signal]);
            }
        }
        (s, vec![])
    }
}
