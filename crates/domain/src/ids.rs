//! Ids: 128-bit values, written like the database's UNIQUEIDENTIFIER columns. An account id carries its
//! environment in its type, so a Paper account's id can't be passed where a Live one is expected.
//!
//! New ids come from the engine and the database, not from here: making one needs randomness, which this pure
//! crate doesn't read.

use crate::env::EnvKind;
use std::fmt;
use std::marker::PhantomData;

/// Text that isn't an id in the 8-4-4-4-12 hexadecimal form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdError(pub String);

impl fmt::Display for IdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} is not an id: expected 8-4-4-4-12 hexadecimal digits",
            self.0
        )
    }
}

impl std::error::Error for IdError {}

fn write_id(raw: u128, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    write!(
        f,
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        (raw >> 96) as u32,
        (raw >> 80) as u16,
        (raw >> 64) as u16,
        (raw >> 48) as u16,
        raw & 0xffff_ffff_ffff
    )
}

fn parse_id(text: &str) -> Result<u128, IdError> {
    let groups: Vec<&str> = text.split('-').collect();
    let lengths: Vec<usize> = groups.iter().map(|g| g.len()).collect();
    if lengths != [8, 4, 4, 4, 12]
        || !groups
            .iter()
            .all(|g| g.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(IdError(text.to_string()));
    }
    u128::from_str_radix(&groups.concat(), 16).map_err(|_| IdError(text.to_string()))
}

macro_rules! id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(u128);

        impl $name {
            pub const fn from_u128(raw: u128) -> Self {
                Self(raw)
            }
            pub const fn as_u128(self) -> u128 {
                self.0
            }
            /// From the 8-4-4-4-12 text, in either case.
            pub fn parse(text: &str) -> Result<Self, IdError> {
                parse_id(text).map(Self)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write_id(self.0, f)
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}({self})", stringify!($name))
            }
        }
    };
}

id!(
    /// One order intent. It is also the order's `orderRef` at IBKR (ORD-3), so an order found after a restart
    /// maps back to the intent that made it.
    IntentId
);
id!(
    /// One bot.
    BotId
);
id!(
    /// The risk check that approved an intent (Doc 7). No intent exists without one.
    RiskDecisionId
);

/// An account's id, typed by its environment. The trait impls are written out, rather than derived, so they don't
/// ask anything of the marker type.
pub struct AccountId<E: EnvKind> {
    raw: u128,
    _env: PhantomData<E>,
}

impl<E: EnvKind> AccountId<E> {
    pub const fn from_u128(raw: u128) -> Self {
        Self {
            raw,
            _env: PhantomData,
        }
    }
    pub const fn as_u128(self) -> u128 {
        self.raw
    }
    /// From the 8-4-4-4-12 text, in either case.
    pub fn parse(text: &str) -> Result<Self, IdError> {
        parse_id(text).map(Self::from_u128)
    }
}

impl<E: EnvKind> Clone for AccountId<E> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<E: EnvKind> Copy for AccountId<E> {}
impl<E: EnvKind> PartialEq for AccountId<E> {
    fn eq(&self, other: &Self) -> bool {
        self.raw == other.raw
    }
}
impl<E: EnvKind> Eq for AccountId<E> {}
impl<E: EnvKind> std::hash::Hash for AccountId<E> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.raw.hash(state);
    }
}

impl<E: EnvKind> fmt::Display for AccountId<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_id(self.raw, f)
    }
}

impl<E: EnvKind> fmt::Debug for AccountId<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "AccountId<{}>({self})", E::ENV)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::{Live, Paper};

    const RAW: u128 = 0x0123_4567_89ab_cdef_0011_2233_4455_6677;

    #[test]
    fn ids_print_as_the_database_writes_them_and_parse_back() {
        let id = IntentId::from_u128(RAW);
        assert_eq!(id.to_string(), "01234567-89ab-cdef-0011-223344556677");
        assert_eq!(IntentId::parse(&id.to_string()), Ok(id));
        assert_eq!(
            IntentId::parse("01234567-89AB-CDEF-0011-223344556677"),
            Ok(id)
        );
        assert_eq!(
            format!("{id:?}"),
            "IntentId(01234567-89ab-cdef-0011-223344556677)"
        );
        assert_eq!(
            IntentId::from_u128(0).to_string(),
            "00000000-0000-0000-0000-000000000000"
        );
        assert_eq!(IntentId::from_u128(u128::MAX).as_u128(), u128::MAX);
    }

    #[test]
    fn anything_else_is_refused() {
        for bad in [
            "",
            "0123456789abcdef0011223344556677",
            "01234567-89ab-cdef-0011-22334455667",
            "01234567-89ab-cdef-0011-2233445566778",
            "01234567-89ab-cdef-00112-23344556677",
            "0123456g-89ab-cdef-0011-223344556677",
            "+1234567-89ab-cdef-0011-223344556677",
            "{01234567-89ab-cdef-0011-223344556677}",
            " 01234567-89ab-cdef-0011-223344556677",
        ] {
            assert_eq!(BotId::parse(bad), Err(IdError(bad.to_string())), "{bad:?}");
        }
        assert!(IdError("x".into()).to_string().contains("8-4-4-4-12"));
    }

    #[test]
    fn an_account_id_names_its_environment() {
        let paper = AccountId::<Paper>::from_u128(RAW);
        assert_eq!(
            format!("{paper:?}"),
            "AccountId<PAPER>(01234567-89ab-cdef-0011-223344556677)"
        );
        assert_eq!(AccountId::<Paper>::parse(&paper.to_string()), Ok(paper));
        assert_eq!(AccountId::<Live>::from_u128(RAW).as_u128(), paper.as_u128());
        assert_ne!(paper, AccountId::<Paper>::from_u128(RAW + 1));
    }
}
