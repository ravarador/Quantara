//! VWAP Reclaim v1 (Doc 5, 5.7). Intraday.
//!
//! After at least `min_minutes_below` minutes of closes below VWAP in a row, a bar that closes back above VWAP,
//! with relative volume of at least `rel_volume`, above yesterday's close, and before the deadline, enters. A
//! close exactly at VWAP ends the run without entering. The stop is the lowest low of the last `lookback_bars`
//! bars, this one included; the entry is skipped if that is more than `max_stop_pct` below the price. The target
//! is `target_r` times the risk. One entry a day.

use crate::common::{check_params, entry, range, whole};
use domain::{Bar, Features, Horizon, ParamError, ParamRange, PositionView, Signal, Strategy};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

pub struct VwapReclaim;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VwapReclaimParams {
    pub min_minutes_below: Decimal,
    pub rel_volume: Decimal,
    pub lookback_bars: Decimal,
    pub max_stop_pct: Decimal,
    pub target_r: Decimal,
    /// Minutes after the open: 90 is 11:00, 300 is 14:30, 330 is 15:00.
    pub deadline_minute: Decimal,
}

/// The most bars the lookback can ask for.
const MAX_LOOKBACK: usize = 30;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VwapReclaimState {
    last_minute: u32,
    minutes_below: u32,
    lows: Vec<Decimal>,
    entered: bool,
}

impl VwapReclaimParams {
    fn values(&self) -> [(&'static str, Decimal); 6] {
        [
            ("min_minutes_below", self.min_minutes_below),
            ("rel_volume", self.rel_volume),
            ("lookback_bars", self.lookback_bars),
            ("max_stop_pct", self.max_stop_pct),
            ("target_r", self.target_r),
            ("deadline_minute", self.deadline_minute),
        ]
    }
}

impl Strategy for VwapReclaim {
    type Params = VwapReclaimParams;
    type State = VwapReclaimState;
    const CODE: &'static str = "VWAP_RECLAIM";
    const VERSION: u32 = 1;
    const HORIZON: Horizon = Horizon::Intraday;
    const DESCRIPTION: &'static str = "VWAP reclaim: after a run of closes below VWAP, a close back above it with volume, above yesterday's close. Stop at the lowest low of the lookback; target a multiple of the risk.";

    fn envelope() -> Vec<ParamRange> {
        vec![
            range("min_minutes_below", "5", "60", "5", "15"),
            range("rel_volume", "1.0", "3.0", "0.1", "1.2"),
            range("lookback_bars", "5", "30", "1", "10"),
            range("max_stop_pct", "0.3", "3.0", "0.1", "1.0"),
            range("target_r", "1", "3", "0.5", "1.5"),
            range("deadline_minute", "90", "330", "15", "300"),
        ]
    }

    fn default_params() -> VwapReclaimParams {
        let d = |s: &str| s.parse().unwrap();
        VwapReclaimParams {
            min_minutes_below: d("15"),
            rel_volume: d("1.2"),
            lookback_bars: d("10"),
            max_stop_pct: d("1.0"),
            target_r: d("1.5"),
            deadline_minute: d("300"),
        }
    }

    fn validate(p: &VwapReclaimParams) -> Result<(), ParamError> {
        check_params(&Self::envelope(), &p.values())
    }

    fn on_bar(
        p: &VwapReclaimParams,
        state: &VwapReclaimState,
        bar: &Bar,
        f: &Features,
        position: Option<&PositionView>,
    ) -> (VwapReclaimState, Vec<Signal>) {
        let mut s = if f.minute <= state.last_minute {
            VwapReclaimState::default()
        } else {
            state.clone()
        };
        s.last_minute = f.minute;
        s.lows.push(bar.low);
        if s.lows.len() > MAX_LOOKBACK {
            s.lows.remove(0);
        }
        let Some(vwap) = f.vwap else {
            s.minutes_below = 0;
            return (s, vec![]);
        };
        if bar.close < vwap {
            s.minutes_below += bar.seconds / 60;
            return (s, vec![]);
        }
        let below = std::mem::take(&mut s.minutes_below);
        if bar.close == vwap || position.is_some() || s.entered {
            return (s, vec![]);
        }
        if Decimal::from(below) < p.min_minutes_below
            || Decimal::from(f.minute) >= p.deadline_minute
            || !f.rel_volume.is_some_and(|rv| rv >= p.rel_volume)
            || !f.prev_close.is_some_and(|pc| bar.close > pc)
        {
            return (s, vec![]);
        }
        let lookback = whole(p.lookback_bars) as usize;
        if s.lows.len() < lookback {
            return (s, vec![]);
        }
        let stop = s.lows[s.lows.len() - lookback..]
            .iter()
            .copied()
            .min()
            .expect("at least 5 lows");
        match entry(
            bar.close,
            stop,
            Some(p.target_r),
            Some(p.max_stop_pct),
            "VWAP_RECLAIM",
        ) {
            Some(signal) => {
                s.entered = true;
                (s, vec![signal])
            }
            None => (s, vec![]),
        }
    }
}
