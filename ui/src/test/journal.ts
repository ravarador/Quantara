// The stand-in's closed trades, and its answers for the journal, the review and the equity curve. The amounts add
// up in whole cents (BigInt), so a test can work out what the totals must be without a floating-point number.
import { http, HttpResponse, type HttpHandler } from 'msw'
import type { AccountEquity, DayPnl, Env, EquityCurve, Group, GroupBy, Journal, Review, Stats, Totals, TradeFilters, TradeRow } from '../api/types.gen'
import { screen } from '@testing-library/react'
import { groupDigits } from '../format'
import { cad, trades } from '../trades'
import { ACCOUNTS, asked, BASE, needsSession, problem } from './fixtures'

const STOCKS: [string, string][] = [
  ['AAPL', 'USD'],
  ['MSFT', 'USD'],
  ['SHOP', 'CAD'],
  ['NVDA', 'USD'],
  ['AAPL', 'USD'],
]
const STRATEGIES: [string | null, number | null][] = [
  ['ORB', 1],
  ['ORB', 2],
  ['VWAP_RECLAIM', 1],
  [null, null],
]
const REGIMES = ['TREND_UP', 'RANGE', null]

/** "1234" cents → "12.34", "-5" → "-0.05". */
export function fromCents(c: bigint): string {
  const neg = c < 0n
  const abs = neg ? -c : c
  return `${neg ? '-' : ''}${abs / 100n}.${String(abs % 100n).padStart(2, '0')}`
}

export function toCents(s: string): bigint {
  const m = /^(-?)(\d+)\.(\d{2})$/.exec(s)
  if (m === null) throw new Error(`not an amount to the cent: ${s}`)
  const c = BigInt(m[2]!) * 100n + BigInt(m[3]!)
  return m[1] === '-' ? -c : c
}

function addDays(date: string, days: number): string {
  const d = new Date(`${date}T00:00:00Z`)
  d.setUTCDate(d.getUTCDate() + days)
  return d.toISOString().slice(0, 10)
}

/** The i-th closed trade of an environment: five a day from 2 November, with a few of every kind. */
function trade(env: Env, i: number): TradeRow {
  const [symbol, currency] = STOCKS[i % STOCKS.length]!
  const [strategy, strategyVersion] = STRATEGIES[(i >> 1) % STRATEGIES.length]!
  const sessionDate = addDays('2026-11-02', Math.floor(i / 5))
  const overnight = i % 9 === 4
  const minute = String((i % 5) * 7).padStart(2, '0')
  const openedUtc = overnight ? `${addDays(sessionDate, -1)}T19:10:00Z` : `${sessionDate}T14:${minute}:00Z`
  const closedUtc = `${sessionDate}T15:${minute}:00Z`
  const noRate = currency === 'USD' && i % 23 === 7
  const cents = BigInt(((i * 7919) % 4001) - 1800)
  const fees = BigInt(100 + (i % 50))
  const account = ACCOUNTS[env][0]
  return {
    tradeId: `${env === 'virtual' ? 'a' : 'b'}0000000-0000-4000-8000-${String(i).padStart(12, '0')}`,
    accountId: account?.accountId ?? '33333333-3333-4333-8333-333333333333',
    accountName: account?.name ?? 'Live main',
    botName: i % 3 === 0 ? null : 'Bot one',
    symbol,
    currency,
    strategy,
    strategyVersion,
    regime: REGIMES[i % REGIMES.length]!,
    openedUtc,
    closedUtc,
    sessionDate,
    qty: String(10 + (i % 7) * 5),
    avgEntryPrice: '187.25',
    avgExitPrice: '188.5',
    grossPnl: i % 11 === 3 ? null : fromCents(cents + fees),
    fees: fromCents(fees),
    netPnl: fromCents(cents),
    fxRateAtClose: currency === 'USD' && !noRate ? '1.4012' : null,
    netCad: noRate ? null : fromCents(cents),
    feesCad: noRate ? null : fromCents(fees),
    holdingMinutes: overnight ? 20 * 60 + 5 : 60 - (i % 5) * 3,
    heldOvernight: overnight,
    entryReason: 'Broke the opening range on volume',
    exitReason: i % 4 === 0 ? 'STOP' : 'TARGET',
    exitNote: i % 4 === 0 ? 'stop filled 2 cents through' : null,
    maePct: '-0.42',
    mfePct: '1.3',
    simulated: env === 'virtual',
  }
}

/** Virtual has more than a page of trades, Paper a few and Live none. */
export const TRADES: Record<Env, TradeRow[]> = {
  virtual: Array.from({ length: 130 }, (_, i) => trade('virtual', i)),
  paper: Array.from({ length: 6 }, (_, i) => trade('paper', i)),
  live: [],
}

export function keep(rows: TradeRow[], f: TradeFilters): TradeRow[] {
  return rows.filter(
    (t) =>
      (f.from === null || t.sessionDate >= f.from) &&
      (f.to === null || t.sessionDate <= f.to) &&
      (f.strategy === null || t.strategy === f.strategy) &&
      (f.symbol === null || t.symbol === f.symbol),
  )
}

/** The totals of some trades, added up in cents. */
export function totalsOf(rows: TradeRow[]): Totals {
  let net = 0n
  let fees = 0n
  let wins = 0
  let losses = 0
  let withoutCad = 0
  for (const t of rows) {
    if (t.netCad === null) withoutCad += 1
    else {
      const c = toCents(t.netCad)
      net += c
      if (c > 0n) wins += 1
      if (c < 0n) losses += 1
    }
    if (t.feesCad !== null) fees += toCents(t.feesCad)
  }
  return { trades: rows.length, withoutCad, wins, losses, netCad: fromCents(net), feesCad: fromCents(fees) }
}

/** a / b to the nearest whole number, halves away from zero. */
function roundDiv(a: bigint, b: bigint): bigint {
  const neg = a < 0n !== b < 0n
  const [x, y] = [a < 0n ? -a : a, b < 0n ? -b : b]
  const q = (2n * x + y) / (2n * y)
  return neg ? -q : q
}

export function statsOf(rows: TradeRow[]): Stats {
  const totals = totalsOf(rows)
  const cents = rows.flatMap((t) => (t.netCad === null ? [] : [toCents(t.netCad)]))
  const gw = cents.filter((c) => c > 0n).reduce((a, c) => a + c, 0n)
  const gl = cents.filter((c) => c < 0n).reduce((a, c) => a + c, 0n)
  let run = 0n
  let peak = 0n
  let dd = 0n
  for (const c of cents) {
    run += c
    if (run > peak) peak = run
    if (peak - run > dd) dd = peak - run
  }
  const held = rows.flatMap((t) => (t.holdingMinutes === null ? [] : [t.holdingMinutes]))
  const n = BigInt(cents.length)
  return {
    totals,
    winRatePct: n === 0n ? null : fromCents(roundDiv(BigInt(totals.wins) * 1000n, n) * 10n).slice(0, -1),
    grossWinCad: fromCents(gw),
    grossLossCad: fromCents(gl),
    avgWinCad: totals.wins === 0 ? null : fromCents(roundDiv(gw, BigInt(totals.wins))),
    avgLossCad: totals.losses === 0 ? null : fromCents(roundDiv(gl, BigInt(totals.losses))),
    profitFactor: totals.losses === 0 ? null : fromCents(roundDiv(gw * 100n, -gl)),
    expectancyCad: n === 0n ? null : fromCents(roundDiv(gw + gl, n)),
    maxDrawdownCad: fromCents(dd),
    avgHoldingMinutes: held.length === 0 ? null : Math.round(held.reduce((a, m) => a + m, 0) / held.length),
    overnight: rows.filter((t) => t.heldOvernight).length,
  }
}

const DAY_NAMES = ['Sunday', 'Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday']

function place(t: TradeRow, by: GroupBy): [number, string, string, string | null] {
  switch (by) {
    case 'strategy':
      return t.strategy === null ? [1, '', 'No strategy', null] : [0, `${t.strategy} v${t.strategyVersion}`, `${t.strategy} v${t.strategyVersion}`, t.strategy]
    case 'stock':
      return [0, t.symbol, t.symbol, t.symbol]
    case 'regime':
      return t.regime === null ? [1, '', 'Not recorded', null] : [0, t.regime, t.regime, null]
    case 'weekday': {
      const day = new Date(t.openedUtc).getUTCDay()
      const n = (day + 6) % 7
      return [n, String(n + 1), `Entered on ${DAY_NAMES[day]}`, null]
    }
    case 'overnight':
      return t.heldOvernight ? [1, 'overnight', 'Held overnight', null] : [0, 'intraday', 'Intraday', null]
  }
}

export function reviewOf(env: Env, filters: TradeFilters, groupBy: GroupBy): Review {
  const rows = keep(TRADES[env], filters)
  const groups = new Map<string, { order: number; key: string; label: string; filter: string | null; rows: TradeRow[] }>()
  for (const t of rows) {
    const [order, key, label, filter] = place(t, groupBy)
    const id = `${order}|${key}`
    const g = groups.get(id) ?? { order, key, label, filter, rows: [] }
    g.rows.push(t)
    groups.set(id, g)
  }
  const sorted = [...groups.values()].sort((a, b) => a.order - b.order || (a.key < b.key ? -1 : a.key > b.key ? 1 : 0))
  const days = new Map<string, TradeRow[]>()
  for (const t of rows) days.set(t.sessionDate, [...(days.get(t.sessionDate) ?? []), t])
  const daily: DayPnl[] = [...days.entries()].map(([date, ts]) => ({ date, trades: ts.length, netCad: totalsOf(ts).netCad }))
  return {
    env,
    filters,
    groupBy,
    total: statsOf(rows),
    groups: sorted.map((g): Group => ({ key: g.key, label: g.label, filter: g.filter, stats: statsOf(g.rows) })),
    daily,
  }
}

function equityDays(start: string, equity: number[]): AccountEquity['days'] {
  return equity.map((e, i) => ({
    date: addDays(start, i),
    equityCad: `${e}.00`,
    tradingPnlCad: i === 0 ? '0.00' : `${e - equity[i - 1]!}.00`,
    unrealizedPnlCad: '0.00',
    fxPnlCad: i === 2 ? '-3.10' : '0.00',
    feesCad: '4.20',
    highWaterMarkCad: `${Math.max(...equity.slice(0, i + 1))}.00`,
    drawdownPct: '0.00',
    openPositions: i % 2,
    tradesClosed: 5,
  }))
}

/** Each environment's accounts by day: one in Virtual, two in Paper (so a legend shows), none in Live. */
export const EQUITY: Record<Env, AccountEquity[]> = {
  virtual: [{ accountId: ACCOUNTS.virtual[0]!.accountId, accountName: 'Virtual main', days: equityDays('2026-11-23', [25000, 25120, 24990, 25210, 25305]) }],
  paper: [
    { accountId: ACCOUNTS.paper[0]!.accountId, accountName: 'Paper main', days: equityDays('2026-11-23', [10000, 10040, 9985, 10110, 10090]) },
    { accountId: '44444444-4444-4444-8444-444444444444', accountName: 'Paper swing', days: equityDays('2026-11-25', [5000, 5030, 5010]) },
  ],
  live: [],
}

function filtersOf(q: URLSearchParams): TradeFilters | Response {
  const refused = needsSession()
  if (refused) return refused
  const text = (k: string) => {
    const v = q.get(k)?.trim() ?? ''
    return v === '' ? null : v
  }
  const f: TradeFilters = { from: text('from'), to: text('to'), strategy: text('strategy')?.toUpperCase() ?? null, symbol: text('symbol')?.toUpperCase() ?? null }
  if (f.from !== null && f.to !== null && f.from > f.to) return problem(400, 'VALIDATION', 'Bad request', `from (${f.from}) is after to (${f.to})`)
  return f
}

const GROUP_BYS: GroupBy[] = ['strategy', 'stock', 'regime', 'weekday', 'overnight']

export const journalHandlers: HttpHandler[] = [
  http.get(`${BASE}/api/v1/env/:env/trades`, ({ params, request }) => {
    const q = new URL(request.url).searchParams
    asked.push(`trades ${String(params.env)} ${q.toString()}`)
    const f = filtersOf(q)
    if (f instanceof Response) return f
    const env = params.env as Env
    const rows = keep(TRADES[env], f)
    return HttpResponse.json({ env, filters: f, trades: rows, totals: totalsOf(rows) } satisfies Journal)
  }),
  http.get(`${BASE}/api/v1/env/:env/performance`, ({ params, request }) => {
    const q = new URL(request.url).searchParams
    asked.push(`performance ${String(params.env)} ${q.toString()}`)
    const f = filtersOf(q)
    if (f instanceof Response) return f
    const by = GROUP_BYS.find((g) => g === q.get('groupBy')) ?? 'strategy'
    return HttpResponse.json(reviewOf(params.env as Env, f, by))
  }),
  http.get(`${BASE}/api/v1/env/:env/equity-curve`, ({ params, request }) => {
    const q = new URL(request.url).searchParams
    asked.push(`equity ${String(params.env)} ${q.toString()}`)
    const f = filtersOf(q)
    if (f instanceof Response) return f
    const env = params.env as Env
    const accounts = EQUITY[env].map((a) => ({
      ...a,
      days: a.days.filter((d) => (f.from === null || d.date >= f.from) && (f.to === null || d.date <= f.to)),
    }))
    return HttpResponse.json({ env, from: f.from, to: f.to, simulated: env === 'virtual', accounts } satisfies EquityCurve)
  }),
]

/** The totals line as it reads on the page. */
export function shownTotals() {
  const t = (id: string) => screen.getByTestId(id).textContent
  return {
    trades: t('total-trades'),
    net: t('total-net'),
    fees: t('total-fees'),
    wins: t('total-wins'),
    losses: t('total-losses'),
    withoutCad: screen.queryByTestId('total-without-cad')?.textContent ?? null,
  }
}

/** What the totals line must read for these totals. */
export function expectedTotals(totals: Totals) {
  return {
    trades: trades(totals.trades),
    net: cad(totals.netCad),
    fees: `${groupDigits(totals.feesCad)} CAD`,
    wins: String(totals.wins),
    losses: String(totals.losses),
    withoutCad:
      totals.withoutCad === 0
        ? null
        : totals.withoutCad === 1
          ? '1 trade has no CAD result yet (a USD trade with no closing rate), so it is counted but not in the amounts.'
          : `${trades(totals.withoutCad)} have no CAD result yet (a USD trade with no closing rate), so they are counted but not in the amounts.`,
  }
}
