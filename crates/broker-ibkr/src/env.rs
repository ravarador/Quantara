//! Which Gateway each broker environment talks to (Doc 8, 8.2 and 8.3).
//!
//! Paper and Live run separate Gateways on separate ports, each with one fixed client id for orders, and IBKR's
//! account codes tell a paper account (`DU...`) from a live one (`U...`). The adapter is generic over
//! [`IbkrEnv`], which only `Paper` and `Live` implement, so a Virtual account can never hold an IBKR adapter
//! (Doc 2, ENV-1 to ENV-3; the compile-fail tests in `tests/ui`).

use domain::{BrokerEnv, Live, Paper};

/// What one broker environment's Gateway looks like.
pub trait IbkrEnv: BrokerEnv {
    /// Gateway's socket port: 4002 for the paper Gateway, 4001 for the live one.
    const PORT: u16;
    /// The client id that places this environment's orders. Gateway's Master API client ID is set to it, so
    /// order and fill messages from other connections reach it (8.2).
    const ORDER_CLIENT_ID: i32;
    /// The client id the market data feed uses on this Gateway, if it uses this one (8.2: prices come in on the
    /// paper Gateway only).
    const DATA_CLIENT_ID: Option<i32>;

    /// Whether an IBKR account code belongs to this environment: `DU`, then at most one capital letter, then
    /// digits for a paper account (`DU1234567`, or `DUR406999` as newer paper accounts are numbered); `U` and
    /// digits for a live one.
    fn account_matches(code: &str) -> bool;
}

impl IbkrEnv for Paper {
    const PORT: u16 = 4002;
    const ORDER_CLIENT_ID: i32 = 11;
    const DATA_CLIENT_ID: Option<i32> = Some(12);

    fn account_matches(code: &str) -> bool {
        code.strip_prefix("DU").is_some_and(|rest| {
            let digits = rest
                .strip_prefix(|c: char| c.is_ascii_uppercase())
                .unwrap_or(rest);
            all_digits(digits)
        })
    }
}

impl IbkrEnv for Live {
    const PORT: u16 = 4001;
    const ORDER_CLIENT_ID: i32 = 21;
    const DATA_CLIENT_ID: Option<i32> = None;

    fn account_matches(code: &str) -> bool {
        code.strip_prefix('U').is_some_and(all_digits)
    }
}

fn all_digits(rest: &str) -> bool {
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_environment_has_its_own_port_and_client_ids() {
        assert_eq!(
            (Paper::PORT, Paper::ORDER_CLIENT_ID, Paper::DATA_CLIENT_ID),
            (4002, 11, Some(12))
        );
        assert_eq!(
            (Live::PORT, Live::ORDER_CLIENT_ID, Live::DATA_CLIENT_ID),
            (4001, 21, None)
        );
        // Client id 0 binds manual TWS orders to itself, so it is never used (8.2).
        for id in [
            Paper::ORDER_CLIENT_ID,
            Live::ORDER_CLIENT_ID,
            Paper::DATA_CLIENT_ID.unwrap(),
        ] {
            assert_ne!(id, 0);
        }
    }

    #[test]
    fn account_codes_tell_paper_from_live() {
        assert!(Paper::account_matches("DU1234567"));
        // Newer paper accounts carry a letter after DU.
        assert!(Paper::account_matches("DUR406999"));
        assert!(Live::account_matches("U1234567"));
        for not_paper in [
            "U1234567",
            "DU",
            "du1234567",
            "DU12a4",
            "DUr406999",
            "DURR406999",
            "DUR",
            "DUR40699X",
            "DF1234567",
            "",
            " DU1234567",
        ] {
            assert!(!Paper::account_matches(not_paper), "{not_paper:?}");
        }
        for not_live in [
            "DU1234567",
            "DUR406999",
            "U",
            "u1234567",
            "U12 34",
            "F1234567",
            "",
        ] {
            assert!(!Live::account_matches(not_live), "{not_live:?}");
        }
    }
}
