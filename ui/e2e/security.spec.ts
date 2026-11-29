// The API's security cases (Doc 4, 4.9) in a real browser, carried over from the apicheck spike to the real API:
// the session cookie, the PIN (on the PIN change and on a limit raise), cross-site and same-site posts, DNS rebinding
// and the WebSocket Origin check.
import { expect, test } from '@playwright/test'
import { randomUUID } from 'node:crypto'
import { call, DASH, OTHER, openSocket, PASSWORD, PIN, postFrom, seen, signIn, UNGUARDED_PORT, USER } from './helpers'

// A POST that needs a session and changes nothing: the audit chain check.
const VERIFY = `${DASH}/api/v1/audit/verify`

test('signing in sets a session cookie that page scripts cannot read', async ({ page, context }) => {
  await signIn(page)
  expect(await page.evaluate(() => document.cookie)).not.toContain('tsid')
  const cookie = (await context.cookies(DASH)).find((c) => c.name === 'tsid')
  expect(cookie?.httpOnly).toBe(true)
  expect(cookie?.sameSite).toBe('Strict')
  expect(await call(page, 'GET', '/api/v1/auth/me')).toEqual({ status: 200, body: { username: USER, pinLockedUntilUtc: null } })
})

test('a wrong password is refused', async ({ page }) => {
  await page.goto(`${DASH}/virtual`)
  const r = await call(page, 'POST', '/api/v1/auth/login', { username: USER, password: `${PASSWORD}x` })
  expect([r.status, r.body.code]).toEqual([401, 'LOGIN_FAILED'])
})

test('changing the PIN needs the current PIN, and a wrong one is refused', async ({ page }) => {
  await signIn(page)
  let r = await call(page, 'POST', '/api/v1/auth/pin', { newPin: PIN })
  expect([r.status, r.body.code]).toEqual([403, 'PIN_REQUIRED'])
  const wrong = String((Number(PIN) + 1) % 1_000_000).padStart(6, '0')
  r = await call(page, 'POST', '/api/v1/auth/pin', { newPin: PIN, pin: wrong })
  expect([r.status, r.body.code]).toEqual([403, 'PIN_INVALID'])
  // The right PIN, changing it to itself, so the other tests keep it. It also clears the wrong one's count.
  r = await call(page, 'POST', '/api/v1/auth/pin', { newPin: PIN, pin: PIN })
  expect(r.status).toBe(204)
})

test('a Paper raise needs the right PIN and starts 15 minutes later, while a lowering applies at once', async ({ page }) => {
  await signIn(page)
  const view = await call(page, 'GET', '/api/v1/env/paper/limits')
  const account = view.body.accounts[0]
  const was = account.effective.values
  const raise = { accountId: account.accountId, changes: { maxTradesPerDay: was.maxTradesPerDay + 2 } }
  let r = await call(page, 'POST', '/api/v1/env/paper/limits', raise)
  expect([r.status, r.body.code]).toEqual([403, 'PIN_REQUIRED'])
  const wrong = String((Number(PIN) + 1) % 1_000_000).padStart(6, '0')
  r = await call(page, 'POST', '/api/v1/env/paper/limits', { ...raise, pin: wrong })
  expect([r.status, r.body.code]).toEqual([403, 'PIN_INVALID'])
  r = await call(page, 'POST', '/api/v1/env/paper/limits', { ...raise, pin: PIN })
  expect(r.status).toBe(202)
  const waits = Date.parse(r.body.effectiveFromUtc) - Date.parse(view.body.dbNowUtc)
  expect(waits).toBeGreaterThanOrEqual(905_000)
  expect(waits).toBeLessThan(905_000 + 30_000)
  r = await call(page, 'GET', '/api/v1/env/paper/limits')
  expect(r.body.accounts[0].effective.values.maxTradesPerDay).toBe(was.maxTradesPerDay)
  expect(r.body.accounts[0].pending[0].values.maxTradesPerDay).toBe(was.maxTradesPerDay + 2)
  // A lowering takes no PIN, applies at once, and replaces the waiting raise.
  r = await call(page, 'POST', '/api/v1/env/paper/limits', { accountId: account.accountId, changes: { maxDailyLossPct: '1.5' } })
  expect([r.status, r.body.coolingOff, r.body.replacedPending]).toEqual([200, false, true])
  r = await call(page, 'GET', '/api/v1/env/paper/limits')
  expect(r.body.accounts[0].effective.values.maxDailyLossPct).toBe('1.5')
  expect(r.body.accounts[0].pending).toEqual([])
})

test('a page from another site cannot use your session', async ({ page, context }) => {
  await signIn(page)
  const other = await context.newPage()
  await other.goto('http://attacker.test:18750/')
  expect(await postFrom(other, VERIFY)).toMatchObject([
    // SameSite=Strict keeps the cookie at home, and the CSRF layer refuses the request anyway.
    { port: 18740, method: 'POST', secFetchSite: 'cross-site', sessionCookie: false, status: 403 },
  ])

  // The classic forgery, a plain HTML form, is refused the same way.
  const marker = randomUUID()
  const answer = other.waitForResponse(`${VERIFY}?t=${marker}`)
  await other.evaluate((url) => {
    const f = document.createElement('form')
    f.method = 'POST'
    f.action = url
    f.enctype = 'text/plain'
    const field = document.createElement('input')
    field.name = '{"x":"'
    field.value = '"}'
    f.appendChild(field)
    document.body.appendChild(f)
    f.submit()
  }, `${VERIFY}?t=${marker}`)
  expect((await answer).status()).toBe(403)
  expect(await seen(marker)).toMatchObject([{ secFetchSite: 'cross-site', sessionCookie: false, status: 403 }])
})

test('a page on another port of this PC cannot post, even though it gets the cookie', async ({ page, context }) => {
  await signIn(page)
  const other = await context.newPage()
  await other.goto(`${OTHER}/`)
  expect(await postFrom(other, VERIFY)).toMatchObject([
    // Same host, other port: the same site, so SameSite=Strict does send the cookie.
    // That is why the CSRF layer refuses same-site requests too.
    { port: 18740, method: 'POST', secFetchSite: 'same-site', sessionCookie: true, status: 403 },
  ])
})

test("the browser's own private-network check stops a public page from reaching the service", async ({ page }) => {
  // A page served by the attacker from the internet, then the name pointed at this PC.
  await page.route('http://rebind.test:18740/', (route) =>
    route.fulfill({ contentType: 'text/html', body: '<!doctype html><p>rebound page</p>' }),
  )
  await page.goto('http://rebind.test:18740/')
  const marker = randomUUID()
  const outcome = await page.evaluate(async (url) => {
    try {
      return `answered ${(await fetch(url)).status}`
    } catch {
      return 'blocked by the browser'
    }
  }, `/api/v1/auth/me?t=${marker}`)
  expect(outcome).toBe('blocked by the browser')
  expect(await seen(marker, 0)).toEqual([]) // nothing reached the service
})

test('a DNS-rebinding page is stopped by the Host allowlist, not by the CSRF layer', async ({ page }) => {
  // The same attack without the browser's check: the page comes over this PC's loopback, as it would in a browser
  // without that check. Its requests reach the service as same-origin requests with an unknown Host.
  await page.route(/^http:\/\/rebind\.test:1874[01]\/$/, (route) => route.continue({ url: `${OTHER}/` }))
  await page.goto('http://rebind.test:18740/')
  let marker = randomUUID()
  let r = await call(page, 'POST', `/api/v1/auth/login?t=${marker}`, { username: USER, password: 'a guess' })
  expect([r.status, r.body.code]).toEqual([421, 'HOST_REJECTED'])
  const refused = await seen(marker)
  expect(refused.length).toBeGreaterThanOrEqual(1)
  // Chrome sends a request again on a fresh connection after a 421, so the log can hold it twice.
  for (const s of refused) expect(s).toMatchObject({ host: 'rebind.test:18740', status: 421 })

  // The same page against the API without the allowlist gets past the CSRF layer to the password check.
  await page.goto(`http://rebind.test:${UNGUARDED_PORT}/`)
  marker = randomUUID()
  r = await call(page, 'POST', `/api/v1/auth/login?t=${marker}`, { username: USER, password: 'a guess' })
  expect([r.status, r.body.code]).toEqual([401, 'LOGIN_FAILED'])
  expect(await seen(marker)).toMatchObject([{ host: `rebind.test:${UNGUARDED_PORT}`, status: 401 }])
})

test('the live-update socket serves the dashboard and refuses other pages', async ({ page, context }) => {
  await signIn(page)
  let marker = randomUUID()
  expect(JSON.parse((await openSocket(page, marker)) ?? 'null')).toMatchObject({ type: 'hello', env: null, seq: 0 })
  expect(await seen(marker)).toMatchObject([{ sessionCookie: true, status: 101 }])

  // Another port gets the cookie (same site), so the Origin check is what refuses it.
  // Another site doesn't get the cookie, so the sign-in check refuses it first.
  // Chrome words the two refusals differently, as recorded here.
  for (const [origin, cookie, status, message] of [
    [OTHER, true, 403, 'Unexpected response code: 403'],
    ['http://attacker.test:18750', false, 401, 'HTTP Authentication failed; no valid credentials available'],
  ] as const) {
    const other = await context.newPage()
    const errors: string[] = []
    other.on('websocket', (ws) => ws.on('socketerror', (e) => errors.push(e)))
    await other.goto(`${origin}/`)
    marker = randomUUID()
    expect(await openSocket(other, marker)).toBeNull()
    expect(await seen(marker)).toMatchObject([{ origin, sessionCookie: cookie, status }])
    await expect.poll(() => errors.join(' ')).toContain(message)
  }
})
