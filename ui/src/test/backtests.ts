// The stand-in tradingd's backtests (B65), with the shapes of the generated types: the strategies a run can ask
// for, and a run that answers with a fixed result made from the request, or with the refusal a test sets.
import { http, HttpResponse, type HttpHandler } from 'msw'
import type { BacktestChoices, BacktestRequest, BacktestResult, BacktestSide, TradeRow } from '../api/types.gen'
import { BASE, needsSession, problem } from './fixtures'
import { statsOf, TRADES } from './journal'

export const CHOICES: BacktestChoices = {
  strategies: [
    {
      code: 'ORB',
      version: 1,
      horizon: 'INTRADAY',
      description: 'Opening range breakout.',
      params: [
        { name: 'range_minutes', min: '5', max: '30', step: '5', default: '15', zeroMeansOff: false },
        { name: 'break_even_r', min: '0.5', max: '2', step: '0.5', default: '1', zeroMeansOff: true },
      ],
    },
    {
      code: 'BREAKOUT_SWING',
      version: 2,
      horizon: 'MULTIDAY',
      description: 'Breakout held for days.',
      params: [{ name: 'max_days', min: '2', max: '10', step: '1', default: '5', zeroMeansOff: false }],
    },
  ],
  maxStocks: 3,
  maxSessions: 60,
  defaultHalfSpread: '0.01',
}

function backtestTrade(i: number, symbol: string, strategy: string, version: number, netCad: string): TradeRow {
  return {
    ...TRADES.virtual[0]!,
    tradeId: `00000000-0000-0000-0000-00000000000${i + 1}`,
    accountId: '00000000-0000-0000-0000-000000000000',
    accountName: 'Backtest',
    botName: null,
    symbol,
    currency: 'USD',
    strategy,
    strategyVersion: version,
    openedUtc: `2026-11-1${6 + i}T15:00:00Z`,
    closedUtc: `2026-11-1${6 + i}T16:15:00Z`,
    sessionDate: `2026-11-1${6 + i}`,
    qty: '1200',
    avgEntryPrice: '1150.25',
    avgExitPrice: '1152.5',
    netCad,
    feesCad: '2.80',
    holdingMinutes: 75,
    heldOvernight: i === 1,
    exitReason: i === 0 ? 'TARGET' : 'STOP',
    simulated: true,
  }
}

function side(rows: TradeRow[]): BacktestSide {
  const dates = rows.map((r) => r.sessionDate).sort()
  return { stats: statsOf(rows), first: dates[0] ?? null, last: dates[dates.length - 1] ?? null }
}

/** The result of a run of `body`: two closed trades of its first stock, one still open. */
export function resultOf(body: BacktestRequest): BacktestResult {
  const first = body.stocks[0]!
  const version = CHOICES.strategies.find((s) => s.code === first.strategy)?.version ?? 1
  const trades = [backtestTrade(0, first.symbol, first.strategy, version, '1340.10'), backtestTrade(1, first.symbol, first.strategy, version, '-215.35')]
  const seen = new Set<string>()
  return {
    from: body.from,
    to: body.to,
    sessions: 5,
    startingCapitalCad: `${body.startingCapitalCad}.00`,
    endingEquityCad: '101090.40',
    usdCad: body.usdCad,
    halfSpread: body.halfSpread ?? '0.01',
    stocks: body.stocks.map((s, i) => ({
      symbol: s.symbol,
      strategy: s.strategy,
      strategyVersion: CHOICES.strategies.find((x) => x.code === s.strategy)?.version ?? 1,
      bars: i === 0 ? 1950 : 1560,
      dailyBars: i === 0 ? 60 : 20,
      missingSessions: i === 0 ? [] : ['2026-11-17'],
    })),
    trades,
    openTrades: 1,
    stats: statsOf(trades),
    days: [
      { date: '2026-11-16', equityCad: '101340.10', tradingPnlCad: '1340.10', openPositions: 0 },
      { date: '2026-11-17', equityCad: '101090.40', tradingPnlCad: '-249.70', openPositions: 1 },
    ],
    comparison: body.stocks
      .filter((s) => !seen.has(s.strategy) && seen.add(s.strategy))
      .map((s, i) => ({
        strategy: s.strategy,
        version: CHOICES.strategies.find((x) => x.code === s.strategy)?.version ?? 1,
        backtest: side(i === 0 ? trades : []),
        virtual: side(i === 0 ? TRADES.virtual.slice(0, 4) : []),
        paper: side([]),
      })),
    notes: [
      'AI is off: every stock ran the strategy and parameters you chose, each session.',
      'Survivorship: only stocks in today’s stock list can be tested.',
      '1 trade was still open after the last session.',
    ],
    alerts: [],
  }
}

const state: { posts: BacktestRequest[]; refusal: string | null; result: ((r: BacktestResult) => BacktestResult) | null; asked: number } = {
  posts: [],
  refusal: null,
  result: null,
  asked: 0,
}

/** Every run the page asked for. */
export const backtestPosts = state.posts

/** The next runs are refused with this reason (422). */
export function refuseBacktests(detail: string | null) {
  state.refusal = detail
}

/** Changes each result before it is sent. */
export function alterResult(f: ((r: BacktestResult) => BacktestResult) | null) {
  state.result = f
}

export function resetBacktests() {
  state.posts.length = 0
  state.refusal = null
  state.result = null
}

export const backtestHandlers: HttpHandler[] = [
  http.get(`${BASE}/api/v1/backtests/strategies`, () => needsSession() ?? HttpResponse.json(CHOICES)),
  http.post(`${BASE}/api/v1/backtests`, async ({ request }) => {
    const refused = needsSession()
    if (refused) return refused
    const body = (await request.json()) as BacktestRequest
    state.posts.push(body)
    if (state.refusal !== null) return problem(422, 'VALIDATION', 'Bad request', state.refusal)
    const r = resultOf(body)
    return HttpResponse.json(state.result === null ? r : state.result(r))
  }),
]
