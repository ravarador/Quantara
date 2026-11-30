// A stand-in tradingd for the component tests: MSW answers the routes the pages call, with the shapes of the
// generated types, and keeps whether someone is signed in.
import { http, HttpResponse, type HttpHandler } from 'msw'
import type {
  Account,
  AccountLimits,
  AuditEntry,
  AuditPage,
  AuditVerdict,
  CheckRow,
  Env,
  LimitsSaved,
  LimitsView,
  LimitValues,
  Me,
  Problem,
  StatusReport,
} from '../api/types.gen'
import { BROKER_DEFAULTS, FIELDS, VIRTUAL_DEFAULTS } from './limits'

export const BASE = 'http://127.0.0.1:8740'
export const USER = 'trader'
export const PASSWORD = 'right horse battery'

export function problem(status: number, code: string, title: string, detail: string | null = null) {
  return HttpResponse.json({ type: 'about:blank', title, status, code, detail } satisfies Problem, { status })
}

const state = { signedIn: false }
export function signedIn(yes: boolean) {
  state.signedIn = yes
}

export const ACCOUNTS: Record<Env, Account[]> = {
  virtual: [
    {
      accountId: '11111111-1111-4111-8111-111111111111',
      env: 'virtual',
      name: 'Virtual main',
      baseCurrency: 'CAD',
      brokerAccountCode: null,
      startingCapital: '25000.00',
      status: 'ACTIVE',
      createdUtc: '2026-11-27T14:30:00Z',
    },
  ],
  paper: [
    {
      accountId: '22222222-2222-4222-8222-222222222222',
      env: 'paper',
      name: 'Paper main',
      baseCurrency: 'CAD',
      brokerAccountCode: 'DUQ1234567',
      startingCapital: null,
      status: 'ACTIVE',
      createdUtc: '2026-11-27T14:30:00Z',
    },
  ],
  live: [],
}

function check(key: string, name: string, env: Env | null, row: Partial<CheckRow> = {}): CheckRow {
  return { key, name, env, state: 'healthy', detail: null, ageMs: 2_000, ttlMs: 30_000, ...row }
}

export const STATUS: StatusReport = {
  version: 'tradingd 0.1.0',
  startedUtc: '2026-11-28T13:00:00Z',
  checks: [
    check('database', 'Database', null, { ageMs: 4_200 }),
    check('marketData', 'Market data', null, { state: 'missing', ageMs: null, ttlMs: 10_000 }),
    check('clock', 'Clock', null, { state: 'missing', ageMs: null, ttlMs: 300_000 }),
    check('disk', 'Disk', null, { state: 'degraded', detail: '9 GB free', ttlMs: 600_000 }),
    check('gateway.paper', 'Gateway (Paper)', 'paper', { state: 'down', detail: 'IB Gateway refused the connection' }),
    check('gateway.live', 'Gateway (Live)', 'live', { state: 'stale', ageMs: 95_000 }),
    check('account.virtual', 'Account (Virtual)', 'virtual'),
    check('account.paper', 'Account (Paper)', 'paper'),
    check('account.live', 'Account (Live)', 'live', { state: 'missing', ageMs: null }),
    check('reconciled.virtual', 'Reconciliation (Virtual)', 'virtual'),
    check('reconciled.paper', 'Reconciliation (Paper)', 'paper'),
    check('reconciled.live', 'Reconciliation (Live)', 'live', { state: 'fromTheFuture', ageMs: null }),
  ],
  environments: [
    {
      env: 'virtual',
      entries: { open: false, reasons: ['Market data: nothing has reported it yet', 'Clock: nothing has reported it yet'] },
      sending: { open: true, reasons: [] },
    },
    {
      env: 'paper',
      entries: {
        open: false,
        reasons: ['Market data: nothing has reported it yet', 'Gateway (Paper) is down: IB Gateway refused the connection'],
      },
      sending: { open: false, reasons: ['Gateway (Paper) is down: IB Gateway refused the connection'] },
    },
    {
      env: 'live',
      entries: { open: false, reasons: ['Gateway (Live): its last report is 95 s old, over its 30 s limit'] },
      sending: { open: false, reasons: ['Account (Live): nothing has reported it yet'] },
    },
  ],
  heartbeat: { configured: true, lastPingUtc: '2026-11-30T14:59:30Z', failing: false, why: [], answered: true, problem: null },
  backupCopy: {
    finishedUtc: '2026-11-30T14:55:00Z',
    ok: true,
    copied: 2,
    errors: [],
    problem: null,
    checkedUtc: '2026-11-30T14:59:00Z',
  },
  backupMonitor: {
    fullMinutesAgo: 420,
    logMinutesAgo: 4,
    certificateExpiry: '2036-12-31',
    problems: [],
    checkedUtc: '2026-11-30T14:50:00Z',
  },
}

/** 120 audit rows, oldest first, as the service would number them. */
export const AUDIT: AuditEntry[] = Array.from({ length: 120 }, (_, i) => {
  const seq = i + 1
  return {
    seq,
    auditId: `00000000-0000-4000-8000-${String(seq).padStart(12, '0')}`,
    occurredUtc: new Date(Date.UTC(2026, 10, 28, 9, 0, seq)).toISOString(),
    actor: seq === 1 ? 'SYSTEM' : 'USER',
    action: seq === 1 ? 'USER_CREATED' : 'SIGN_IN',
    env: seq === 7 ? 'paper' : null,
    entityType: seq === 1 ? 'AppUser' : null,
    entityId: null,
    details: JSON.stringify({ username: USER, via: 'dashboard' }),
    rowHash: `${seq.toString(16).toUpperCase().padStart(4, '0')}${'AB'.repeat(30)}`,
  }
})

export const verdicts = {
  good: { firstBadSeq: null, rowsChecked: 120, lastHash: AUDIT[119]!.rowHash, checkedUtc: '2026-11-28T14:00:00Z' } satisfies AuditVerdict,
  bad: { firstBadSeq: 118, rowsChecked: 120, lastHash: AUDIT[119]!.rowHash, checkedUtc: '2026-11-28T14:00:00Z' } satisfies AuditVerdict,
}
let verdict: AuditVerdict = verdicts.good
export function chainVerdict(v: AuditVerdict) {
  verdict = v
}

/** The routes the requests asked for, in order, so a test can see what the page fetched. */
export const asked: string[] = []

export function needsSession(): Response | null {
  return state.signedIn ? null : problem(401, 'AUTH_REQUIRED', 'Sign in first')
}

export const handlers: HttpHandler[] = [
  http.get(`${BASE}/api/v1/auth/me`, () => needsSession() ?? HttpResponse.json({ username: USER, pinLockedUntilUtc: null } satisfies Me)),
  http.post(`${BASE}/api/v1/auth/login`, async ({ request }) => {
    const body = (await request.json()) as { username: string; password: string }
    if (body.password === 'too many') {
      return new HttpResponse(JSON.stringify({ type: 'about:blank', title: 'Too many requests', status: 429, code: 'RATE_LIMITED', detail: null }), {
        status: 429,
        headers: { 'Content-Type': 'application/problem+json', 'Retry-After': '120' },
      })
    }
    if (body.username !== USER || body.password !== PASSWORD) return problem(401, 'LOGIN_FAILED', 'Wrong username or password')
    state.signedIn = true
    return HttpResponse.json({ username: USER, pinLockedUntilUtc: null } satisfies Me)
  }),
  http.post(`${BASE}/api/v1/auth/logout`, () => {
    const refused = needsSession()
    if (refused) return refused
    state.signedIn = false
    return new HttpResponse(null, { status: 204 })
  }),
  http.get(`${BASE}/api/v1/env/:env/accounts`, ({ params }) => {
    asked.push(`accounts ${String(params.env)}`)
    return needsSession() ?? HttpResponse.json(ACCOUNTS[params.env as Env])
  }),
  http.get(`${BASE}/api/v1/status`, () => needsSession() ?? HttpResponse.json(STATUS)),
  http.get(`${BASE}/api/v1/audit`, ({ request }) => {
    const refused = needsSession()
    if (refused) return refused
    const q = new URL(request.url).searchParams
    asked.push(`audit ${q.toString()}`)
    const limit = Number(q.get('limit') ?? '100')
    const before = q.get('before') === null ? Infinity : Number(q.get('before'))
    const older = AUDIT.filter((r) => r.seq < before).reverse()
    const rows = older.slice(0, limit)
    const page: AuditPage = { rows, nextCursor: older.length > limit ? String(rows[rows.length - 1]!.seq) : null }
    return HttpResponse.json(page)
  }),
  http.post(`${BASE}/api/v1/audit/verify`, () => needsSession() ?? HttpResponse.json(verdict)),
]

/** The database's clock in the limits answers. */
export const DB_NOW = '2026-11-30T15:00:00Z'

function inEffect(id: string, values: LimitValues): AccountLimits['effective'] {
  return { limitSetId: id, values, effectiveFromUtc: '2026-11-27T14:30:00Z', createdUtc: '2026-11-27T14:30:00Z', createdBy: 'setup', reason: null }
}

/** Each environment's limits: one account each, with Doc 7, 7.2's defaults in effect. */
export function limitsView(env: Env): LimitsView {
  const account: Record<Env, AccountLimits> = {
    virtual: { accountId: ACCOUNTS.virtual[0]!.accountId, accountName: 'Virtual main', effective: inEffect('v-1', VIRTUAL_DEFAULTS), pending: [], defaults: null },
    paper: { accountId: ACCOUNTS.paper[0]!.accountId, accountName: 'Paper main', effective: inEffect('p-1', BROKER_DEFAULTS), pending: [], defaults: null },
    live: { accountId: '33333333-3333-4333-8333-333333333333', accountName: 'Live main', effective: inEffect('l-1', BROKER_DEFAULTS), pending: [], defaults: null },
  }
  return { env, dbNowUtc: DB_NOW, coolingOffMs: env === 'virtual' ? 0 : 905_000, fields: structuredClone(FIELDS), accounts: [structuredClone(account[env])] }
}

let limits: Record<Env, LimitsView> = { virtual: limitsView('virtual'), paper: limitsView('paper'), live: limitsView('live') }
/** Replaces an environment's limits answer. */
export function setLimits(env: Env, view: LimitsView) {
  limits[env] = view
}

/** Every change the page posted, as sent. */
export const limitPosts: { env: string; body: { accountId: string; changes: Partial<LimitValues>; reason?: string; pin?: string } }[] = []

/** The answer to a change that applies now: one set with the changes on top of the limits in effect. */
export function savedNow(view: LimitsView, changes: Partial<LimitValues>): LimitsSaved {
  const a = view.accounts[0]!
  const values = { ...(a.effective?.values ?? BROKER_DEFAULTS), ...changes }
  return {
    accountId: a.accountId,
    sets: [{ limitSetId: 'saved-1', values, effectiveFromUtc: DB_NOW, createdUtc: DB_NOW, createdBy: USER, reason: null }],
    tightened: Object.keys(changes),
    loosened: [],
    coolingOff: false,
    effectiveFromUtc: DB_NOW,
    replacedPending: a.pending.length > 0,
  }
}

export const limitHandlers: HttpHandler[] = [
  http.get(`${BASE}/api/v1/env/:env/limits`, ({ params }) => {
    asked.push(`limits ${String(params.env)}`)
    return needsSession() ?? HttpResponse.json(limits[params.env as Env])
  }),
  http.post(`${BASE}/api/v1/env/:env/limits`, async ({ params, request }) => {
    const refused = needsSession()
    if (refused) return refused
    const body = (await request.json()) as (typeof limitPosts)[number]['body']
    limitPosts.push({ env: String(params.env), body })
    return HttpResponse.json(savedNow(limits[params.env as Env], body.changes))
  }),
]
handlers.push(...limitHandlers)

export function resetFixtures() {
  state.signedIn = false
  verdict = verdicts.good
  asked.length = 0
  limits = { virtual: limitsView('virtual'), paper: limitsView('paper'), live: limitsView('live') }
  limitPosts.length = 0
}
