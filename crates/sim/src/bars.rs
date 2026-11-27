//! Filling from 1-minute bars (Doc 9): replaying working orders over the minutes missed while
//! the service was down, and backtests (BT-1, BT-2). A bar can only fill orders that were
//! working before it started, so nothing sees the future. Inside a bar the order of prices is
//! unknown, so the rules take the worse case: the stop before the take-profit, a limit only on a
//! trade through it, and no take-profit for shares bought in the same bar.

use rust_decimal::Decimal;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bar {
    pub open: Decimal,
    pub high: Decimal,
    pub low: Decimal,
    pub close: Decimal,
    pub volume: Decimal,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BarParams {
    /// Half the stock's usual spread, measured from its recorded 5-second bid and ask.
    pub half_spread: Decimal,
    /// Ticks lost on a fill at the open or after a stop.
    pub slip_ticks: u32,
    /// The most of a bar's volume a limit order may take.
    pub participation: Decimal,
    pub tick: Decimal,
}

impl Default for BarParams {
    fn default() -> Self {
        BarParams {
            half_spread: Decimal::new(1, 2),
            slip_ticks: 1,
            participation: Decimal::new(1, 1),
            tick: Decimal::new(1, 2),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BarFill {
    Entry { qty: Decimal, price: Decimal },
    TakeProfit { qty: Decimal, price: Decimal },
    Stop { qty: Decimal, price: Decimal },
}

/// An entry bracket working across bars: BUY LMT entry, SELL LMT take-profit, SELL STP stop.
#[derive(Clone, Debug, PartialEq)]
pub struct BarBracket {
    pub entry: Decimal,
    pub take_profit: Decimal,
    pub stop: Decimal,
    pub qty: Decimal,
    pub bought: Decimal,
    pub sold: Decimal,
    /// The entry can still buy: not yet filled, not expired.
    pub entry_working: bool,
}

impl BarBracket {
    pub fn new(entry: Decimal, take_profit: Decimal, stop: Decimal, qty: Decimal) -> Self {
        BarBracket {
            entry,
            take_profit,
            stop,
            qty,
            bought: Decimal::ZERO,
            sold: Decimal::ZERO,
            entry_working: true,
        }
    }

    pub fn held(&self) -> Decimal {
        self.bought - self.sold
    }

    /// Applies one bar that started after every order here was working.
    pub fn step(&mut self, bar: &Bar, p: &BarParams) -> Vec<BarFill> {
        let mut fills = Vec::new();
        let cap = (bar.volume * p.participation).floor();
        let slip = p.tick * Decimal::from(p.slip_ticks);
        let held_before = self.held();

        // The entry: at the open if the ask was already at or below the limit, otherwise only on
        // a trade below the limit.
        if self.entry_working && self.bought < self.qty {
            let ask_at_open = bar.open + p.half_spread;
            let price = if ask_at_open <= self.entry {
                Some((ask_at_open + slip).min(self.entry))
            } else if bar.low < self.entry {
                Some(self.entry)
            } else {
                None
            };
            if let Some(price) = price {
                let qty = (self.qty - self.bought).min(cap);
                if qty > Decimal::ZERO {
                    self.bought += qty;
                    fills.push(BarFill::Entry { qty, price });
                }
            }
            if self.bought >= self.qty {
                self.entry_working = false;
            }
        }

        // The stop first: it sells everything held, at the open if the bar gapped below it.
        let held = self.held();
        if held > Decimal::ZERO && bar.low <= self.stop {
            let base = bar.open.min(self.stop);
            let price = (base - p.half_spread - slip).max(p.tick);
            self.sold += held;
            fills.push(BarFill::Stop { qty: held, price });
            return fills;
        }

        // The take-profit, for shares held before this bar only.
        if held_before > Decimal::ZERO {
            let bid_at_open = bar.open - p.half_spread;
            let price = if bid_at_open >= self.take_profit {
                Some((bid_at_open - slip).max(self.take_profit))
            } else if bar.high > self.take_profit {
                Some(self.take_profit)
            } else {
                None
            };
            if let Some(price) = price {
                let qty = held_before.min(cap);
                if qty > Decimal::ZERO {
                    self.sold += qty;
                    fills.push(BarFill::TakeProfit { qty, price });
                }
            }
        }
        fills
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        s.parse().expect("decimal")
    }

    fn bar(open: &str, high: &str, low: &str, close: &str, volume: u32) -> Bar {
        Bar {
            open: d(open),
            high: d(high),
            low: d(low),
            close: d(close),
            volume: Decimal::from(volume),
        }
    }

    fn holding(qty: u32) -> BarBracket {
        let mut b = BarBracket::new(d("10.00"), d("10.50"), d("9.80"), Decimal::from(qty));
        b.bought = Decimal::from(qty);
        b.entry_working = false;
        b
    }

    #[test]
    fn a_gap_below_the_stop_sells_at_the_open_less_spread_and_slip() {
        let mut b = holding(100);
        let f = b.step(
            &bar("9.50", "9.60", "9.40", "9.55", 10_000),
            &BarParams::default(),
        );
        assert_eq!(
            f,
            vec![BarFill::Stop {
                qty: d("100"),
                price: d("9.48"),
            }]
        );
    }

    #[test]
    fn a_bar_that_reaches_both_exits_counts_as_the_stop() {
        let mut b = holding(100);
        let f = b.step(
            &bar("10.10", "10.60", "9.80", "10.20", 10_000),
            &BarParams::default(),
        );
        assert_eq!(
            f,
            vec![BarFill::Stop {
                qty: d("100"),
                price: d("9.78"),
            }]
        );
    }

    #[test]
    fn a_buy_limit_needs_a_trade_below_it() {
        let p = BarParams::default();
        let mut b = BarBracket::new(d("10.00"), d("10.50"), d("9.80"), d("100"));
        assert!(
            b.step(&bar("10.05", "10.08", "10.00", "10.04", 10_000), &p)
                .is_empty()
        );
        assert_eq!(
            b.step(&bar("10.05", "10.08", "9.99", "10.04", 10_000), &p),
            vec![BarFill::Entry {
                qty: d("100"),
                price: d("10.00"),
            }]
        );
    }

    #[test]
    fn a_fill_takes_at_most_a_tenth_of_the_bar() {
        let mut b = BarBracket::new(d("10.00"), d("10.50"), d("9.80"), d("300"));
        let f = b.step(
            &bar("9.95", "10.02", "9.90", "9.97", 1_234),
            &BarParams::default(),
        );
        assert_eq!(
            f,
            vec![BarFill::Entry {
                qty: d("123"),
                price: d("9.97"),
            }]
        );
        assert!(b.entry_working);
    }

    #[test]
    fn shares_bought_in_a_bar_can_be_stopped_out_in_it_but_not_take_profit() {
        let p = BarParams::default();
        let mut b = BarBracket::new(d("10.00"), d("10.50"), d("9.80"), d("100"));
        // Bought on a dip that also went through the stop: the worse case is both.
        let f = b.step(&bar("10.05", "10.06", "9.75", "9.90", 10_000), &p);
        assert_eq!(
            f,
            vec![
                BarFill::Entry {
                    qty: d("100"),
                    price: d("10.00"),
                },
                BarFill::Stop {
                    qty: d("100"),
                    price: d("9.78"),
                },
            ]
        );
        // Bought, and the same bar reached the target: no take-profit until the next bar.
        let mut c = BarBracket::new(d("10.00"), d("10.50"), d("9.80"), d("100"));
        assert_eq!(
            c.step(&bar("10.05", "10.60", "9.95", "10.40", 10_000), &p)
                .len(),
            1
        );
        // A high exactly at the target is not a trade through it.
        assert!(
            c.step(&bar("10.40", "10.50", "10.30", "10.45", 10_000), &p)
                .is_empty()
        );
        assert_eq!(
            c.step(&bar("10.40", "10.55", "10.30", "10.50", 10_000), &p),
            vec![BarFill::TakeProfit {
                qty: d("100"),
                price: d("10.50"),
            }]
        );
    }
    #[test]
    fn an_ask_at_the_limit_at_the_open_fills_even_with_no_spread() {
        let p = BarParams {
            half_spread: Decimal::ZERO,
            ..BarParams::default()
        };
        let mut b = BarBracket::new(d("10.00"), d("10.50"), d("9.80"), d("100"));
        assert_eq!(
            b.step(&bar("10.00", "10.05", "10.00", "10.02", 10_000), &p),
            vec![BarFill::Entry {
                qty: d("100"),
                price: d("10.00"),
            }]
        );
    }
    #[test]
    fn a_stop_in_a_bar_never_sells_below_one_cent() {
        let mut b = BarBracket::new(d("0.05"), d("0.08"), d("0.03"), d("100"));
        b.bought = d("100");
        b.entry_working = false;
        assert_eq!(
            b.step(
                &bar("0.02", "0.02", "0.01", "0.01", 10_000),
                &BarParams::default()
            ),
            vec![BarFill::Stop {
                qty: d("100"),
                price: d("0.01"),
            }]
        );
    }
}
