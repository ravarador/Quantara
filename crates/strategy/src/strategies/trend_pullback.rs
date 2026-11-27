//! Trend Pullback v1 (Doc 5, 5.7). Multi-day.
//!
//! In a daily uptrend (yesterday's close above SMA 50, and SMA 20 above SMA 50) with RSI(2) below `rsi2_max`, the
//! first 1-minute close above VWAP after 10:00 enters. The stop is `atr_mult` daily ATRs below the price and the
//! target `target_r` times the risk. Once the price is `breakeven_r` times the risk above the cost, the stop moves
//! up to the cost (0 turns this off). At the hold-or-exit time on day `max_days`, counting the entry day as day 1,
//! it exits. One entry a day.

use crate::common::{ceil_cent, check_params, entry, range};
use domain::{Bar, Features, Horizon, ParamError, ParamRange, PositionView, Signal, Strategy};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

pub struct TrendPullback;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrendPullbackParams {
    pub rsi2_max: Decimal,
    pub atr_mult: Decimal,
    pub target_r: Decimal,
    /// 0 is off.
    pub breakeven_r: Decimal,
    pub max_days: Decimal,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrendPullbackState {
    last_minute: u32,
    entered: bool,
}

/// 10:00 New York time.
const AFTER_MINUTE: u32 = 30;

impl TrendPullbackParams {
    fn values(&self) -> [(&'static str, Decimal); 5] {
        [
            ("rsi2_max", self.rsi2_max),
            ("atr_mult", self.atr_mult),
            ("target_r", self.target_r),
            ("breakeven_r", self.breakeven_r),
            ("max_days", self.max_days),
        ]
    }
}

impl Strategy for TrendPullback {
    type Params = TrendPullbackParams;
    type State = TrendPullbackState;
    const CODE: &'static str = "TREND_PULLBACK";
    const VERSION: u32 = 1;
    const HORIZON: Horizon = Horizon::MultiDay;
    const DESCRIPTION: &'static str = "Trend pullback: in a daily uptrend with a low RSI(2), the first close above VWAP after 10:00. Stop a multiple of daily ATR below; target a multiple of the risk; stop to break-even after a set gain; time stop.";

    fn envelope() -> Vec<ParamRange> {
        vec![
            range("rsi2_max", "2", "30", "1", "10"),
            range("atr_mult", "1.0", "3.0", "0.1", "1.5"),
            range("target_r", "1", "4", "0.5", "2"),
            ParamRange {
                zero_means_off: true,
                ..range("breakeven_r", "0.5", "2", "0.5", "1")
            },
            range("max_days", "1", "10", "1", "5"),
        ]
    }

    fn default_params() -> TrendPullbackParams {
        let d = |s: &str| s.parse().unwrap();
        TrendPullbackParams {
            rsi2_max: d("10"),
            atr_mult: d("1.5"),
            target_r: d("2"),
            breakeven_r: d("1"),
            max_days: d("5"),
        }
    }

    fn validate(p: &TrendPullbackParams) -> Result<(), ParamError> {
        check_params(&Self::envelope(), &p.values())
    }

    fn on_bar(
        p: &TrendPullbackParams,
        state: &TrendPullbackState,
        bar: &Bar,
        f: &Features,
        position: Option<&PositionView>,
    ) -> (TrendPullbackState, Vec<Signal>) {
        let mut s = if f.minute <= state.last_minute {
            TrendPullbackState::default()
        } else {
            state.clone()
        };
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
            if let Some(stop) = pos.stop.filter(|st| *st < pos.avg_cost)
                && !p.breakeven_r.is_zero()
                && bar.close - pos.avg_cost >= p.breakeven_r * (pos.avg_cost - stop)
            {
                let to = ceil_cent(pos.avg_cost);
                return (
                    s,
                    vec![Signal::MoveStop {
                        stop: to,
                        reason: "BREAK_EVEN",
                    }],
                );
            }
            return (s, vec![]);
        }
        if s.entered || f.minute <= AFTER_MINUTE {
            return (s, vec![]);
        }
        let (Some(prev), Some(sma20), Some(sma50), Some(rsi2), Some(atr), Some(vwap)) =
            (f.prev_close, f.sma20, f.sma50, f.rsi2, f.atr14, f.vwap)
        else {
            return (s, vec![]);
        };
        let uptrend = prev > sma50 && sma20 > sma50 && rsi2 < p.rsi2_max;
        if uptrend
            && bar.close > vwap
            && let Some(signal) = entry(
                bar.close,
                bar.close - p.atr_mult * atr,
                Some(p.target_r),
                None,
                "TREND_PULLBACK",
            )
        {
            s.entered = true;
            return (s, vec![signal]);
        }
        (s, vec![])
    }
}
