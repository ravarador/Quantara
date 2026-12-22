//! The catalogue fits ref.Strategy, and each version's code is pinned by its hash.
use std::collections::BTreeSet;

fn hex(h: &[u8; 32]) -> String {
    h.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn the_catalogue_fits_ref_strategy() {
    let cat = strategy::catalogue();
    assert_eq!(
        cat.iter().map(|i| i.code).collect::<Vec<_>>(),
        [
            "ORB",
            "VWAP_RECLAIM",
            "TREND_PULLBACK",
            "TREND_PULLBACK",
            "BREAKOUT_SWING",
            "NO_TRADE"
        ]
    );
    let versions: BTreeSet<_> = cat.iter().map(|i| (i.code, i.version)).collect();
    assert_eq!(versions.len(), cat.len());
    assert!(versions.contains(&("TREND_PULLBACK", 1)) && versions.contains(&("TREND_PULLBACK", 2)));
    for i in &cat {
        assert!(i.code.len() <= 32 && i.version >= 1, "{}", i.code);
        assert!(
            !i.description.is_empty() && i.description.chars().count() <= 400,
            "{}",
            i.code
        );
        assert!(["INTRADAY", "MULTIDAY"].contains(&i.horizon_db()));
        let env: serde_json::Value = serde_json::from_str(&i.envelope_json()).unwrap();
        assert_eq!(env.as_array().unwrap().len(), i.envelope.len());
        if let Some(first) = env.as_array().unwrap().first() {
            // Decimals as strings, so nothing is lost on the way to the database or the AI.
            assert!(
                first["min"].is_string() && first["name"].is_string(),
                "{first}"
            );
        }
        assert!(i.default_params.is_object());
    }
    let horizon = |c: &str| cat.iter().find(|i| i.code == c).unwrap().horizon_db();
    assert_eq!(
        (horizon("ORB"), horizon("VWAP_RECLAIM")),
        ("INTRADAY", "INTRADAY")
    );
    assert_eq!(
        (horizon("TREND_PULLBACK"), horizon("BREAKOUT_SWING")),
        ("MULTIDAY", "MULTIDAY")
    );
}

/// Virtual tries the new version in the place of the two that didn't cover their fees in the history test. Paper and
/// Live keep the list they had.
#[test]
fn each_environment_is_offered_its_own_list() {
    use domain::Env;
    let offered = |env| -> Vec<String> {
        strategy::offered(env)
            .iter()
            .map(|i| format!("{} v{}", i.code, i.version))
            .collect()
    };
    assert_eq!(
        offered(Env::Virtual),
        [
            "ORB v1",
            "VWAP_RECLAIM v1",
            "TREND_PULLBACK v2",
            "NO_TRADE v1"
        ]
    );
    for env in [Env::Paper, Env::Live] {
        assert_eq!(
            offered(env),
            [
                "ORB v1",
                "VWAP_RECLAIM v1",
                "TREND_PULLBACK v1",
                "BREAKOUT_SWING v1",
                "NO_TRADE v1"
            ]
        );
    }
    // Only the longer hold sells by its own rules alone.
    let own: Vec<(&str, u32)> = strategy::catalogue()
        .iter()
        .filter(|i| i.own_exits)
        .map(|i| (i.code, i.version))
        .collect();
    assert_eq!(own, [("TREND_PULLBACK", 2)]);
    // And only it asks how strong the stock is and which way the market is going.
    let asks: Vec<(&str, u32)> = strategy::catalogue()
        .iter()
        .filter(|i| i.needs_backdrop)
        .map(|i| (i.code, i.version))
        .collect();
    assert_eq!(asks, [("TREND_PULLBACK", 2)]);
    assert_eq!(strategy::find("TREND_PULLBACK", 2).unwrap().version, 2);
    assert_eq!(strategy::find("TREND_PULLBACK", 3), None);
    assert_eq!(strategy::find("MOMENTUM", 1), None);
}

/// A trade saved without its strategy is filed by the reason its entry gave, so each version's own code must give the
/// reason listed for it, and no other the same.
#[test]
fn each_strategys_entry_reason_is_the_one_its_code_gives() {
    let source = |of: &(&str, u32)| match of {
        ("ORB", 1) => include_str!("../src/strategies/orb.rs"),
        ("VWAP_RECLAIM", 1) => include_str!("../src/strategies/vwap_reclaim.rs"),
        ("TREND_PULLBACK", 1) => include_str!("../src/strategies/trend_pullback.rs"),
        ("TREND_PULLBACK", 2) => include_str!("../src/strategies/trend_pullback_v2.rs"),
        ("BREAKOUT_SWING", 1) => include_str!("../src/strategies/breakout_swing.rs"),
        other => panic!("{other:?} has no source here"),
    };
    let trading: Vec<(&str, u32)> = strategy::catalogue()
        .iter()
        .map(|i| (i.code, i.version))
        .filter(|(c, _)| *c != "NO_TRADE")
        .collect();
    let listed: Vec<(&str, u32)> = strategy::ENTRY_REASONS
        .iter()
        .map(|(_, c, v)| (*c, *v))
        .collect();
    assert_eq!(listed, trading);
    for (reason, code, version) in strategy::ENTRY_REASONS {
        for other in &trading {
            // The last argument of `entry(...)`, on a line of its own.
            let gives = source(other)
                .lines()
                .any(|l| l.trim() == format!("\"{reason}\","));
            assert_eq!(gives, *other == (code, version), "{reason} in {other:?}");
        }
    }
}

/// The hash of each version's code. When this fails, the code changed: if what the strategy does changed, raise
/// its VERSION (Doc 5, 5.7), then put the new hash here. A change to the shared code changes every hash.
const PINNED: &[(&str, u32, &str)] = &[
    (
        "ORB",
        1,
        "7e03f49bf89d06e29871d4521efc015202368d7ded5fe2d08f0c31746ddf833d",
    ),
    (
        "VWAP_RECLAIM",
        1,
        "449d964370be274ca99a7f7ec96afbb927baa9fe9efee8b82508109e372add9e",
    ),
    (
        "TREND_PULLBACK",
        1,
        "3c40e7f642c6566953a32cde063a31ec00c01f68665a87680a99ff7ab8d3b8d5",
    ),
    (
        "TREND_PULLBACK",
        2,
        "5a7700caea46692a9e99bac9ec227e7e08858dee8610d442ecec35852c5d9fec",
    ),
    (
        "BREAKOUT_SWING",
        1,
        "16b4870125d78b13ca42d7109fa7540663b10c69ed0d562e0a74ff993a82d91b",
    ),
    (
        "NO_TRADE",
        1,
        "03cb1ca242e4381fe016e2c95761bec96f72e06da7fc4220c4200a46cfd5bdf0",
    ),
];

#[test]
fn each_versions_code_is_pinned() {
    let cat = strategy::catalogue();
    let now: Vec<(&str, u32, String)> = cat
        .iter()
        .map(|i| (i.code, i.version, hex(&i.code_hash)))
        .collect();
    let pinned: Vec<(&str, u32, String)> = PINNED
        .iter()
        .map(|(c, v, h)| (*c, *v, h.to_string()))
        .collect();
    assert_eq!(now, pinned, "a strategy's code changed; see PINNED");
    assert_eq!(
        cat.iter()
            .map(|i| i.code_hash)
            .collect::<BTreeSet<_>>()
            .len(),
        cat.len(),
        "hashes differ"
    );
}
