//! Checks IB Gateway's own settings at connect, read with ibapi's `Client::config()` (IBKR
//! server version 219, Gateway 10.43 or later, per ibapi 5.8.0's changelog).
//!
//! Every problem keeps the environment's entries suspended and Live disarmed until it is fixed
//! in Gateway's settings, so Paper rehearses exactly what Live needs. A setting Gateway does not
//! report counts as a problem, because it can't be verified.

use ibapi::config::Config;

/// What this environment's Gateway must look like.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Expected {
    pub port: i32,
    /// The client id that places this environment's orders. It must also be Gateway's master
    /// client id, so open orders placed elsewhere (a manual order on your phone) are visible.
    pub order_client_id: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// Gateway did not report this setting.
    NotReported(&'static str),
    /// "Read-Only API" is on, so every order would be refused.
    ReadOnlyApi,
    /// "Allow connections from localhost only" is off.
    NotLocalhostOnly,
    /// Other computers are trusted to connect. This PC's own address (127.0.0.1, which Gateway lists by
    /// default, ::1 or localhost) doesn't count: 8.3's rule is that nothing but this PC can connect.
    TrustedIps(Vec<String>),
    WrongPort {
        expected: i32,
        actual: i32,
    },
    MasterClientId {
        expected: i32,
        actual: i32,
    },
    /// Gateway rejects messages above the rate limit instead of pacing them.
    RejectsAboveMaxRate,
    /// API orders may wait for a confirmation that nobody sees.
    PrecautionsNotBypassed,
    /// Orders sent while Gateway was cut off from IBKR would be dropped, not resubmitted.
    NoResubmitOnReconnect,
}

/// Whether a trusted address is this PC itself.
fn is_this_pc(ip: &str) -> bool {
    let ip = ip.trim();
    ip.eq_ignore_ascii_case("localhost")
        || ip
            .parse::<std::net::IpAddr>()
            .is_ok_and(|a| a.is_loopback())
}

/// Every problem with the reported settings; empty when all is as expected.
pub fn check(c: &Config, want: Expected) -> Vec<Problem> {
    use Problem::*;
    let mut out = Vec::new();
    let Some(api) = c.api.as_ref() else {
        out.push(NotReported("api"));
        return out;
    };

    match api.settings.as_ref() {
        None => out.push(NotReported("api settings")),
        Some(s) => {
            match s.read_only_api {
                Some(false) => {}
                Some(true) => out.push(ReadOnlyApi),
                None => out.push(NotReported("read-only API")),
            }
            match s.allow_localhost_only {
                Some(true) => {}
                Some(false) => out.push(NotLocalhostOnly),
                None => out.push(NotReported("localhost only")),
            }
            let others: Vec<String> = s
                .trusted_ips
                .iter()
                .filter(|ip| !is_this_pc(ip))
                .cloned()
                .collect();
            if !others.is_empty() {
                out.push(TrustedIps(others));
            }
            match s.socket_port {
                Some(p) if p == want.port => {}
                Some(p) => out.push(WrongPort {
                    expected: want.port,
                    actual: p,
                }),
                None => out.push(NotReported("socket port")),
            }
            match s.master_client_id {
                Some(id) if id == want.order_client_id => {}
                Some(id) => out.push(MasterClientId {
                    expected: want.order_client_id,
                    actual: id,
                }),
                None => out.push(NotReported("master client id")),
            }
            match s.reject_messages_above_max_rate {
                Some(false) => {}
                Some(true) => out.push(RejectsAboveMaxRate),
                None => out.push(NotReported("reject messages above max rate")),
            }
            match s.maintain_and_resubmit_orders_on_reconnect {
                Some(true) => {}
                Some(false) => out.push(NoResubmitOnReconnect),
                None => out.push(NotReported("resubmit orders on reconnect")),
            }
        }
    }

    match api.precautions.as_ref().map(|p| p.bypass_order_precautions) {
        Some(Some(true)) => {}
        Some(Some(false)) => out.push(PrecautionsNotBypassed),
        _ => out.push(NotReported("bypass order precautions")),
    }
    out
}

/// Settings as 8.3 wants them, for the tests of the modules that use this check.
#[cfg(test)]
pub(crate) mod tests_support {
    use ibapi::config::{ApiConfig, ApiPrecautions, ApiSettings, Config};

    pub(crate) fn good(port: i32, master_client_id: i32) -> Config {
        Config {
            api: Some(ApiConfig {
                precautions: Some(ApiPrecautions {
                    bypass_order_precautions: Some(true),
                    ..ApiPrecautions::default()
                }),
                settings: Some(ApiSettings {
                    read_only_api: Some(false),
                    allow_localhost_only: Some(true),
                    socket_port: Some(port),
                    master_client_id: Some(master_client_id),
                    reject_messages_above_max_rate: Some(false),
                    maintain_and_resubmit_orders_on_reconnect: Some(true),
                    ..ApiSettings::default()
                }),
            }),
            ..Config::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Problem::*;
    use super::*;
    use ibapi::config::{ApiConfig, ApiPrecautions, ApiSettings};

    const PAPER: Expected = Expected {
        port: 4002,
        order_client_id: 11,
    };

    fn good() -> Config {
        Config {
            api: Some(ApiConfig {
                precautions: Some(ApiPrecautions {
                    bypass_order_precautions: Some(true),
                    ..ApiPrecautions::default()
                }),
                settings: Some(ApiSettings {
                    read_only_api: Some(false),
                    allow_localhost_only: Some(true),
                    socket_port: Some(4002),
                    master_client_id: Some(11),
                    reject_messages_above_max_rate: Some(false),
                    maintain_and_resubmit_orders_on_reconnect: Some(true),
                    ..ApiSettings::default()
                }),
            }),
            ..Config::default()
        }
    }

    fn settings(c: &mut Config) -> &mut ApiSettings {
        c.api.as_mut().unwrap().settings.as_mut().unwrap()
    }

    #[test]
    fn the_recommended_settings_pass() {
        assert_eq!(check(&good(), PAPER), vec![]);
    }

    #[test]
    fn this_pc_s_own_address_in_trusted_ips_is_fine_and_any_other_is_not() {
        let mut c = good();
        settings(&mut c).trusted_ips = vec!["127.0.0.1".into(), "::1".into(), " localhost ".into()];
        assert_eq!(check(&c, PAPER), vec![]);
        settings(&mut c).trusted_ips = vec![
            "127.0.0.1".into(),
            "10.0.0.5".into(),
            "127.0.0.1.evil".into(),
        ];
        assert_eq!(
            check(&c, PAPER),
            vec![TrustedIps(vec!["10.0.0.5".into(), "127.0.0.1.evil".into()])]
        );
    }

    #[test]
    fn each_wrong_setting_is_named() {
        let mut c = good();
        let s = settings(&mut c);
        s.read_only_api = Some(true);
        s.allow_localhost_only = Some(false);
        s.trusted_ips = vec!["192.168.1.20".into()];
        s.socket_port = Some(4001);
        s.master_client_id = Some(0);
        s.reject_messages_above_max_rate = Some(true);
        s.maintain_and_resubmit_orders_on_reconnect = Some(false);
        c.api.as_mut().unwrap().precautions = Some(ApiPrecautions {
            bypass_order_precautions: Some(false),
            ..ApiPrecautions::default()
        });
        assert_eq!(
            check(&c, PAPER),
            vec![
                ReadOnlyApi,
                NotLocalhostOnly,
                TrustedIps(vec!["192.168.1.20".into()]),
                WrongPort {
                    expected: 4002,
                    actual: 4001
                },
                MasterClientId {
                    expected: 11,
                    actual: 0
                },
                RejectsAboveMaxRate,
                NoResubmitOnReconnect,
                PrecautionsNotBypassed,
            ]
        );
    }

    #[test]
    fn an_unreported_setting_is_a_problem() {
        assert_eq!(check(&Config::default(), PAPER), vec![NotReported("api")]);
        let mut c = good();
        settings(&mut c).master_client_id = None;
        settings(&mut c).read_only_api = None;
        c.api.as_mut().unwrap().precautions = None;
        assert_eq!(
            check(&c, PAPER),
            vec![
                NotReported("read-only API"),
                NotReported("master client id"),
                NotReported("bypass order precautions")
            ]
        );
    }
}
