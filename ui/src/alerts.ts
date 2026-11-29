// What the alert screens share (Doc 10, 10.9): the list the header counts and the Alerts page shows, and how an
// alert reads. The UI has no WebSocket yet, so the list is asked for again every few seconds.
import { useQuery } from '@tanstack/react-query'
import type { AlertSeverity, AlertsView, AlertView } from './api/types.gen'
import { useApi } from './api/hooks'
import { when } from './format'

/** How often the header and the page ask again. The service saves an alert the moment it is raised. */
export const ALERTS_POLL_MS = 5_000

export const ALERTS = ['alerts'] as const

/** The alerts, while someone is signed in. Asking isn't activity, so the header's polls don't keep a session alive. */
export function useAlerts(enabled = true) {
  const api = useApi()
  return useQuery({
    queryKey: ALERTS,
    queryFn: () => api.get<AlertsView>('/api/v1/alerts'),
    refetchInterval: ALERTS_POLL_MS,
    enabled,
  })
}

export const SEVERITY_TEXT: Record<AlertSeverity, string> = {
  critical: 'Critical',
  warning: 'Warning',
  info: 'Info',
}

const RANK: Record<AlertSeverity, number> = { critical: 2, warning: 1, info: 0 }

/** The worst severity among `alerts`, or null when there are none. */
export function worst(alerts: AlertView[]): AlertSeverity | null {
  return alerts.reduce<AlertSeverity | null>((w, a) => (w === null || RANK[a.severity] > RANK[w] ? a.severity : w), null)
}

/** Where an alert stands now, in words. */
export function standing(a: AlertView): string {
  if (a.kind === 'event') return a.acknowledgedUtc === null ? 'Needs you' : `Acknowledged ${when(a.acknowledgedUtc)}`
  if (a.clearedUtc !== null) return `Cleared ${when(a.clearedUtc)}`
  if (a.earlier) return 'Raised before the last restart'
  return 'Still holds'
}
