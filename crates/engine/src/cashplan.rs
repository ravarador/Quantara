//! The cash plan (Doc 5, 5.11; Doc 8, 8.10): Paper and Live convert CAD to USD in one order before the open,
//! instead of at every entry, so the conversion's fee is paid once.
//!
//! "One Day BUY LMT on USD.CAD before 9:00 whenever the cash plan needs USD, sized by a Settings amount and at
//! least USD 25,000 when your capital allows. The limit is the ask rounded up to the pair's tick from IBKR's
//! contract details; it is re-priced once after 60 seconds and cancelled after 5 minutes with an alert. An FX
//! order isn't a trade, so the entry rules don't apply, but only the cash plan can place one, and never above the
//! Settings amount."
//!
//! What the blueprint leaves open is decided here, and named in the stage's notes:
//!
//! * the Settings amount is the USD the account should hold before the open; 0 turns the plan off;
//! * the plan needs USD when the account holds at least [`MIN_GAP_USD`] less than that;
//! * the order goes between [`Window::from`] and [`Window::last_start`], so its five minutes end by 9:00;
//! * the conversion is booked once, when the order has ended, with IBKR's commission or, if that hasn't come
//!   [`COMMISSION_WAIT`] after the end, IBKR's listed price for it.
//!
//! The decisions here are pure; the engine carries them out ([`crate::engine::Engine`]).

use broker_ibkr::fx::{FxOrder, estimated_commission_usd};
use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use domain::Currency;
use rust_decimal::Decimal;

/// A gap smaller than this isn't worth an order that costs USD 2.00.
pub const MIN_GAP_USD: Decimal = Decimal::from_parts(1_000, 0, 0, false, 0);
/// IdealPro's minimum size (8.10): a smaller order is an odd lot, filled a little worse.
pub const IDEALPRO_MIN_USD: Decimal = Decimal::from_parts(25_000, 0, 0, false, 0);
/// The CAD kept aside when sizing: a thousandth of the order's value for the limit moving up at the re-price and
/// for the commission, and CAD 5.
pub const CAD_MARGIN_RATE: Decimal = Decimal::from_parts(1_001, 0, 0, false, 3);
pub const CAD_MARGIN_FLAT: Decimal = Decimal::from_parts(5, 0, 0, false, 0);

pub const REPRICE_AFTER: TimeDelta = TimeDelta::seconds(60);
pub const CANCEL_AFTER: TimeDelta = TimeDelta::minutes(5);
pub const COMMISSION_WAIT: TimeDelta = TimeDelta::seconds(60);
/// The ask a limit is made from is at most this old.
pub const MAX_QUOTE_AGE: TimeDelta = TimeDelta::seconds(60);
/// IBKR's balances the size is made from are at most this old.
pub const MAX_CASH_AGE_MS: i64 = 10 * 60 * 1_000;
/// While an order is being waited for, IBKR's lists are read this often, for what the stream may have missed.
pub const REFRESH_EVERY: TimeDelta = TimeDelta::seconds(15);

/// The order's reference at IBKR: one a session, so a restart finds the day's order by its name.
pub fn reference(session: NaiveDate) -> String {
    format!("{}{session}", broker_ibkr::fx::REF_PREFIX)
}

/// When the plan may act on a session's morning, from the session's open (9:30 New York on every NYSE day).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    /// 8:30: the first moment an order may go.
    pub from: DateTime<Utc>,
    /// 8:55: the last moment one may go, so its five minutes end by 9:00.
    pub last_start: DateTime<Utc>,
    /// 9:00: an order still working now is cancelled.
    pub end: DateTime<Utc>,
    /// 9:30: the session's open.
    pub open: DateTime<Utc>,
}

pub fn window(open: DateTime<Utc>) -> Window {
    Window {
        from: open - TimeDelta::minutes(60),
        last_start: open - TimeDelta::minutes(35),
        end: open - TimeDelta::minutes(30),
        open,
    }
}

/// What the plan would buy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Size {
    /// No amount is set in Settings.
    Off,
    /// The account holds the amount, or is short by less than [`MIN_GAP_USD`].
    Enough,
    /// Buy this many USD.
    Buy(Decimal),
    /// USD is needed and the CAD at IBKR doesn't pay for [`MIN_GAP_USD`] of it.
    NoCad { gap: Decimal, affordable: Decimal },
}

/// The order's size in whole USD. `amount` is the Settings amount, `usd` what the account holds (the lower of the
/// books' and IBKR's figure), `cad` the CAD at IBKR and `limit` the order's limit in CAD for one USD.
pub fn size(amount: Decimal, usd: Decimal, cad: Decimal, limit: Decimal) -> Size {
    if amount <= Decimal::ZERO {
        return Size::Off;
    }
    // Never above the Settings amount, whatever the account is short of.
    let gap = (amount - usd).min(amount).floor();
    if gap < MIN_GAP_USD {
        return Size::Enough;
    }
    let affordable = if limit > Decimal::ZERO {
        ((cad - CAD_MARGIN_FLAT) / (limit * CAD_MARGIN_RATE))
            .floor()
            .max(Decimal::ZERO)
    } else {
        Decimal::ZERO
    };
    // "At least USD 25,000 when your capital allows", and the Settings amount allows it too.
    let want =
        if gap < IDEALPRO_MIN_USD && amount >= IDEALPRO_MIN_USD && affordable >= IDEALPRO_MIN_USD {
            IDEALPRO_MIN_USD
        } else {
            gap
        };
    if want <= affordable {
        Size::Buy(want)
    } else if affordable >= MIN_GAP_USD {
        Size::Buy(affordable)
    } else {
        Size::NoCad { gap, affordable }
    }
}

/// The commission to book for an ended order: IBKR's own when every fill has one, all in USD or all in CAD;
/// otherwise IBKR's listed price for the USD bought, marked as an estimate.
pub fn commission(o: &FxOrder) -> (Decimal, Currency, bool) {
    let estimate = || {
        (
            estimated_commission_usd(o.filled_usd()),
            Currency::Usd,
            true,
        )
    };
    let mut total = Decimal::ZERO;
    let mut currency = None;
    for f in &o.fills {
        let Some(c) = &f.commission else {
            return estimate();
        };
        let this = match c.currency.as_str() {
            "USD" => Currency::Usd,
            "CAD" => Currency::Cad,
            _ => return estimate(),
        };
        if currency.is_some_and(|c| c != this) || c.amount < Decimal::ZERO {
            return estimate();
        }
        currency = Some(this);
        total += c.amount;
    }
    match currency {
        Some(c) => (total, c, false),
        None => estimate(),
    }
}

/// What the plan remembers of one session's morning. Nothing here is saved: after a restart the order is found
/// at IBKR by its reference and a booked conversion in the books.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Morning {
    pub session: Option<NaiveDate>,
    /// The pair's tick, once IBKR gave it.
    pub tick: Option<Decimal>,
    /// When the order was sent, or first found working after a restart.
    pub since: Option<DateTime<Utc>>,
    /// The one re-price is done, or can't be known not to have been done.
    pub repriced: bool,
    pub cancel_asked: bool,
    /// A cancel was tried and didn't go; it is tried again, not at every tick.
    pub cancel_failed: bool,
    /// Why no order has gone yet, for the alert if none goes at all.
    pub why: Option<String>,
    /// When the order was first seen ended.
    pub ended_at: Option<DateTime<Utc>>,
    /// The order's end was dealt with: its conversion booked, or nothing to book.
    pub settled: bool,
    /// When IBKR's lists were last read for the order.
    /// When IBKR was last asked something for the plan that isn't asked at every tick.
    pub read_at: Option<DateTime<Utc>>,
    /// What you were already told this morning, so each thing is said once.
    pub told: Vec<&'static str>,
}

impl Morning {
    /// Starts a new morning when the session changes.
    pub fn for_session(&mut self, session: NaiveDate) {
        if self.session != Some(session) {
            *self = Morning {
                session: Some(session),
                ..Morning::default()
            };
        }
    }

    /// True the first time `what` is said this morning.
    pub fn first(&mut self, what: &'static str) -> bool {
        if self.told.contains(&what) {
            return false;
        }
        self.told.push(what);
        true
    }

    /// IBKR's lists are due to be read again.
    pub fn read_due(&self, now: DateTime<Utc>) -> bool {
        self.read_at.is_none_or(|t| now - t >= REFRESH_EVERY)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use broker_ibkr::fx::{FxCommission, FxFill};
    use chrono::TimeZone;
    use ports::BrokerStatus;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    #[test]
    fn the_reference_is_the_sessions_date() {
        let day = NaiveDate::from_ymd_opt(2026, 12, 3).unwrap();
        assert_eq!(reference(day), "FX:2026-12-03");
        assert!(broker_ibkr::fx::is_fx_ref(&reference(day)));
    }

    #[test]
    fn the_window_is_half_past_eight_to_five_to_nine_and_ends_at_nine() {
        // 9:30 New York on 3 Dec 2026 is 14:30 UTC.
        let open = Utc.with_ymd_and_hms(2026, 12, 3, 14, 30, 0).unwrap();
        let w = window(open);
        assert_eq!(
            w.from,
            Utc.with_ymd_and_hms(2026, 12, 3, 13, 30, 0).unwrap()
        );
        assert_eq!(
            w.last_start,
            Utc.with_ymd_and_hms(2026, 12, 3, 13, 55, 0).unwrap()
        );
        assert_eq!(w.end, Utc.with_ymd_and_hms(2026, 12, 3, 14, 0, 0).unwrap());
        assert_eq!(w.open, open);
        // An order sent at the last moment has its five minutes by the end.
        assert_eq!(w.last_start + CANCEL_AFTER, w.end);
    }

    #[test]
    fn no_amount_no_order() {
        assert_eq!(size(d("0"), d("0"), d("100000"), d("1.4")), Size::Off);
        assert_eq!(size(d("-1"), d("0"), d("100000"), d("1.4")), Size::Off);
    }

    #[test]
    fn a_small_gap_is_not_worth_an_order() {
        let cad = d("100000");
        assert_eq!(size(d("30000"), d("30000"), cad, d("1.4")), Size::Enough);
        assert_eq!(size(d("30000"), d("45000"), cad, d("1.4")), Size::Enough);
        assert_eq!(size(d("30000"), d("29000.01"), cad, d("1.4")), Size::Enough);
        // Exactly USD 1,000 short is worth it, and with the CAD for it the order is IdealPro's minimum.
        assert_eq!(
            size(d("30000"), d("29000"), cad, d("1.4")),
            Size::Buy(d("25000"))
        );
    }

    #[test]
    fn the_order_is_the_gap_in_whole_dollars_and_at_least_idealpros_minimum() {
        let cad = d("200000");
        // A gap over the minimum is bought as it is, rounded down to a whole dollar.
        assert_eq!(
            size(d("70000"), d("1200.75"), cad, d("1.4")),
            Size::Buy(d("68799"))
        );
        assert_eq!(
            size(d("25000"), d("0"), cad, d("1.4")),
            Size::Buy(d("25000"))
        );
        // A smaller one is raised to the minimum.
        assert_eq!(
            size(d("40000"), d("30000"), cad, d("1.4")),
            Size::Buy(d("25000"))
        );
        // Unless the Settings amount itself is under the minimum: never above the Settings amount.
        assert_eq!(
            size(d("24999"), d("20000"), cad, d("1.4")),
            Size::Buy(d("4999"))
        );
        assert_eq!(
            size(d("10000"), d("0"), cad, d("1.4")),
            Size::Buy(d("10000"))
        );
    }

    #[test]
    fn the_order_is_never_above_the_settings_amount() {
        // USD borrowed by a trade of your own: the gap is larger than the amount, the order isn't.
        assert_eq!(
            size(d("30000"), d("-5000"), d("200000"), d("1.4")),
            Size::Buy(d("30000"))
        );
    }

    #[test]
    fn cad_has_to_pay_for_it_with_a_margin() {
        // 25,000 at 1.4 with a thousandth on top is CAD 35,035, and CAD 5 more is kept.
        assert_eq!(
            size(d("40000"), d("30000"), d("35040"), d("1.4")),
            Size::Buy(d("25000"))
        );
        // One cent less CAD and the minimum isn't affordable: the gap itself is bought.
        assert_eq!(
            size(d("40000"), d("30000"), d("35039.99"), d("1.4")),
            Size::Buy(d("10000"))
        );
        // CAD for part of the gap only: what it pays for, in whole dollars.
        assert_eq!(
            size(d("70000"), d("0"), d("14019"), d("1.4")),
            Size::Buy(d("10000"))
        );
        assert_eq!(
            size(d("70000"), d("0"), d("14018.99"), d("1.4")),
            Size::Buy(d("9999"))
        );
        // CAD for less than USD 1,000: nothing, and you are told.
        assert_eq!(
            size(d("70000"), d("0"), d("1406.40"), d("1.4")),
            Size::Buy(d("1000"))
        );
        assert_eq!(
            size(d("70000"), d("0"), d("1406.39"), d("1.4")),
            Size::NoCad {
                gap: d("70000"),
                affordable: d("999")
            }
        );
        assert_eq!(
            size(d("70000"), d("0"), d("-50"), d("1.4")),
            Size::NoCad {
                gap: d("70000"),
                affordable: d("0")
            }
        );
        // No limit, no size.
        assert_eq!(
            size(d("70000"), d("0"), d("100000"), d("0")),
            Size::NoCad {
                gap: d("70000"),
                affordable: d("0")
            }
        );
    }

    fn order(fills: Vec<(&str, Option<(&str, &str)>)>) -> FxOrder {
        FxOrder {
            reference: "FX:2026-12-03".into(),
            order_id: Some(1),
            status: BrokerStatus::Filled,
            usd: Some(d("25000")),
            limit: Some(d("1.4")),
            fills: fills
                .into_iter()
                .enumerate()
                .map(|(n, (usd, c))| FxFill {
                    exec_id: format!("x{n}.01"),
                    usd: d(usd),
                    rate: d("1.4"),
                    commission: c.map(|(a, cur)| FxCommission {
                        amount: d(a),
                        currency: cur.into(),
                    }),
                })
                .collect(),
            rejected: None,
            cancel_asked: false,
        }
    }

    #[test]
    fn ibkrs_commission_is_booked_as_reported() {
        assert_eq!(
            commission(&order(vec![("25000", Some(("2", "USD")))])),
            (d("2"), Currency::Usd, false)
        );
        assert_eq!(
            commission(&order(vec![
                ("10000", Some(("1.25", "CAD"))),
                ("15000", Some(("1.55", "CAD")))
            ])),
            (d("2.80"), Currency::Cad, false)
        );
        assert_eq!(
            commission(&order(vec![("25000", Some(("0", "USD")))])),
            (d("0"), Currency::Usd, false)
        );
    }

    #[test]
    fn a_commission_that_cant_be_booked_as_reported_is_estimated() {
        // Missing for a fill.
        assert_eq!(
            commission(&order(vec![("10000", Some(("2", "USD"))), ("15000", None)])),
            (d("2"), Currency::Usd, true)
        );
        // In two currencies, or one the books don't keep, or negative.
        for fills in [
            vec![
                ("10000", Some(("2", "USD"))),
                ("15000", Some(("1.5", "CAD"))),
            ],
            vec![("25000", Some(("1.8", "EUR")))],
            vec![("25000", Some(("-2", "USD")))],
        ] {
            assert_eq!(commission(&order(fills)), (d("2"), Currency::Usd, true));
        }
        // The estimate is IBKR's list price: a fifth of a basis point, at least USD 2.
        assert_eq!(
            commission(&order(vec![("1000000", None)])),
            (d("20"), Currency::Usd, true)
        );
        // No fill at all: the minimum, never asked for in practice.
        assert_eq!(commission(&order(vec![])), (d("2"), Currency::Usd, true));
    }

    #[test]
    fn a_morning_starts_again_with_each_session_and_says_each_thing_once() {
        let day = |d| NaiveDate::from_ymd_opt(2026, 12, d).unwrap();
        let at = |s| Utc.with_ymd_and_hms(2026, 12, 3, 13, 30, s).unwrap();
        let mut m = Morning::default();
        m.for_session(day(3));
        assert!(m.first("late"));
        assert!(!m.first("late"));
        assert!(m.first("no cad"));
        m.repriced = true;
        m.since = Some(at(0));
        assert!(m.read_due(at(0)), "never read");
        m.read_at = Some(at(0));
        assert!(!m.read_due(at(14)));
        assert!(m.read_due(at(15)));
        // The same session again changes nothing.
        m.for_session(day(3));
        assert!(m.repriced);
        assert!(!m.first("late"));
        m.for_session(day(4));
        assert_eq!(
            m,
            Morning {
                session: Some(day(4)),
                ..Morning::default()
            }
        );
        assert!(m.first("late"));
    }
}
