// Shared by the browser tests: the addresses of crates/api/examples/e2e.rs, the generated test secrets, and ways to
// make the browser itself send requests, so it sets Origin, Sec-Fetch-Site and the cookie, not the test.
import { expect, type Page } from '@playwright/test'
import { randomUUID } from 'node:crypto'

export const DASH = 'http://127.0.0.1:18740'
export const UNGUARDED_PORT = 18741
export const OTHER = 'http://127.0.0.1:18750'
export const SOCKET = 'ws://127.0.0.1:18740/api/v1/ws'
const LOG = 'http://127.0.0.1:18760/log'
export const USER = 'tester'

function secret(name: string): string {
  const value = process.env[name]
  if (!value) throw new Error(`${name} is not set; playwright.config.ts generates it`)
  return value
}
export const PASSWORD = secret('TRADING_E2E_PASSWORD')
export const PIN = secret('TRADING_E2E_PIN')

export type Reply = { status: number; body: any }
export type Seen = {
  port: number
  method: string
  uri: string
  host: string
  origin: string | null
  secFetchSite: string | null
  sessionCookie: boolean
  status: number
}

/** Collects every console error and uncaught exception the page reports, to fail the test on. One kind is left out: the
 * browser's own "Failed to load resource" line for an API read the request rate turned away (429), because the
 * dashboard asks again after its Retry-After (hooks.tsx) and the test then checks what the page shows. On a fast PC
 * the tests ask faster than the 20 a second the API allows. */
export function watchForErrors(page: Page): string[] {
  const errors: string[] = []
  page.on('console', (m) => {
    if (m.type() !== 'error') return
    const rateLimited = /status of 429 \(Too Many Requests\)/.test(m.text()) && m.location().url.startsWith(`${DASH}/api/`)
    // The price socket's handshake is one more request under the same rate; the page opens it again a second later.
    const socketLimited = /^WebSocket connection to 'ws:\/\/127\.0\.0\.1:18740\/api\/v1\/ws' failed: .*Unexpected response code: 429$/.test(m.text())
    if (!rateLimited && !socketLimited) errors.push(m.text())
  })
  page.on('pageerror', (e) => errors.push(e.message))
  return errors
}

/** A fetch from inside the page. Only for answers the page is allowed to read (its own origin). A request turned away
 * by the API's request rate (20 a second) is sent again after its Retry-After, as the dashboard's own reads are: on a
 * fast PC the tests ask faster than that. */
export async function call(page: Page, method: string, url: string, body?: unknown): Promise<Reply> {
  return page.evaluate(
    async ({ method, url, body }) => {
      const send = () =>
        fetch(url, {
          method,
          credentials: 'include',
          headers: body === undefined ? {} : { 'Content-Type': 'application/json' },
          body: body === undefined ? undefined : JSON.stringify(body),
        })
      let r = await send()
      for (let tries = 1; r.status === 429 && tries <= 5; tries++) {
        const wait = Number(r.headers.get('Retry-After')) || 1
        // A long wait is a sign-in slow-down, which the caller wants to see.
        if (wait > 5) break
        await new Promise((done) => setTimeout(done, wait * 1000))
        r = await send()
      }
      const text = await r.text()
      let parsed: unknown = text
      try {
        parsed = JSON.parse(text)
      } catch {
        // not JSON; keep the text
      }
      return { status: r.status, body: parsed }
    },
    { method, url, body },
  )
}

/** Signs in with a request from the dashboard's own page, for the tests that aren't about the form. */
export async function signIn(page: Page): Promise<void> {
  await page.goto(`${DASH}/virtual`)
  const r = await call(page, 'POST', '/api/v1/auth/login', { username: USER, password: PASSWORD })
  expect(r.status).toBe(200)
}

/** Signs in through the sign-in page, as a person does. */
export async function signInWithForm(page: Page, password = PASSWORD): Promise<void> {
  const form = page.getByRole('form', { name: 'Sign in' })
  await form.getByLabel('Username').fill(USER)
  await form.getByLabel('Password').fill(password)
  await form.getByRole('button', { name: 'Sign in' }).click()
}

/**
 * What the service received for requests carrying this marker, read from the server's log. A browser hides the
 * answer to a refused cross-origin request from the page, so this is how the test sees the status.
 */
export async function seen(marker: string, expected = 1): Promise<Seen[]> {
  let found: Seen[] = []
  for (let i = 0; i < 40 && found.length < expected; i++) {
    if (i > 0) await new Promise((r) => setTimeout(r, 50))
    const log: Seen[] = await (await fetch(LOG)).json()
    found = log.filter((s) => s.uri.includes(`t=${marker}`))
  }
  return found
}

/** A POST from the page with text/plain, which keeps it a "simple" request that browsers send without asking first. */
export async function postFrom(page: Page, url: string): Promise<Seen[]> {
  const marker = randomUUID()
  await page.evaluate(async (url) => {
    await fetch(url, {
      method: 'POST',
      credentials: 'include',
      headers: { 'Content-Type': 'text/plain' },
      body: '{}',
    }).catch(() => undefined) // the page is not allowed to see the refusal
  }, `${url}?t=${marker}`)
  return seen(marker)
}

/** Opens the live-update socket from the page: its first message, or null if the handshake was refused. */
export async function openSocket(page: Page, marker: string): Promise<string | null> {
  return page.evaluate(
    (url) =>
      new Promise<string | null>((resolve) => {
        const ws = new WebSocket(url)
        ws.onmessage = (e) => {
          resolve(String(e.data))
          ws.close()
        }
        ws.onerror = () => resolve(null)
      }),
    `${SOCKET}?t=${marker}`,
  )
}
