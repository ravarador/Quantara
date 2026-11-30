//! Doc 8's test 1 as `paper_md check` reports it ([`broker_ibkr::paper::connected`]): the version, the account and
//! the settings, for each client, from what the Gateway said.

mod support;

use broker_ibkr::connect::Hello;
use broker_ibkr::gateway::GatewayError;
use broker_ibkr::paper::connected;
use domain::Paper;
use support::{LIVE_ACCOUNT, PAPER_ACCOUNT, good_config};

fn hello(version: i32, accounts: &[&str]) -> Hello {
    Hello {
        server_version: version,
        accounts: accounts.iter().map(|a| a.to_string()).collect(),
        next_order_id: 1,
    }
}

#[test]
fn a_paper_gateway_with_the_right_settings_passes_on_both_clients() {
    for client in [11, 12] {
        let c = connected::<Paper>(
            client,
            PAPER_ACCOUNT,
            &hello(222, &[PAPER_ACCOUNT]),
            Ok(good_config(4002, 11)),
        );
        assert!(c.passed(), "{c:?}");
        assert_eq!((c.client_id, c.server_version), (client, 222));
        assert_eq!(c.accounts, [PAPER_ACCOUNT]);
    }
}

#[test]
fn an_old_gateway_a_live_login_or_a_wrong_setting_fails() {
    let good = || Ok(good_config(4002, 11));
    let old = connected::<Paper>(12, PAPER_ACCOUNT, &hello(218, &[PAPER_ACCOUNT]), good());
    assert!(!old.passed());
    assert!(old.refused.unwrap().contains("version 219"));

    let live = connected::<Paper>(12, LIVE_ACCOUNT, &hello(222, &[LIVE_ACCOUNT]), good());
    assert!(!live.passed());
    assert!(live.refused.unwrap().contains(LIVE_ACCOUNT));

    let other = connected::<Paper>(12, "DU9999999", &hello(222, &[PAPER_ACCOUNT]), good());
    assert!(other.refused.unwrap().contains("not to account DU9999999"));

    let mut read_only = good_config(4002, 11);
    read_only
        .api
        .as_mut()
        .unwrap()
        .settings
        .as_mut()
        .unwrap()
        .read_only_api = Some(true);
    let ro = connected::<Paper>(
        11,
        PAPER_ACCOUNT,
        &hello(222, &[PAPER_ACCOUNT]),
        Ok(read_only),
    );
    assert!(ro.refused.is_none() && !ro.passed());
    assert_eq!(ro.problems, ["ReadOnlyApi"]);

    let unread = connected::<Paper>(
        12,
        PAPER_ACCOUNT,
        &hello(222, &[PAPER_ACCOUNT]),
        Err(GatewayError("no answer".into())),
    );
    assert!(!unread.passed());
    assert!(
        unread.problems[0].contains("could not be read: IB Gateway: no answer"),
        "{:?}",
        unread.problems
    );
}
