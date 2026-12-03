//! Runs `cargo metadata` on this workspace and checks it against Doc 14's dependency rules (14.3),
//! for the Windows target and for Linux.
use archcheck::{Graph, Kind, Rules, violations};
use serde_json::Value;
use std::{collections::HashMap, process::Command};

const WINDOWS: &str = "x86_64-pc-windows-msvc";
const LINUX: &str = "x86_64-unknown-linux-gnu";

fn graph(target: &str) -> Graph {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let out = Command::new(env!("CARGO"))
        .current_dir(root)
        .args([
            "metadata",
            "--format-version",
            "1",
            "--locked",
            "--filter-platform",
            target,
        ])
        .output()
        .expect("run cargo metadata");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    parse(&serde_json::from_slice(&out.stdout).unwrap())
}

/// The packages, workspace members and resolved dependencies of cargo's metadata, as a plain graph.
fn parse(m: &Value) -> Graph {
    let name: HashMap<&str, &str> = m["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| (p["id"].as_str().unwrap(), p["name"].as_str().unwrap()))
        .collect();
    let mut g = Graph::default();
    for id in m["workspace_members"].as_array().unwrap() {
        g.members.insert(name[id.as_str().unwrap()].to_string());
    }
    for node in m["resolve"]["nodes"].as_array().unwrap() {
        let from = name[node["id"].as_str().unwrap()];
        for d in node["deps"].as_array().unwrap() {
            for k in d["dep_kinds"].as_array().unwrap() {
                let kind = match k["kind"].as_str() {
                    None => Kind::Normal,
                    Some("dev") => Kind::Dev,
                    Some("build") => Kind::Build,
                    Some(other) => panic!("unknown dependency kind {other}"),
                };
                g.add(from, name[d["pkg"].as_str().unwrap()], kind);
            }
        }
    }
    g
}

#[test]
fn dependency_kinds_are_read_as_cargo_reports_them() {
    // The shape of `cargo metadata --format-version 1`, cut down: `a` uses `b` normally, `c` in its tests only,
    // `d` in its build script, and `e` both normally and in its tests.
    let m: Value = serde_json::from_str(
        r#"{
          "packages": [{"id": "a 1", "name": "a"}, {"id": "b 1", "name": "b"}, {"id": "c 1", "name": "c"},
                       {"id": "d 1", "name": "d"}, {"id": "e 1", "name": "e"}],
          "workspace_members": ["a 1"],
          "resolve": {"nodes": [{"id": "a 1", "deps": [
            {"pkg": "b 1", "dep_kinds": [{"kind": null, "target": null}]},
            {"pkg": "c 1", "dep_kinds": [{"kind": "dev", "target": null}]},
            {"pkg": "d 1", "dep_kinds": [{"kind": "build", "target": null}]},
            {"pkg": "e 1", "dep_kinds": [{"kind": null, "target": null}, {"kind": "dev", "target": null}]}
          ]}]}
        }"#,
    )
    .unwrap();
    let g = parse(&m);
    assert_eq!(g.members.iter().collect::<Vec<_>>(), ["a"]);
    let mut deps = g.deps["a"].clone();
    deps.sort_by(|x, y| x.0.cmp(&y.0));
    assert_eq!(
        deps,
        [
            ("b".to_string(), Kind::Normal),
            ("c".to_string(), Kind::Dev),
            ("d".to_string(), Kind::Build),
            ("e".to_string(), Kind::Normal),
            ("e".to_string(), Kind::Dev),
        ]
    );
    assert!(g.path("a", "c").is_none(), "a dev-dependency doesn't ship");
    assert!(g.path("a", "d").is_some(), "a build dependency does");
}

/// Doc 14, 14.3.
const RULES: Rules = Rules {
    owners: &[
        // One crate talks to each outside system.
        ("ibapi", &["broker-ibkr"]),
        ("tiberius", &["store"]),
        ("tiberius-ng", &["store"]),
        ("bb8", &["store"]),
        ("axum", &["api"]),
        ("axum-extra", &["api"]),
        ("tower", &["api"]),
        ("tower-http", &["api"]),
        ("ts-rs", &["api"]),
        ("reqwest", &["ai", "fx", "notify"]),
        ("windows-sys", &["ops"]),
        ("windows-service", &["tradingd"]),
        ("argon2", &["ops"]),
        ("tracing-subscriber", &["tradingd", "tradingctl"]),
        ("tracing-appender", &["tradingd", "tradingctl"]),
        // The top of the graph: only the service wires these.
        ("api", &["tradingd"]),
        ("engine", &["api", "tradingd"]),
        ("execution", &["engine", "tradingd"]),
        ("broker-ibkr", &["engine", "tradingd"]),
        // Test helpers never ship.
        ("testkit", &[]),
    ],
    pure: &[
        "domain",
        "calendar",
        "risk",
        "strategy",
        "sim",
        "gates",
        "backupfiles",
        "tradingtask",
    ],
    forbidden: &[
        "tokio",
        "reqwest",
        "hyper",
        "tiberius",
        "tiberius-ng",
        "bb8",
        "ibapi",
        "axum",
        "tower",
        "store",
        "broker-ibkr",
    ],
    never: &[
        // The AI proposes; only the engine acts, after its own checks (Doc 6).
        (
            "ai",
            &[
                "store",
                "execution",
                "broker-ibkr",
                "sim",
                "engine",
                "api",
                "marketdata",
            ],
        ),
        (
            "broker-ibkr",
            &["store", "execution", "engine", "ai", "api", "marketdata"],
        ),
        ("marketdata", &["execution", "broker-ibkr", "ai", "engine"]),
        ("notify", &["execution", "broker-ibkr", "ai", "engine"]),
        ("fx", &["execution", "broker-ibkr", "ai", "engine"]),
        (
            "tradingctl",
            &["engine", "api", "broker-ibkr", "ai", "execution", "notify"],
        ),
        (
            "store",
            &[
                "engine",
                "execution",
                "ai",
                "api",
                "broker-ibkr",
                "marketdata",
            ],
        ),
        (
            "ops",
            &["store", "engine", "execution", "broker-ibkr", "ai", "api"],
        ),
    ],
};

/// Not vacuous: real edges that the rules above check, so a rule can't pass only because there is nothing to check.
/// Each line is switched on, uncommented, by the task that adds the edge (Stage 5, S5.3).
/// (task, from, to): `from` must reach `to` through shipped dependencies, for Windows and for Linux.
const PRESENT: &[(&str, &str, &str)] = &[
    ("B04", "ops", "argon2"),
    ("B05", "tradingd", "ops"),
    ("B05", "tradingd", "tracing-subscriber"),
    ("B06", "store", "tiberius"),
    ("B06", "store", "bb8"),
    ("B06", "tradingctl", "store"),
    ("B12", "tradingctl", "ops"),
    ("B20", "execution", "domain"),
    ("B22", "risk", "domain"),
    ("B23", "strategy", "domain"),
    ("B26", "execution", "sim"),
    ("B28", "ai", "domain"),
    ("B29", "engine", "ai"),
    ("B29", "engine", "execution"),
    ("B29", "engine", "risk"),
    ("B29", "engine", "strategy"),
    // Doc 14 expected this edge at B40; the first use is the backtest route.
    ("B65", "api", "engine"),
    ("B46", "tradingctl", "backupfiles"),
    ("B46", "tradingtask", "backupfiles"),
    ("B40", "tradingd", "api"),
    ("B50", "broker-ibkr", "ibapi"),
    ("B51", "marketdata", "store"),
    ("B52", "fx", "reqwest"),
    ("B53", "ai", "reqwest"),
    ("B54", "tradingd", "engine"),
    ("B54", "tradingd", "broker-ibkr"),
    ("B54", "tradingd", "marketdata"),
    ("B54", "tradingd", "execution"),
    // ("B62", "api", "broker-ibkr"),
    // ("B62", "tradingd", "ibapi"),
];

/// The same for Windows-only dependencies, which must also be absent for Linux.
const WINDOWS_ONLY: &[(&str, &str, &str)] = &[
    ("B04", "ops", "windows-sys"),
    ("B05", "tradingd", "windows-service"),
];

#[test]
fn the_workspace_follows_doc_14_on_windows_and_linux() {
    for target in [WINDOWS, LINUX] {
        let g = graph(target);
        assert_eq!(
            violations(&g, &RULES),
            Vec::<String>::new(),
            "target {target}"
        );
    }
}

#[test]
fn the_rules_are_not_vacuous() {
    let (win, linux) = (graph(WINDOWS), graph(LINUX));
    let mut wrong = Vec::new();
    for &(task, from, to) in PRESENT {
        for (target, g) in [(WINDOWS, &win), (LINUX, &linux)] {
            if g.path(from, to).is_none() {
                wrong.push(format!("{task}: {from} should reach {to} for {target}"));
            }
        }
    }
    for &(task, from, to) in WINDOWS_ONLY {
        if win.path(from, to).is_none() {
            wrong.push(format!("{task}: {from} should reach {to} for {WINDOWS}"));
        }
        if linux.path(from, to).is_some() {
            wrong.push(format!("{task}: {from} should not reach {to} for {LINUX}"));
        }
    }
    assert_eq!(wrong, Vec::<String>::new());
}
