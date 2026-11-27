//! Amounts with their currency. The account is in CAD and US stocks trade in USD (Doc 3), so an amount never
//! travels without its currency, and two amounts in different currencies never add up by mistake.

use rust_decimal::Decimal;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Currency {
    Usd,
    Cad,
}

impl Currency {
    /// The text the database stores (`CK_*_Currency`: 'USD', 'CAD').
    pub const fn as_str(self) -> &'static str {
        match self {
            Currency::Usd => "USD",
            Currency::Cad => "CAD",
        }
    }

    pub fn from_db(text: &str) -> Option<Currency> {
        match text {
            "USD" => Some(Currency::Usd),
            "CAD" => Some(Currency::Cad),
            _ => None,
        }
    }
}

impl fmt::Display for Currency {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Money {
    pub amount: Decimal,
    pub currency: Currency,
}

/// Adding or subtracting amounts in two currencies, which needs a conversion first (Doc 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CurrencyMismatch {
    pub left: Currency,
    pub right: Currency,
}

impl fmt::Display for CurrencyMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "can't combine {} with {} without a conversion",
            self.left, self.right
        )
    }
}

impl std::error::Error for CurrencyMismatch {}

impl Money {
    pub const fn new(amount: Decimal, currency: Currency) -> Self {
        Money { amount, currency }
    }

    pub const fn zero(currency: Currency) -> Self {
        Money::new(Decimal::ZERO, currency)
    }

    pub fn checked_add(self, other: Money) -> Result<Money, CurrencyMismatch> {
        self.same_currency(other)?;
        Ok(Money::new(self.amount + other.amount, self.currency))
    }

    pub fn checked_sub(self, other: Money) -> Result<Money, CurrencyMismatch> {
        self.same_currency(other)?;
        Ok(Money::new(self.amount - other.amount, self.currency))
    }

    fn same_currency(self, other: Money) -> Result<(), CurrencyMismatch> {
        if self.currency == other.currency {
            Ok(())
        } else {
            Err(CurrencyMismatch {
                left: self.currency,
                right: other.currency,
            })
        }
    }
}

impl fmt::Display for Money {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.amount, self.currency)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usd(s: &str) -> Money {
        Money::new(s.parse().unwrap(), Currency::Usd)
    }

    #[test]
    fn same_currency_adds_and_subtracts() {
        assert_eq!(usd("100.25").checked_add(usd("0.75")), Ok(usd("101.00")));
        assert_eq!(usd("100.25").checked_sub(usd("100.50")), Ok(usd("-0.25")));
        assert_eq!(
            Money::zero(Currency::Cad).checked_add(Money::zero(Currency::Cad)),
            Ok(Money::zero(Currency::Cad))
        );
        assert_eq!(usd("12.5").to_string(), "12.5 USD");
    }

    #[test]
    fn different_currencies_never_combine() {
        let cad = Money::new("1".parse().unwrap(), Currency::Cad);
        let err = CurrencyMismatch {
            left: Currency::Usd,
            right: Currency::Cad,
        };
        assert_eq!(usd("1").checked_add(cad), Err(err));
        assert_eq!(usd("1").checked_sub(cad), Err(err));
        assert_eq!(
            cad.checked_add(usd("1")),
            Err(CurrencyMismatch {
                left: Currency::Cad,
                right: Currency::Usd
            })
        );
        assert_eq!(
            err.to_string(),
            "can't combine USD with CAD without a conversion"
        );
    }

    #[test]
    fn the_database_text_round_trips() {
        for c in [Currency::Usd, Currency::Cad] {
            assert_eq!(Currency::from_db(c.as_str()), Some(c));
        }
        for other in ["", "usd", "EUR", "CAD "] {
            assert_eq!(Currency::from_db(other), None);
        }
    }
}
