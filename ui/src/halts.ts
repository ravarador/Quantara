// The halts (Doc 4, 4.3; RISK-4): what the header's Halt button and the banner share. A halt applies the moment it
// arrives and needs no PIN; resuming takes the PIN. The UI has no WebSocket yet, so the halts are asked for again
// every few seconds, as the alerts are.
import { useQuery } from '@tanstack/react-query'
import type { Env, HaltActor, HaltScope, HaltsView, HaltView } from './api/types.gen'
import { useApi } from './api/hooks'

export const HALTS = ['halts'] as const
export const HALTS_POLL_MS = 5_000

/** The halts, while someone is signed in. Asking isn't activity, so the polls don't keep a session alive. */
export function useHalts(enabled = true) {
  const api = useApi()
  return useQuery({
    queryKey: HALTS,
    queryFn: () => api.get<HaltsView>('/api/v1/halts'),
    refetchInterval: HALTS_POLL_MS,
    enabled,
  })
}

export const SCOPE_TEXT: Record<HaltScope, string> = {
  all: 'every environment',
  virtual: 'Virtual',
  paper: 'Paper',
  live: 'Live',
}

export const ACTOR_TEXT: Record<HaltActor, string> = {
  user: 'from the dashboard',
  telegram: 'with /halt on Telegram',
  system: 'by the service',
}

/** The halt that stops `env`'s entries: every environment's first, as the service decides, else its own. */
export function haltOn(view: HaltsView | undefined, env: Env): HaltView | null {
  if (view === undefined) return null
  return view.halts.find((h) => h.scope === 'all') ?? view.halts.find((h) => h.scope === env) ?? null
}
