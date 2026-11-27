"""Planted-bug runs (Doc 13, 13.11): plants one bug at a time in a crate and checks that its tests catch it.

Each case changes one or more files, runs the crate's tests, and restores every file and Cargo.lock, even on Ctrl+C.
A case counts as caught only when the tests fail, and, where the case names the message it expects, the output
contains that message, so a failure for some other reason (a build error, say) isn't counted as a catch.

Run from anywhere, on a clean working tree:
    python3 -I scripts/planted.py archcheck         one crate
    python3 -I scripts/planted.py ops D5 PW1        only those cases, by id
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


OPS_TEST = ["cargo", "test", "-q", "-p", "ops"]
PW = "crates/ops/src/passwords.rs"
CFG = "crates/ops/src/config.rs"
SELF = "crates/ops/src/selftest.rs"
SEC = "crates/ops/src/secrets.rs"
F = "crates/ops/src/files.rs"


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
    "ops": [
        # The lint rules for unsafe code (Doc 14, 14.4).
        case("L1 unsafe code outside the DPAPI module", [(F, "    std::fs::rename(&tmp, path)\n}", "    unsafe {}\n    std::fs::rename(&tmp, path)\n}")],
             OPS_TEST, "usage of an `unsafe` block"),
        case("L2 the DPAPI module without its allow, checked for Windows", [(SEC, "#[cfg(windows)]\n#[allow(unsafe_code)]\npub mod dpapi {", "#[cfg(windows)]\npub mod dpapi {")],
             ["cargo", "check", "-q", "-p", "ops", "--target", "x86_64-pc-windows-gnu"], "usage of an `unsafe` block"),
        # Passwords and the PIN.
        case("PW1 one character too few accepted", [(PW, "if n < MIN_PASSWORD_CHARS {", "if n < MIN_PASSWORD_CHARS - 1 {")], OPS_TEST),
        case("PW2 one character too many accepted", [(PW, "if n > MAX_PASSWORD_CHARS {", "if n > MAX_PASSWORD_CHARS + 1 {")], OPS_TEST),
        case("PW3 a repeated character accepted", [(PW, "if chars.all(|c| Some(c) == first) {", "if false && chars.all(|c| Some(c) == first) {")], OPS_TEST),
        case("PW4 fewer Argon2 passes", [(PW, "const T_COST: u32 = 2;", "const T_COST: u32 = 1;")], OPS_TEST),
        case("PW5 Argon2i or Argon2d hashes accepted as Argon2id", [(PW, 'phc.starts_with("$argon2id$")', 'phc.starts_with("$argon2")')], OPS_TEST),
        case("PW6 verify ignores the result", [(PW, "Ok(h) => argon2()", "Ok(h) => true || argon2()")], OPS_TEST),
        case("PW7 a PIN with other characters accepted", [(PW, "if !p.chars().all(|c| c.is_ascii_digit()) {", "if !p.chars().all(|c| c.is_ascii_alphanumeric()) {")], OPS_TEST),
        case("PW8 a 13-digit PIN accepted", [(PW, "if !(MIN_PIN_DIGITS..=MAX_PIN_DIGITS).contains(&n) {", "if !(MIN_PIN_DIGITS..=MAX_PIN_DIGITS + 1).contains(&n) {")], OPS_TEST),
        case("PW9 a 5-digit PIN accepted", [(PW, "if !(MIN_PIN_DIGITS..=MAX_PIN_DIGITS).contains(&n) {", "if !(MIN_PIN_DIGITS - 1..=MAX_PIN_DIGITS).contains(&n) {")], OPS_TEST),
        case("PW10 descending runs accepted", [(PW, "if steps.iter().all(|&s| s == 1) || steps.iter().all(|&s| s == -1) {", "if steps.iter().all(|&s| s == 1) {")], OPS_TEST),
        case("PW11 the PIN may equal the password", [(PW, "if password.expose() == pin.expose() {", "if password.expose() == pin.expose() && false {")], OPS_TEST),
        # tradingd.toml.
        case("C1 unknown keys accepted in [market_data]", [(CFG, "#[derive(Debug, Deserialize)]\n#[serde(deny_unknown_fields)]\npub struct MarketData {", "#[derive(Debug, Deserialize)]\npub struct MarketData {")], OPS_TEST),
        case("C2 the dashboard may listen beyond this PC", [(CFG, "if !listen.ip().is_loopback() {", "if listen.ip().is_multicast() {")], OPS_TEST),
        case("C3 the database may be on another machine", [(CFG, "if !is_loopback_host(&db.host) {", "if db.host.is_empty() {")], OPS_TEST),
        case("C4 a live account code accepted for paper", [(CFG, "} else if name == \"paper\" && !code.starts_with('D') {", "} else if name == \"paper\" && code.is_empty() {")], OPS_TEST),
        case("C5 neighbouring client ids not compared", [(CFG, "for (b, y) in &ids[i + 1..] {", "for (b, y) in ids.iter().skip(i + 2) {")], OPS_TEST),
        case("C6 the data session's client id not checked", [(CFG, "if data_gateway.1.data_client_id.is_none() {", "if data_gateway.1.data_client_id.is_some() && false {")], OPS_TEST),
        case("C7 87 symbols refused", [(CFG, "if !(1..=MAX_SYMBOLS).contains(&self.market_data.max_symbols) {", "if !(1..MAX_SYMBOLS).contains(&self.market_data.max_symbols) {")], OPS_TEST),
        case("C8 relative paths accepted", [(CFG, "if !is_absolute(p) {", "if p.as_os_str().is_empty() {")], OPS_TEST),
        # The DPAPI self-test.
        case("D1 a different value passes", [(SELF, "if hex(&Sha256::digest(&plain[..])) == saved.sha256 {", "if hex(&Sha256::digest(&plain[..])) != saved.sha256 || true {")], OPS_TEST),
        case("D2 a scope change goes unnoticed", [(SELF, "if saved.scope != scope {", "if false {")], OPS_TEST),
        case("D3 a damaged file is replaced", [(SELF, "        Ok(f) => f,\n        Err(e) => {\n            return fail(format!(\n                \"{} is damaged ({e}); it was left as it is\",",
                                                    "        Ok(f) => f,\n        Err(_) if true => return create(&file, protector, scope, now_utc, random, None),\n        Err(e) => {\n            return fail(format!(\n                \"{} is damaged ({e}); it was left as it is\",")], OPS_TEST),
        case("D4 the test value is never randomised", [(SELF, "if let Err(e) = random(&mut value[..]) {", "if let Err(e) = Ok::<(), String>(()) {")], OPS_TEST),
        case("D5 a future file version accepted", [(SELF, "if saved.version != 1 {", "if saved.version > 2 {")], OPS_TEST),
        # Files, secrets and the spike's own modules.
        case("F1 the temporary file is copied and left behind", [(F, "    std::fs::rename(&tmp, path)", "    std::fs::copy(&tmp, path).map(|_| ())")], OPS_TEST),
        case("S1 a secret prints its value", [(SEC, 'f.write_str("Secret(***)")', 'write!(f, "Secret({})", &*self.0)')], OPS_TEST),
        case("S2 any secret name accepted", [(SEC, "if KNOWN.contains(&name) {", "if !name.is_empty() {")], OPS_TEST),
        case("S3 a damaged secrets file overwritten", [(SEC, "        let mut f = self.load()?;\n        let blob", "        let mut f = self.load().unwrap_or(FileV1 { version: 1, entries: BTreeMap::new() });\n        let blob")], OPS_TEST),
        case("S4 remove reports a secret it didn't have", [(SEC, "        Ok(removed)\n", "        let _ = removed;\n        Ok(true)\n")], OPS_TEST),
        case("H1 the account check lives ten times longer", [("crates/ops/src/health.rs", "Check::Account(_) => 5_000,", "Check::Account(_) => 50_000,")], OPS_TEST),
        case("H2 sending orders without the database", [("crates/ops/src/health.rs", "let mut v = vec![Check::Database, Check::Account(env)];", "let mut v = vec![Check::Account(env)];")], OPS_TEST),
        case("H3 security alerts never reach Telegram", [("crates/ops/src/alerts.rs", '"security" => r(Severity::Warning, Some(0), None),', '"security" => r(Severity::Warning, None, None),')], OPS_TEST),
        case("W1 the watchdog fires at the limit instead of after it", [("crates/ops/src/watchdog.rs", "(age > limit_ms).then_some(age)", "(age >= limit_ms).then_some(age)")], OPS_TEST),
        case("B1 back-off below its floor", [("crates/ops/src/backoff.rs", ".clamp(self.min_ms, self.cap_ms)", ".min(self.cap_ms)")], OPS_TEST),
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
    only = set(args[1:])
    cases = [c for c in CASES[crate] if not only or c["name"].split()[0] in only]
    if only and len(cases) != len(only):
        sys.exit(f"unknown case ids: {sorted(only - {c['name'].split()[0] for c in cases})}")
    caught = 0
    missed = []
    lock = ROOT / "Cargo.lock"
    for c in cases:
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
            elif c["expect"]:
                verdict = "CAUGHT" if c["expect"] in out else "FAILED FOR ANOTHER REASON"
            elif "could not compile" in out:
                verdict = "DIDN'T COMPILE"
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
    print(f"{caught} of {len(cases)} caught; working tree restored")
    return 1 if missed else 0


if __name__ == "__main__":
    sys.exit(main())
