//! Prices: symbols, quotes, bars and the events a price feed sends (Doc 2; Doc 5).

use chrono::{DateTime, Duration, Utc};
use rust_decimal::Decimal;
use std::fmt;

/// A stock's ticker as IBKR and `ref.Instrument.Symbol` (VARCHAR(16)) write it: 1 to 16 characters, starting
/// with a capital letter, then capital letters, digits, '.' or '-' (as in BRK.B).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Symbol(String);

impl Symbol {
    pub fn new(text: &str) -> Result<Self, SymbolError> {
        let mut bytes = text.bytes();
        let first_ok = bytes.next().is_some_and(|b| b.is_ascii_uppercase());
        let rest_ok =
            bytes.all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'.' || b == b'-');
        if first_ok && rest_ok && text.len() <= 16 {
            Ok(Symbol(text.to_string()))
        } else {
            Err(SymbolError(text.to_string()))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Symbol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolError(pub String);

impl fmt::Display for SymbolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} is not a symbol: 1 to 16 characters, a capital letter first, then capital letters, digits, '.' or '-'",
            self.0
        )
    }
}

impl std::error::Error for SymbolError {}

/// Where a price came from (MD-2). Every price carries one, so a delayed or made-up price is never taken for a
/// live one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PriceLabel {
    Live,
    Delayed,
    Historical,
    /// Made up: the synthetic days of the tests and replays.
    Simulated,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Quote {
    pub symbol: Symbol,
    pub bid: Decimal,
    pub ask: Decimal,
    pub bid_size: Decimal,
    pub ask_size: Decimal,
    pub last: Option<Decimal>,
    pub at: DateTime<Utc>,
    pub label: PriceLabel,
}

impl Quote {
    pub fn spread(&self) -> Decimal {
        self.ask - self.bid
    }

    pub fn mid(&self) -> Decimal {
        (self.bid + self.ask) / Decimal::TWO
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bar {
    pub symbol: Symbol,
    pub start: DateTime<Utc>,
    pub seconds: u32,
    pub open: Decimal,
    pub high: Decimal,
    pub low: Decimal,
    pub close: Decimal,
    pub volume: Decimal,
    pub label: PriceLabel,
}

impl Bar {
    /// When the bar closes, which is when it can first be known.
    pub fn end(&self) -> DateTime<Utc> {
        self.start + Duration::seconds(i64::from(self.seconds))
    }

    /// Whether the prices fit together: a positive low, open and close between the low and the high, no negative
    /// volume, and a length.
    pub fn is_consistent(&self) -> bool {
        self.low > Decimal::ZERO
            && self.low <= self.open.min(self.close)
            && self.high >= self.open.max(self.close)
            && self.volume >= Decimal::ZERO
            && self.seconds > 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarketEvent {
    Quote(Quote),
    Bar(Bar),
    /// No update within the staleness window: entries for this symbol stop until prices come back.
    Stale {
        symbol: Symbol,
        since: DateTime<Utc>,
    },
    /// Prices missing between two times, after a reconnection; filled in later from history.
    Gap {
        symbol: Symbol,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        reason: GapReason,
    },
}

/// Why some prices are missing (`md.DataGap.Reason`, Doc 8, 8.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GapReason {
    /// The first minute after subscribing: trades before the first tick are unknown.
    Subscribed,
    /// Gateway lost IBKR's servers (1100), or a reconnect dropped the requests (1101).
    LinkLost,
    /// The socket to Gateway was reset and ibapi reconnected (1300, -8).
    Reconnected,
    /// The market data farm was down (2103).
    FarmDown,
    /// IBKR showed delayed prices, or none (10167, 354, 10197).
    NoLiveData,
    /// The day's cumulative volume went down, so a bar's volume is unknown.
    VolumeReset,
    /// No update for longer than the staleness window.
    Stale,
    /// Anything else that left a bar incomplete, such as volume reported before any price.
    Incomplete,
}

impl GapReason {
    /// How `md.DataGap.Reason` (VARCHAR(24)) writes it.
    pub fn db_name(self) -> &'static str {
        match self {
            GapReason::Subscribed => "SUBSCRIBED",
            GapReason::LinkLost => "LINK_LOST",
            GapReason::Reconnected => "RECONNECTED",
            GapReason::FarmDown => "FARM_DOWN",
            GapReason::NoLiveData => "NO_LIVE_DATA",
            GapReason::VolumeReset => "VOLUME_RESET",
            GapReason::Stale => "STALE",
            GapReason::Incomplete => "INCOMPLETE",
        }
    }
}

impl MarketEvent {
    pub fn symbol(&self) -> &Symbol {
        match self {
            MarketEvent::Quote(q) => &q.symbol,
            MarketEvent::Bar(b) => &b.symbol,
            MarketEvent::Stale { symbol, .. } | MarketEvent::Gap { symbol, .. } => symbol,
        }
    }

    /// When the event is known: a quote's time, a bar's end, when a symbol went stale, the end of a gap.
    pub fn at(&self) -> DateTime<Utc> {
        match self {
            MarketEvent::Quote(q) => q.at,
            MarketEvent::Bar(b) => b.end(),
            MarketEvent::Stale { since, .. } => *since,
            MarketEvent::Gap { to, .. } => *to,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    #[test]
    fn symbols_follow_the_listing_rules() {
        for good in ["A", "AAPL", "BRK.B", "BF-B", "X1", "ABCDEFGHIJKLMNOP"] {
            assert_eq!(Symbol::new(good).unwrap().as_str(), good);
        }
        for bad in [
            "",
            "aapl",
            "Aapl",
            "aAPL",
            "1A",
            ".A",
            "AAPL ",
            "A/B",
            "ABCDEFGHIJKLMNOPQ",
            "ÄPPL",
        ] {
            assert_eq!(
                Symbol::new(bad),
                Err(SymbolError(bad.to_string())),
                "{bad:?}"
            );
        }
        assert!(
            SymbolError("x".into())
                .to_string()
                .contains("16 characters")
        );
    }

    fn bar(open: &str, high: &str, low: &str, close: &str) -> Bar {
        Bar {
            symbol: Symbol::new("AAPL").unwrap(),
            start: Utc.with_ymd_and_hms(2026, 11, 27, 14, 30, 0).unwrap(),
            seconds: 60,
            open: d(open),
            high: d(high),
            low: d(low),
            close: d(close),
            volume: d("100"),
            label: PriceLabel::Simulated,
        }
    }

    #[test]
    fn a_bar_is_known_at_its_end() {
        let b = bar("10", "11", "9", "10.5");
        assert_eq!(
            b.end(),
            Utc.with_ymd_and_hms(2026, 11, 27, 14, 31, 0).unwrap()
        );
        assert_eq!(MarketEvent::Bar(b.clone()).at(), b.end());
        assert_eq!(MarketEvent::Bar(b).symbol().as_str(), "AAPL");
    }

    #[test]
    fn bar_consistency_on_both_sides_of_each_limit() {
        assert!(bar("10", "11", "9", "10.5").is_consistent());
        assert!(bar("10", "10", "10", "10").is_consistent(), "a flat bar");
        assert!(
            !bar("10", "11", "10.01", "10.5").is_consistent(),
            "open below the low"
        );
        assert!(
            !bar("10", "11", "9", "8.99").is_consistent(),
            "close below the low"
        );
        assert!(
            !bar("11.01", "11", "9", "10").is_consistent(),
            "open above the high"
        );
        assert!(
            !bar("10", "11", "9", "11.01").is_consistent(),
            "close above the high"
        );
        assert!(!bar("0", "1", "0", "1").is_consistent(), "a zero low");
        let mut b = bar("10", "11", "9", "10");
        b.volume = d("-1");
        assert!(!b.is_consistent(), "negative volume");
        b.volume = Decimal::ZERO;
        assert!(b.is_consistent(), "no trades in the bar");
        b.seconds = 0;
        assert!(!b.is_consistent(), "no length");
    }

    #[test]
    fn quote_spread_and_mid() {
        let at = Utc.with_ymd_and_hms(2026, 11, 27, 14, 30, 5).unwrap();
        let q = Quote {
            symbol: Symbol::new("MSFT").unwrap(),
            bid: d("100.00"),
            ask: d("100.04"),
            bid_size: d("300"),
            ask_size: d("200"),
            last: Some(d("100.02")),
            at,
            label: PriceLabel::Live,
        };
        assert_eq!(q.spread(), d("0.04"));
        assert_eq!(q.mid(), d("100.02"));
        assert_eq!(MarketEvent::Quote(q).at(), at);
        let s = Symbol::new("MSFT").unwrap();
        let later = at + Duration::seconds(30);
        assert_eq!(
            MarketEvent::Stale {
                symbol: s.clone(),
                since: at
            }
            .at(),
            at
        );
        assert_eq!(
            MarketEvent::Gap {
                symbol: s,
                from: at,
                to: later,
                reason: GapReason::LinkLost,
            }
            .at(),
            later
        );
        let names = [
            GapReason::Subscribed,
            GapReason::LinkLost,
            GapReason::Reconnected,
            GapReason::FarmDown,
            GapReason::NoLiveData,
            GapReason::VolumeReset,
            GapReason::Stale,
            GapReason::Incomplete,
        ]
        .map(GapReason::db_name);
        assert!(
            names.iter().all(|n| n.len() <= 24),
            "md.DataGap.Reason is VARCHAR(24)"
        );
        assert_eq!(
            names.iter().collect::<std::collections::HashSet<_>>().len(),
            names.len()
        );
    }
}
