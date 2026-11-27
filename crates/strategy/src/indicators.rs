//! The shared indicators (Doc 5, 5.7), computed once per bar by the engine. Exact decimals throughout; a value
//! is `None` until there is enough history for it.

use domain::{Bar, Features};
use rust_decimal::Decimal;

/// The mean of the last `n` values.
pub fn sma(values: &[Decimal], n: usize) -> Option<Decimal> {
    if n == 0 || values.len() < n {
        return None;
    }
    let sum: Decimal = values[values.len() - n..].iter().sum();
    Some(sum / Decimal::from(n))
}

/// Wilder's RSI over `n` periods: the first averages are plain means of the first `n` changes, then each new
/// change is folded in as `(average x (n - 1) + change) / n`. With no losses it is 100, and with no change at all
/// 50. Needs `n + 1` closes.
pub fn rsi(closes: &[Decimal], n: usize) -> Option<Decimal> {
    if n == 0 || closes.len() < n + 1 {
        return None;
    }
    let changes: Vec<Decimal> = closes.windows(2).map(|w| w[1] - w[0]).collect();
    let nd = Decimal::from(n);
    let gain = |c: &Decimal| (*c).max(Decimal::ZERO);
    let loss = |c: &Decimal| (-*c).max(Decimal::ZERO);
    let mut avg_gain: Decimal = changes[..n].iter().map(gain).sum::<Decimal>() / nd;
    let mut avg_loss: Decimal = changes[..n].iter().map(loss).sum::<Decimal>() / nd;
    for c in &changes[n..] {
        avg_gain = (avg_gain * (nd - Decimal::ONE) + gain(c)) / nd;
        avg_loss = (avg_loss * (nd - Decimal::ONE) + loss(c)) / nd;
    }
    let hundred = Decimal::ONE_HUNDRED;
    Some(if avg_loss.is_zero() {
        if avg_gain.is_zero() {
            Decimal::from(50)
        } else {
            hundred
        }
    } else {
        hundred - hundred / (Decimal::ONE + avg_gain / avg_loss)
    })
}

/// A bar's true range: the largest of its own range and its distance from the previous close.
pub fn true_range(bar: &Bar, prev_close: Decimal) -> Decimal {
    (bar.high - bar.low)
        .max((bar.high - prev_close).abs())
        .max((bar.low - prev_close).abs())
}

/// Wilder's average true range over `n` daily bars: the mean of the first `n` true ranges, then smoothed like the
/// RSI. Needs `n + 1` bars, since each true range needs the close before it.
pub fn atr(daily: &[Bar], n: usize) -> Option<Decimal> {
    if n == 0 || daily.len() < n + 1 {
        return None;
    }
    let trs: Vec<Decimal> = daily
        .windows(2)
        .map(|w| true_range(&w[1], w[0].close))
        .collect();
    let nd = Decimal::from(n);
    let mut a: Decimal = trs[..n].iter().sum::<Decimal>() / nd;
    for tr in &trs[n..] {
        a = (a * (nd - Decimal::ONE) + tr) / nd;
    }
    Some(a)
}

/// The highest high of the last `n` bars.
pub fn highest_high(bars: &[Bar], n: usize) -> Option<Decimal> {
    if n == 0 || bars.len() < n {
        return None;
    }
    bars[bars.len() - n..].iter().map(|b| b.high).max()
}

/// The daily figures, from earlier sessions' daily bars, oldest first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Daily {
    pub prev_close: Option<Decimal>,
    pub atr14: Option<Decimal>,
    pub sma5: Option<Decimal>,
    pub sma20: Option<Decimal>,
    pub sma50: Option<Decimal>,
    pub rsi2: Option<Decimal>,
    pub high20: Option<Decimal>,
}

impl Daily {
    pub fn from_bars(daily: &[Bar]) -> Daily {
        let closes: Vec<Decimal> = daily.iter().map(|b| b.close).collect();
        Daily {
            prev_close: closes.last().copied(),
            atr14: atr(daily, 14),
            sma5: sma(&closes, 5),
            sma20: sma(&closes, 20),
            sma50: sma(&closes, 50),
            rsi2: rsi(&closes, 2),
            high20: highest_high(daily, 20),
        }
    }
}

/// Builds each bar's [`Features`] through one session.
#[derive(Debug, Clone)]
pub struct Session {
    daily: Daily,
    /// Earlier sessions' 1-minute volumes, oldest first: `[session][minute - 1]`.
    volume_history: Vec<Vec<Decimal>>,
    price_volume: Decimal,
    volume: Decimal,
}

/// Sessions the relative volume averages over.
pub const REL_VOLUME_SESSIONS: usize = 10;

impl Session {
    pub fn new(daily: Daily, volume_history: Vec<Vec<Decimal>>) -> Session {
        Session {
            daily,
            volume_history,
            price_volume: Decimal::ZERO,
            volume: Decimal::ZERO,
        }
    }

    /// The features as `bar` closes, `minute` minutes after the open.
    pub fn next(&mut self, bar: &Bar, minute: u32, hold_or_exit_due: bool) -> Features {
        let typical = (bar.high + bar.low + bar.close) / Decimal::from(3);
        self.price_volume += typical * bar.volume;
        self.volume += bar.volume;
        let vwap = (!self.volume.is_zero()).then(|| self.price_volume / self.volume);
        Features {
            minute,
            hold_or_exit_due,
            vwap,
            rel_volume: self.rel_volume(bar.volume, minute),
            prev_close: self.daily.prev_close,
            atr14: self.daily.atr14,
            sma5: self.daily.sma5,
            sma20: self.daily.sma20,
            sma50: self.daily.sma50,
            rsi2: self.daily.rsi2,
            high20: self.daily.high20,
        }
    }

    /// Against the same minute's average over the last 10 sessions; `None` if any of them lacks that minute (an
    /// early close, or not enough history) or the average is 0.
    fn rel_volume(&self, volume: Decimal, minute: u32) -> Option<Decimal> {
        let n = self.volume_history.len();
        if n < REL_VOLUME_SESSIONS || minute == 0 {
            return None;
        }
        let i = minute as usize - 1;
        let same_minute: Option<Vec<Decimal>> = self.volume_history[n - REL_VOLUME_SESSIONS..]
            .iter()
            .map(|s| s.get(i).copied())
            .collect();
        let avg = sma(&same_minute?, REL_VOLUME_SESSIONS)?;
        (!avg.is_zero()).then(|| volume / avg)
    }
}
