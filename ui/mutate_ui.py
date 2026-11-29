"""Planted bugs for the dashboard (Doc 13, 13.11; Stage 5, B41). Each mutant edits one file, runs the type check and
the Vitest tests, and restores the file. A mutant is caught when either fails. Run from anywhere: python3 mutate_ui.py
The browser tests have their own planted bugs: python3 -I scripts/planted.py browser"""
import pathlib, shutil, subprocess, sys
HERE = pathlib.Path(__file__).resolve().parent
NPM = shutil.which("npm")
MUTANTS = [
    ("P1 the client treats a 4xx answer as success", "src/api/client.ts", "if (!res.ok) {", "if (res.status >= 500) {"),
    ("P2 the MSW 2 option name", "src/test/setup.ts", "onUnhandledFrame: 'error'", "onUnhandledRequest: 'error'"),
    ("P3 a field renamed in the Rust type", "src/api/types.gen.ts", "newPin: string, pin?", "pinNew: string, pin?"),
    ("P4 a request nobody mocked", "src/api/client.test.ts", "api.get<Account[]>('/api/v1/env/virtual/accounts')", "api.get<Account[]>('/api/v1/env/virtual/account')"),
    # The environment on every page (ENV-7; criterion 8's environment part).
    ("P5 the Live banner on Paper instead", "src/components/Shell.tsx", "{env === 'live' && <LiveBanner />}", "{env === 'paper' && <LiveBanner />}"),
    ("P6 every badge says Virtual", "src/components/Shell.tsx", "<EnvBadge env={env} />", "<EnvBadge env=\"virtual\" />"),
    ("P7 the tab title without the environment", "src/page.ts", "`${ENV_LABEL[env]} · ${page} · Trading`", "`${page} · Trading`"),
    ("P8 the switcher drops the page", "src/components/Shell.tsx", "to={`/${e}/${rest}`}", "to={`/${e}`}"),
    ("P9 environments in any case", "src/env.ts", "ENVS.find((e) => e === text)", "ENVS.find((e) => e === text?.toLowerCase())"),
    ("P10 the sign-in page without the frame", "src/components/Shell.tsx", "  const user = me.data ?? null\n", "  const user = me.data ?? null\n  if (me.data === null) return <SignIn env={env} />\n"),
    # The health and audit pages.
    ("P11 another environment's checks on the health page", "src/pages/Health.tsx", "c.env === null || c.env === env", "c.env === null || c.env !== env"),
    ("P12 only the first reason a gate is blocked", "src/pages/Health.tsx", "{gate.reasons.map((r) => (", "{gate.reasons.slice(0, 1).map((r) => ("),
    ("P13 no older audit rows", "src/pages/Audit.tsx", "getNextPageParam: (last: AuditPage): string | null => last.nextCursor,", "getNextPageParam: (_last: AuditPage): string | null => null,"),
    ("P14 a row number lands one row late", "src/pages/Audit.tsx", "initialPageParam: from === null ? null : String(from + 1),", "initialPageParam: from === null ? null : String(from),"),
    ("P15 a broken chain marks only its first row", "src/pages/Audit.tsx", "bad={bad !== null && r.seq >= bad}", "bad={bad !== null && r.seq === bad}"),
    ("P16 money through a float", "src/format.ts", "  return `${groupDigits(amount)} ${currency}`", "  return `${Number(amount).toLocaleString('en-US', { minimumFractionDigits: 2 })} ${currency}`"),
    ("P17 a wrong password keeps the password typed", "src/pages/SignIn.tsx", "      setPassword('')\n", ""),
    # The Settings page's limits (B42).
    ("P18 a Paper raise without the PIN box", "src/pages/Settings.tsx", "const needsPin = broker && (raises.length > 0 || effective === null)", "const needsPin = broker && effective === null"),
    ("P19 Live saves without asking", "src/pages/Settings.tsx", "    if (env === 'live' && !confirming) {", "    if (env === 'paper' && !confirming) {"),
    ("P20 a lower minimum price shown as lowering risk", "src/limits.ts", "return higher === (f.looser === 'higher') ? 'raise' : 'lower'", "return higher ? 'raise' : 'lower'"),
    ("P21 decimals compared as floats", "src/limits.ts", "  if (aw.length !== bw.length) return aw.length < bw.length ? -1 : 1\n", "  if (a !== b) return Math.sign(Number(a) - Number(b))\n  if (aw.length !== bw.length) return aw.length < bw.length ? -1 : 1\n"),
    ("P22 an exclusive minimum allowed", "src/limits.ts", "(low === 0 && f.minExclusive)", "(low === 0 && f.minExclusive && false)"),
    ("P23 one decimal place too many allowed", "src/limits.ts", "if (places > f.decimals) return", "if (places > f.decimals + 1) return"),
    ("P24 a waiting change that started not asked for again", "src/pages/Settings.tsx", "if (done) onDoneNow.current()", "if (done && false) onDoneNow.current()"),
    ("P25 cancelling sends the form", "src/pages/Settings.tsx", "const cancelWaiting = () => save.mutate({ changes: {} })", "const cancelWaiting = () => send()"),
    ("P26 the PIN sent with every change", "src/pages/Settings.tsx", "if (showPin && pin !== '') body.pin = pin", "body.pin = pin"),
    ("P27 the form doesn't follow the limits in effect", "src/pages/Settings.tsx", "if (!dirty) setDraft(start())", "if (dirty) setDraft(start())"),
    ("P28 refused fields not marked", "src/pages/Settings.tsx", "setRefused(e.problem.fields ?? [])", "setRefused([])"),
    ("P29 the client drops the refused fields", "src/api/client.ts", "  fields: z.array(z.string()).optional(),\n", ""),
    ("P30 the 202's time not shown", "src/pages/Settings.tsx", "raises apply at ${when(s.effectiveFromUtc)}, after the 15-minute wait.", "raises apply after the 15-minute wait."),
    # The journal and the review (B42): both pages show the API's totals for the same filters (criterion 10).
    ("P31 the review shows its first group's totals", "src/pages/Review.tsx", "<TotalsLine env={env} totals={data.total.totals}", "<TotalsLine env={env} totals={data.groups[0]?.stats.totals ?? data.total.totals}"),
    ("P32 the journal counts its own rows", "src/pages/Journal.tsx", "totals={journal.data.totals}", "totals={{ ...journal.data.totals, trades: journal.data.trades.length }}"),
    ("P33 the review asks without the grouping", "src/pages/Review.tsx", "queryOf(filters, { groupBy })", "queryOf(filters)"),
    ("P34 the review link drops the filters", "src/pages/Journal.tsx", "<Link to={withQuery(`/${env}/review`, query)}>", "<Link to={`/${env}/review`}>"),
    ("P35 the CSV link drops the filters", "src/pages/Journal.tsx", "href={withQuery(`/api/v1/env/${env}/trades.csv`, query)}", "href={`/api/v1/env/${env}/trades.csv`}"),
    ("P36 filters sent as typed, in lower case", "src/components/TradeFilters.tsx", "k === 'strategy' || k === 'symbol' ? v.toUpperCase() : v", "v"),
    ("P37 the equity asked with the strategy and stock", "src/pages/Review.tsx", "const dates = queryOf({ from: filters.from, to: filters.to, strategy: '', symbol: '' })", "const dates = queryOf(filters)"),
    ("P38 every row marked simulated", "src/pages/Journal.tsx", "{t.simulated && (", "{(t.simulated || true) && ("),
    ("P39 Virtual's totals not marked simulated", "src/pages/Journal.tsx", "        {env === 'virtual' && <span className=\"tag\">simulated</span>}\n      </p>\n      {totals.withoutCad > 0", "      </p>\n      {totals.withoutCad > 0"),
    ("P40 one trade with no CAD result not mentioned", "src/pages/Journal.tsx", "{totals.withoutCad > 0 && (", "{totals.withoutCad > 1 && ("),
    ("P41 every row at once", "src/pages/Journal.tsx", "rows.slice(0, shown)", "rows"),
    ("P42 a stock group links to a strategy", "src/pages/Review.tsx", "const filterKey = data.groupBy === 'stock' ? 'symbol' : 'strategy'", "const filterKey = 'strategy'"),
    ("P43 a group's link drops the other filters", "src/pages/Review.tsx", "queryOf({ ...applied, [filterKey]: g.filter })", "queryOf({ from: '', to: '', strategy: '', symbol: '', [filterKey]: g.filter })"),
    ("P44 the totals named for the address while the old answer shows", "src/pages/Journal.tsx", "what={describeFilters(appliedFilters(journal.data.filters))}", "what={describeFilters(filters)}"),
    ("P45 no losses shown as a dash", "src/pages/Review.tsx", "return s.totals.wins > 0 ? 'No losses' : '—'", "return '—'"),
    ("P46 the drawdown shown as a gain", "src/pages/Review.tsx", "`-${stats.maxDrawdownCad} CAD`", "`${stats.maxDrawdownCad} CAD`"),
    ("P47 the left arrow doesn't move the tooltip", "src/components/Charts.tsx", "      return Math.max(0, i < 0 ? count - 1 : i - 1)", "      return i"),
    ("P48 a large axis always in thousands, so ticks repeat", "src/components/Charts.tsx", "ts.every((t) => t % 1000 === 0)", "true"),
    ("P49 ticks inside the data, not framing it", "src/components/Charts.tsx", "Math.floor(lo / step + 1e-9) * step", "Math.ceil(lo / step - 1e-9) * step"),
    ("P50 journal times in UTC", "src/format.ts", "  timeZone: 'America/New_York',", "  timeZone: 'UTC',"),
    ("P51 an address changed from outside not shown in the form", "src/components/TradeFilters.tsx", "    if (params.toString() !== sent) {", "    if (false) {"),
    ("P52 the group heading follows the address, not the answer", "src/pages/Review.tsx", "const groupLabel = GROUP_BY.find((g) => g.key === data.groupBy)?.label ?? 'Strategy'", "const groupLabel = GROUP_BY.find((g) => g.key === groupByFrom(new URLSearchParams(window.location.search)))?.label ?? 'Strategy'"),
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
