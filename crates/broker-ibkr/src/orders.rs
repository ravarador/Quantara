//! Order builders for the IBKR adapter, on ibapi 5.8.0 types.
//!
//! Prices and quantities stay `Decimal` until this module; they become `f64` here, after the
//! tick check, and a value that would not print back as the same decimal is refused.

use ibapi::contracts::Contract;
use ibapi::orders::builder::BracketPrices;
use ibapi::orders::{Action, Order, TimeInForce, order_builder};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use std::str::FromStr;

/// US stocks at USD 1 or more are priced in cents; the bot never trades below USD 5 (R14).
pub const STOCK_TICK: Decimal = Decimal::from_parts(1, 0, 0, false, 2);
/// Largest share quantity the adapter will send; a backstop, far above any sized order.
pub const MAX_SHARES: i64 = 1_000_000;

#[derive(Debug, Clone, PartialEq)]
pub enum OrderError {
    Quantity(Decimal),
    NotPositive(&'static str),
    NotOnTick(&'static str, Decimal),
    WrongSide,
    NotRepresentable(Decimal),
    Builder(String),
    NotAStop,
    StopDown { old: Decimal, new: Decimal },
    NotASellLimit,
    NotASell,
    QuantityUp { old: Decimal, new: Decimal },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Down,
    Up,
}

/// Rounds to the tick. Sizing uses the direction that never adds risk: a buy limit down, a
/// take-profit up, a protective stop up.
pub fn round_to_tick(price: Decimal, tick: Decimal, dir: Direction) -> Decimal {
    let steps = price / tick;
    let steps = match dir {
        Direction::Down => steps.floor(),
        Direction::Up => steps.ceil(),
    };
    steps * tick
}

/// Converts for ibapi, refusing a value whose `f64` would not print back as the same decimal.
pub fn to_wire(d: Decimal) -> Result<f64, OrderError> {
    let f = d.to_f64().ok_or(OrderError::NotRepresentable(d))?;
    if !f.is_finite() {
        return Err(OrderError::NotRepresentable(d));
    }
    match Decimal::from_str(&f.to_string()) {
        Ok(back) if back == d => Ok(f),
        _ => Err(OrderError::NotRepresentable(d)),
    }
}

fn shares(q: Decimal) -> Result<f64, OrderError> {
    if q < Decimal::ONE || q.fract() != Decimal::ZERO || q > Decimal::from(MAX_SHARES) {
        return Err(OrderError::Quantity(q));
    }
    to_wire(q)
}

fn on_tick(name: &'static str, p: Decimal, tick: Decimal) -> Result<f64, OrderError> {
    if p <= Decimal::ZERO {
        return Err(OrderError::NotPositive(name));
    }
    if round_to_tick(p, tick, Direction::Down) != p {
        return Err(OrderError::NotOnTick(name, p));
    }
    to_wire(p)
}

/// One entry with its protective stop and take-profit, already sized and approved by risk.
#[derive(Debug, Clone)]
pub struct BracketPlan<'a> {
    /// The parent's IBKR order id; the take-profit and stop get the next two.
    pub first_order_id: i32,
    pub account: &'a str,
    /// Intent ids (GUIDs) of the entry, take-profit and stop. Each goes to IBKR as `orderRef`.
    pub intent_ids: [&'a str; 3],
    pub qty: Decimal,
    pub entry_limit: Decimal,
    pub take_profit: Decimal,
    pub stop: Decimal,
}

/// The three legs, in sending order. Only the stop has `transmit` set, so IBKR receives all
/// three before any can act. The entry is a Day order; the stop and take-profit are GTC so
/// they keep protecting a position held overnight. None may trade outside regular hours.
pub fn entry_bracket(p: &BracketPlan) -> Result<Vec<Order>, OrderError> {
    let qty = shares(p.qty)?;
    let entry = on_tick("entry", p.entry_limit, STOCK_TICK)?;
    let take_profit = on_tick("take profit", p.take_profit, STOCK_TICK)?;
    let stop = on_tick("stop", p.stop, STOCK_TICK)?;
    if !(p.stop < p.entry_limit && p.entry_limit < p.take_profit) {
        return Err(OrderError::WrongSide);
    }
    let prices = BracketPrices {
        entry,
        take_profit,
        stop_loss: stop,
    };
    let mut legs = order_builder::bracket_order(p.first_order_id, Action::Buy, qty, prices)
        .map_err(|e| OrderError::Builder(format!("{e:?}")))?;
    for (leg, intent) in legs.iter_mut().zip(p.intent_ids) {
        leg.order_ref = intent.to_string();
        leg.account = p.account.to_string();
        leg.outside_rth = false;
        leg.tif = TimeInForce::GoodTillCanceled;
    }
    legs[0].tif = TimeInForce::Day;
    Ok(legs)
}

/// The same stop order with a higher stop price; IBKR modifies an order when it receives the
/// same order id again. Lowering a stop is refused, as in Doc 7's X02.
pub fn raise_stop(current: &Order, new_stop: Decimal) -> Result<Order, OrderError> {
    if current.order_type != "STP" {
        return Err(OrderError::NotAStop);
    }
    let old = current
        .aux_price
        .and_then(|f| Decimal::from_str(&f.to_string()).ok())
        .ok_or(OrderError::NotAStop)?;
    let wire = on_tick("stop", new_stop, STOCK_TICK)?;
    if new_stop < old {
        return Err(OrderError::StopDown { old, new: new_stop });
    }
    let mut o = current.clone();
    o.aux_price = Some(wire);
    o.transmit = true;
    Ok(o)
}

/// The same sell limit order at another limit price, for the exit that re-prices a take-profit towards the bid
/// (8.6). The order's type never changes, because IBKR advises against it.
pub fn reprice_limit(current: &Order, new_limit: Decimal) -> Result<Order, OrderError> {
    if current.order_type != "LMT" || current.action != Action::Sell {
        return Err(OrderError::NotASellLimit);
    }
    let wire = on_tick("limit", new_limit, STOCK_TICK)?;
    let mut o = current.clone();
    o.limit_price = Some(wire);
    o.transmit = true;
    Ok(o)
}

/// The same sell order for fewer shares, for a stop or take-profit whose entry filled only in part (Doc 5: the
/// children are resized to the filled quantity). A buy is refused, and so is a larger size: a sell for more
/// shares than are held could open a short position.
pub fn resize(current: &Order, new_qty: Decimal) -> Result<Order, OrderError> {
    if current.action != Action::Sell {
        return Err(OrderError::NotASell);
    }
    let wire = shares(new_qty)?;
    let old =
        Decimal::from_str(&current.total_quantity.to_string()).map_err(|_| OrderError::NotASell)?;
    if new_qty > old {
        return Err(OrderError::QuantityUp { old, new: new_qty });
    }
    let mut o = current.clone();
    o.total_quantity = wire;
    o.transmit = true;
    Ok(o)
}

/// An order IBKR lists, reduced to what the adapter itself sets when it sends one, so a change sends the same
/// order with one price different and nothing IBKR filled in on its side (8.6: change nothing "aside from order
/// price, size, and tif"). A stop keeps no limit price and a limit no stop price.
pub fn as_sent(order_id: i32, listed: &Order) -> Order {
    let ty = listed.order_type.as_str();
    Order {
        order_id,
        action: listed.action,
        order_type: listed.order_type.clone(),
        total_quantity: listed.total_quantity,
        limit_price: listed.limit_price.filter(|_| ty != "STP" && ty != "MKT"),
        aux_price: listed.aux_price.filter(|_| ty != "LMT" && ty != "MKT"),
        tif: listed.tif.clone(),
        order_ref: listed.order_ref.clone(),
        account: listed.account.clone(),
        parent_id: listed.parent_id,
        outside_rth: false,
        transmit: true,
        ..Order::default()
    }
}

/// Buying USD with CAD: IBKR lists only USD.CAD, the action is for the first currency, and the
/// quantity is in units of it, so this is a BUY of `usd` on USD.CAD at a CAD-per-USD limit.
#[derive(Debug, Clone)]
pub struct FxPlan<'a> {
    pub order_id: i32,
    pub account: &'a str,
    pub intent_id: &'a str,
    pub usd: Decimal,
    pub limit_cad_per_usd: Decimal,
    /// The pair's price increment, from IBKR's contract details at run time.
    pub tick: Decimal,
}

pub fn buy_usd(p: &FxPlan) -> Result<(Contract, Order), OrderError> {
    let qty = shares(p.usd)?;
    let limit = fx_limit(p.limit_cad_per_usd, p.tick)?;
    let contract = Contract::forex("USD", "CAD").build();
    let order = Order {
        order_id: p.order_id,
        action: Action::Buy,
        order_type: "LMT".to_owned(),
        total_quantity: qty,
        limit_price: Some(limit),
        tif: TimeInForce::Day,
        order_ref: p.intent_id.to_string(),
        account: p.account.to_string(),
        transmit: true,
        ..Order::default()
    };
    Ok((contract, order))
}

/// A conversion's limit for ibapi: positive and on the pair's tick.
pub fn fx_limit(limit_cad_per_usd: Decimal, tick: Decimal) -> Result<f64, OrderError> {
    if tick <= Decimal::ZERO {
        return Err(OrderError::NotOnTick("FX limit", limit_cad_per_usd));
    }
    on_tick("FX limit", limit_cad_per_usd, tick)
}

/// One order for one intent, as the account actor sends it through [`ports::ExecutionAdapter`]: a US stock on
/// SMART in USD, with the intent id as `orderRef`, the account code, regular hours only and `transmit` on.
/// Quantities must be whole shares and prices on the stock tick; a value that can't go to IBKR exactly is
/// refused here, before anything is sent (8.6).
pub fn single_order<E: domain::EnvKind>(
    order_id: i32,
    account: &str,
    intent: &domain::OrderIntent<E>,
) -> Result<(Contract, Order), OrderError> {
    use domain::{OrderType, Side, TimeInForce as Tif};
    let spec = &intent.spec;
    let qty = shares(spec.qty())?;
    let (order_type, limit, stop) = match spec.order_type() {
        OrderType::Market => ("MKT", None, None),
        OrderType::Limit { limit } => ("LMT", Some(limit), None),
        OrderType::Stop { stop } => ("STP", None, Some(stop)),
        OrderType::StopLimit { stop, limit } => ("STP LMT", Some(limit), Some(stop)),
    };
    let limit_price = limit.map(|p| on_tick("limit", p, STOCK_TICK)).transpose()?;
    let aux_price = stop.map(|p| on_tick("stop", p, STOCK_TICK)).transpose()?;
    let contract = Contract::stock(intent.symbol.as_str()).build();
    let order = Order {
        order_id,
        action: match spec.side() {
            Side::Buy => Action::Buy,
            Side::Sell => Action::Sell,
        },
        order_type: order_type.to_owned(),
        total_quantity: qty,
        limit_price,
        aux_price,
        tif: match spec.tif() {
            Tif::Day => TimeInForce::Day,
            Tif::Gtc => TimeInForce::GoodTillCanceled,
        },
        order_ref: intent.id.to_string(),
        account: account.to_string(),
        outside_rth: false,
        transmit: true,
        ..Order::default()
    };
    Ok((contract, order))
}

/// A number IBKR sent as `f64`, as the decimal it printed as. `None` for a value that isn't finite.
pub fn from_wire(f: f64) -> Option<Decimal> {
    if !f.is_finite() {
        return None;
    }
    Decimal::from_str(&f.to_string()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ibapi::contracts::SecurityType;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn plan() -> BracketPlan<'static> {
        BracketPlan {
            first_order_id: 1_001,
            account: "DU4200002",
            intent_ids: [
                "0197a1b2-0000-7000-8000-000000000001",
                "0197a1b2-0000-7000-8000-000000000002",
                "0197a1b2-0000-7000-8000-000000000003",
            ],
            qty: d("37"),
            entry_limit: d("101.25"),
            take_profit: d("104.10"),
            stop: d("99.75"),
        }
    }

    fn intent(
        purpose: domain::Purpose,
        qty: &str,
        ty: domain::OrderType,
        tif: domain::TimeInForce,
    ) -> domain::OrderIntent<domain::Paper> {
        domain::OrderIntent {
            id: domain::IntentId::parse("0197a1b2-0000-7000-8000-0000000000aa").unwrap(),
            account: domain::AccountId::from_u128(7),
            bot: None,
            symbol: domain::Symbol::new("AAPL").unwrap(),
            spec: domain::OrderSpec::new(purpose, d(qty), ty, tif).unwrap(),
            risk_decision: domain::RiskDecisionId::from_u128(9),
        }
    }

    #[test]
    fn a_single_order_carries_the_intent_and_the_account() {
        use domain::{OrderType as T, Purpose as P, TimeInForce as Tif};
        let i = intent(P::Entry, "25", T::Limit { limit: d("187.43") }, Tif::Day);
        let (c, o) = single_order(4_242, "DU4200002", &i).unwrap();
        assert_eq!(c.symbol.to_string(), "AAPL");
        assert_eq!(c.security_type, SecurityType::Stock);
        assert_eq!(c.exchange.to_string(), "SMART");
        assert_eq!(c.currency.to_string(), "USD");
        assert_eq!(o.order_id, 4_242);
        assert_eq!(o.action, Action::Buy);
        assert_eq!(o.order_type, "LMT");
        assert_eq!(o.total_quantity, 25.0);
        assert_eq!(o.limit_price, Some(187.43));
        assert_eq!(o.aux_price, None);
        assert_eq!(o.tif, TimeInForce::Day);
        assert_eq!(o.order_ref, "0197a1b2-0000-7000-8000-0000000000aa");
        assert_eq!(o.account, "DU4200002");
        assert!(!o.outside_rth);
        assert!(o.transmit);
        assert_eq!(o.parent_id, 0);
    }

    #[test]
    fn every_order_type_has_its_ibkr_name_and_prices() {
        use domain::{OrderType as T, Purpose as P, TimeInForce as Tif};
        let cases = [
            (
                intent(P::Flatten, "3", T::Market, Tif::Day),
                "MKT",
                None,
                None,
                Action::Sell,
            ),
            (
                intent(P::Stop, "3", T::Stop { stop: d("99.5") }, Tif::Gtc),
                "STP",
                None,
                Some(99.5),
                Action::Sell,
            ),
            (
                intent(
                    P::Stop,
                    "3",
                    T::StopLimit {
                        stop: d("99.50"),
                        limit: d("99.00"),
                    },
                    Tif::Gtc,
                ),
                "STP LMT",
                Some(99.0),
                Some(99.5),
                Action::Sell,
            ),
            (
                intent(P::Target, "3", T::Limit { limit: d("120") }, Tif::Gtc),
                "LMT",
                Some(120.0),
                None,
                Action::Sell,
            ),
        ];
        for (i, ty, limit, aux, action) in cases {
            let (_, o) = single_order(1, "DU1", &i).unwrap();
            assert_eq!(
                (o.order_type.as_str(), o.limit_price, o.aux_price, o.action),
                (ty, limit, aux, action)
            );
        }
        let (_, o) = single_order(
            1,
            "DU1",
            &intent(P::Stop, "3", T::Stop { stop: d("99.5") }, Tif::Gtc),
        )
        .unwrap();
        assert_eq!(o.tif, TimeInForce::GoodTillCanceled);
    }

    #[test]
    fn a_single_order_off_the_tick_or_in_part_shares_is_refused() {
        use domain::{OrderType as T, Purpose as P, TimeInForce as Tif};
        assert_eq!(
            single_order(
                1,
                "DU1",
                &intent(P::Entry, "5", T::Limit { limit: d("10.005") }, Tif::Day)
            )
            .unwrap_err(),
            OrderError::NotOnTick("limit", d("10.005"))
        );
        assert_eq!(
            single_order(
                1,
                "DU1",
                &intent(P::Stop, "5", T::Stop { stop: d("9.999") }, Tif::Gtc)
            )
            .unwrap_err(),
            OrderError::NotOnTick("stop", d("9.999"))
        );
        assert_eq!(
            single_order(1, "DU1", &intent(P::Entry, "2.5", T::Market, Tif::Day)).unwrap_err(),
            OrderError::Quantity(d("2.5"))
        );
        assert_eq!(
            single_order(1, "DU1", &intent(P::Entry, "1000001", T::Market, Tif::Day)).unwrap_err(),
            OrderError::Quantity(d("1000001"))
        );
    }

    #[test]
    fn wire_numbers_come_back_as_the_decimals_they_print_as() {
        assert_eq!(from_wire(187.43), Some(d("187.43")));
        assert_eq!(from_wire(25.0), Some(d("25")));
        assert_eq!(from_wire(0.0), Some(Decimal::ZERO));
        assert_eq!(from_wire(f64::NAN), None);
        assert_eq!(from_wire(f64::INFINITY), None);
    }

    #[test]
    fn bracket_has_the_shape_ibkr_expects() {
        let legs = entry_bracket(&plan()).unwrap();
        assert_eq!(legs.len(), 3);
        let ids: Vec<i32> = legs.iter().map(|o| o.order_id).collect();
        assert_eq!(ids, vec![1_001, 1_002, 1_003]);
        assert_eq!(legs[0].action, Action::Buy);
        assert_eq!(
            (legs[1].action, legs[2].action),
            (Action::Sell, Action::Sell)
        );
        let types: Vec<&str> = legs.iter().map(|o| o.order_type.as_str()).collect();
        assert_eq!(types, vec!["LMT", "LMT", "STP"]);
        assert_eq!(legs[0].limit_price, Some(101.25));
        assert_eq!(legs[1].limit_price, Some(104.10));
        assert_eq!(legs[2].aux_price, Some(99.75));
        assert_eq!(
            (legs[0].parent_id, legs[1].parent_id, legs[2].parent_id),
            (0, 1_001, 1_001)
        );
        let transmit: Vec<bool> = legs.iter().map(|o| o.transmit).collect();
        assert_eq!(transmit, vec![false, false, true]);
        assert_eq!(legs[0].tif, TimeInForce::Day);
        assert_eq!(
            (legs[1].tif.clone(), legs[2].tif.clone()),
            (TimeInForce::GoodTillCanceled, TimeInForce::GoodTillCanceled)
        );
        for (leg, intent) in legs.iter().zip(plan().intent_ids) {
            assert_eq!(leg.order_ref, intent);
            assert_eq!(leg.account, "DU4200002");
            assert!(!leg.outside_rth);
            assert_eq!(leg.total_quantity, 37.0);
        }
    }

    #[test]
    fn bad_plans_are_refused() {
        let cases: Vec<(BracketPlan, OrderError)> = vec![
            (
                BracketPlan {
                    qty: d("0"),
                    ..plan()
                },
                OrderError::Quantity(d("0")),
            ),
            (
                BracketPlan {
                    qty: d("12.5"),
                    ..plan()
                },
                OrderError::Quantity(d("12.5")),
            ),
            (
                BracketPlan {
                    qty: d("1000001"),
                    ..plan()
                },
                OrderError::Quantity(d("1000001")),
            ),
            (
                BracketPlan {
                    entry_limit: d("101.255"),
                    ..plan()
                },
                OrderError::NotOnTick("entry", d("101.255")),
            ),
            (
                BracketPlan {
                    stop: d("0"),
                    ..plan()
                },
                OrderError::NotPositive("stop"),
            ),
            (
                BracketPlan {
                    stop: d("101.25"),
                    ..plan()
                },
                OrderError::WrongSide,
            ),
            (
                BracketPlan {
                    take_profit: d("101.00"),
                    ..plan()
                },
                OrderError::WrongSide,
            ),
        ];
        for (p, e) in cases {
            assert_eq!(entry_bracket(&p).unwrap_err(), e);
        }
    }

    #[test]
    fn ibapi_itself_refuses_a_stop_above_the_entry() {
        let prices = BracketPrices {
            entry: 100.0,
            take_profit: 105.0,
            stop_loss: 101.0,
        };
        assert!(order_builder::bracket_order(1, Action::Buy, 10.0, prices).is_err());
    }

    #[test]
    fn rounding_never_adds_risk() {
        assert_eq!(
            round_to_tick(d("100.129"), STOCK_TICK, Direction::Down),
            d("100.12")
        );
        assert_eq!(
            round_to_tick(d("100.121"), STOCK_TICK, Direction::Up),
            d("100.13")
        );
        assert_eq!(
            round_to_tick(d("100.12"), STOCK_TICK, Direction::Up),
            d("100.12")
        );
        assert_eq!(
            round_to_tick(d("1.36785"), d("0.00005"), Direction::Down),
            d("1.36785")
        );
        assert_eq!(
            round_to_tick(d("1.367874"), d("0.00005"), Direction::Down),
            d("1.36785")
        );
    }

    #[test]
    fn wire_values_print_back_exactly() {
        assert_eq!(to_wire(d("101.25")), Ok(101.25));
        assert_eq!(to_wire(d("0.1")), Ok(0.1));
        assert_eq!(to_wire(d("1.36785")), Ok(1.36785));
        let long = d("0.1234567890123456789012345678");
        assert_eq!(to_wire(long), Err(OrderError::NotRepresentable(long)));
    }

    #[test]
    fn a_stop_only_moves_up() {
        let legs = entry_bracket(&plan()).unwrap();
        let stop = &legs[2];
        let up = raise_stop(stop, d("100.40")).unwrap();
        assert_eq!(
            (up.order_id, up.aux_price, up.parent_id, up.transmit),
            (1_003, Some(100.40), 1_001, true)
        );
        assert_eq!(up.order_ref, stop.order_ref);
        assert_eq!(up.tif, TimeInForce::GoodTillCanceled);
        assert_eq!(raise_stop(stop, d("99.75")).unwrap().aux_price, Some(99.75));
        assert_eq!(
            raise_stop(stop, d("99.74")),
            Err(OrderError::StopDown {
                old: d("99.75"),
                new: d("99.74")
            })
        );
        assert_eq!(raise_stop(&legs[1], d("105")), Err(OrderError::NotAStop));
        assert_eq!(
            raise_stop(stop, d("100.405")),
            Err(OrderError::NotOnTick("stop", d("100.405")))
        );
    }

    #[test]
    fn a_child_is_only_ever_made_smaller() {
        let legs = entry_bracket(&plan()).unwrap();
        let whole = Decimal::from_str(&legs[2].total_quantity.to_string()).unwrap();
        assert!(whole > d("2"), "the plan buys more than two shares");
        for leg in [&legs[1], &legs[2]] {
            let less = resize(leg, whole - d("1")).unwrap();
            assert_eq!(less.total_quantity, leg.total_quantity - 1.0);
            assert!(less.transmit);
            assert_eq!(
                (
                    less.order_id,
                    &less.order_type,
                    less.parent_id,
                    &less.order_ref
                ),
                (leg.order_id, &leg.order_type, leg.parent_id, &leg.order_ref)
            );
            assert_eq!(
                (less.limit_price, less.aux_price, &less.tif),
                (leg.limit_price, leg.aux_price, &leg.tif)
            );
            // The same size again is no change and is allowed; one share is the least.
            assert_eq!(
                resize(leg, whole).unwrap().total_quantity,
                leg.total_quantity
            );
            assert_eq!(resize(leg, d("1")).unwrap().total_quantity, 1.0);
            assert_eq!(
                resize(leg, whole + d("1")),
                Err(OrderError::QuantityUp {
                    old: whole,
                    new: whole + d("1")
                })
            );
            assert_eq!(resize(leg, d("0")), Err(OrderError::Quantity(d("0"))));
            assert_eq!(resize(leg, d("1.5")), Err(OrderError::Quantity(d("1.5"))));
        }
        assert_eq!(resize(&legs[0], d("1")), Err(OrderError::NotASell));
    }

    #[test]
    fn fx_order_buys_usd_on_usd_cad() {
        let p = FxPlan {
            order_id: 2_001,
            account: "DU4200002",
            intent_id: "0197a1b2-0000-7000-8000-0000000000fx",
            usd: d("25000"),
            limit_cad_per_usd: d("1.40125"),
            tick: d("0.00005"),
        };
        let (c, o) = buy_usd(&p).unwrap();
        assert_eq!(
            (
                c.symbol.0.as_str(),
                c.currency.0.as_str(),
                c.exchange.0.as_str()
            ),
            ("USD", "CAD", "IDEALPRO")
        );
        assert_eq!(c.security_type, SecurityType::ForexPair);
        assert_eq!(
            (
                o.action,
                o.order_type.as_str(),
                o.total_quantity,
                o.limit_price
            ),
            (Action::Buy, "LMT", 25_000.0, Some(1.40125))
        );
        assert_eq!(o.order_ref, p.intent_id);
        assert!(o.transmit);
        assert_eq!(
            buy_usd(&FxPlan {
                limit_cad_per_usd: d("1.40126"),
                ..p.clone()
            })
            .unwrap_err(),
            OrderError::NotOnTick("FX limit", d("1.40126"))
        );
        assert_eq!(
            buy_usd(&FxPlan { usd: d("0.5"), ..p }).unwrap_err(),
            OrderError::Quantity(d("0.5"))
        );
    }

    #[test]
    fn a_sell_limit_is_repriced_and_nothing_else_is() {
        let legs = entry_bracket(&plan()).unwrap();
        let o = reprice_limit(&legs[1], d("101.30")).unwrap();
        assert_eq!(o.limit_price, Some(101.3));
        assert!(o.transmit, "a change goes at once");
        let mut same = o.clone();
        same.limit_price = legs[1].limit_price;
        same.transmit = legs[1].transmit;
        assert_eq!(same, legs[1]);
        assert_eq!(
            reprice_limit(&legs[0], d("101.30")),
            Err(OrderError::NotASellLimit),
            "the entry is a buy"
        );
        assert_eq!(
            reprice_limit(&legs[2], d("101.30")),
            Err(OrderError::NotASellLimit),
            "the stop is not a limit order"
        );
        assert_eq!(
            reprice_limit(&legs[1], d("101.305")),
            Err(OrderError::NotOnTick("limit", d("101.305")))
        );
        assert_eq!(
            reprice_limit(&legs[1], d("-1")),
            Err(OrderError::NotPositive("limit"))
        );
    }

    #[test]
    fn an_order_as_listed_is_cut_back_to_what_the_adapter_sends() {
        let legs = entry_bracket(&plan()).unwrap();
        for (k, leg) in legs.iter().enumerate() {
            // IBKR lists it with its own fields filled in, and with prices an order of that type doesn't have.
            let mut listed = leg.clone();
            listed.perm_id = 77;
            listed.client_id = 11;
            listed.filled_quantity = 3.0;
            listed.outside_rth = true;
            listed.transmit = false;
            if leg.order_type == "STP" {
                listed.limit_price = Some(0.0);
            } else {
                listed.aux_price = Some(0.0);
            }
            let mut want = leg.clone();
            want.transmit = true;
            assert_eq!(as_sent(leg.order_id, &listed), want, "leg {k}");
        }
        // A completed order is listed without its id: the caller gives it.
        let mut listed = legs[2].clone();
        listed.order_id = 0;
        assert_eq!(as_sent(1_003, &listed).order_id, 1_003);
        // A stop limit keeps both prices; a market order has neither.
        let mut stop_limit = legs[2].clone();
        stop_limit.order_type = "STP LMT".into();
        stop_limit.limit_price = Some(99.5);
        let o = as_sent(1, &stop_limit);
        assert_eq!((o.limit_price, o.aux_price), (Some(99.5), Some(99.75)));
        let mut market = legs[1].clone();
        market.order_type = "MKT".into();
        market.aux_price = Some(0.0);
        let o = as_sent(1, &market);
        assert_eq!((o.limit_price, o.aux_price), (None, None));
    }
}
