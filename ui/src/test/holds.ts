// The stand-in tradingd's hold panel: each environment's day and the holds it says are raised. Virtual runs with
// the drawdown limit raised; Paper runs with nothing held; Live doesn't run. A clear takes the PIN, a day that runs
// and a hold that is raised, and the day drops it from the list.
import { http, HttpResponse, type HttpHandler } from 'msw'
import type { Env, HoldsView } from '../api/types.gen'
import { PIN } from './alerts'
import { BASE, needsSession, problem } from './fixtures'

const fresh = (): Record<Env, HoldsView> => ({
  virtual: { env: 'virtual', running: true, holds: ['DRAWDOWN'] },
  paper: { env: 'paper', running: true, holds: [] },
  live: { env: 'live', running: false, holds: [] },
})
const state = { views: fresh() }

/** Every clear the panel sent: the environment and its body. */
export const holdPosts: { env: string; body: Record<string, unknown> }[] = []

export function setHolds(env: Env, change: (v: HoldsView) => void) {
  change(state.views[env])
}

export function resetHolds() {
  state.views = fresh()
  holdPosts.length = 0
}

const NAME: Record<Env, string> = { virtual: 'Virtual', paper: 'Paper', live: 'Live' }

export const holdHandlers: HttpHandler[] = [
  http.get(`${BASE}/api/v1/env/:env/holds`, ({ params }) => {
    const refused = needsSession()
    if (refused) return refused
    return HttpResponse.json(state.views[String(params.env) as Env])
  }),
  http.post(`${BASE}/api/v1/env/:env/holds/clear`, async ({ params, request }) => {
    const refused = needsSession()
    if (refused) return refused
    const env = String(params.env) as Env
    const body = (await request.json()) as Record<string, unknown>
    holdPosts.push({ env, body })
    if (body.pin === undefined) return problem(403, 'PIN_REQUIRED', 'This action needs your PIN')
    if (body.pin !== PIN) return problem(403, 'PIN_INVALID', 'Wrong PIN')
    const v = state.views[env]
    if (!v.running)
      return problem(
        409,
        'VALIDATION',
        'Bad request',
        `${NAME[env]}'s trading day isn't running, so there is no hold to clear: start it, then try again`,
      )
    if (!v.holds.includes(String(body.hold)))
      return problem(409, 'VALIDATION', 'Bad request', `${String(body.hold)} isn't holding ${NAME[env]}'s bot now`)
    const answer = { ...v, holds: [...v.holds] }
    v.holds = v.holds.filter((h) => h !== body.hold)
    return HttpResponse.json(answer)
  }),
]
