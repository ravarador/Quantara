// The stand-in tradingd's activity: nothing open and nothing assigned in any environment until a test says so.
import { http, HttpResponse, type HttpHandler } from 'msw'
import type { Activity, Env } from '../api/types.gen'
import { BASE, needsSession } from './fixtures'

const fresh = (): Record<Env, Activity> => ({
  virtual: { env: 'virtual', openTrades: [], sinceUtc: '2026-12-01T15:00:00Z', assignments: [] },
  paper: { env: 'paper', openTrades: [], sinceUtc: '2026-12-01T15:00:00Z', assignments: [] },
  live: { env: 'live', openTrades: [], sinceUtc: '2026-12-01T15:00:00Z', assignments: [] },
})
const state = { views: fresh() }

export function setActivity(env: Env, change: (a: Activity) => void) {
  change(state.views[env])
}

export function resetActivity() {
  state.views = fresh()
}

export const activityHandlers: HttpHandler[] = [
  http.get(`${BASE}/api/v1/env/:env/activity`, ({ params }) => needsSession() ?? HttpResponse.json(state.views[String(params.env) as Env])),
]
