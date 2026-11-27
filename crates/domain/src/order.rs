//! Orders: what to trade (`OrderSpec`) and the intent to send it (`OrderIntent`).
//!
//! `OrderSpec::new` refuses what `trd.OrderIntent`'s CHECK constraints refuse (V001), so an order the database
//! would turn down is turned down here first, with the same reason. Trading is long only (Doc 5): an entry buys
//! and everything else sells, so the side follows from the purpose.

use crate::env::EnvKind;
use crate::ids::{AccountId, BotId, IntentId, RiskDecisionId};
use crate::market::Symbol;
use rust_decimal::Decimal;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Side {
    Buy,
    Sell,
}

impl Side {
    pub const fn as_str(self) -> &'static str {
        match self {
            Side::Buy => "BUY",
            Side::Sell => "SELL",
        }
    }
}

/// What an order is for (`CK_Intent_Purpose`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Purpose {
    /// Opens a position.
    Entry,
    /// The protective stop.
    Stop,
    /// The profit target.
    Target,
    /// A strategy's exit.
    Exit,
    /// Your flatten, or the end-of-day one.
    Flatten,
}

impl Purpose {
    pub const fn as_str(self) -> &'static str {
        match self {
            Purpose::Entry => "ENTRY",
            Purpose::Stop => "STOP",
            Purpose::Target => "TARGET",
            Purpose::Exit => "EXIT",
            Purpose::Flatten => "FLATTEN",
        }
    }

    /// Long only: an entry buys, everything else sells (`CK_Intent_LongOnly`, `CK_Intent_ExitsSell`).
    pub const fn side(self) -> Side {
        match self {
            Purpose::Entry => Side::Buy,
            _ => Side::Sell,
        }
    }
}

/// The order type with exactly the prices it needs (`CK_Intent_Prices`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderType {
    Market,
    Limit { limit: Decimal },
    Stop { stop: Decimal },
    StopLimit { stop: Decimal, limit: Decimal },
}

impl OrderType {
    /// The database's `OrderType` text.
    pub const fn code(&self) -> &'static str {
        match self {
            OrderType::Market => "MKT",
            OrderType::Limit { .. } => "LMT",
            OrderType::Stop { .. } => "STP",
            OrderType::StopLimit { .. } => "STP_LMT",
        }
    }

    pub const fn limit_price(&self) -> Option<Decimal> {
        match self {
            OrderType::Limit { limit } | OrderType::StopLimit { limit, .. } => Some(*limit),
            _ => None,
        }
    }

    pub const fn stop_price(&self) -> Option<Decimal> {
        match self {
            OrderType::Stop { stop } | OrderType::StopLimit { stop, .. } => Some(*stop),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TimeInForce {
    Day,
    Gtc,
}

impl TimeInForce {
    pub const fn as_str(self) -> &'static str {
        match self {
            TimeInForce::Day => "DAY",
            TimeInForce::Gtc => "GTC",
        }
    }
}

/// Why an order spec was refused; each names the database constraint it mirrors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrderError {
    /// `CK_Intent_Qty`.
    QtyNotPositive(Decimal),
    /// `CK_Intent_Prices`.
    PriceNotPositive { which: &'static str, price: Decimal },
    /// `CK_Intent_EntryIsDay`: an entry never outlives its session.
    EntryMustBeDay,
    /// `CK_Intent_StopType`: a protective stop is a stop or stop-limit order.
    StopNeedsStopType,
}

impl fmt::Display for OrderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OrderError::QtyNotPositive(q) => {
                write!(f, "quantity {q} must be above zero (CK_Intent_Qty)")
            }
            OrderError::PriceNotPositive { which, price } => {
                write!(
                    f,
                    "{which} price {price} must be above zero (CK_Intent_Prices)"
                )
            }
            OrderError::EntryMustBeDay => {
                f.write_str("an entry must be a DAY order (CK_Intent_EntryIsDay)")
            }
            OrderError::StopNeedsStopType => {
                f.write_str("a protective stop must be a STP or STP_LMT order (CK_Intent_StopType)")
            }
        }
    }
}

impl std::error::Error for OrderError {}

/// What to trade, checked as the database checks it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderSpec {
    purpose: Purpose,
    qty: Decimal,
    order_type: OrderType,
    tif: TimeInForce,
}

impl OrderSpec {
    pub fn new(
        purpose: Purpose,
        qty: Decimal,
        order_type: OrderType,
        tif: TimeInForce,
    ) -> Result<Self, OrderError> {
        if qty <= Decimal::ZERO {
            return Err(OrderError::QtyNotPositive(qty));
        }
        for (which, price) in [
            ("limit", order_type.limit_price()),
            ("stop", order_type.stop_price()),
        ] {
            if let Some(price) = price.filter(|p| *p <= Decimal::ZERO) {
                return Err(OrderError::PriceNotPositive { which, price });
            }
        }
        if purpose == Purpose::Entry && tif != TimeInForce::Day {
            return Err(OrderError::EntryMustBeDay);
        }
        if purpose == Purpose::Stop && order_type.stop_price().is_none() {
            return Err(OrderError::StopNeedsStopType);
        }
        Ok(OrderSpec {
            purpose,
            qty,
            order_type,
            tif,
        })
    }

    pub fn purpose(&self) -> Purpose {
        self.purpose
    }
    pub fn side(&self) -> Side {
        self.purpose.side()
    }
    pub fn qty(&self) -> Decimal {
        self.qty
    }
    pub fn order_type(&self) -> OrderType {
        self.order_type
    }
    pub fn tif(&self) -> TimeInForce {
        self.tif
    }
}

/// An order the platform means to send, for one account in environment `E`. It is saved before it is sent, and
/// its id goes to IBKR as the `orderRef` (ORD-2, ORD-3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderIntent<E: EnvKind> {
    pub id: IntentId,
    pub account: AccountId<E>,
    /// `None` for your own actions, such as a flatten.
    pub bot: Option<BotId>,
    pub symbol: Symbol,
    pub spec: OrderSpec,
    pub risk_decision: RiskDecisionId,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    fn lmt(p: &str) -> OrderType {
        OrderType::Limit { limit: d(p) }
    }

    #[test]
    fn a_plain_entry_and_each_exit_pass() {
        let entry =
            OrderSpec::new(Purpose::Entry, d("10"), lmt("190.25"), TimeInForce::Day).unwrap();
        assert_eq!(
            (entry.side(), entry.qty(), entry.tif()),
            (Side::Buy, d("10"), TimeInForce::Day)
        );
        assert_eq!(entry.order_type().code(), "LMT");
        let stop = OrderType::Stop { stop: d("185") };
        let s = OrderSpec::new(Purpose::Stop, d("10"), stop, TimeInForce::Gtc).unwrap();
        assert_eq!((s.purpose(), s.side()), (Purpose::Stop, Side::Sell));
        for p in [Purpose::Target, Purpose::Exit, Purpose::Flatten] {
            assert_eq!(
                OrderSpec::new(p, d("10"), OrderType::Market, TimeInForce::Day)
                    .unwrap()
                    .side(),
                Side::Sell
            );
        }
    }

    #[test]
    fn quantity_on_both_sides_of_zero() {
        assert!(
            OrderSpec::new(
                Purpose::Exit,
                d("0.0001"),
                OrderType::Market,
                TimeInForce::Day
            )
            .is_ok()
        );
        assert_eq!(
            OrderSpec::new(Purpose::Exit, d("0"), OrderType::Market, TimeInForce::Day),
            Err(OrderError::QtyNotPositive(d("0")))
        );
        assert_eq!(
            OrderSpec::new(Purpose::Exit, d("-1"), OrderType::Market, TimeInForce::Day),
            Err(OrderError::QtyNotPositive(d("-1")))
        );
    }

    #[test]
    fn every_price_on_both_sides_of_zero() {
        let cases = [
            (OrderType::Limit { limit: d("0") }, "limit"),
            (OrderType::Stop { stop: d("0") }, "stop"),
            (
                OrderType::StopLimit {
                    stop: d("0"),
                    limit: d("1"),
                },
                "stop",
            ),
            (
                OrderType::StopLimit {
                    stop: d("1"),
                    limit: d("0"),
                },
                "limit",
            ),
            (
                OrderType::StopLimit {
                    stop: d("1"),
                    limit: d("-0.01"),
                },
                "limit",
            ),
        ];
        for (t, which) in cases {
            match OrderSpec::new(Purpose::Exit, d("1"), t, TimeInForce::Day) {
                Err(OrderError::PriceNotPositive { which: w, .. }) => assert_eq!(w, which, "{t:?}"),
                other => panic!("{t:?}: {other:?}"),
            }
        }
        let tiny = OrderType::StopLimit {
            stop: d("0.0001"),
            limit: d("0.0001"),
        };
        assert!(OrderSpec::new(Purpose::Exit, d("1"), tiny, TimeInForce::Day).is_ok());
    }

    #[test]
    fn an_entry_is_a_day_order() {
        assert_eq!(
            OrderSpec::new(Purpose::Entry, d("1"), lmt("10"), TimeInForce::Gtc),
            Err(OrderError::EntryMustBeDay)
        );
        assert!(OrderSpec::new(Purpose::Exit, d("1"), lmt("10"), TimeInForce::Gtc).is_ok());
    }

    #[test]
    fn a_protective_stop_is_a_stop_order() {
        for t in [OrderType::Market, lmt("10")] {
            assert_eq!(
                OrderSpec::new(Purpose::Stop, d("1"), t, TimeInForce::Gtc),
                Err(OrderError::StopNeedsStopType)
            );
        }
        let sl = OrderType::StopLimit {
            stop: d("10"),
            limit: d("9.9"),
        };
        assert!(OrderSpec::new(Purpose::Stop, d("1"), sl, TimeInForce::Gtc).is_ok());
        assert!(OrderSpec::new(Purpose::Target, d("1"), lmt("12"), TimeInForce::Gtc).is_ok());
    }

    #[test]
    fn the_database_texts() {
        let t = [
            OrderType::Market.code(),
            lmt("1").code(),
            OrderType::Stop { stop: d("1") }.code(),
            OrderType::StopLimit {
                stop: d("1"),
                limit: d("1"),
            }
            .code(),
        ];
        assert_eq!(t, ["MKT", "LMT", "STP", "STP_LMT"]);
        let p = [
            Purpose::Entry,
            Purpose::Stop,
            Purpose::Target,
            Purpose::Exit,
            Purpose::Flatten,
        ]
        .map(Purpose::as_str);
        assert_eq!(p, ["ENTRY", "STOP", "TARGET", "EXIT", "FLATTEN"]);
        assert_eq!([Side::Buy.as_str(), Side::Sell.as_str()], ["BUY", "SELL"]);
        assert_eq!(
            [TimeInForce::Day.as_str(), TimeInForce::Gtc.as_str()],
            ["DAY", "GTC"]
        );
        assert!(
            OrderError::EntryMustBeDay
                .to_string()
                .contains("CK_Intent_EntryIsDay")
        );
        assert!(
            OrderError::QtyNotPositive(d("0"))
                .to_string()
                .contains("CK_Intent_Qty")
        );
    }
}
