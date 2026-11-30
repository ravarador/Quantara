// The stand-in tradingd's Live arming (B44), with the shapes of the generated types. Live starts disarmed, as every
// start of the service does; arming takes ARM LIVE exactly, then the PIN, and disarming takes neither.
import { http, HttpResponse, type HttpHandler } from 'msw'
import type { ArmingView } from '../api/types.gen'
import { BASE, needsSession, problem } from './fixtures'
import { PIN } from './alerts'

export const NOW = '2026-11-30T14:15:00.000Z'
/** 5:00 PM in New York on 30 Nov 2026 (EST). */
export const UNTIL = '2026-11-30T22:00:00.000Z'

const state: { view: ArmingView; posts: { path: string; body: unknown }[]; dbAway: boolean } = {
  view: disarmedView(),
  posts: [],
  dbAway: false,
}

function disarmedView(): ArmingView {
  return { armed: false, by: null, sinceUtc: null, untilUtc: null, saved: true, nowUtc: NOW }
}

/** Every arm and disarm the page sent, with its body. */
export const armingPosts = state.posts

export function armed(by = 'ravni') {
  state.view = { armed: true, by, sinceUtc: NOW, untilUtc: UNTIL, saved: true, nowUtc: NOW }
}

/** The service restarted (or 5:00 PM came): Live is disarmed. */
export function disarmed(saved = true) {
  state.view = { ...disarmedView(), saved }
}

export function armingDatabaseAway(away: boolean) {
  state.dbAway = away
}

export const armingHandlers: HttpHandler[] = [
  http.get(`${BASE}/api/v1/env/live/arming`, () => needsSession() ?? HttpResponse.json(state.view)),
  http.post(`${BASE}/api/v1/env/live/arm`, async ({ request }) => {
    const refused = needsSession()
    if (refused) return refused
    const body = (await request.json()) as { confirm: string; pin?: string }
    state.posts.push({ path: 'arm', body })
    if (body.confirm !== 'ARM LIVE') return problem(422, 'VALIDATION', 'Bad request', 'type ARM LIVE exactly to arm Live')
    if (body.pin === undefined) return problem(403, 'PIN_REQUIRED', 'This action needs your PIN')
    if (body.pin !== PIN) return problem(403, 'PIN_INVALID', 'Wrong PIN')
    if (state.dbAway) return problem(503, 'DB_UNAVAILABLE', 'The database is unavailable')
    armed()
    return HttpResponse.json(state.view)
  }),
  http.post(`${BASE}/api/v1/env/live/disarm`, async ({ request }) => {
    const refused = needsSession()
    if (refused) return refused
    const text = await request.text()
    state.posts.push({ path: 'disarm', body: text === '' ? null : JSON.parse(text) })
    disarmed(!state.dbAway)
    return HttpResponse.json(state.view)
  }),
]

export function resetArming() {
  state.view = disarmedView()
  state.posts.length = 0
  state.dbAway = false
}
