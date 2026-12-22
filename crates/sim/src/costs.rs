//! What Virtual charges, from IBKR Canada's published prices (Doc 9).
//!
//! - Two price plans for US stocks ([`Plan`]), each with a price a share, a minimum an order and a maximum of 1% of
//!   the trade value; when the maximum is below the minimum, the maximum applies. Fixed is USD 0.005 a share and at
//!   least USD 1.00, with exchange and clearing fees included. Tiered is USD 0.0035 a share (up to 300,000 shares a
//!   month) and at least USD 0.35, with those fees on top.
//! - Regulatory fees on top of either: the SEC fee on the value of sales, FINRA's Trading Activity Fee on
//!   shares sold, and the CAT fee on shares traded. They change during the year, so they are
//!   settings, not constants.
//! - A modified order, and an order still open the next day, count as new orders for the
//!   minimum; a `Segment` is one such order.
//! - CAD to USD: IBKR's automatic conversion adds about 0.03% to the rate.

use crate::engine::Side;
use rust_decimal::{Decimal, RoundingStrategy};

/// Which of IBKR's two price plans the account is on. You pick it in IBKR's own settings; here it says what Virtual
/// charges and what the cost check counts on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Plan {
    Fixed,
    #[default]
    Tiered,
}

impl Plan {
    /// Its name in the settings and on the API.
    pub fn code(self) -> &'static str {
        match self {
            Plan::Fixed => "FIXED",
            Plan::Tiered => "TIERED",
        }
    }

    pub fn from_code(s: &str) -> Option<Plan> {
        [Plan::Fixed, Plan::Tiered]
            .into_iter()
            .find(|p| p.code() == s)
    }
}

/// What an order pays under a plan, regulatory fees aside.
#[derive(Clone, Debug, PartialEq)]
pub struct Schedule {
    /// IBKR's commission: a price a share, the least an order pays, and the most as a share of its value.
    pub per_share: Decimal,
    pub min: Decimal,
    pub max_rate: Decimal,
    /// The exchange's fee, per share. Every fill is charged as one that takes the displayed price, at the highest
    /// fee an exchange may ask, and none gets the rebate for adding to the book, so the real cost is at most this.
    pub exchange_per_share: Decimal,
    /// The clearing house's fee (NSCC and DTC), per share, and the most as a share of the order's value.
    pub clearing_per_share: Decimal,
    pub clearing_max_rate: Decimal,
    /// NYSE's and FINRA's fees that IBKR passes on, times its commission.
    pub pass_through: Decimal,
}

impl Schedule {
    /// The plan's prices on IBKR Canada's stock commissions page, read on 22 Dec 2026. The exchange fee is the cap in
    /// the SEC's Rule 610(c), USD 0.0030 a share, which a lower one replaces in November 2027.
    pub fn of(plan: Plan) -> Schedule {
        let none = Decimal::ZERO;
        match plan {
            Plan::Fixed => Schedule {
                per_share: Decimal::new(5, 3),
                min: Decimal::ONE,
                max_rate: Decimal::new(1, 2),
                exchange_per_share: none,
                clearing_per_share: none,
                clearing_max_rate: none,
                pass_through: none,
            },
            Plan::Tiered => Schedule {
                per_share: Decimal::new(35, 4),
                min: Decimal::new(35, 2),
                max_rate: Decimal::new(1, 2),
                exchange_per_share: Decimal::new(3, 3),
                clearing_per_share: Decimal::new(2, 4),
                clearing_max_rate: Decimal::new(5, 3),
                // NYSE 0.000175 and FINRA 0.000563.
                pass_through: Decimal::new(738, 6),
            },
        }
    }

    /// What an order pays for its total shares and value.
    pub fn order(&self, qty: Decimal, value: Decimal) -> Decimal {
        let commission = (qty * self.per_share)
            .max(self.min)
            .min(value * self.max_rate);
        commission * (Decimal::ONE + self.pass_through)
            + qty * self.exchange_per_share
            + (qty * self.clearing_per_share).min(value * self.clearing_max_rate)
    }
}

/// One order for the minimum: the same order id, version and trading day. Each execution pays
/// the rise in the order's cost so far, so partial fills add up to the whole order's.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Segment {
    qty: Decimal,
    value: Decimal,
    charged: Decimal,
}

impl Segment {
    pub fn execution(&mut self, s: &Schedule, qty: Decimal, price: Decimal) -> Decimal {
        self.qty += qty;
        self.value += qty * price;
        let total = s.order(self.qty, self.value);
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
    fn the_fixed_plan_matches_ibkrs_rules_and_example() {
        let f = Schedule::of(Plan::Fixed);
        let c = |qty: &str, price: &str| f.order(d(qty), d(qty) * d(price));
        // IBKR's example: 10 shares of a USD 0.20 stock pay USD 0.02.
        assert_eq!(c("10", "0.20"), d("0.02"));
        assert_eq!(c("100", "50"), d("1.00"));
        assert_eq!(c("1000", "5"), d("5.000"));
        assert_eq!(c("200", "0.40"), d("0.80"));
    }

    #[test]
    fn the_tiered_plan_has_a_lower_minimum_and_the_exchanges_fees_on_top() {
        let t = Schedule::of(Plan::Tiered);
        let c = |qty: &str, price: &str| t.order(d(qty), d(qty) * d(price));
        // 4 shares at USD 35: the USD 0.35 minimum, 0.000738 of it passed on, 4 x 0.0030 and 4 x 0.0002.
        assert_eq!(c("4", "35"), d("0.35") + d("0.0002583") + d("0.0128"));
        // 1,000 shares at USD 5: 0.0035 a share, so 3.50, and 3.20 of exchange and clearing fees.
        assert_eq!(c("1000", "5"), d("3.50") + d("0.002583") + d("3.2"));
        // One share at USD 20: 1% of the value is below the minimum.
        assert_eq!(c("1", "20"), d("0.20") + d("0.0001476") + d("0.0032"));
        // A stock under 4 cents: clearing is at most half a percent of the value.
        assert_eq!(
            c("1000", "0.02"),
            d("0.20") + d("0.0001476") + d("3") + d("0.1")
        );
        // At this account's size an order costs about a third of what it does on Fixed.
        let fixed = Schedule::of(Plan::Fixed).order(d("4"), d("140"));
        assert!(c("4", "35") * d("2.7") < fixed);
    }

    #[test]
    fn a_plans_name_reads_back() {
        for p in [Plan::Fixed, Plan::Tiered] {
            assert_eq!(Plan::from_code(p.code()), Some(p));
        }
        assert_eq!(Plan::from_code("tiered"), None);
        assert_eq!(Plan::default(), Plan::Tiered);
    }

    #[test]
    fn partial_fills_of_one_order_pay_the_minimum_once() {
        let f = Schedule::of(Plan::Fixed);
        let mut s = Segment::default();
        let paid: Vec<Decimal> = [50, 50, 300]
            .iter()
            .map(|q| s.execution(&f, Decimal::from(*q), d("20")))
            .collect();
        assert_eq!(paid, vec![d("1.00"), d("0"), d("1.00")]);
        // A modified order is a new segment, so it pays the minimum again.
        let mut after_modify = Segment::default();
        assert_eq!(after_modify.execution(&f, d("50"), d("20")), d("1.00"));
        // On Tiered the second fill pays its exchange and clearing fees, and no second minimum.
        let t = Schedule::of(Plan::Tiered);
        let mut s = Segment::default();
        assert_eq!(s.execution(&t, d("3"), d("35")), d("0.3598583"));
        assert_eq!(s.execution(&t, d("1"), d("35")), d("0.0032"));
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
