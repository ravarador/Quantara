"""Planted bugs for the dashboard (Doc 13, 13.11; Stage 5, B41). Each mutant edits one file, runs the type check and
the Vitest tests, and restores the file. A mutant is caught when either fails. Run from anywhere: python3 mutate_ui.py
Only some, by id: python3 mutate_ui.py P53 P54. The browser tests have their own planted bugs: python3 -I scripts/planted.py browser"""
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
    # The stocks screens (B42; UNI-1 to UNI-3, UNI-6): the search, the approvals' permissions and their days, Live's
    # question before a revoke, the watchlists, and a stock's page and chart.
    ('P53 the search asks on every key', 'src/pages/Stocks.tsx', '    }, SEARCH_DELAY_MS)\n', '    }, 0)\n'),
    ('P54 a search in the address not shown in the box', 'src/pages/Stocks.tsx', '    setSeen(q)\n    setText(q)\n', '    setSeen(q)\n'),
    ('P55 Trade starts on in Paper', 'src/pages/Stocks.tsx', "useState(env === 'virtual')", "useState(env !== 'live')"),
    ("P56 Live's real-money warning shown in Paper instead", 'src/pages/Stocks.tsx', '{env === \'live\' && monitor && trade && <p className="warn">', '{env === \'paper\' && monitor && trade && <p className="warn">'),
    # Sending `trade` alone in place of `monitor && trade` changed nothing, as unticking Monitor already clears Trade:
    # this one stops the clearing, so Trade would come back ticked with Monitor.
    ('P57 Trade comes back with Monitor', 'src/pages/Stocks.tsx', '                  if (!e.target.checked) setTrade(false)\n', ''),
    ("P58 a day's approval sent without its day", 'src/pages/Stocks.tsx', "...(scope === 'day' ? { date } : {}),", "...(scope === 'day' ? {} : { date }),"),
    ('P59 a Live revoke without asking', 'src/pages/Stocks.tsx', "onClick={() => (env === 'live' ? setConfirming(true) : revoke.mutate())}", 'onClick={() => revoke.mutate()}'),
    ('P60 every revoke asks', 'src/pages/Stocks.tsx', "onClick={() => (env === 'live' ? setConfirming(true) : revoke.mutate())}", 'onClick={() => (env.length > 0 ? setConfirming(true) : revoke.mutate())}'),
    ('P61 unticking Monitor keeps Trade', 'src/pages/Stocks.tsx', 'change({ canMonitor: e.target.checked, canTrade: e.target.checked && entry.canTrade })', 'change({ canMonitor: e.target.checked, canTrade: entry.canTrade })'),
    ('P62 a refused change keeps its box ticked', 'src/pages/Stocks.tsx', '    onError: (e) => {\n      setAsked(null)\n', '    onError: (e) => {\n'),
    ("P63 another day's approvals asked for today", 'src/pages/Stocks.tsx', "`/api/v1/env/${env}/universe${day === '' ? '' : `?date=${day}`}`", '`/api/v1/env/${env}/universe`'),
    ("P64 a stock's link without its listing", 'src/stocks.ts', 'const q = new URLSearchParams({ exchange: s.exchange, currency: s.currency })', 'const q = new URLSearchParams()'),
    ("P65 a bar size's link without the size", 'src/stocks.ts', "  if (interval !== undefined && interval !== '1d') q.set('interval', interval)\n", ''),
    ('P66 any bar size taken from the address', 'src/stocks.ts', "return INTERVALS.find((i) => i.key === text)?.key ?? '1d'", "return (text as Interval | null) ?? '1d'"),
    ("P67 the first bar's close shown as the last", 'src/pages/Stock.tsx', '  const last = data.bars[data.bars.length - 1]\n', '  const last = data.bars[0]\n'),
    ('P68 a fall in the rising colour', 'src/pages/Stock.tsx', "last.change.startsWith('-') ? 'pnl-down' : 'pnl-up'", "last.change.startsWith('-') ? 'pnl-up' : 'pnl-up'"),
    ('P69 a rise without its plus', 'src/components/Charts.tsx', "  const plus = (v: string) => (v.startsWith('-') ? v : `+${v}`)\n", '  const plus = (v: string) => v\n'),
    ('P70 the quote note shown once quotes come', 'src/pages/Stock.tsx', '  if (quote === undefined || quote.available) return null\n', '  if (quote === undefined) return null\n'),
    ('P71 candles drawn however thin', 'src/components/Charts.tsx', "  const candles = draw !== 'line' && band >= 3\n", "  const candles = draw !== 'line'\n"),
    ('P72 a missing average drawn as zero', 'src/components/Charts.tsx', '      .filter((p): p is { i: number; v: string } => p.v !== null)\n', '      .filter((p): p is { i: number; v: string } => true)\n'),
    ("P73 minute bars at UTC's time", 'src/components/Charts.tsx', "  return interval === '1d' ? utc.slice(0, 10) : newYork(utc).slice(0, interval === '5s' ? 19 : 16)", "  return interval === '1d' ? utc.slice(0, 10) : utc.replace('T', ' ').slice(0, interval === '5s' ? 19 : 16)"),
    ('P74 a stock added by hand not searched for', 'src/pages/Stocks.tsx', '<AddByHand onAdded={(s) => setText(s.symbol)} />', '<AddByHand onAdded={() => undefined} />'),
    ('P75 a stock always added to the first list', 'src/pages/Stocks.tsx', "  const chosen = list === '' ? (lists[0]?.watchlistId ?? '') : list\n", "  const chosen = lists[0]?.watchlistId ?? ''\n"),
    ('P76 every search result offered as a listing', 'src/pages/Stock.tsx', '  const same = (found.data?.stocks ?? []).filter((s) => s.symbol === symbol)\n', '  const same = found.data?.stocks ?? []\n'),
    ("P77 the chart's first day not asked for", 'src/pages/Stock.tsx', "  if (from !== '') ask.set('from', from)\n", ''),
    ('P78 more matches never said', 'src/pages/Stocks.tsx', '{found.data.more && <p className="quiet">More stocks match.', '{false && <p className="quiet">More stocks match.'),
    ("P79 the scale left out of the stock's price", 'src/pages/Stock.tsx', '            {groupDigits(last.close)} <span className="unit">{data.stock.currency}</span>\n', '            {groupDigits(last.close)}\n'),
    ("P80 a renamed list's old name kept in the box after Cancel", 'src/pages/Stocks.tsx', '              setRenaming(false)\n              setName(list.name)\n', '              setRenaming(false)\n'),
    # Reads turned away by the API's request rate (the criterion 10 browser test on a fast PC).
    ("P81 a read turned away for the request rate not asked again", "src/api/hooks.tsx", "retry: (count, e) => (brieflyLimited(e) ? count < 3 : !(e instanceof ApiError) && count < 2),", "retry: (count, e) => !(e instanceof ApiError) && count < 2,"),
    ("P82 a two-minute slow-down waited out", "src/api/hooks.tsx", "return isProblem(e, 'RATE_LIMITED') && (e.retryAfter ?? 1) <= RATE_RETRY_MAX_S", "return isProblem(e, 'RATE_LIMITED')"),
    ("P83 Retry-After not waited for", "src/api/hooks.tsx", "return brieflyLimited(e) ? (e.retryAfter ?? 1) * 1000 :", "return brieflyLimited(e) ? 0 :"),
    ("P84 a change turned away for the request rate not sent again", "src/api/hooks.tsx", "retry: (count, e) => brieflyLimited(e) && count < 3,", "retry: false,"),
    ("P85 a change sent again whatever refused it", "src/api/hooks.tsx", "retry: (count, e) => brieflyLimited(e) && count < 3,", "retry: (count) => count < 3,"),
    # The alerts and the secrets (B43).
    ("P86 the header asks for alerts while nobody is signed in", "src/components/Shell.tsx", "const alerts = useAlerts(user !== null)", "const alerts = useAlerts(true)"),
    ("P87 the header counts the history", "src/components/Shell.tsx", "const needYou = alerts.data?.active ?? []", "const needYou = alerts.data?.recent ?? []"),
    ("P88 a condition offered to acknowledge", "src/pages/Alerts.tsx", "{a.kind === 'event' ? (", "{a.active ? ("),
    ("P89 a cleared condition said to hold still", "src/alerts.ts", "  if (a.clearedUtc !== null) return `Cleared ${when(a.clearedUtc)}`\n", ""),
    ("P90 a condition from before the restart said to hold still", "src/alerts.ts", "  if (a.earlier) return 'Raised before the last restart'\n", ""),
    ("P91 the alerts never asked for again", "src/alerts.ts", "    refetchInterval: ALERTS_POLL_MS,\n", ""),
    ("P92 an alert for every environment shown as Virtual's", "src/pages/Alerts.tsx", "{a.env === null ? 'All' : ENV_NAME[a.env]}", "{ENV_NAME[a.env ?? 'virtual']}"),
    ("P93 a stored secret left in its box", "src/components/Secrets.tsx", "    setMode(null)\n    setValue('')\n", "    setMode(null)\n"),
    ("P94 a wrong PIN left in its box", "src/components/Secrets.tsx", "        setPin('')\n        setError('Wrong PIN.", "        setError('Wrong PIN."),
    ("P95 a secret removed without the PIN", "src/components/Secrets.tsx", ": api.del<SecretsView>(`/api/v1/secrets/${s.name}`, { pin: c.pin }),", ": api.del<SecretsView>(`/api/v1/secrets/${s.name}`, {}),"),
    ("P96 a refused value's reason shown away from its box", "src/components/Secrets.tsx", "        setValueProblem(e.problem.detail ?? e.problem.title)\n        setError(null)", "        setError(e.problem.detail ?? e.problem.title)"),
    ("P97 a secret shown as it is typed", "src/components/Secrets.tsx", "              type=\"password\"\n              autoComplete=\"off\"\n              spellCheck", "              type=\"text\"\n              autoComplete=\"off\"\n              spellCheck"),
    ("P98 storing offered with no secrets file", "src/components/Secrets.tsx", "{mode === null && available && (", "{mode === null && ("),
    ("P99 the client's DELETE drops its body", "src/api/client.ts", "del: <T>(path: string, body?: unknown) => call<T>('DELETE', path, body),", "del: <T>(path: string, _body?: unknown) => call<T>('DELETE', path),"),
    ("P100 a secret already removed shown as removed now", "src/components/Secrets.tsx", "        setError(`The ${s.label} was already removed.`)", "        setMessage(`Removed the ${s.label}.`)"),
    # The halt controls and Settings → Telegram (B43 part 2).
    ("P101 the banner for another environment's halt", 'src/halts.ts', "return view.halts.find((h) => h.scope === 'all') ?? view.halts.find((h) => h.scope === env) ?? null", "return view.halts.find((h) => h.scope === 'all') ?? view.halts[0] ?? null"),
    ('P102 a halt that asks for the PIN', 'src/components/Halt.tsx', "      api.post<HaltsView>('/api/v1/halts', reason.trim() === '' ? { scope } : { scope, reason: reason.trim() }),", "      api.post<HaltsView>('/api/v1/halts', reason.trim() === '' ? { scope, pin: '' } : { scope, reason: reason.trim() }),"),
    ('P103 the reason sent as typed', 'src/components/Halt.tsx', '{ scope, reason: reason.trim() }', '{ scope, reason }'),
    ('P104 resuming the environment instead of every one', 'src/components/Halt.tsx', '    resume.mutate({ scope: h.scope, pin })', '    resume.mutate({ scope: env, pin })'),
    ('P105 a wrong PIN left in the resume box', 'src/pin.ts', "  if (isProblem(e, 'PIN_INVALID')) return { text: 'Wrong PIN. Five wrong PINs in a row lock PIN actions for 15 minutes.', clear: true }", "  if (isProblem(e, 'PIN_INVALID')) return { text: 'Wrong PIN. Five wrong PINs in a row lock PIN actions for 15 minutes.', clear: false }"),
    ('P106 the unsaved halt not mentioned', 'src/components/Halt.tsx', '      {!halts.data.saved && (', '      {false && ('),
    ('P107 the halts never asked for again', 'src/halts.ts', '    refetchInterval: HALTS_POLL_MS,\n', ''),
    ("P108 the code's page not asked again while it waits", 'src/components/Telegram.tsx', 'refetchInterval: (query) => (query.state.data?.pairing ? PAIRING_POLL_MS : TELEGRAM_POLL_MS),', 'refetchInterval: TELEGRAM_POLL_MS,'),
    ('P109 connecting without the PIN', 'src/components/Telegram.tsx', "        ? api.post<TelegramView>('/api/v1/telegram/connect', { pin: v.pin })", "        ? api.post<TelegramView>('/api/v1/telegram/connect', {})"),
    ("P110 the bot's link opened in the dashboard's tab", 'src/components/Telegram.tsx', 'target="_blank" rel="noopener noreferrer"', 'rel="noopener noreferrer"'),
    ('P111 the connection never announced', 'src/components/Telegram.tsx', '    if (lastChat.current === null && chatName !== null) {', '    if (lastChat.current === undefined && chatName !== null) {'),
    ('P112 the halt banner shown to nobody signed in', 'src/components/Shell.tsx', '      {user !== null && <HaltBanner env={env} />}', '      <HaltBanner env={env} />'),
    # The watches from outside the PC on the health page (B43 part 3).
    ('P113 a heartbeat without a URL shown as pinging', 'src/pages/Health.tsx', '  if (!h.configured) {', '  if (!h.configured && false) {'),
    ('P114 the first reason for /fail left out', 'src/pages/Health.tsx', '            {h.why.map((w) => (', '            {h.why.slice(1).map((w) => ('),
    ('P115 a /fail ping shown as healthy', 'src/pages/Health.tsx', "      state: 'down',\n      label: 'Pinging /fail',", "      state: 'healthy',\n      label: 'Pinging /fail',"),
    ("P116 a refused ping shown as taken", 'src/pages/Health.tsx', "  if (!h.answered) return { state: 'degraded'", "  if (!h.answered && false) return { state: 'degraded'"),
    ('P117 the Settings link to Virtual from every page', 'src/pages/Health.tsx', '<Link to={`/${env}/settings`}>Settings</Link>', '<Link to="/virtual/settings">Settings</Link>'),
    ('P118 the backup alert hidden', 'src/pages/Health.tsx', '  if (b.problem !== null) {', "  if (b.problem === 'never') {"),
    ('P119 a failed copy shown as working', 'src/pages/Health.tsx', '  if (b.ok === false) {', '  if (b.ok === null) {'),
    ('P120 the copy row hidden until a copy runs', 'src/pages/Health.tsx', '<WatchLine name="Backup copy off the PC" w={backupWatch(s.backupCopy)} testId="watch-backup" />', '{s.backupCopy !== null && <WatchLine name="Backup copy off the PC" w={backupWatch(s.backupCopy)} testId="watch-backup" />}'),
    # The backups on the PC (B46): the monitor's row, and the copy that isn't set up yet.
    ('P121 the monitor\'s problems shown as running', 'src/pages/Health.tsx', '  if (m.problems.length > 0) {', '  if (m.problems.length > 5) {'),
    ('P122 no backups shown as not read yet', 'src/pages/Health.tsx', "  if (m === null) {\n    return {\n      state: 'missing',\n      label: 'Not set up',", "  if (m === null) {\n    return {\n      state: 'missing',\n      label: 'Not read yet',"),
    ('P123 a copy that is not set up shown as healthy', 'src/pages/Health.tsx', "  if (b === null) {\n    return {\n      state: 'missing',", "  if (b === null) {\n    return {\n      state: 'healthy',"),
    ('P124 the log backup left out of the running row', 'src/pages/Health.tsx', "  const log = m.logMinutesAgo === null ? '' : `, last log backup ${minutesAgo(m.logMinutesAgo)}`", "  const log = ''"),
    # Live arming (B44): disarmed until ARM LIVE and the PIN, disarmed with a click, and Settings' readable secrets.
    ("P125 arming shown on Paper too", 'src/components/Shell.tsx', "{user !== null && env === 'live' && <ArmingBanner />}", "{user !== null && env !== 'virtual' && <ArmingBanner />}"),
    ("P126 arming with ARM LIVE in any case", 'src/components/Arming.tsx', "const ready = typed === CONFIRM && pin !== '' && !arm.isPending", "const ready = typed.toUpperCase() === CONFIRM && pin !== '' && !arm.isPending"),
    ("P127 arming offered without the PIN", 'src/components/Arming.tsx', "const ready = typed === CONFIRM && pin !== '' && !arm.isPending", "const ready = typed === CONFIRM && !arm.isPending"),
    ("P128 a wrong PIN left in its box", 'src/components/Arming.tsx', "if (p.clear) setPin('')", "if (p.clear && false) setPin('')"),
    ("P129 a restart not shown on an open page", 'src/arming.ts', "refetchInterval: ARMING_POLL_MS", "refetchInterval: false"),
    ("P130 the armed banner without the time here", 'src/components/Arming.tsx', "in New York ({when(a.untilUtc)} here), or", "in New York, or"),
    ("P131 a disarm waiting for the database not said", 'src/components/Arming.tsx', "{!a.saved && ", "{false && "),
    ("P132 disarming asks for the PIN", 'src/components/Arming.tsx', "mutationFn: () => api.post<ArmingView>('/api/v1/env/live/disarm'),", "mutationFn: () => api.post<ArmingView>('/api/v1/env/live/disarm', { pin: '' }),"),
    ("P133 a secret the service can't read not said", 'src/components/Secrets.tsx', "{s.readable === false && (", "{s.readable === null && ("),
    ("P134 the form sent with a typo by Enter", 'src/components/Arming.tsx', "if (!ready) return", "if (pin === '') return"),
    # The promotion page (B63; ENV-6; Doc 12, 12.9).
    ("P135 only the first reason a promotion is blocked", "src/pages/Promote.tsx", "{inTheWay.map((b) => (", "{inTheWay.slice(0, 1).map((b) => ("),
    ("P136 a figure that is only shown counted as a blocker", "src/pages/Promote.tsx", "c.items.filter((i) => i.hard && !i.passed)", "c.items.filter((i) => !i.passed)"),
    ("P137 the PIN box offered while the promotion is blocked", "src/pages/Promote.tsx", "{done === undefined && c.allowed && c.bot !== null && (", "{done === undefined && c.bot !== null && ("),
    ("P138 a refused promotion's verdict thrown away", "src/pages/Promote.tsx", "        qc.setQueryData(key, e.body)\n", ""),
    ("P139 the client drops a refusal's body", "src/api/client.ts", "        p.success ? null : data,\n", ""),
    ("P140 Paper's page asks about Virtual", "src/pages/Promote.tsx", "const q = new URLSearchParams({ from })", "const q = new URLSearchParams({ from: 'virtual' })"),
    ("P141 the chosen account not sent with the promotion", "src/pages/Promote.tsx", "    if (toAccountId !== '') body.toAccountId = toAccountId\n", ""),
    ("P142 a wrong PIN stays typed", "src/pages/Promote.tsx", "        if (p.clear) setPin('')\n        setTimeout(() => pinBox.current?.focus(), 0)", "        setTimeout(() => pinBox.current?.focus(), 0)"),
    ("P143 the form still there after promoting", "src/pages/Promote.tsx", "{done === undefined && c.allowed && c.bot !== null && (", "{c.allowed && c.bot !== null && ("),
    ("P144 a shown-only figure reads as not yet", "src/pages/Promote.tsx", "if (!i.hard) return { text: 'Shown only', cls: 'gate-shown' }", "if (!i.hard && i.passed) return { text: 'Shown only', cls: 'gate-shown' }"),
    ("P145 Live's page asks for a check", "src/pages/Promote.tsx", "export const NEXT: Record<Env, Env | null> = { virtual: 'paper', paper: 'live', live: null }", "export const NEXT: Record<Env, Env | null> = { virtual: 'paper', paper: 'live', live: 'live' }"),
    ("P146 the chosen bot not asked about", "src/pages/Promote.tsx", "      if (botId !== '') q.set('botId', botId)\n", ""),
    ("P147 the promotion sent without the bot it showed", "src/pages/Promote.tsx", "    if (c.bot !== null) body.botId = c.bot.botId\n", ""),
    # The backtest page (B65).
    ('P148 the symbol sent as typed', 'src/pages/Backtest.tsx', '    const symbol = s.symbol.trim().toUpperCase()\n', '    const symbol = s.symbol.trim()\n'),
    ('P149 a parameter of another strategy sent', 'src/pages/Backtest.tsx', "    for (const p of strategy.params) {\n      const typed = (s.params[p.name] ?? '').trim()\n      if (typed === '') continue", "    for (const [name, v] of Object.entries(s.params)) {\n      const p = { name, min: '', max: '', step: '', default: '', zeroMeansOff: false }\n      const typed = v.trim()\n      if (typed === '') continue"),
    ('P150 an empty half spread sent as empty', 'src/pages/Backtest.tsx', "  if (d.halfSpread.trim() !== '') body.halfSpread = d.halfSpread.trim()\n", '  body.halfSpread = d.halfSpread.trim()\n'),
    ('P151 a stock listed twice sent', 'src/pages/Backtest.tsx', '    else if (seen.has(symbol)) problems.push(`${symbol} is listed twice.`)\n', ''),
    ('P152 only the first problem of the form shown', 'src/pages/Backtest.tsx', '      setProblems(r.problems)\n', '      setProblems(r.problems.slice(0, 1))\n'),
    ('P153 a form with problems sent anyway', 'src/pages/Backtest.tsx', '      setProblems(r.problems)\n      return\n', '      setProblems(r.problems)\n'),
    ('P154 a second click runs a second backtest', 'src/pages/Backtest.tsx', '    if (run.isPending) return\n', ''),
    ('P155 a changed strategy keeps the old parameters', 'src/pages/Backtest.tsx', 'onChange={(e) => stock(i, { strategy: e.target.value, params: {} })}', 'onChange={(e) => stock(i, { strategy: e.target.value })}'),
    ('P156 more stocks than a run takes', 'src/pages/Backtest.tsx', 'disabled={draft.stocks.length >= choices.maxStocks}', 'disabled={false}'),
    ('P157 removing a stock removes the first', 'src/pages/Backtest.tsx', 'stocks: draft.stocks.filter((_, n) => n !== i) })}', 'stocks: draft.stocks.filter((_, n) => n !== 0) })}'),
    ('P158 an earlier result stays under a refusal', 'src/pages/Backtest.tsx', "  const run = useMutation({ mutationFn: (body: BacktestRequest) => api.post<BacktestResult>('/api/v1/backtests', body) })", "  const run0 = useMutation({ mutationFn: (body: BacktestRequest) => api.post<BacktestResult>('/api/v1/backtests', body) })\n  const [kept, setKept] = useState<BacktestResult | undefined>(undefined)\n  if (run0.data !== undefined && run0.data !== kept) setKept(run0.data)\n  const run = { ...run0, data: kept }"),
    ("P159 the account's change worked out in floats", 'src/pages/Backtest.tsx', "  const cents = (a: string) => BigInt(a.replace('.', ''))\n  const diff = cents(r.endingEquityCad) - cents(r.startingCapitalCad)\n  const abs = (diff < 0n ? -diff : diff).toString().padStart(3, '0')\n  return `${diff < 0n ? '-' : ''}${abs.slice(0, -2)}.${abs.slice(-2)}`", '  return (Number(r.endingEquityCad) - Number(r.startingCapitalCad)).toFixed(2)'),
    ('P160 the notes after the figures', 'src/pages/Backtest.tsx', '      <div className="pending" data-testid="notes">\n        <strong>Read this first</strong>\n        <ul>\n          {r.notes.map((n) => (\n            <li key={n}>{n}</li>\n          ))}\n        </ul>\n      </div>\n', ''),
    ('P161 only the first note shown', 'src/pages/Backtest.tsx', '          {r.notes.map((n) => (', '          {r.notes.slice(0, 1).map((n) => ('),
    ("P162 Paper's row shows Virtual's figures", 'src/pages/Backtest.tsx', "    ['Paper', c.paper],", "    ['Paper', c.virtual],"),
    ('P163 sessions with no bars not called out', 'src/pages/Backtest.tsx', "<td className={s.missingSessions.length > 0 ? 'warn' : undefined}>{s.missingSessions.length === 0 ? 'None' : s.missingSessions.join(', ')}</td>", '<td>None</td>'),
    ("P164 the engine's alerts never shown", 'src/pages/Backtest.tsx', '      {r.alerts.length > 0 && (', '      {r.alerts.length > 99 && ('),
    ('P165 a range without its off value', 'src/pages/Backtest.tsx', "${p.zeroMeansOff ? ', or 0 for off' : ''}", ''),
    ("P166 the refusal's reason not shown", 'src/pages/Backtest.tsx', '          {describeError(run.error)}\n', '          The backtest could not run.\n'),
    ('P167 the first session may come after the last', 'src/pages/Backtest.tsx', "  else if (d.from > d.to) problems.push('The first session is after the last.')\n", ''),
    # The Calibration page (B64).
    ("P168 earlier and later swapped", 'src/pages/Calibration.tsx', "ms.startsWith('-') ? `${groupDigits(ms.slice(1))} ms earlier`", "!ms.startsWith('-') ? `${groupDigits(ms)} ms earlier`"),
    ("P169 better and worse swapped", 'src/pages/Calibration.tsx', "usd.startsWith('-') ? `${groupDigits(usd.slice(1))} USD better`", "!usd.startsWith('-') ? `${groupDigits(usd)} USD better`"),
    ("P170 Virtual asks for a report", 'src/pages/Calibration.tsx', "    enabled: env !== 'virtual',\n", ""),
    ("P171 the week picked not asked for", 'src/pages/Calibration.tsx', "${day === '' ? '' : `?to=${day}`}", "${day === '' ? '' : ''}"),
    ("P172 the Paper note on Live", 'src/pages/Calibration.tsx', "{env === 'paper' && 'Paper can’t tune", "{env !== 'virtual' && 'Paper can’t tune"),
    ("P173 a suggestion equal to the setting not said", 'src/pages/Calibration.tsx', "t.suggestedMs === t.nowMs ?", "t.suggestedMs === -1 ?"),
    ("P174 a range shown for one measurement", 'src/pages/Calibration.tsx', "      {s.count > 1 && (", "      {s.count > 0 && ("),
    ("P175 an earlier version called the one in force", 'src/pages/Calibration.tsx', "{v.current ? ' (in force now)' : ' (an earlier version)'}", "{!v.current ? ' (in force now)' : ' (an earlier version)'}"),
    ("P176 the two one-sided counts swapped", 'src/pages/Calibration.tsx', "['Only the simulator filled', v.simOnly],", "['Only the simulator filled', v.brokerOnly],"),
    ("P177 an empty week shows nothing", 'src/pages/Calibration.tsx', "{r.versions.length === 0 ? (", "{r.versions.length < 0 ? ("),
    ("P178 how many measurements there are not said", 'src/pages/Calibration.tsx', "const has = t.measured?.count ?? 0", "const has = 0"),
    ("P179 the shares IBKR filled shown as predicted", 'src/pages/Calibration.tsx', "{groupDigits(v.predictedShares)} predicted, {groupDigits(v.actualShares)} at IBKR", "{groupDigits(v.actualShares)} predicted, {groupDigits(v.predictedShares)} at IBKR"),
    ("P180 a database outage shown as loading", 'src/pages/Calibration.tsx', "report.isError ? <ProblemNote error={report.error} />", "report.isError ? <p className=\"quiet\">Loading…</p>"),
    ("P181 the menu without the page", 'src/components/Shell.tsx', "            <NavLink to={`/${env}/calibration`}>Calibration</NavLink>\n", ""),
    ("P182 the stop's measurement shown as a plain time", 'src/pages/Calibration.tsx', "  if (t.setting === 'stop_ms') {", "  if (t.setting === 'stop') {"),
    ("P183 neither shown as both", 'src/pages/Calibration.tsx', "['Neither filled', v.neither],", "['Neither filled', v.both],"),
    # The Reconciliation page (the Paper desk stage, part 5).
    ("P184 Virtual gets the page and asks the API", 'src/pages/Reconciliation.tsx', "  if (env === 'virtual')\n    return (\n      <section>\n        <h1>Virtual reconciliation</h1>", "  if (env === 'live')\n    return (\n      <section>\n        <h1>Virtual reconciliation</h1>"),
    ("P185 the PIN typed for Paper is kept for Live", 'src/pages/Reconciliation.tsx', "  return <Screen key={env} env={env} />", "  return <Screen env={env} />"),
    ("P186 Check now waits for the PIN", 'src/pages/Reconciliation.tsx', "disabled={busy || !v.running}>", "disabled={busy || noPin || !v.running}>"),
    ("P187 Check now offered with no day running", 'src/pages/Reconciliation.tsx', "disabled={busy || !v.running}>", "disabled={busy}>"),
    ("P188 a difference resolved without a note", 'src/pages/Reconciliation.tsx', "          <button type=\"submit\" disabled={disabled || note.trim() === ''}>", "          <button type=\"submit\" disabled={disabled}>"),
    ("P189 the note sent as typed, spaces and all", 'src/pages/Reconciliation.tsx', "    resolve(note.trim())", "    resolve(note)"),
    ("P190 a wrong PIN stays typed", 'src/pages/Reconciliation.tsx', "        if (p.clear) setPin('')\n", ""),
    ("P191 the PIN stays typed after an action", 'src/pages/Reconciliation.tsx', "      if (a.kind !== 'check') setPin('')\n", ""),
    ("P192 an old refusal stays beside a success", 'src/pages/Reconciliation.tsx', "      setError(null)\n      setDone(DONE[a.kind])", "      setDone(DONE[a.kind])"),
    ("P193 IBKR's cash figure offered with no cash difference", 'src/pages/Reconciliation.tsx', "      {hasCash && (", "      {(hasCash || v.account === null) && ("),
    ("P194 IBKR's cash figure taken with no day running", 'src/pages/Reconciliation.tsx', "disabled={noPin || busy || !v.running}>", "disabled={noPin || busy}>"),
    ("P195 Resume offered when nothing waits", 'src/pages/Reconciliation.tsx', "      {(v.mismatch || v.unexpected) && (", "      {v.running && ("),
    ("P196 a bot that waits shown as fine", 'src/pages/Reconciliation.tsx', "s.waits ? 'verdict-bad' : 'verdict-good'", "s.waits ? 'verdict-good' : 'verdict-bad'"),
    ("P197 a day that isn't running said to wait for you", 'src/pages/Reconciliation.tsx', "  if (!v.running)\n    return {", "  if (!v.running && !v.mismatch)\n    return {"),
    ("P198 the form keeps what was saved", 'src/pages/Reconciliation.tsx', "      if (a.kind === 'hold' && a.symbol === symbol.trim()) {", "      if (a.kind === 'hold' && a.symbol === '') {"),
    ("P199 None any more marks the same shares again", 'src/pages/Reconciliation.tsx', "act.mutate({ kind: 'hold', symbol: h.symbol, qty: '0', note: '' })", "act.mutate({ kind: 'hold', symbol: h.symbol, qty: h.qty, note: '' })"),
    ("P200 an empty note sent", 'src/pages/Reconciliation.tsx', "          if (a.note !== '') body.note = a.note", "          body.note = a.note"),
    ("P201 the stock sent as typed, spaces and all", 'src/pages/Reconciliation.tsx', "act.mutate({ kind: 'hold', symbol: symbol.trim(), qty: qty.trim(), note: note.trim() })", "act.mutate({ kind: 'hold', symbol: symbol, qty: qty.trim(), note: note.trim() })"),
    ("P202 a check that found nothing new said to have found some", 'src/pages/Reconciliation.tsx', "c.diffCount === 0 ? 'Differs, as already listed' :", "c.diffCount < 0 ? 'Differs, as already listed' :"),
    ("P203 a check that couldn't read IBKR shown as agreeing", 'src/pages/Reconciliation.tsx', "  if (c.result === 'OK') return 'Agrees with IBKR'", "  if (c.result !== 'MISMATCH') return 'Agrees with IBKR'"),
    ("P204 the menu without the page", 'src/components/Shell.tsx', "            <NavLink to={`/${env}/reconciliation`}>Reconciliation</NavLink>\n", ""),
    ("P205 the cleared order names no stock", 'src/pages/Reconciliation.tsx', "act.mutate({ kind: 'clear', symbol: sym })", "act.mutate({ kind: 'clear', symbol: '' })"),
    ("P206 Live's page reads and writes Paper's", 'src/pages/Reconciliation.tsx', "  const base = `/api/v1/env/${env}/reconciliation`", "  const base = `/api/v1/env/paper/reconciliation`"),
    ("P207 your shares shown without their thousands", 'src/pages/Reconciliation.tsx', "<td className=\"number\">{groupDigits(h.qty)}</td>", "<td className=\"number\">{h.qty}</td>"),
    ("P208 Resume sends the cash action", 'src/pages/Reconciliation.tsx', "          return api.post<ReconciliationView>(`${base}/resume`, { pin } satisfies ReconPinRequest)", "          return api.post<ReconciliationView>(`${base}/cash`, { pin } satisfies ReconPinRequest)"),
    ("P209 a difference's two sides swapped", 'src/pages/Reconciliation.tsx', "      <td>{d.expected}</td>\n      <td>{d.actual}</td>", "      <td>{d.actual}</td>\n      <td>{d.expected}</td>"),
    ("P210 the open differences under another heading", 'src/pages/Reconciliation.tsx', "      <h2>Open differences</h2>", "      <h2>Differences</h2>"),
    ("P211 the page waits 5 seconds to show what an action did", 'src/pages/Reconciliation.tsx', "      void qc.invalidateQueries({ queryKey: key })\n", ""),
    ("P212 the page never asks faster after an action", 'src/pages/Reconciliation.tsx', "      fastUntil.current = Date.now() + RECON_FAST_MS\n", ""),
    # The audit page's plain words, the stock links and the stock page's stretches (PR 56).
    ("P213 an audit row's details left as raw JSON", 'src/audit.ts', "  if (parsed === null || typeof parsed !== 'object' || Array.isArray(parsed)) return null\n", "  return null\n"),
    ("P214 the JSON as stored dropped from an audit row", 'src/pages/Audit.tsx', "        <code>{details}</code>\n", "        <code />\n"),
    ("P215 a journal symbol's chart link loses its environment", 'src/components/StockLink.tsx', "  return `/${env}/stocks/${encodeURIComponent(s.symbol)}${text === '' ? '' : `?${text}`}`\n", "  return `/virtual/stocks/${encodeURIComponent(s.symbol)}${text === '' ? '' : `?${text}`}`\n"),
    ("P216 a falling stretch drawn in the rising colour", 'src/components/Charts.tsx', "  const rising = Number(bars[bars.length - 1]?.close ?? 0) >= Number(bars[0]?.close ?? 0)\n", "  const rising = true\n"),
    ("P217 a delayed bar labelled as stored", 'src/pages/Stock.tsx', "  DELAYED: { text: 'Delayed', cls: 'badge-delayed' },\n", "  DELAYED: { text: 'Stored', cls: 'badge-stored' },\n"),
    ("P218 dates of your own light the year", 'src/stocks.ts', "  if (to !== '') return null\n", ""),
    ("P219 the averages drawn though switched off", 'src/pages/Stock.tsx', " draw={draw} averages={averages} volume={volume} />", " draw={draw} volume={volume} />"),
    # IBKR's price plan, and the refused entries and corrected balances on the audit page.
    ("P220 the plan you pick never sent", 'src/components/Simulator.tsx', "    plan: d.plan,\n", "    plan: 'TIERED',\n"),
    ("P221 the plan in force shown as Tiered whatever it is", 'src/components/Simulator.tsx', "{PLANS[q.data.plan]}", "{PLANS.TIERED}"),
    ("P222 a rule's code shown as it is stored", 'src/audit.ts', "v === '' ? '(empty)' : ruleWords(v)", "v === '' ? '(empty)' : v"),
    ("P223 a date's dashes taken out", 'src/audit.ts', "  if (/^\\d{4}-\\d\\d-\\d\\d$/.test(key)) return key\n", ""),
    # The strong stocks in a pullback, which only Virtual looks for.
    ("P224 every environment's page tells of the strong stocks", 'src/pages/Scanner.tsx', "        {env === 'virtual' && 'The strong stocks", "        {env !== 'live' && 'The strong stocks"),
    ("P225 the filters said to be for the 8:30 list alone", 'src/pages/Scanner.tsx', "      {env === 'virtual' && (\n        <p className=\"quiet\">\n          The price", "      {env === 'live' && (\n        <p className=\"quiet\">\n          The price"),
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
only = set(sys.argv[1:])
chosen = [m for m in MUTANTS if not only or m[0].split()[0] in only]
if only and len(chosen) != len(only):
    sys.exit(f"unknown mutant ids: {sorted(only - {m[0].split()[0] for m in chosen})}")
caught = 0
for name, rel, old, new in chosen:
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
print(f"{caught} of {len(chosen)} caught")
