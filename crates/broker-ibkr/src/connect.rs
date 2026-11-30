//! What the adapter checks every time it connects, before it sends anything (Doc 8, 8.1 to 8.3; Doc 2's runtime
//! check). Pure, so each rule is tested on its own.
//!
//! * The Gateway must be new enough to report its settings: server version 219, Gateway 10.43 (8.1).
//! * It must be logged in to exactly the account this environment trades, and that account must be of this
//!   environment's kind: a paper `DU...` account on the paper Gateway, a live `U...` one on the live Gateway.
//!   Either mistake refuses the connection, so nothing is ever sent to the wrong account.
//! * Its own settings must be as 8.3 says ([`crate::settings`]). A difference doesn't refuse the connection, so
//!   exits and stops still go, but it keeps entries suspended until it is fixed.

use crate::env::IbkrEnv;
use crate::settings::{self, Problem};
use ibapi::config::Config;
use std::fmt;

/// The server version that added the settings request (ibapi 5.8.0's `server_versions::CONFIG`).
pub const MIN_SERVER_VERSION: i32 = 219;

/// What the Gateway said when the connection opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hello {
    pub server_version: i32,
    /// The accounts this login can trade, as IBKR lists them.
    pub accounts: Vec<String>,
    /// The next order id the Gateway will accept from this client id.
    pub next_order_id: i32,
}

/// Why the adapter refused a connection. Nothing is sent on a refused connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The Gateway is too old to report its settings.
    OldGateway { have: i32, need: i32 },
    /// The configured account isn't of this environment's kind: a live account set up for Paper, or a paper one
    /// for Live.
    WrongKindOfAccount { account: String },
    /// The Gateway's login can't trade the configured account.
    AccountNotLoggedIn {
        account: String,
        logged_in: Vec<String>,
    },
    /// The Gateway's login trades accounts of the other environment's kind as well: a paper Gateway logged in
    /// with a live username, say.
    MixedLogin { logged_in: Vec<String> },
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refusal::OldGateway { have, need } => write!(
                f,
                "IB Gateway reports server version {have}; version {need} (Gateway 10.43) or later is needed to read its settings"
            ),
            Refusal::WrongKindOfAccount { account } => {
                write!(f, "account {account} is not an account of this environment")
            }
            Refusal::AccountNotLoggedIn { account, logged_in } => write!(
                f,
                "IB Gateway is logged in to {} but not to account {account}",
                logged_in.join(", ")
            ),
            Refusal::MixedLogin { logged_in } => write!(
                f,
                "IB Gateway's login trades accounts of another environment: {}",
                logged_in.join(", ")
            ),
        }
    }
}

/// Checks the Gateway's hello for environment `E` trading `account`.
pub fn check_hello<E: IbkrEnv>(account: &str, h: &Hello) -> Result<(), Refusal> {
    if h.server_version < MIN_SERVER_VERSION {
        return Err(Refusal::OldGateway {
            have: h.server_version,
            need: MIN_SERVER_VERSION,
        });
    }
    if !E::account_matches(account) {
        return Err(Refusal::WrongKindOfAccount {
            account: account.to_string(),
        });
    }
    if !h.accounts.iter().any(|a| a == account) {
        return Err(Refusal::AccountNotLoggedIn {
            account: account.to_string(),
            logged_in: h.accounts.clone(),
        });
    }
    if h.accounts.iter().any(|a| !E::account_matches(a)) {
        return Err(Refusal::MixedLogin {
            logged_in: h.accounts.clone(),
        });
    }
    Ok(())
}

/// The settings check for environment `E`, on what the Gateway reported, or on its failure to report anything.
pub fn check_settings<E: IbkrEnv>(reported: Option<&Config>) -> Vec<Problem> {
    match reported {
        Some(c) => settings::check(
            c,
            settings::Expected {
                port: i32::from(E::PORT),
                order_client_id: E::ORDER_CLIENT_ID,
            },
        ),
        None => vec![Problem::NotReported("settings")],
    }
}

/// Splits IBKR's comma-separated account list, as the handshake's managed-accounts message carries it.
pub fn account_list(text: &str) -> Vec<String> {
    text.split(',')
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::{Live, Paper};

    fn hello(accounts: &[&str]) -> Hello {
        Hello {
            server_version: 222,
            accounts: accounts.iter().map(|a| a.to_string()).collect(),
            next_order_id: 1,
        }
    }

    #[test]
    fn the_right_account_on_a_new_enough_gateway_passes() {
        assert_eq!(check_hello::<Paper>("DU111", &hello(&["DU111"])), Ok(()));
        assert_eq!(check_hello::<Live>("U222", &hello(&["U222"])), Ok(()));
        // A login may trade several accounts of the same kind.
        assert_eq!(
            check_hello::<Paper>("DU111", &hello(&["DU999", "DU111"])),
            Ok(())
        );
    }

    #[test]
    fn version_219_is_the_oldest_accepted() {
        let mut h = hello(&["DU111"]);
        h.server_version = 219;
        assert_eq!(check_hello::<Paper>("DU111", &h), Ok(()));
        h.server_version = 218;
        assert_eq!(
            check_hello::<Paper>("DU111", &h),
            Err(Refusal::OldGateway {
                have: 218,
                need: 219
            })
        );
    }

    #[test]
    fn an_account_of_the_other_environment_is_refused() {
        // A live account configured for Paper, and a paper one for Live, even if the Gateway trades it.
        assert_eq!(
            check_hello::<Paper>("U222", &hello(&["U222"])),
            Err(Refusal::WrongKindOfAccount {
                account: "U222".into()
            })
        );
        assert_eq!(
            check_hello::<Live>("DU111", &hello(&["DU111"])),
            Err(Refusal::WrongKindOfAccount {
                account: "DU111".into()
            })
        );
    }

    #[test]
    fn a_gateway_not_logged_in_to_the_account_is_refused() {
        assert_eq!(
            check_hello::<Paper>("DU111", &hello(&["DU999"])),
            Err(Refusal::AccountNotLoggedIn {
                account: "DU111".into(),
                logged_in: vec!["DU999".into()]
            })
        );
        assert!(matches!(
            check_hello::<Paper>("DU111", &hello(&[])),
            Err(Refusal::AccountNotLoggedIn { .. })
        ));
    }

    #[test]
    fn a_login_that_also_trades_the_other_kind_is_refused() {
        assert_eq!(
            check_hello::<Paper>("DU111", &hello(&["DU111", "U222"])),
            Err(Refusal::MixedLogin {
                logged_in: vec!["DU111".into(), "U222".into()]
            })
        );
    }

    #[test]
    fn settings_are_checked_against_this_environment() {
        assert_eq!(
            check_settings::<Paper>(None),
            vec![Problem::NotReported("settings")]
        );
        // The ports and client ids come from the environment, so Live's settings fail Paper's check.
        let live = crate::settings::tests_support::good(4001, 21);
        assert_eq!(check_settings::<Live>(Some(&live)), vec![]);
        assert_eq!(
            check_settings::<Paper>(Some(&live)),
            vec![
                Problem::WrongPort {
                    expected: 4002,
                    actual: 4001
                },
                Problem::MasterClientId {
                    expected: 11,
                    actual: 21
                },
            ]
        );
    }

    #[test]
    fn the_account_list_is_split_on_commas() {
        assert_eq!(account_list("DU111,DU222,"), vec!["DU111", "DU222"]);
        assert_eq!(account_list(" DU111 "), vec!["DU111"]);
        assert_eq!(account_list(""), Vec::<String>::new());
    }

    #[test]
    fn refusals_read_as_sentences() {
        let r = Refusal::AccountNotLoggedIn {
            account: "DU111".into(),
            logged_in: vec!["DU9".into(), "DU8".into()],
        };
        assert_eq!(
            r.to_string(),
            "IB Gateway is logged in to DU9, DU8 but not to account DU111"
        );
    }
}
