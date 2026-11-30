//! RT Volume (generic tick 233) and RT Trade Volume (generic tick 375) strings.
//!
//! IBKR documents what the tick holds (the last trade's price, size and time, the day's total
//! volume, VWAP, and whether one market maker filled it) and gives one example:
//! `701.28;1;1348075471534;67854;701.46918464;true`. The field order and the millisecond time
//! unit are read from that example, so they must be confirmed on Paper.

use rust_decimal::Decimal;
use std::str::FromStr;

/// One trade tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trade {
    /// `None` for a volume-only update with an empty price field.
    pub price: Option<Decimal>,
    /// Shares in the last trade; 0 when the field is empty.
    pub size: Decimal,
    /// Unix time in milliseconds.
    pub time_ms: i64,
    /// The day's cumulative volume in shares.
    pub total_volume: Decimal,
    pub vwap: Option<Decimal>,
    pub single_market_maker: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TickError {
    FieldCount(usize),
    Missing(&'static str),
    Number(&'static str),
    NotPositive(&'static str),
    Negative(&'static str),
    Flag,
}

/// Parses `price;size;time_ms;total_volume;vwap;single_market_maker`.
pub fn parse_rt_volume(s: &str) -> Result<Trade, TickError> {
    let f: Vec<&str> = s.split(';').collect();
    if f.len() != 6 {
        return Err(TickError::FieldCount(f.len()));
    }
    let price = decimal(f[0], "price")?;
    if price.is_some_and(|p| p.is_zero()) {
        return Err(TickError::NotPositive("price"));
    }
    let size = decimal(f[1], "size")?.unwrap_or(Decimal::ZERO);
    let time = f[2].trim();
    if time.is_empty() {
        return Err(TickError::Missing("time"));
    }
    let time_ms = time.parse::<i64>().map_err(|_| TickError::Number("time"))?;
    if time_ms <= 0 {
        return Err(TickError::NotPositive("time"));
    }
    let total_volume = decimal(f[3], "total volume")?.ok_or(TickError::Missing("total volume"))?;
    let vwap = decimal(f[4], "vwap")?;
    let single_market_maker = match f[5].trim() {
        "true" => true,
        "false" => false,
        _ => return Err(TickError::Flag),
    };
    Ok(Trade {
        price,
        size,
        time_ms,
        total_volume,
        vwap,
        single_market_maker,
    })
}

fn decimal(s: &str, name: &'static str) -> Result<Option<Decimal>, TickError> {
    let s = s.trim();
    if s.is_empty() {
        return Ok(None);
    }
    let d = Decimal::from_str(s).map_err(|_| TickError::Number(name))?;
    if d.is_sign_negative() && !d.is_zero() {
        return Err(TickError::Negative(name));
    }
    Ok(Some(d))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    #[test]
    fn ibkr_example_parses() {
        let t = parse_rt_volume("701.28;1;1348075471534;67854;701.46918464;true").unwrap();
        assert_eq!(t.price, Some(d("701.28")));
        assert_eq!(t.size, d("1"));
        assert_eq!(t.time_ms, 1_348_075_471_534);
        assert_eq!(t.total_volume, d("67854"));
        assert_eq!(t.vwap, Some(d("701.46918464")));
        assert!(t.single_market_maker);
    }

    #[test]
    fn volume_only_update_has_no_price() {
        let t = parse_rt_volume(";0;1348075471534;67900;701.46;false").unwrap();
        assert_eq!(t.price, None);
        assert_eq!(t.size, Decimal::ZERO);
        assert!(!t.single_market_maker);
    }

    #[test]
    fn malformed_ticks_are_refused() {
        use TickError::*;
        let cases: [(&str, TickError); 10] = [
            ("701.28;1;1348075471534;67854;701.46", FieldCount(5)),
            ("701.28;1;1348075471534;67854;701.46;true;x", FieldCount(7)),
            ("abc;1;1348075471534;67854;701.46;true", Number("price")),
            ("0;1;1348075471534;67854;701.46;true", NotPositive("price")),
            ("-1;1;1348075471534;67854;701.46;true", Negative("price")),
            ("701.28;1;;67854;701.46;true", Missing("time")),
            (
                "701.28;1;1348075471534;;701.46;true",
                Missing("total volume"),
            ),
            ("701.28;1;1348075471534;67854;701.46;yes", Flag),
            ("701.28;1;12.5;67854;701.46;true", Number("time")),
            ("701.28;1;0;67854;701.46;true", NotPositive("time")),
        ];
        for (s, e) in cases {
            assert_eq!(parse_rt_volume(s), Err(e), "{s}");
        }
    }
}
