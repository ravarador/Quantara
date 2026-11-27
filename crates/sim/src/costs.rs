//! What Virtual charges, from IBKR Canada's published prices (Doc 9).
//!
//! - Fixed pricing for US stocks: USD 0.005 a share, at least USD 1.00 and at most 1% of the
//!   trade value an order; when the maximum is below the minimum, the maximum applies.
//! - Regulatory fees on top: the SEC fee on the value of sales, FINRA's Trading Activity Fee on
//!   shares sold, and the CAT fee on shares traded. They change during the year, so they are
//!   settings, not constants.
//! - A modified order, and an order still open the next day, count as new orders for the
//!   minimum; a `Segment` is one such order.
//! - CAD to USD: IBKR's automatic conversion adds about 0.03% to the rate.

use crate::engine::Side;
use rust_decimal::{Decimal, RoundingStrategy};

#[derive(Clone, Debug, PartialEq)]
pub struct Fixed {
    pub per_share: Decimal,
    pub min: Decimal,
    pub max_rate: Decimal,
}

impl Default for Fixed {
    fn default() -> Self {
        Fixed {
            per_share: Decimal::new(5, 3),
            min: Decimal::ONE,
            max_rate: Decimal::new(1, 2),
        }
    }
}

/// The commission for an order's total shares and value.
pub fn fixed_commission(f: &Fixed, qty: Decimal, value: Decimal) -> Decimal {
    (qty * f.per_share).max(f.min).min(value * f.max_rate)
}

/// One order for the minimum: the same order id, version and trading day. Each execution pays
/// the rise in the order's commission so far, so partial fills add up to the whole order's.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Segment {
    qty: Decimal,
    value: Decimal,
    charged: Decimal,
}

impl Segment {
    pub fn execution(&mut self, f: &Fixed, qty: Decimal, price: Decimal) -> Decimal {
        self.qty += qty;
        self.value += qty * price;
        let total = fixed_commission(f, self.qty, self.value);
        let c = total - self.charged;
        self.charged = total;
        c
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RegFees {
    /// SEC fee, times the value of sales.
    pub sec_rate: Decimal,
    /// FINRA Trading Activity Fee, per share sold, with its cap per trade if there is one.
    pub taf_per_share: Decimal,
    pub taf_max: Option<Decimal>,
    /// FINRA CAT fee, per share traded.
    pub cat_per_share: Decimal,
}

impl Default for RegFees {
    /// The rates on IBKR Canada's stock commissions page on 26 Nov 2026; the TAF is on a fee
    /// holiday until 31 Dec 2026.
    fn default() -> Self {
        RegFees {
            sec_rate: Decimal::new(206, 7),
            taf_per_share: Decimal::ZERO,
            taf_max: None,
            cat_per_share: Decimal::new(3, 6),
        }
    }
}

pub fn reg_fees(r: &RegFees, side: Side, qty: Decimal, price: Decimal) -> Decimal {
    let mut fee = qty * r.cat_per_share;
    if side == Side::Sell {
        fee += qty * price * r.sec_rate;
        let taf = qty * r.taf_per_share;
        fee += r.taf_max.map_or(taf, |m| taf.min(m));
    }
    fee
}

#[derive(Clone, Debug, PartialEq)]
pub struct FxBuy {
    /// CAD paid for the USD, at the USD.CAD ask, rounded up to the cent.
    pub cad: Decimal,
    /// The conversion's cost in CAD, rounded up to the cent.
    pub fee_cad: Decimal,
}

/// Buying `usd` with CAD at `ask` (CAD for one USD), with a fee of `fee_rate` of the CAD amount.
pub fn buy_usd(usd: Decimal, ask: Decimal, fee_rate: Decimal) -> FxBuy {
    let up = |x: Decimal| x.round_dp_with_strategy(2, RoundingStrategy::ToPositiveInfinity);
    let cad = usd * ask;
    FxBuy {
        cad: up(cad),
        fee_cad: up(cad * fee_rate),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        s.parse().expect("decimal")
    }

    #[test]
    fn fixed_commission_matches_ibkrs_rules_and_example() {
        let f = Fixed::default();
        let c = |qty: &str, price: &str| fixed_commission(&f, d(qty), d(qty) * d(price));
        // IBKR's example: 10 shares of a USD 0.20 stock pay USD 0.02.
        assert_eq!(c("10", "0.20"), d("0.02"));
        assert_eq!(c("100", "50"), d("1.00"));
        assert_eq!(c("1000", "5"), d("5.000"));
        assert_eq!(c("200", "0.40"), d("0.80"));
    }

    #[test]
    fn partial_fills_of_one_order_pay_the_minimum_once() {
        let f = Fixed::default();
        let mut s = Segment::default();
        let paid: Vec<Decimal> = [50, 50, 300]
            .iter()
            .map(|q| s.execution(&f, Decimal::from(*q), d("20")))
            .collect();
        assert_eq!(paid, vec![d("1.00"), d("0"), d("1.00")]);
        // A modified order is a new segment, so it pays the minimum again.
        let mut after_modify = Segment::default();
        assert_eq!(after_modify.execution(&f, d("50"), d("20")), d("1.00"));
    }

    #[test]
    fn regulatory_fees_fall_mostly_on_sales() {
        let r = RegFees::default();
        assert_eq!(reg_fees(&r, Side::Sell, d("1000"), d("20")), d("0.415"));
        assert_eq!(reg_fees(&r, Side::Buy, d("1000"), d("20")), d("0.003"));
        // Made-up TAF settings, to show the cap per trade works once the fee holiday ends.
        let with_taf = RegFees {
            taf_per_share: d("0.0002"),
            taf_max: Some(d("5.00")),
            ..RegFees::default()
        };
        assert_eq!(
            reg_fees(&with_taf, Side::Sell, d("100000"), d("1")),
            d("2.06") + d("5.00") + d("0.3")
        );
    }

    #[test]
    fn buying_usd_rounds_against_us() {
        let fx = buy_usd(d("10000"), d("1.4000"), d("0.0003"));
        assert_eq!(fx.cad, d("14000.00"));
        assert_eq!(fx.fee_cad, d("4.20"));
        let odd = buy_usd(d("1234.56"), d("1.38765"), d("0.0003"));
        assert_eq!(odd.cad, d("1713.14"));
        assert_eq!(odd.fee_cad, d("0.52"));
    }
}
