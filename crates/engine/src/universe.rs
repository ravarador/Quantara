//! What the engine may watch and trade, and the dates it trades around (Stage 5, B52).
//!
//! * **Approvals** come from `trd.UniverseEntry` (UNI-3, UNI-4): standing, or for one New York trading day, each with
//!   Monitor and Trade. A stock is watched when an approval in force for the day monitors it, and traded only when
//!   one also lets it trade. A scanner suggestion you haven't approved is not here at all, so it is never traded.
//! * **Corporate actions** are the ones you entered (Doc 9, 9.7). A dividend is credited on its pay date for the
//!   shares held at the close before its ex-date. A gap of more than 30% at a held stock's open with no action
//!   recorded for the day looks like a missed split: an alert, and entries in that stock wait until you confirm.

use chrono::NaiveDate;
use domain::Symbol;
use rust_decimal::Decimal;
use std::collections::BTreeSet;

/// One approval in force.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approval {
    pub symbol: Symbol,
    /// The New York trading date of a day's approval; `None` for a standing one.
    pub day: Option<NaiveDate>,
    pub can_monitor: bool,
    pub can_trade: bool,
}

impl Approval {
    /// A standing approval to watch and trade: what you approve by hand in Phase 1 (Doc 5, 5.1).
    pub fn standing(symbol: Symbol) -> Approval {
        Approval {
            symbol,
            day: None,
            can_monitor: true,
            can_trade: true,
        }
    }

    pub fn in_force(&self, day: NaiveDate) -> bool {
        self.day.is_none_or(|d| d == day)
    }
}

/// The stocks watched on `day`, and the ones of those that may also be traded.
pub fn watched_and_traded(
    approvals: &[Approval],
    day: NaiveDate,
) -> (BTreeSet<Symbol>, BTreeSet<Symbol>) {
    let live: Vec<&Approval> = approvals
        .iter()
        .filter(|a| a.in_force(day) && a.can_monitor)
        .collect();
    let watched = live.iter().map(|a| a.symbol.clone()).collect();
    let traded = live
        .iter()
        .filter(|a| a.can_trade)
        .map(|a| a.symbol.clone())
        .collect();
    (watched, traded)
}

/// A split or a dividend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionKind {
    /// New shares for each old one.
    Split { ratio: Decimal },
    /// USD a share, paid on `pay_date`.
    Dividend {
        cash_per_share: Decimal,
        pay_date: NaiveDate,
    },
}

/// One of `trd.CorporateAction`'s rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorporateAction {
    pub id: u128,
    pub symbol: Symbol,
    pub ex_date: NaiveDate,
    pub kind: ActionKind,
}

/// A gap this large at a held stock's open, with no action recorded, looks like a missed split (Doc 9, 9.7).
pub const MISSED_SPLIT_GAP_PCT: Decimal = Decimal::from_parts(30, 0, 0, false, 0);

/// How far `open` is from `last_close`, in percent, either way.
pub fn gap_pct(last_close: Decimal, open: Decimal) -> Option<Decimal> {
    if last_close <= Decimal::ZERO {
        return None;
    }
    Some(((open - last_close) / last_close * Decimal::ONE_HUNDRED).abs())
}

/// Whether a held stock's open looks like a split nobody recorded: more than 30% from its last close, and no action
/// of any kind recorded for it on `day`.
pub fn looks_like_missed_split(
    actions: &[CorporateAction],
    symbol: &Symbol,
    day: NaiveDate,
    last_close: Decimal,
    open: Decimal,
) -> bool {
    let recorded = actions
        .iter()
        .any(|a| &a.symbol == symbol && a.ex_date == day);
    !recorded && gap_pct(last_close, open).is_some_and(|g| g > MISSED_SPLIT_GAP_PCT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(x: &str) -> Symbol {
        Symbol::new(x).unwrap()
    }

    fn d(x: &str) -> NaiveDate {
        x.parse().unwrap()
    }

    fn dec(x: &str) -> Decimal {
        x.parse().unwrap()
    }

    #[test]
    fn a_stock_is_traded_only_when_an_approval_in_force_lets_it() {
        let a = [
            Approval::standing(s("AAPL")),
            Approval {
                symbol: s("MSFT"),
                day: Some(d("2026-12-01")),
                can_monitor: true,
                can_trade: false,
            },
            Approval {
                symbol: s("NVDA"),
                day: Some(d("2026-12-02")),
                can_monitor: true,
                can_trade: true,
            },
            Approval {
                symbol: s("TSLA"),
                day: None,
                can_monitor: false,
                can_trade: false,
            },
        ];
        let (w, t) = watched_and_traded(&a, d("2026-12-01"));
        assert_eq!(w, [s("AAPL"), s("MSFT")].into_iter().collect());
        assert_eq!(t, [s("AAPL")].into_iter().collect());
        let (w, t) = watched_and_traded(&a, d("2026-12-02"));
        assert_eq!(w, [s("AAPL"), s("NVDA")].into_iter().collect());
        assert_eq!(t, w);
        // MSFT monitored by a standing approval and traded by the day's: both apply.
        let both = [
            Approval {
                can_trade: false,
                ..Approval::standing(s("MSFT"))
            },
            Approval {
                symbol: s("MSFT"),
                day: Some(d("2026-12-01")),
                can_monitor: true,
                can_trade: true,
            },
        ];
        let (_, t) = watched_and_traded(&both, d("2026-12-01"));
        assert!(t.contains(&s("MSFT")));
        let (_, t) = watched_and_traded(&both, d("2026-12-02"));
        assert!(t.is_empty());
    }

    #[test]
    fn a_gap_of_more_than_30_percent_with_nothing_recorded_looks_like_a_missed_split() {
        let day = d("2026-12-01");
        let none: [CorporateAction; 0] = [];
        assert!(looks_like_missed_split(
            &none,
            &s("NVDA"),
            day,
            dec("100"),
            dec("25")
        ));
        assert!(looks_like_missed_split(
            &none,
            &s("NVDA"),
            day,
            dec("100"),
            dec("131")
        ));
        assert!(!looks_like_missed_split(
            &none,
            &s("NVDA"),
            day,
            dec("100"),
            dec("130")
        ));
        assert!(!looks_like_missed_split(
            &none,
            &s("NVDA"),
            day,
            dec("100"),
            dec("70")
        ));
        assert!(!looks_like_missed_split(
            &none,
            &s("NVDA"),
            day,
            dec("0"),
            dec("70")
        ));
        let split = [CorporateAction {
            id: 1,
            symbol: s("NVDA"),
            ex_date: day,
            kind: ActionKind::Split { ratio: dec("4") },
        }];
        assert!(!looks_like_missed_split(
            &split,
            &s("NVDA"),
            day,
            dec("100"),
            dec("25")
        ));
        assert!(looks_like_missed_split(
            &split,
            &s("AAPL"),
            day,
            dec("100"),
            dec("25")
        ));
        assert!(looks_like_missed_split(
            &split,
            &s("NVDA"),
            d("2026-12-02"),
            dec("100"),
            dec("25")
        ));
        assert_eq!(gap_pct(dec("100"), dec("70")), Some(dec("30")));
    }
}
