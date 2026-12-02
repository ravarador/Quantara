// The stand-in tradingd's alerts and secrets (B43), with the shapes of the generated types. Nothing needs you until a
// test raises an alert; storing a secret keeps only when it was stored, as the service does.
import { http, HttpResponse, type HttpHandler } from 'msw'
import type { AlertsView, AlertView, SecretsView, SecretView } from '../api/types.gen'
import { BASE, needsSession, problem } from './fixtures'

export const PIN = '482913'

function alert(id: number, row: Partial<AlertView>): AlertView {
  return {
    alertId: `aaaaaaaa-0000-4000-8000-${String(id).padStart(12, '0')}`,
    key: 'database',
    category: 'database',
    severity: 'critical',
    kind: 'condition',
    env: null,
    message: 'The database is down: login timeout',
    raisedUtc: '2026-11-29T14:00:00Z',
    clearedUtc: null,
    acknowledgedUtc: null,
    earlier: false,
    active: true,
    ...row,
  }
}

/** A day of alerts: the database down now, a PIN lockout to acknowledge, Paper's Gateway back, an old one. */
export function someAlerts(): AlertView[] {
  return [
    alert(4, { key: 'security.pin_locked', category: 'security', severity: 'warning', kind: 'event', message: '5 wrong PINs in a row, so PIN actions are locked for 15 minutes.', raisedUtc: '2026-11-29T14:05:00Z' }),
    alert(3, {}),
    alert(2, { key: 'gateway.paper', category: 'gateway', env: 'paper', message: 'Gateway (Paper) is down: IB Gateway refused the connection', raisedUtc: '2026-11-29T13:00:00Z', clearedUtc: '2026-11-29T13:02:30Z', active: false }),
    alert(1, { key: 'disk_low', category: 'disk_low', severity: 'warning', message: 'Disk is low: 9 GB free', raisedUtc: '2026-11-28T09:00:00Z', earlier: true, active: false }),
  ]
}

const state: { alerts: AlertView[]; acks: string[]; secrets: Record<string, string | null>; unreadable: string[]; available: boolean; changes: { method: string; name: string; body: unknown }[] } = {
  alerts: [],
  acks: [],
  secrets: {},
  unreadable: [],
  available: true,
  changes: [],
}

/** Replaces the alerts the service holds, newest first. */
export function setAlerts(alerts: AlertView[]) {
  state.alerts = structuredClone(alerts)
}
/** The alerts the page acknowledged, by id. */
export const acks = state.acks
/** Every store and remove the page sent, with its body. */
export const secretChanges = state.changes

export function secretsAvailable(yes: boolean) {
  state.available = yes
}
/** A stored secret the service can no longer decrypt (DPAPI under another account, or a broken file). */
export function unreadableSecret(name: string) {
  state.unreadable.push(name)
}

export function storedSecret(name: string, at: string | null) {
  state.secrets[name] = at
}

const RANK = { critical: 2, warning: 1, info: 0 }

/** As the service answers: what needs you worst first, then newest first; the history newest first. */
function view(): AlertsView {
  const active = state.alerts
    .filter((a) => a.active)
    .sort((x, y) => RANK[y.severity] - RANK[x.severity] || Date.parse(y.raisedUtc) - Date.parse(x.raisedUtc))
  return { active, recent: state.alerts }
}

const LABELS: [string, string, string][] = [
  ['anthropic_api_key', 'Anthropic API key', 'The AI’s calls (Doc 6). Without it, the AI stays off.'],
  ['telegram_bot_token', 'Telegram bot token', 'Alerts on your phone, and /status and /halt. Without it, alerts stay on the dashboard.'],
  ['healthchecks_ping_url', 'healthchecks.io ping URL', 'The heartbeat that emails you when the service goes quiet. Without it, there is no heartbeat.'],
  ['alphavantage_api_key', 'Alpha Vantage API key', 'The earnings calendar each morning (Doc 8, 8.11). Without it, no new earnings dates are fetched.'],
]

function secretsView(): SecretsView {
  const secrets: SecretView[] = LABELS.map(([name, label, purpose]) => ({
    name,
    label,
    purpose,
    setUtc: state.secrets[name] ?? null,
    readable: (state.secrets[name] ?? null) === null ? null : !state.unreadable.includes(name),
  }))
  return { secrets, available: state.available }
}

export const STORED_AT = '2026-11-29T15:00:00.000Z'

export const alertHandlers: HttpHandler[] = [
  http.get(`${BASE}/api/v1/alerts`, () => needsSession() ?? HttpResponse.json(view())),
  http.post(`${BASE}/api/v1/alerts/:id/ack`, ({ params }) => {
    const refused = needsSession()
    if (refused) return refused
    const a = state.alerts.find((x) => x.alertId === params.id)
    if (a === undefined) return problem(404, 'NOT_FOUND', 'Not found', 'no such alert')
    state.acks.push(String(params.id))
    if (a.acknowledgedUtc === null) a.acknowledgedUtc = '2026-11-29T14:10:00Z'
    a.active = false
    return HttpResponse.json(a)
  }),
  http.get(`${BASE}/api/v1/secrets`, () => needsSession() ?? HttpResponse.json(secretsView())),
  http.put(`${BASE}/api/v1/secrets/:name`, async ({ params, request }) => {
    const refused = needsSession()
    if (refused) return refused
    const name = String(params.name)
    const body = (await request.json()) as { value: string; pin?: string }
    state.changes.push({ method: 'PUT', name, body })
    if (body.pin !== PIN) return problem(403, 'PIN_INVALID', 'Wrong PIN')
    state.secrets[name] = STORED_AT
    return HttpResponse.json(secretsView())
  }),
  http.delete(`${BASE}/api/v1/secrets/:name`, async ({ params, request }) => {
    const refused = needsSession()
    if (refused) return refused
    const name = String(params.name)
    const body = (await request.json()) as { pin?: string }
    state.changes.push({ method: 'DELETE', name, body })
    if (body.pin !== PIN) return problem(403, 'PIN_INVALID', 'Wrong PIN')
    if ((state.secrets[name] ?? null) === null) return problem(404, 'NOT_FOUND', 'Not found', 'no such stored secret')
    state.secrets[name] = null
    return HttpResponse.json(secretsView())
  }),
]

export function resetAlerts() {
  state.alerts = []
  state.acks.length = 0
  state.secrets = {}
  state.unreadable = []
  state.available = true
  state.changes.length = 0
}
