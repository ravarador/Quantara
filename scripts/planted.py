"""Planted-bug runs (Doc 13, 13.11): plants one bug at a time in a crate and checks that its tests catch it.

Each case changes one or more files, runs the crate's tests, and restores every file and Cargo.lock, even on Ctrl+C.
A case counts as caught only when the tests fail, and, where the case names the message it expects, the output
contains that message, so a failure for some other reason (a build error, say) isn't counted as a catch.

Run from anywhere, on a clean working tree:
    python3 -I scripts/planted.py archcheck         one crate
    python3 -I scripts/planted.py --list            the crates it knows
Exits 1 when any case is missed.
"""
import pathlib, subprocess, sys

ROOT = pathlib.Path(__file__).resolve().parent.parent


def case(name, edits, test, expect=None):
    """edits: [(file, old, new)], each old must occur exactly once in its file."""
    return {"name": name, "edits": edits, "test": test, "expect": expect}


ARCH_TEST = ["cargo", "test", "-q", "-p", "archcheck"]
ARCH_LIB = "crates/archcheck/src/lib.rs"
ARCH_RULES = "crates/archcheck/tests/boundaries.rs"


def dep(crate_toml, line):
    """Adds a dependency line under [dependencies], which `cargo new` left empty."""
    return (crate_toml, "[dependencies]\n", "[dependencies]\n" + line + "\n")


CASES = {
    "archcheck": [
        # The checker itself (the spike's 11).
        case("A1 dev dependencies counted as shipped", [(ARCH_LIB, ".filter(|(_, k)| *k != Kind::Dev)", ".filter(|(_, k)| true || *k != Kind::Dev)")], ARCH_TEST),
        case("A2 the owner rule ignores who may use it", [(ARCH_LIB, "if uses && !allowed.contains(&m.as_str()) {", "if uses && false {")], ARCH_TEST),
        case("A3 only direct dependencies followed", [(ARCH_LIB, "                    queue.push_back(d);", "                    if p == from { queue.push_back(d); }")], ARCH_TEST),
        case("A4 a misspelt pure crate skipped quietly", [(ARCH_LIB, '            out.push(format!("{p} is listed as pure but is not in the workspace"));\n', "")], ARCH_TEST),
        case("A5 build dependencies ignored", [(ARCH_LIB, ".filter(|(_, k)| *k != Kind::Dev)", ".filter(|(_, k)| *k == Kind::Normal)")], ARCH_TEST),
        case("A6 chain printed backwards", [(ARCH_LIB, "                chain.reverse();\n", "")], ARCH_TEST),
        case("A7 the test reads dev edges as normal", [(ARCH_RULES, 'Some("dev") => Kind::Dev,', 'Some("dev") => Kind::Normal,')], ARCH_TEST),
        case("A8 the test drops build edges", [(ARCH_RULES, 'Some("build") => Kind::Build,', 'Some("build") => Kind::Dev,')], ARCH_TEST),
        case("A9 never rules not checked", [(ARCH_LIB, "    for (from, targets) in rules.never {", "    for (from, targets) in rules.never.iter().take(0) {")], ARCH_TEST),
        case("A10 a never rule for a misspelt crate skipped quietly", [(ARCH_LIB, '            out.push(format!(\n                "{from} has a never rule but is not in the workspace"\n            ));\n', "")], ARCH_TEST),
        case("A11 a test-only crate gets the general message", [(ARCH_LIB, "out.push(if allowed.is_empty() {", "out.push(if false {")], ARCH_TEST),
        # Forbidden dependencies planted in the real workspace (B03's done-when).
        case("P1 risk reads the database", [dep("crates/risk/Cargo.toml", 'store = { path = "../store" }')], ARCH_TEST,
             "risk must not reach store: risk -> store"),
        case("P2 domain pulls in Tokio, which every pure crate reaching domain would then reach",
             [dep("crates/domain/Cargo.toml", 'tokio = "1.54.1"')], ARCH_TEST, "domain must not reach tokio: domain -> tokio"),
        case("P3 the AI crate uses the database", [dep("crates/ai/Cargo.toml", 'store = { path = "../store" }')], ARCH_TEST,
             "ai must never reach store: ai -> store"),
        case("P4 the AI crate reaches the broker through notify",
             [dep("crates/notify/Cargo.toml", 'broker-ibkr = { path = "../broker-ibkr" }'), dep("crates/ai/Cargo.toml", 'notify = { path = "../notify" }')],
             ARCH_TEST, "ai must never reach broker-ibkr: ai -> notify -> broker-ibkr"),
        case("P5 tradingctl links the engine", [dep("apps/tradingctl/Cargo.toml", 'engine = { path = "../../crates/engine" }')], ARCH_TEST,
             "tradingctl must never reach engine: tradingctl -> engine"),
        case("P6 the engine ships with testkit", [dep("crates/engine/Cargo.toml", 'testkit = { path = "../testkit" }')], ARCH_TEST,
             "engine depends on testkit, which is for tests only (a dev-dependency)"),
        case("P7 the backup task links the database", [dep("apps/tradingtask/Cargo.toml", 'store = { path = "../../crates/store" }')], ARCH_TEST,
             "tradingtask must not reach store: tradingtask -> store"),
        case("P8 a library sets up logging", [dep("crates/marketdata/Cargo.toml", 'tracing-subscriber = "0.3.23"')], ARCH_TEST,
             "marketdata depends on tracing-subscriber, which only tradingd, tradingctl may use"),
        case("P9 store reaches up to the engine", [dep("crates/store/Cargo.toml", 'engine = { path = "../engine" }')], ARCH_TEST,
             "store must never reach engine: store -> engine"),
    ],
}


def run(cmd):
    r = subprocess.run(cmd, cwd=ROOT, capture_output=True, text=True)
    return r.returncode, r.stdout + r.stderr


def main():
    args = sys.argv[1:]
    if not args or args[0] == "--list":
        print("crates:", ", ".join(sorted(CASES)))
        return 0
    crate = args[0]
    if crate not in CASES:
        sys.exit(f"no cases for {crate!r}; known: {', '.join(sorted(CASES))}")
    code, out = run(["git", "status", "--porcelain"])
    if code != 0 or out.strip():
        sys.exit("the working tree has changes; commit or stash them first, so a restore can't lose work\n" + out)
    caught = 0
    missed = []
    lock = ROOT / "Cargo.lock"
    for c in CASES[crate]:
        originals = {}
        try:
            for f, old, new in c["edits"]:
                p = ROOT / f
                text = originals.get(p) or p.read_text(encoding="utf-8")
                originals.setdefault(p, text)
                current = p.read_text(encoding="utf-8")
                n = current.count(old)
                if n != 1:
                    sys.exit(f"{c['name']}: expected the text once in {f}, found it {n} times")
                p.write_text(current.replace(old, new), encoding="utf-8")
            originals.setdefault(lock, lock.read_text(encoding="utf-8"))
            if any(f.endswith("Cargo.toml") for f, _, _ in c["edits"]):
                # Let cargo record the planted dependency, so `--locked` in the test doesn't fail first.
                code, out = run(["cargo", "metadata", "--format-version", "1", "-q"])
                if code != 0:
                    sys.exit(f"{c['name']}: cargo couldn't resolve the planted dependency:\n{out}")
            code, out = run(c["test"])
            if code == 0:
                verdict = "MISSED"
            elif c["expect"] and c["expect"] not in out:
                verdict = "FAILED FOR ANOTHER REASON"
            else:
                verdict = "CAUGHT"
        finally:
            for p, text in originals.items():
                p.write_text(text, encoding="utf-8")
        print(f"{verdict:8} {c['name']}", flush=True)
        if verdict == "CAUGHT":
            caught += 1
        else:
            missed.append(c["name"])
            if verdict != "MISSED":
                print("\n".join("    " + line for line in out.splitlines()[-15:]))
    code, out = run(["git", "status", "--porcelain"])
    if out.strip():
        sys.exit("files were not restored:\n" + out)
    print(f"{caught} of {len(CASES[crate])} caught; working tree restored")
    return 1 if missed else 0


if __name__ == "__main__":
    sys.exit(main())
