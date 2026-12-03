//! USD that Paper and Live entries may spend, and when a cash difference with IBKR counts.
//!
//! Doc 7's R20 never lets the bot borrow USD, but it read only the platform's own ledger. IBKR's
//! real USD cash can be lower: a trade you placed on your phone, market data fees, interest, a
//! conversion fee. In a margin account IBKR would accept the order and lend the difference. So
//! entries spend the lower of the two figures, after reservations, and nothing at all when IBKR's
//! figure is missing or old.

use rust_decimal::Decimal;

/// USD cash as IBKR reports it, from the account summary's `$LEDGER:USD` rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BrokerCash {
    pub usd: Decimal,
    /// CAD cash from the `$LEDGER:CAD` rows, for the cash plan's conversion (Doc 8, 8.10). `None` when IBKR
    /// sent no CAD row.
    pub cad: Option<Decimal>,
    /// When that row last arrived, in milliseconds. The adapter keeps the raw subscription,
    /// whose rows arrive on every change and periodically, so this stays fresh even when the
    /// figure doesn't change.
    pub at_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CashBlock {
    /// No figure from IBKR yet.
    Unknown,
    /// The figure is older than allowed, or dated in the future.
    Stale { age_ms: i64 },
}

pub fn usd_for_entries(
    ledger_usd: Decimal,
    reserved_usd: Decimal,
    broker: Option<BrokerCash>,
    now_ms: i64,
    max_age_ms: i64,
) -> Result<Decimal, CashBlock> {
    let b = broker.ok_or(CashBlock::Unknown)?;
    let age_ms = now_ms - b.at_ms;
    if !(0..=max_age_ms).contains(&age_ms) {
        return Err(CashBlock::Stale { age_ms });
    }
    Ok((ledger_usd.min(b.usd) - reserved_usd).max(Decimal::ZERO))
}

/// A cash difference (ledger minus IBKR) becomes a reconciliation difference only when it is
/// over the tolerance in two checks in a row with no fill or conversion between them, because
/// IBKR's figure can lag a fill by a few minutes.
pub fn cash_difference(
    first: (Decimal, Decimal),
    second: (Decimal, Decimal),
    cash_moved_between: bool,
    tolerance: Decimal,
) -> Option<Decimal> {
    let gap = |(ledger, ibkr): (Decimal, Decimal)| ledger - ibkr;
    let (a, b) = (gap(first), gap(second));
    (!cash_moved_between && a.abs() > tolerance && b.abs() > tolerance).then_some(b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    const TEN_MIN: i64 = 600_000;

    fn ibkr(usd: &str, at_ms: i64) -> Option<BrokerCash> {
        Some(BrokerCash {
            usd: d(usd),
            cad: None,
            at_ms,
        })
    }

    #[test]
    fn entries_spend_the_lower_of_the_ledger_and_ibkr() {
        assert_eq!(
            usd_for_entries(d("1000"), d("100"), ibkr("800", 0), 0, TEN_MIN),
            Ok(d("700"))
        );
        assert_eq!(
            usd_for_entries(d("800"), d("100"), ibkr("1000", 0), 0, TEN_MIN),
            Ok(d("700"))
        );
        // Reservations larger than the cash leave nothing, never a negative amount.
        assert_eq!(
            usd_for_entries(d("800"), d("900"), ibkr("1000", 0), 0, TEN_MIN),
            Ok(d("0"))
        );
    }

    #[test]
    fn without_a_recent_figure_from_ibkr_nothing_can_be_spent() {
        assert_eq!(
            usd_for_entries(d("1000"), d("0"), None, 0, TEN_MIN),
            Err(CashBlock::Unknown)
        );
        let at = 1_000_000;
        assert_eq!(
            usd_for_entries(d("1000"), d("0"), ibkr("1000", at), at + TEN_MIN, TEN_MIN),
            Ok(d("1000"))
        );
        assert_eq!(
            usd_for_entries(
                d("1000"),
                d("0"),
                ibkr("1000", at),
                at + TEN_MIN + 1,
                TEN_MIN
            ),
            Err(CashBlock::Stale {
                age_ms: TEN_MIN + 1
            })
        );
        // A figure dated in the future is refused too, as on the health board.
        assert_eq!(
            usd_for_entries(d("1000"), d("0"), ibkr("1000", at), at - 1, TEN_MIN),
            Err(CashBlock::Stale { age_ms: -1 })
        );
    }

    #[test]
    fn a_cash_difference_counts_only_when_it_lasts() {
        let tol = d("25");
        let over = (d("1000"), d("970"));
        let at = (d("1000"), d("975"));
        assert_eq!(cash_difference(over, over, false, tol), Some(d("30")));
        // IBKR above the ledger is a difference too.
        assert_eq!(
            cash_difference((d("970"), d("1000")), (d("970"), d("1000")), false, tol),
            Some(d("-30"))
        );
        // A fill or a conversion between the checks: look again instead.
        assert_eq!(cash_difference(over, over, true, tol), None);
        // Gone at the second check, or never over the tolerance.
        assert_eq!(
            cash_difference(over, (d("1000"), d("1000")), false, tol),
            None
        );
        assert_eq!(
            cash_difference((d("1000"), d("1000")), over, false, tol),
            None
        );
        assert_eq!(cash_difference(at, at, false, tol), None);
    }
}
