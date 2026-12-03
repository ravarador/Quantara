// The stand-in tradingd's reconciliation screen (the Paper desk stage, part 5), with the shapes of the generated
// types. Paper has an account, a day that runs, a cash and a shares difference, 5 MSFT shares of yours, AAPL waiting
// on an order of yours and a bot that waits for you; Live has nothing. Everything but a check takes the PIN.
import { http, HttpResponse, type HttpHandler } from 'msw'
import type { Env, ReconciliationView } from '../api/types.gen'
import { PIN } from './alerts'
import { asked, BASE, needsSession, problem, USER } from './fixtures'

export const DIFF_SHARES = 'd0000000-0000-4000-8000-000000000001'
export const DIFF_CASH = 'd0000000-0000-4000-8000-000000000002'

export function paperScreen(): ReconciliationView {
  return {
    env: 'paper',
    account: { accountId: '22222222-2222-4222-8222-222222222222', name: 'Paper main', brokerCode: 'DUQ1234567' },
    running: true,
    mismatch: true,
    unexpected: false,
    blockedByYourOrders: ['AAPL'],
    differences: [
      { diffId: DIFF_SHARES, runId: 'a0000000-0000-4000-8000-000000000002', trigger: 'PERIODIC', foundUtc: '2026-12-03T15:05:00Z', kind: 'POSITION', symbol: 'NVDA', expected: '10 shares', actual: '8 shares' },
      { diffId: DIFF_CASH, runId: 'a0000000-0000-4000-8000-000000000003', trigger: 'MANUAL', foundUtc: '2026-12-03T15:10:00Z', kind: 'CASH', symbol: null, expected: 'USD 100000', actual: 'USD 100100' },
    ],
    holdings: [{ symbol: 'MSFT', qty: '1250.5', markedBy: USER, note: 'bought by hand', markedUtc: '2026-12-02T14:00:00Z' }],
    checks: [
      { runId: 'a0000000-0000-4000-8000-000000000003', trigger: 'MANUAL', startedUtc: '2026-12-03T15:10:00Z', finishedUtc: '2026-12-03T15:10:01Z', result: 'MISMATCH', diffCount: 1 },
      { runId: 'a0000000-0000-4000-8000-000000000002', trigger: 'PERIODIC', startedUtc: '2026-12-03T15:05:00Z', finishedUtc: '2026-12-03T15:05:01Z', result: 'MISMATCH', diffCount: 2 },
      { runId: 'a0000000-0000-4000-8000-000000000001', trigger: 'STARTUP', startedUtc: '2026-12-03T13:00:00Z', finishedUtc: '2026-12-03T13:00:02Z', result: 'OK', diffCount: 0 },
      { runId: 'a0000000-0000-4000-8000-000000000000', trigger: 'EOD', startedUtc: '2026-12-02T21:00:00Z', finishedUtc: null, result: 'FAILED', diffCount: 0 },
    ],
  }
}

export function emptyScreen(env: Env): ReconciliationView {
  return { env, account: null, running: false, mismatch: false, unexpected: false, blockedByYourOrders: [], differences: [], holdings: [], checks: [] }
}

type Brokered = 'paper' | 'live'
const state: { views: Record<Brokered, ReconciliationView> } = { views: { paper: paperScreen(), live: emptyScreen('live') } }

/** Every action the page sent: the environment, the last part of its path and its body. */
export const reconPosts: { env: string; what: string; body: Record<string, unknown> | null }[] = []

export function setScreen(env: Brokered, change: (v: ReconciliationView) => void) {
  change(state.views[env])
}

/** The cash plan's amount for each environment (Settings → Cash plan), and every change the page sent. */
export const cashPlan: { amounts: Record<Brokered, string>; puts: { env: string; body: Record<string, unknown> }[] } = {
  amounts: { paper: '0', live: '0' },
  puts: [],
}

export function resetReconciliation() {
  state.views = { paper: paperScreen(), live: emptyScreen('live') }
  reconPosts.length = 0
  cashPlan.amounts = { paper: '0', live: '0' }
  cashPlan.puts.length = 0
}

const notRunning = (env: string) =>
  problem(409, 'VALIDATION', 'Bad request', `${env === 'live' ? 'Live' : 'Paper'}'s trading day isn't running, so there is nothing to ask IBKR with: start it, then try again`)

async function act(env: string, what: string, request: Request, needsPin: boolean, needsDay: boolean, change: (v: ReconciliationView, body: Record<string, unknown>) => Response | null) {
  const refused = needsSession()
  if (refused) return refused
  if (env !== 'paper' && env !== 'live') return problem(400, 'VALIDATION', 'Bad request', 'Virtual has no broker to reconcile with: use paper or live')
  const text = await request.text()
  const body = text === '' ? null : (JSON.parse(text) as Record<string, unknown>)
  reconPosts.push({ env, what, body })
  if (needsPin) {
    if (body?.pin === undefined) return problem(403, 'PIN_REQUIRED', 'This action needs your PIN')
    if (body.pin !== PIN) return problem(403, 'PIN_INVALID', 'Wrong PIN')
  }
  const v = state.views[env]
  if (needsDay && !v.running) return notRunning(env)
  return change(v, body ?? {}) ?? HttpResponse.json(v)
}

const root = `${BASE}/api/v1/env/:env/reconciliation`

const noCashPlan = () => problem(400, 'VALIDATION', 'Bad request', 'Virtual has no cash plan: its simulator converts CAD at each entry. Use paper or live')

export const reconciliationHandlers: HttpHandler[] = [
  http.get(`${BASE}/api/v1/env/:env/cash-plan`, ({ params }) => {
    const refused = needsSession()
    if (refused) return refused
    const env = String(params.env)
    if (env !== 'paper' && env !== 'live') return noCashPlan()
    return HttpResponse.json({ env, usdAmount: cashPlan.amounts[env] })
  }),
  http.put(`${BASE}/api/v1/env/:env/cash-plan`, async ({ params, request }) => {
    const refused = needsSession()
    if (refused) return refused
    const env = String(params.env)
    if (env !== 'paper' && env !== 'live') return noCashPlan()
    const body = (await request.json()) as Record<string, unknown>
    cashPlan.puts.push({ env, body })
    if (body.pin === undefined) return problem(403, 'PIN_REQUIRED', 'This action needs your PIN')
    if (body.pin !== PIN) return problem(403, 'PIN_INVALID', 'Wrong PIN')
    cashPlan.amounts[env] = String(Number(body.usdAmount))
    return HttpResponse.json({ env, usdAmount: cashPlan.amounts[env] })
  }),
  http.get(root, ({ params }) => {
    const refused = needsSession()
    if (refused) return refused
    const env = String(params.env)
    asked.push(`reconciliation ${env}`)
    if (env !== 'paper' && env !== 'live') return problem(400, 'VALIDATION', 'Bad request', 'Virtual has no broker to reconcile with: use paper or live')
    return HttpResponse.json(state.views[env])
  }),
  http.post(`${root}/check`, ({ params, request }) => act(String(params.env), 'check', request, false, true, () => null)),
  http.post(`${root}/differences/:id/resolve`, ({ params, request }) =>
    act(String(params.env), `resolve ${String(params.id)}`, request, true, false, (v) => {
      const before = v.differences.length
      v.differences = v.differences.filter((d) => d.diffId !== params.id)
      return v.differences.length === before ? problem(404, 'NOT_FOUND', 'No such open difference') : null
    }),
  ),
  http.post(`${root}/holdings`, ({ params, request }) =>
    act(String(params.env), 'holdings', request, true, false, (v, body) => {
      const symbol = String(body.symbol).trim().toUpperCase()
      if (symbol === 'ZZZZ')
        return HttpResponse.json(
          { type: 'about:blank', title: 'Bad request', status: 422, code: 'VALIDATION', detail: 'no US stock ZZZZ is on file: add it on the Stocks page first', fields: ['symbol'] },
          { status: 422 },
        )
      v.holdings = v.holdings.filter((h) => h.symbol !== symbol)
      if (Number(body.qty) > 0)
        v.holdings.push({ symbol, qty: String(body.qty), markedBy: USER, note: typeof body.note === 'string' ? body.note : null, markedUtc: '2026-12-03T15:20:00Z' })
      v.holdings.sort((a, b) => a.symbol.localeCompare(b.symbol))
      return null
    }),
  ),
  http.post(`${root}/cash`, ({ params, request }) => act(String(params.env), 'cash', request, true, true, () => null)),
  http.post(`${root}/order-block/clear`, ({ params, request }) =>
    act(String(params.env), 'clear', request, true, true, (v, body) => {
      v.blockedByYourOrders = v.blockedByYourOrders.filter((s) => s !== body.symbol)
      return null
    }),
  ),
  http.post(`${root}/resume`, ({ params, request }) =>
    act(String(params.env), 'resume', request, true, true, (v) => {
      v.mismatch = false
      v.unexpected = false
      return null
    }),
  ),
]
