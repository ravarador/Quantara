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
            "BREAKOUT_SWING",
            "NO_TRADE"
        ]
    );
    assert_eq!(
        cat.iter().map(|i| i.code).collect::<BTreeSet<_>>().len(),
        cat.len()
    );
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

/// A trade saved without its strategy is filed by the reason its entry gave, so each strategy's own code must give
/// the reason listed for it, and no other strategy the same.
#[test]
fn each_strategys_entry_reason_is_the_one_its_code_gives() {
    let source = |code: &str| match code {
        "ORB" => include_str!("../src/strategies/orb.rs"),
        "VWAP_RECLAIM" => include_str!("../src/strategies/vwap_reclaim.rs"),
        "TREND_PULLBACK" => include_str!("../src/strategies/trend_pullback.rs"),
        "BREAKOUT_SWING" => include_str!("../src/strategies/breakout_swing.rs"),
        other => panic!("{other} has no source here"),
    };
    let trading: Vec<&str> = strategy::catalogue()
        .iter()
        .map(|i| i.code)
        .filter(|c| *c != "NO_TRADE")
        .collect();
    let codes: Vec<&str> = strategy::ENTRY_REASONS.iter().map(|(_, c)| *c).collect();
    assert_eq!(codes, trading);
    for (reason, code) in strategy::ENTRY_REASONS {
        for other in &trading {
            // The last argument of `entry(...)`, on a line of its own.
            let gives = source(other)
                .lines()
                .any(|l| l.trim() == format!("\"{reason}\","));
            assert_eq!(gives, *other == code, "{reason} in {other}");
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
