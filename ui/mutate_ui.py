"""Planted bugs for the dashboard scaffold (Doc 14). Each mutant edits one file, runs the type check and the
tests, and restores the file. A mutant is caught when either fails. Run from anywhere: python3 mutate_ui.py"""
import pathlib, shutil, subprocess, sys
HERE = pathlib.Path(__file__).resolve().parent
NPM = shutil.which("npm")
MUTANTS = [
    ("P1 the client treats a 4xx answer as success", "src/api/client.ts", "if (!res.ok) {", "if (res.status >= 500) {"),
    ("P2 the MSW 2 option name", "src/api/client.test.ts", "onUnhandledFrame: 'error'", "onUnhandledRequest: 'error'"),
    ("P3 a field renamed in the Rust type", "src/api/types.gen.ts", "riskPerTradePct: string, pin", "riskPerTrade: string, pin"),
    ("P4 a request nobody mocked", "src/api/client.test.ts", "api.post<LimitsAccepted>('/api/limits/paper'", "api.post<LimitsAccepted>('/api/limit/paper'"),
]
def run():
    out = ""
    for script in (["run", "-s", "typecheck"], ["test", "--silent"]):
        r = subprocess.run([NPM, *script], cwd=HERE, capture_output=True, text=True)
        out += r.stdout + r.stderr
        if r.returncode != 0:
            return ("the tests" if script[0] == "test" else "the type check"), out
    return None, out
failed, out = run()
if failed:
    sys.exit("the unmutated project must pass first:\n" + out[-3000:])
caught = 0
for name, rel, old, new in MUTANTS:
    p = HERE / rel
    orig = p.read_text()
    assert orig.count(old) == 1, f"{name}: anchor not found exactly once"
    p.write_text(orig.replace(old, new))
    try:
        failed, out = run()
    finally:
        p.write_text(orig)
    caught += failed is not None
    first = next((l.strip() for l in out.splitlines() if "error TS" in l or "FAIL" in l or "AssertionError" in l or "Error:" in l), "")
    print(f"{name}: {'CAUGHT by ' + failed if failed else 'MISSED'} :: {first[:170]}")
print(f"{caught} of {len(MUTANTS)} caught")
