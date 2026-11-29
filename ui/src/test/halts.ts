// The stand-in tradingd's halts and Telegram (B43 part 2), with the shapes of the generated types. Nothing is halted
// and no chat is connected until a test says so; halting needs no PIN, resuming and connecting take it.
import { http, HttpResponse, type HttpHandler } from 'msw'
import type { Env, HaltActor, HaltScope, HaltsView, HaltView, TelegramView } from '../api/types.gen'
import { BASE, needsSession, problem } from './fixtures'
import { PIN } from './alerts'

export const HALTED_AT = '2026-11-29T15:30:00.000Z'
export const CODE = 'K7XQ2M9P'

const ENVS: Env[] = ['virtual', 'paper', 'live']

const state: {
  halts: HaltView[]
  saved: boolean
  posts: { path: string; body: unknown }[]
  dbAway: boolean
  telegram: TelegramView
} = { halts: [], saved: true, posts: [], dbAway: false, telegram: emptyTelegram() }

function emptyTelegram(): TelegramView {
  return { tokenStored: false, bot: null, chat: null, pairing: null, problem: null }
}

/** Every halt, resume, connect, disconnect and test the page sent, with its body. */
export const haltPosts = state.posts

export function halted(scope: HaltScope, actor: HaltActor = 'user', reason = 'Halted from the dashboard') {
  state.halts = state.halts.filter((h) => h.scope !== scope)
  state.halts.push({ scope, actor, reason, sinceUtc: HALTED_AT })
}

/** The database away: halts apply and wait to be saved, resumes are refused. */
export function databaseAway(away: boolean) {
  state.dbAway = away
}

export function setTelegram(t: Partial<TelegramView>) {
  state.telegram = { ...state.telegram, ...t }
}

export function haltsView(): HaltsView {
  const order: HaltScope[] = ['all', 'virtual', 'paper', 'live']
  const halts = [...state.halts].sort((a, b) => order.indexOf(a.scope) - order.indexOf(b.scope))
  return {
    halts,
    environments: ENVS.map((env) => {
      const by = halts.find((h) => h.scope === 'all')?.scope ?? halts.find((h) => h.scope === env)?.scope ?? null
      return { env, halted: by !== null, by }
    }),
    saved: state.saved,
  }
}

export const haltHandlers: HttpHandler[] = [
  http.get(`${BASE}/api/v1/halts`, () => needsSession() ?? HttpResponse.json(haltsView())),
  http.post(`${BASE}/api/v1/halts`, async ({ request }) => {
    const refused = needsSession()
    if (refused) return refused
    const body = (await request.json()) as { scope: HaltScope; reason?: string }
    state.posts.push({ path: 'halts', body })
    if (!state.halts.some((h) => h.scope === body.scope)) halted(body.scope, 'user', body.reason ?? 'Halted from the dashboard')
    if (state.dbAway) state.saved = false
    return HttpResponse.json(haltsView())
  }),
  http.post(`${BASE}/api/v1/halts/resume`, async ({ request }) => {
    const refused = needsSession()
    if (refused) return refused
    const body = (await request.json()) as { scope: HaltScope; pin?: string }
    state.posts.push({ path: 'halts/resume', body })
    if (state.dbAway) return problem(503, 'DB_UNAVAILABLE', 'The database is unavailable')
    if (body.pin === undefined) return problem(403, 'PIN_REQUIRED', 'This action needs your PIN')
    if (body.pin !== PIN) return problem(403, 'PIN_INVALID', 'Wrong PIN')
    state.halts = state.halts.filter((h) => h.scope !== body.scope)
    state.saved = true
    return HttpResponse.json(haltsView())
  }),
  http.get(`${BASE}/api/v1/telegram`, () => needsSession() ?? HttpResponse.json(state.telegram)),
  http.post(`${BASE}/api/v1/telegram/connect`, async ({ request }) => {
    const refused = needsSession()
    if (refused) return refused
    const body = (await request.json()) as { pin?: string }
    state.posts.push({ path: 'telegram/connect', body })
    if (body.pin !== PIN) return problem(403, 'PIN_INVALID', 'Wrong PIN')
    if (!state.telegram.tokenStored) return problem(409, 'VALIDATION', 'Bad request', 'Store the Telegram bot token in Secrets first.')
    const bot = (state.telegram.bot ?? '@Bot').slice(1)
    state.telegram.pairing = { code: CODE, link: `https://t.me/${bot}?start=${CODE}`, expiresUtc: '2026-11-29T15:40:00.000Z' }
    return HttpResponse.json(state.telegram)
  }),
  http.delete(`${BASE}/api/v1/telegram`, async ({ request }) => {
    const refused = needsSession()
    if (refused) return refused
    const body = (await request.json()) as { pin?: string }
    state.posts.push({ path: 'telegram/disconnect', body })
    if (body.pin !== PIN) return problem(403, 'PIN_INVALID', 'Wrong PIN')
    if (state.telegram.chat === null) return problem(404, 'NOT_FOUND', 'Not found', 'no connected chat')
    state.telegram.chat = null
    return HttpResponse.json(state.telegram)
  }),
  http.post(`${BASE}/api/v1/telegram/test`, () => {
    const refused = needsSession()
    if (refused) return refused
    state.posts.push({ path: 'telegram/test', body: null })
    if (state.telegram.chat === null) return problem(409, 'VALIDATION', 'Bad request', 'Connect a chat first.')
    return HttpResponse.json(state.telegram)
  }),
]

export function resetHalts() {
  state.halts = []
  state.saved = true
  state.posts.length = 0
  state.dbAway = false
  state.telegram = emptyTelegram()
}
