import { afterAll, afterEach, beforeAll, expect, test } from 'vitest'
import { http, HttpResponse } from 'msw'
import { setupServer } from 'msw/node'
import { ApiError, createClient } from './client'
import type { LimitsAccepted, LimitsChange, LoginRequest } from './types.gen'

const BASE = 'http://127.0.0.1:8740'
const server = setupServer(
  http.post(`${BASE}/api/login`, async ({ request }) => {
    const body = (await request.json()) as LoginRequest
    if (body.password === 'right') return HttpResponse.json({ username: body.username })
    return HttpResponse.json(
      { type: 'about:blank', title: 'Wrong username or password', status: 401, code: 'bad_credentials', detail: null },
      { status: 401 },
    )
  }),
  http.post(`${BASE}/api/limits/paper`, async ({ request }) => {
    const body = (await request.json()) as LimitsChange
    const accepted: LimitsAccepted = { env: 'paper', riskPerTradePct: body.riskPerTradePct, effectiveFromUtc: '2026-11-26T15:15:00Z', coolingOff: true }
    return HttpResponse.json(accepted)
  }),
)
beforeAll(() => server.listen({ onUnhandledFrame: 'error' }))
afterEach(() => server.resetHandlers())
afterAll(() => server.close())

test('a refused login surfaces the problem code', async () => {
  const api = createClient(BASE)
  const err = await api.post('/api/login', { username: 'u', password: 'wrong' } satisfies LoginRequest).catch((e: unknown) => e)
  expect(err).toBeInstanceOf(ApiError)
  expect((err as ApiError).problem).toMatchObject({ status: 401, code: 'bad_credentials' })
})

test('an accepted login returns the body', async () => {
  const api = createClient(BASE)
  await expect(api.post('/api/login', { username: 'u', password: 'right' } satisfies LoginRequest)).resolves.toEqual({ username: 'u' })
})

test('a raised limit comes back with its cooling-off time, and money stays a string', async () => {
  const api = createClient(BASE)
  const change: LimitsChange = { riskPerTradePct: '0.50', pin: '123456' }
  const r = await api.post<LimitsAccepted>('/api/limits/paper', change)
  expect(r).toEqual({ env: 'paper', riskPerTradePct: '0.50', effectiveFromUtc: '2026-11-26T15:15:00Z', coolingOff: true })
})
