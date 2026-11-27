//! Checks the workspace's dependency rules (Doc 14) against the graph that `cargo metadata` reports.
//! The library has no dependencies; the tests read cargo's JSON and hand over a plain graph.
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// What a dependency is for. Normal and build dependencies end up in the shipped program; dev ones don't.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Normal,
    Dev,
    Build,
}

/// Packages by name, each with its dependencies by name and kind.
#[derive(Default, Debug)]
pub struct Graph {
    pub members: BTreeSet<String>,
    pub deps: BTreeMap<String, Vec<(String, Kind)>>,
}

/// The rules. Owners: an outside crate that only the listed workspace crates may depend on directly.
/// Pure: workspace crates that must not reach any forbidden crate, directly or through other crates.
/// Never: a workspace crate that must not reach the listed crates, directly or through other crates.
pub struct Rules<'a> {
    pub owners: &'a [(&'a str, &'a [&'a str])],
    pub pure: &'a [&'a str],
    pub forbidden: &'a [&'a str],
    pub never: &'a [(&'a str, &'a [&'a str])],
}

impl Graph {
    pub fn add(&mut self, from: &str, to: &str, kind: Kind) {
        self.deps
            .entry(from.to_string())
            .or_default()
            .push((to.to_string(), kind));
    }

    fn shipped(&self, pkg: &str) -> impl Iterator<Item = &str> {
        self.deps
            .get(pkg)
            .into_iter()
            .flatten()
            .filter(|(_, k)| *k != Kind::Dev)
            .map(|(n, _)| n.as_str())
    }

    /// The shortest chain of shipped dependencies from `from` to `to`, if there is one.
    pub fn path(&self, from: &str, to: &str) -> Option<Vec<String>> {
        let mut came_from: BTreeMap<&str, &str> = BTreeMap::new();
        let mut seen = BTreeSet::from([from]);
        let mut queue = VecDeque::from([from]);
        while let Some(p) = queue.pop_front() {
            if p == to {
                let mut chain = vec![to.to_string()];
                let mut at = to;
                while let Some(&before) = came_from.get(at) {
                    chain.push(before.to_string());
                    at = before;
                }
                chain.reverse();
                return Some(chain);
            }
            for d in self.shipped(p) {
                if seen.insert(d) {
                    came_from.insert(d, p);
                    queue.push_back(d);
                }
            }
        }
        None
    }
}

/// Every broken rule, in words. Empty means the graph follows the rules.
pub fn violations(g: &Graph, rules: &Rules) -> Vec<String> {
    let mut out = Vec::new();
    for (outside, allowed) in rules.owners {
        for m in &g.members {
            let uses = g.shipped(m).any(|d| d == *outside);
            if uses && !allowed.contains(&m.as_str()) {
                out.push(if allowed.is_empty() {
                    format!("{m} depends on {outside}, which is for tests only (a dev-dependency)")
                } else {
                    format!(
                        "{m} depends on {outside}, which only {} may use",
                        allowed.join(", ")
                    )
                });
            }
        }
    }
    for p in rules.pure {
        if !g.members.contains(*p) {
            out.push(format!("{p} is listed as pure but is not in the workspace"));
            continue;
        }
        for f in rules.forbidden {
            if let Some(chain) = g.path(p, f) {
                out.push(format!("{p} must not reach {f}: {}", chain.join(" -> ")));
            }
        }
    }
    for (from, targets) in rules.never {
        if !g.members.contains(*from) {
            out.push(format!(
                "{from} has a never rule but is not in the workspace"
            ));
            continue;
        }
        for t in *targets {
            if let Some(chain) = g.path(from, t) {
                out.push(format!(
                    "{from} must never reach {t}: {}",
                    chain.join(" -> ")
                ));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const RULES: Rules = Rules {
        owners: &[
            ("ibapi", &["broker-ibkr"]),
            ("tiberius", &["store"]),
            ("testkit", &[]),
        ],
        pure: &["domain", "risk", "sim"],
        forbidden: &["tokio", "ibapi", "tiberius"],
        never: &[("ai", &["execution", "broker-ibkr"])],
    };

    /// A small workspace that follows the rules.
    fn clean() -> Graph {
        let mut g = Graph::default();
        for m in [
            "domain",
            "risk",
            "sim",
            "broker-ibkr",
            "store",
            "engine",
            "ai",
            "execution",
        ] {
            g.members.insert(m.into());
        }
        g.add("risk", "domain", Kind::Normal);
        g.add("risk", "rust_decimal", Kind::Normal);
        g.add("risk", "proptest", Kind::Dev);
        g.add("sim", "domain", Kind::Normal);
        g.add("broker-ibkr", "domain", Kind::Normal);
        g.add("broker-ibkr", "ibapi", Kind::Normal);
        g.add("ibapi", "tokio", Kind::Normal);
        g.add("store", "tiberius", Kind::Normal);
        g.add("engine", "broker-ibkr", Kind::Normal);
        g.add("engine", "store", Kind::Normal);
        g.add("engine", "execution", Kind::Normal);
        g.add("engine", "ai", Kind::Normal);
        g.add("execution", "domain", Kind::Normal);
        g.add("ai", "domain", Kind::Normal);
        g
    }

    #[test]
    fn a_clean_graph_breaks_no_rule() {
        assert_eq!(violations(&clean(), &RULES), Vec::<String>::new());
    }

    #[test]
    fn a_pure_crate_reaching_tokio_directly_or_through_another_crate_is_caught() {
        let mut g = clean();
        g.add("sim", "tokio", Kind::Normal);
        assert_eq!(
            violations(&g, &RULES),
            ["sim must not reach tokio: sim -> tokio"]
        );
        let mut g = clean();
        g.add("domain", "tokio", Kind::Normal);
        let v = violations(&g, &RULES);
        assert!(
            v.contains(&"risk must not reach tokio: risk -> domain -> tokio".to_string()),
            "{v:?}"
        );
        assert_eq!(v.len(), 3, "domain, risk and sim all reach it: {v:?}");
    }

    #[test]
    fn build_dependencies_count_and_dev_dependencies_do_not() {
        let mut g = clean();
        g.add("sim", "tokio", Kind::Dev);
        assert!(violations(&g, &RULES).is_empty());
        g.add("sim", "tokio", Kind::Build);
        assert_eq!(
            violations(&g, &RULES),
            ["sim must not reach tokio: sim -> tokio"]
        );
    }

    #[test]
    fn only_the_owner_may_use_an_outside_crate() {
        let mut g = clean();
        g.add("engine", "tiberius", Kind::Normal);
        assert_eq!(
            violations(&g, &RULES),
            ["engine depends on tiberius, which only store may use"]
        );
        let mut g = clean();
        g.add("risk", "ibapi", Kind::Normal);
        let v = violations(&g, &RULES);
        assert!(
            v.contains(&"risk depends on ibapi, which only broker-ibkr may use".to_string()),
            "{v:?}"
        );
        assert!(
            v.contains(&"risk must not reach ibapi: risk -> ibapi".to_string()),
            "{v:?}"
        );
        assert!(
            v.contains(&"risk must not reach tokio: risk -> ibapi -> tokio".to_string()),
            "{v:?}"
        );
    }

    #[test]
    fn a_test_helper_may_only_be_a_dev_dependency() {
        let mut g = clean();
        g.add("risk", "testkit", Kind::Dev);
        assert!(violations(&g, &RULES).is_empty());
        g.add("engine", "testkit", Kind::Normal);
        assert_eq!(
            violations(&g, &RULES),
            ["engine depends on testkit, which is for tests only (a dev-dependency)"]
        );
    }

    #[test]
    fn a_misspelt_pure_crate_is_reported_rather_than_skipped() {
        let rules = Rules {
            pure: &["rsik"],
            ..RULES
        };
        assert_eq!(
            violations(&clean(), &rules),
            ["rsik is listed as pure but is not in the workspace"]
        );
    }

    #[test]
    fn the_ai_crate_reaching_execution_or_the_broker_is_caught() {
        let mut g = clean();
        g.add("ai", "broker-ibkr", Kind::Normal);
        assert_eq!(
            violations(&g, &RULES),
            ["ai must never reach broker-ibkr: ai -> broker-ibkr"]
        );
        let mut g = clean();
        g.add("ai", "store", Kind::Normal);
        g.add("store", "engine", Kind::Normal); // a wrong turn two crates away
        assert_eq!(
            violations(&g, &RULES),
            [
                "ai must never reach execution: ai -> store -> engine -> execution",
                "ai must never reach broker-ibkr: ai -> store -> engine -> broker-ibkr"
            ]
        );
        let mut g = clean();
        g.add("ai", "execution", Kind::Dev); // its tests may use it; the shipped crate may not
        assert!(violations(&g, &RULES).is_empty());
    }

    #[test]
    fn a_never_rule_for_a_misspelt_crate_is_reported_rather_than_skipped() {
        let rules = Rules {
            never: &[("ia", &["execution"])],
            ..RULES
        };
        assert_eq!(
            violations(&clean(), &rules),
            ["ia has a never rule but is not in the workspace"]
        );
    }

    #[test]
    fn paths_are_shortest_and_survive_cycles() {
        let mut g = clean();
        g.add("domain", "risk", Kind::Normal); // a cycle through dev tools can happen in real graphs
        g.add("sim", "risk", Kind::Normal);
        g.add("risk", "tokio", Kind::Normal);
        assert_eq!(g.path("sim", "tokio").unwrap(), ["sim", "risk", "tokio"]);
        assert_eq!(g.path("tokio", "sim"), None);
    }
}
