import { beforeEach, expect, test } from 'vitest'
import { http, HttpResponse } from 'msw'
import { server } from '../test/server'
import { signedIn } from '../test/fixtures'
import { ApiError, createClient } from './client'
import type { Account, ChangePin, LoginRequest, Me } from './types.gen'

const BASE = 'http://127.0.0.1:8740'
const handlers = [
  http.post(`${BASE}/api/v1/auth/login`, async ({ request }) => {
    const body = (await request.json()) as LoginRequest
    if (body.password === 'right') return HttpResponse.json({ username: body.username, pinLockedUntilUtc: null } satisfies Me)
    return HttpResponse.json(
      { type: 'about:blank', title: 'Wrong username or password', status: 401, code: 'LOGIN_FAILED', detail: null },
      { status: 401 },
    )
  }),
  http.post(`${BASE}/api/v1/auth/pin`, async ({ request }) => {
    const body = (await request.json()) as ChangePin
    if (body.pin === undefined)
      return HttpResponse.json(
        { type: 'about:blank', title: 'This action needs your PIN', status: 403, code: 'PIN_REQUIRED', detail: null },
        { status: 403 },
      )
    return HttpResponse.json({ changed: body.newPin.length })
  }),
  http.get(`${BASE}/api/v1/env/virtual/accounts`, () => {
    const accounts: Account[] = [
      {
        accountId: '11111111-1111-4111-8111-111111111111',
        env: 'virtual',
        name: 'Virtual',
        baseCurrency: 'CAD',
        brokerAccountCode: null,
        startingCapital: '25000.00',
        status: 'ACTIVE',
        createdUtc: '2026-11-27T14:30:00Z',
      },
    ]
    return HttpResponse.json(accounts)
  }),
]
beforeEach(() => server.use(...handlers))

test('a refused login surfaces the problem code', async () => {
  const api = createClient(BASE)
  const err = await api.post('/api/v1/auth/login', { username: 'u', password: 'wrong' } satisfies LoginRequest).catch((e: unknown) => e)
  expect(err).toBeInstanceOf(ApiError)
  expect((err as ApiError).problem).toMatchObject({ status: 401, code: 'LOGIN_FAILED' })
})

test('an accepted login returns who is signed in', async () => {
  const api = createClient(BASE)
  await expect(api.post<Me>('/api/v1/auth/login', { username: 'u', password: 'right' } satisfies LoginRequest)).resolves.toEqual({
    username: 'u',
    pinLockedUntilUtc: null,
  })
})

test('a PIN action without the PIN is refused with PIN_REQUIRED', async () => {
  const api = createClient(BASE)
  const change: ChangePin = { newPin: '135792' }
  const err = await api.post('/api/v1/auth/pin', change).catch((e: unknown) => e)
  expect((err as ApiError).problem.code).toBe('PIN_REQUIRED')
})

test('accounts come back with money as a string', async () => {
  const api = createClient(BASE)
  const r = await api.get<Account[]>('/api/v1/env/virtual/accounts')
  expect(r[0]).toMatchObject({ env: 'virtual', startingCapital: '25000.00' })
})

test('signing out answers 204 with no body, and the client takes it', async () => {
  signedIn(true)
  const api = createClient(BASE)
  await expect(api.post<null>('/api/v1/auth/logout')).resolves.toBeNull()
})

test('a refusal with Retry-After carries the wait in seconds', async () => {
  server.use(
    http.post(
      `${BASE}/api/v1/auth/login`,
      () =>
        new HttpResponse(JSON.stringify({ type: 'about:blank', title: 'Too many requests', status: 429, code: 'RATE_LIMITED', detail: null }), {
          status: 429,
          headers: { 'Content-Type': 'application/problem+json', 'Retry-After': '120' },
        }),
    ),
  )
  const api = createClient(BASE)
  const err = await api.post('/api/v1/auth/login', { username: 'u', password: 'too many' } satisfies LoginRequest).catch((e: unknown) => e)
  expect([(err as ApiError).code, (err as ApiError).retryAfter]).toEqual(['RATE_LIMITED', 120])
})

test('an answer that is not problem details still becomes an ApiError with its status', async () => {
  server.use(http.get(`${BASE}/api/v1/status`, () => new HttpResponse('<html>proxy error</html>', { status: 502, statusText: 'Bad Gateway' })))
  const api = createClient(BASE)
  const err = await api.get('/api/v1/status').catch((e: unknown) => e)
  expect((err as ApiError).problem).toMatchObject({ status: 502, code: 'unexpected', title: 'Bad Gateway' })
})
