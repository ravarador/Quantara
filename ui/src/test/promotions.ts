// The stand-in tradingd's promotion check and record (B63), with the shapes of the generated types. Virtual has one
// bot that passes its gate and Paper one account, until a test says otherwise; promoting takes the PIN, and a
// promotion the evidence blocks is refused with the whole verdict (409) before the PIN is looked at.
import { http, HttpResponse, type HttpHandler } from 'msw'
import type { Env, GateItem, PromotionCheck, PromotionDone, PromotionRequest } from '../api/types.gen'
import { BASE, needsSession, problem } from './fixtures'
import { PIN } from './alerts'

export const BOT_V = 'b1111111-1111-4111-8111-111111111111'
export const BOT_V2 = 'b1111111-1111-4111-8111-222222222222'
export const BOT_P = 'b2222222-2222-4222-8222-222222222222'
export const PAPER_ACCOUNT = '22222222-2222-4222-8222-222222222222'
export const PAPER_ACCOUNT_2 = '22222222-2222-4222-8222-333333333333'
export const CHECKED = '2026-12-02T15:00:00.000Z'

const pass = (id: string, detail: string, hard = true): GateItem => ({ id, hard, passed: true, detail })
const fail = (id: string, detail: string): GateItem => ({ id, hard: true, passed: false, detail })

export const GOOD_ITEMS: GateItem[] = [
  pass('C1', 'Checked just now: 120 rows, none bad.'),
  pass('C2', 'No difference is open in Virtual.'),
  pass('C3', 'No Critical alert is open.'),
  pass('C4', 'Cash and positions match.'),
  pass('C5', 'Log backup 4 minutes old, full backup 5 hours old, restore drill passed 1 day ago.'),
  pass('C6', 'Developer Edition (64-bit).'),
  pass('V1', '10 sessions and 20 round trips.'),
  pass('F1', '20 round trips, 15 wins, 0 held overnight, 5 exits at the stop.', false),
  { id: 'F2', hard: false, passed: false, detail: 'Net 147.50 CAD, profit factor 4.69, one cent worse 143.50 CAD: short of the bar for Live.' },
]

export function goodCheck(): PromotionCheck {
  const bot = { botId: BOT_V, name: 'Momentum', status: 'RUNNING', accountId: '11111111-1111-4111-8111-111111111111', accountName: 'Virtual main' }
  return {
    from: 'virtual',
    to: 'paper',
    bot,
    bots: [bot],
    targets: [{ accountId: PAPER_ACCOUNT, name: 'Paper main' }],
    allowed: true,
    problems: [],
    items: GOOD_ITEMS.map((i) => ({ ...i })),
    countedFromUtc: '2026-10-30T00:00:00.000Z',
    checkedUtc: CHECKED,
  }
}

/** The same bot with two items failing and a problem outside the gate. */
export function blockedCheck(): PromotionCheck {
  const c = goodCheck()
  c.allowed = false
  c.items = c.items.map((i) =>
    i.id === 'C3' ? fail('C3', '2 Critical alerts are open.') : i.id === 'V1' ? fail('V1', '7 of 10 sessions and 12 of 20 round trips.') : i,
  )
  return c
}

/** Nothing in Paper to promote, and no Live account. */
export function emptyCheck(from: Env, to: Env): PromotionCheck {
  return {
    from,
    to,
    bot: null,
    bots: [],
    targets: [],
    allowed: false,
    problems: [`There is no bot in ${from === 'paper' ? 'Paper' : 'Virtual'} to promote.`],
    items: [],
    countedFromUtc: null,
    checkedUtc: CHECKED,
  }
}

const state: {
  checks: Partial<Record<Env, PromotionCheck>>
  /** What a promotion finds when it checks again, when that differs from what the page was shown. */
  atWrite: PromotionCheck | null
  asked: string[]
  posts: PromotionRequest[]
} = { checks: {}, atWrite: null, asked: [], posts: [] }

/** Every check the page asked for, as its query string, and every promotion it sent. */
export const promotionAsks = state.asked
export const promotionPosts = state.posts

export function setCheck(from: Env, c: PromotionCheck) {
  state.checks[from] = c
}

export function atWrite(c: PromotionCheck | null) {
  state.atWrite = c
}

function checkFor(from: Env, botId: string | null, toAccountId: string | null): PromotionCheck {
  const base = state.checks[from] ?? (from === 'virtual' ? goodCheck() : emptyCheck(from, 'live'))
  const c: PromotionCheck = { ...base, problems: [...base.problems] }
  if (c.bots.length > 1) {
    c.bot = c.bots.find((b) => b.botId === botId) ?? null
    if (c.bot === null) c.problems.push('Virtual has more than one bot: choose which one to promote.')
  }
  if (c.targets.length > 1 && !c.targets.some((t) => t.accountId === toAccountId))
    c.problems.push('Paper has more than one account: choose which one the bot goes to.')
  if (c.problems.length > 0) c.allowed = false
  return c
}

export const promotionHandlers: HttpHandler[] = [
  http.get(`${BASE}/api/v1/promotions/check`, ({ request }) => {
    const refused = needsSession()
    if (refused) return refused
    const q = new URL(request.url).searchParams
    state.asked.push(q.toString())
    const from = q.get('from')
    if (from !== 'virtual' && from !== 'paper') return problem(400, 'VALIDATION', 'Bad request', 'from must be virtual or paper')
    return HttpResponse.json(checkFor(from, q.get('botId'), q.get('toAccountId')))
  }),
  http.post(`${BASE}/api/v1/promotions`, async ({ request }) => {
    const refused = needsSession()
    if (refused) return refused
    const body = (await request.json()) as PromotionRequest
    state.posts.push(body)
    const from = body.from as Env
    const c = state.atWrite ?? checkFor(from, body.botId ?? null, body.toAccountId ?? null)
    if (!c.allowed || c.bot === null) return HttpResponse.json(c, { status: 409 })
    if (body.pin === undefined) return problem(403, 'PIN_REQUIRED', 'This action needs your PIN')
    if (body.pin !== PIN) return problem(403, 'PIN_INVALID', 'Wrong PIN')
    const done: PromotionDone = {
      promotionId: 'c0000000-0000-4000-8000-000000000001',
      botId: BOT_P,
      botName: body.botName ?? `${c.bot.name} (Paper)`,
      from,
      to: c.to,
      toAccountId: body.toAccountId ?? c.targets[0]!.accountId,
      assignments: 3,
      universeEntries: 1,
    }
    // The next check still passes here, as it may in the moment before the page asks again: what hides the form
    // after a promotion is the page itself.
    return HttpResponse.json(done, { status: 201 })
  }),
]

export function resetPromotions() {
  state.checks = {}
  state.atWrite = null
  state.asked.length = 0
  state.posts.length = 0
}
