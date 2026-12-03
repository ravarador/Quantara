//! The cash plan's conversion order as the adapter keeps it (Doc 8, 8.10; Doc 5, 5.11).
//!
//! A conversion is one Day BUY limit order on USD.CAD. It is not a trade: it has no intent, it is known at IBKR
//! by a reference of its own, `FX:` and the session's date, and it never reaches the account actor. So the
//! adapter keeps what IBKR says of it here, from the update stream and from IBKR's lists, and whoever placed it
//! reads it with [`crate::adapter::IbkrAdapter::fx_order`]. After a restart the lists give it back by its
//! reference alone, as they give an order back by its intent.

use crate::orders::{Direction, round_to_tick};
use ports::BrokerStatus;
use rust_decimal::Decimal;

/// What every conversion order's `orderRef` starts with. It is not an intent id, so nothing that looks for the
/// desk's own orders takes a conversion for one.
pub const REF_PREFIX: &str = "FX:";

/// IBKR's commission on a conversion (Doc 8, 8.10): 0.20 basis points of the trade's value, at least USD 2.00.
pub const COMMISSION_RATE: Decimal = Decimal::from_parts(2, 0, 0, false, 5);
pub const COMMISSION_MIN_USD: Decimal = Decimal::from_parts(2, 0, 0, false, 0);

/// Whether an `orderRef` names a conversion order.
pub fn is_fx_ref(order_ref: &str) -> bool {
    order_ref.starts_with(REF_PREFIX) && order_ref.len() > REF_PREFIX.len()
}

/// The limit for a conversion: the ask rounded up to the pair's tick (8.10). `None` without an ask or a tick.
pub fn limit_from_ask(ask: Decimal, tick: Decimal) -> Option<Decimal> {
    (ask > Decimal::ZERO && tick > Decimal::ZERO)
        .then(|| round_to_tick(ask, tick, Direction::Up).normalize())
}

/// What IBKR's price list says a conversion of `usd` costs, in USD: for a commission IBKR never reported.
pub fn estimated_commission_usd(usd: Decimal) -> Decimal {
    (usd * COMMISSION_RATE).max(COMMISSION_MIN_USD)
}

/// IBKR's commission for one fill of a conversion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FxCommission {
    pub amount: Decimal,
    /// The currency IBKR charged it in, as IBKR names it.
    pub currency: String,
}

/// One fill of a conversion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FxFill {
    pub exec_id: String,
    /// USD bought.
    pub usd: Decimal,
    /// CAD paid for one USD.
    pub rate: Decimal,
    /// `None` until IBKR reports it.
    pub commission: Option<FxCommission>,
}

/// A conversion order as far as the adapter knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FxOrder {
    pub reference: String,
    /// `None` for an order only seen in the completed list or by its fills, which carry no usable order id.
    pub order_id: Option<i32>,
    pub status: BrokerStatus,
    /// USD ordered, where known.
    pub usd: Option<Decimal>,
    /// The limit as last sent or listed, in CAD for one USD.
    pub limit: Option<Decimal>,
    pub fills: Vec<FxFill>,
    /// IBKR's words, when it rejected the order or a change to it.
    pub rejected: Option<String>,
    /// A cancel was asked for.
    pub cancel_asked: bool,
}

impl FxOrder {
    pub(crate) fn new(reference: &str) -> FxOrder {
        FxOrder {
            reference: reference.to_string(),
            order_id: None,
            status: BrokerStatus::Unknown,
            usd: None,
            limit: None,
            fills: Vec::new(),
            rejected: None,
            cancel_asked: false,
        }
    }

    /// The order can't fill any more.
    pub fn ended(&self) -> bool {
        matches!(self.status, BrokerStatus::Filled | BrokerStatus::Cancelled)
    }

    pub fn filled_usd(&self) -> Decimal {
        self.fills.iter().map(|f| f.usd).sum()
    }

    /// CAD paid for the USD bought, before the commission.
    pub fn paid_cad(&self) -> Decimal {
        self.fills.iter().map(|f| f.usd * f.rate).sum()
    }

    /// Every fill has its commission.
    pub fn commissions_in(&self) -> bool {
        self.fills.iter().all(|f| f.commission.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    #[test]
    fn a_reference_is_fx_and_a_date_or_more() {
        assert!(is_fx_ref("FX:2026-12-03"));
        assert!(!is_fx_ref("FX:"));
        assert!(!is_fx_ref("fx:2026-12-03"));
        assert!(!is_fx_ref("0197a1b2-0000-7000-8000-000000000001"));
        assert!(!is_fx_ref(""));
    }

    #[test]
    fn the_limit_is_the_ask_rounded_up_to_the_tick() {
        let tick = d("0.00005");
        assert_eq!(limit_from_ask(d("1.40121"), tick), Some(d("1.40125")));
        assert_eq!(limit_from_ask(d("1.40125"), tick), Some(d("1.40125")));
        assert_eq!(limit_from_ask(d("1.401251"), tick), Some(d("1.4013")));
        assert_eq!(limit_from_ask(d("0"), tick), None);
        assert_eq!(limit_from_ask(d("1.4"), d("0")), None);
        assert_eq!(limit_from_ask(d("-1.4"), tick), None);
    }

    #[test]
    fn the_estimate_is_a_fifth_of_a_basis_point_and_at_least_two_dollars() {
        assert_eq!(estimated_commission_usd(d("25000")), d("2"));
        assert_eq!(estimated_commission_usd(d("100000")), d("2.00000"));
        assert_eq!(estimated_commission_usd(d("100001")), d("2.00002"));
        assert_eq!(estimated_commission_usd(d("1000000")), d("20"));
    }

    #[test]
    fn an_orders_totals_come_from_its_fills() {
        let mut o = FxOrder::new("FX:2026-12-03");
        assert!(!o.ended());
        assert!(o.commissions_in(), "no fill lacks one");
        o.fills.push(FxFill {
            exec_id: "a.01".into(),
            usd: d("10000"),
            rate: d("1.4001"),
            commission: Some(FxCommission {
                amount: d("2"),
                currency: "USD".into(),
            }),
        });
        o.fills.push(FxFill {
            exec_id: "b.01".into(),
            usd: d("15000"),
            rate: d("1.4002"),
            commission: None,
        });
        assert_eq!(o.filled_usd(), d("25000"));
        assert_eq!(o.paid_cad(), d("35004"));
        assert!(!o.commissions_in());
        o.status = BrokerStatus::Filled;
        assert!(o.ended());
        o.status = BrokerStatus::Cancelled;
        assert!(o.ended());
        o.status = BrokerStatus::Working;
        assert!(!o.ended());
    }
}
