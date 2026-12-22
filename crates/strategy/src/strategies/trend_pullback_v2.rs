//! Trend Pullback v2 (Doc 5, 5.7). Multi-day.
//!
//! Version 1's pullback, bought only in a strong stock while the market rises, and held for weeks. In a daily uptrend
//! (yesterday's close above SMA 50, and SMA 20 above SMA 50) with RSI(2) below `rsi2_max`, the first 1-minute close
//! above VWAP after 10:00 enters, provided that the stock's six-month gain ranks above `strength_min` among the day's
//! wide search and the S&P 500's fund last closed above its 200-day average. Either one not known means no entry.
//!
//! The stop is `atr_mult` daily ATRs below the price, and there is no target. Once the highest daily close since the
//! entry is 1R above the cost, the stop trails `trail_atr` ATRs under that close and only ever moves up; a price
//! already at or under it exits. The daily closes and the ATR change once a session, and so does the trail: it holds
//! nothing of its own from day to day, so a restart loses none of it. At the hold-or-exit time on day `max_days`,
//! counting the entry day as day 1, it exits. One entry a day.
//!
//! Its gain comes from the few positions that run for weeks, and a hold cut to ten days lost half of it in the
//! history test. So its stop and its last day do all its selling: the AI isn't asked about its positions.

use crate::common::{check_params, entry, floor_cent, range};
use domain::{
    Backdrop, Bar, Features, Horizon, ParamError, ParamRange, PositionView, Signal, Strategy,
};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

pub struct TrendPullbackV2;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrendPullbackV2Params {
    pub rsi2_max: Decimal,
    pub strength_min: Decimal,
    pub atr_mult: Decimal,
    pub trail_atr: Decimal,
    pub max_days: Decimal,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrendPullbackV2State {
    last_minute: u32,
    entered: bool,
}

/// 10:00 New York time.
const AFTER_MINUTE: u32 = 30;

impl TrendPullbackV2Params {
    fn values(&self) -> [(&'static str, Decimal); 5] {
        [
            ("rsi2_max", self.rsi2_max),
            ("strength_min", self.strength_min),
            ("atr_mult", self.atr_mult),
            ("trail_atr", self.trail_atr),
            ("max_days", self.max_days),
        ]
    }

    /// Where the trailing stop belongs now, once the position has been 1R ahead at a daily close.
    fn trail(&self, pos: &PositionView, f: &Features) -> Option<Decimal> {
        let (highest, atr) = (pos.highest_close?, f.atr14?);
        (pos.risk > Decimal::ZERO && highest - pos.avg_cost >= pos.risk)
            .then(|| floor_cent(highest - self.trail_atr * atr))
    }
}

impl Strategy for TrendPullbackV2 {
    type Params = TrendPullbackV2Params;
    type State = TrendPullbackV2State;
    const CODE: &'static str = "TREND_PULLBACK";
    const VERSION: u32 = 2;
    const HORIZON: Horizon = Horizon::MultiDay;
    const DESCRIPTION: &'static str = "Trend pullback held for weeks: in a daily uptrend with a low RSI(2), a strong stock's first close above VWAP after 10:00, while the S&P 500 is above its 200-day average. Stop a multiple of daily ATR below; no target; once 1R is reached at a daily close, the stop trails the highest close; time stop.";
    const OWN_EXITS: bool = true;

    fn envelope() -> Vec<ParamRange> {
        vec![
            range("rsi2_max", "3", "15", "1", "10"),
            range("strength_min", "70", "90", "5", "80"),
            range("atr_mult", "2.5", "4", "0.5", "3"),
            range("trail_atr", "2.5", "4", "0.5", "3"),
            range("max_days", "30", "60", "5", "60"),
        ]
    }

    fn default_params() -> TrendPullbackV2Params {
        let d = |s: &str| s.parse().unwrap();
        TrendPullbackV2Params {
            rsi2_max: d("10"),
            strength_min: d("80"),
            atr_mult: d("3"),
            trail_atr: d("3"),
            max_days: d("60"),
        }
    }

    fn validate(p: &TrendPullbackV2Params) -> Result<(), ParamError> {
        check_params(&Self::envelope(), &p.values())
    }

    fn may_enter(p: &TrendPullbackV2Params, b: &Backdrop) -> Result<(), String> {
        match b.market_up {
            Some(true) => {}
            Some(false) => {
                return Err("the S&P 500 last closed under its 200-day average".into());
            }
            None => return Err("the S&P 500's 200-day average isn't known".into()),
        }
        match b.strength {
            Some(s) if s > p.strength_min => Ok(()),
            Some(s) => Err(format!(
                "its strength is {}, and it must be over {}",
                s.round_dp(1),
                p.strength_min.normalize()
            )),
            None => Err("its strength isn't known today".into()),
        }
    }

    fn on_bar(
        p: &TrendPullbackV2Params,
        state: &TrendPullbackV2State,
        bar: &Bar,
        f: &Features,
        position: Option<&PositionView>,
    ) -> (TrendPullbackV2State, Vec<Signal>) {
        let mut s = if f.minute <= state.last_minute {
            TrendPullbackV2State::default()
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
            // With no stop working there is none to raise: the desk is placing one, and the next bar looks again.
            let signals = match (p.trail(pos, f), pos.stop) {
                (Some(trail), Some(stop)) if trail > stop => {
                    // It opened under where the stop now belongs: a stop above the price can't wait there.
                    vec![if bar.close <= trail {
                        Signal::Exit { reason: "TRAIL" }
                    } else {
                        Signal::MoveStop {
                            stop: trail,
                            reason: "TRAIL",
                        }
                    }]
                }
                _ => vec![],
            };
            return (s, signals);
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
                None,
                None,
                "STRONG_PULLBACK",
            )
        {
            s.entered = true;
            return (s, vec![signal]);
        }
        (s, vec![])
    }
}
