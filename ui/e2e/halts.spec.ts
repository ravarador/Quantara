// Telegram and the halts in a real browser (Stage 5, B43 part 2; NOT-1; RISK-4). The service's real Telegram loop
// talks to a stand-in for the Bot API on 127.0.0.1:18770, and the tests type in "your chat" through 18760. Connecting
// your chat takes the PIN and the code your chat sends; /halt from that chat applies within a second and shows on
// every page; the header's Halt needs no PIN; resuming takes it. Each test leaves nothing halted and no chat.
import { expect, test, type Page } from '@playwright/test'
import { call, DASH, PIN, signIn, watchForErrors } from './helpers'

const CONTROL = 'http://127.0.0.1:18760'
// The token the stand-in Bot API answers for (crates/api/examples/e2e.rs), as alerts.spec.ts stores it.
const TOKEN = '123456789:AAH-d1zZ9x_EXAMPLE-only-for-e2e_000'
const BOT = '@QuantaraTestBot'
const ME = 4242

/** A message typed in your chat with the bot. */
async function says(text: string, chatId = ME): Promise<void> {
  const r = await fetch(`${CONTROL}/telegram/says`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ chatId, username: 'trader', text }),
  })
  expect(r.status).toBe(204)
}

async function sent(): Promise<{ chatId: number; text: string }[]> {
  return (await fetch(`${CONTROL}/telegram/sent`)).json()
}

/** Waits for a message from the bot to your chat containing `part`, sent after the first `after`. */
async function botSays(part: string, after: number): Promise<string> {
  let found = ''
  await expect
    .poll(async () => {
      found = (await sent()).slice(after).find((m) => m.chatId === ME && m.text.includes(part))?.text ?? ''
      return found !== ''
    }, { timeout: 10_000 })
    .toBe(true)
  return found
}

/** Nothing halted, no chat connected, and no event of ours waiting, whatever the test left. */
async function clean(page: Page): Promise<void> {
  const halts = await call(page, 'GET', '/api/v1/halts')
  expect(halts.status).toBe(200)
  for (const h of (halts.body as { halts: { scope: string }[] }).halts) {
    expect((await call(page, 'POST', '/api/v1/halts/resume', { scope: h.scope, pin: PIN })).status).toBe(200)
  }
  const gone = await call(page, 'DELETE', '/api/v1/telegram', { pin: PIN })
  expect([200, 404]).toContain(gone.status)
  const list = await call(page, 'GET', '/api/v1/alerts')
  for (const a of (list.body as { active: { alertId: string; kind: string; key: string }[] }).active) {
    if (a.kind === 'event' && a.key === 'security.telegram_chat') await call(page, 'POST', `/api/v1/alerts/${a.alertId}/ack`)
  }
}

/** The token stored, and the loop has heard the bot's name from Telegram. */
async function tokenStored(page: Page): Promise<void> {
  expect((await call(page, 'PUT', '/api/v1/secrets/telegram_bot_token', { value: TOKEN, pin: PIN })).status).toBe(200)
  await expect.poll(async () => (await call(page, 'GET', '/api/v1/telegram')).body.bot, { timeout: 10_000 }).toBe(BOT)
}

/** Your chat connected, as Settings does it: the PIN, then the code from your chat. */
async function chatConnected(page: Page): Promise<void> {
  await tokenStored(page)
  const c = await call(page, 'POST', '/api/v1/telegram/connect', { pin: PIN })
  expect(c.status).toBe(200)
  await says(`/start ${c.body.pairing.code}`)
  await expect.poll(async () => (await call(page, 'GET', '/api/v1/telegram')).body.chat?.name, { timeout: 10_000 }).toBe('@trader')
}

test.afterEach(async ({ page }) => {
  await clean(page)
})

test('connecting your chat takes the PIN and the code your chat sends, and the test message arrives', async ({ page }) => {
  await signIn(page)
  await clean(page)
  await tokenStored(page)
  const errors = watchForErrors(page)
  await page.goto(`${DASH}/paper/settings`)
  const card = page.getByTestId('telegram')
  await expect(card.getByTestId('telegram-state')).toHaveText(`No chat connected to ${BOT} yet, so alerts stay on the dashboard.`)
  await card.getByRole('button', { name: 'Connect your chat' }).click()
  const form = card.getByRole('form', { name: 'Connect a Telegram chat' })
  await form.getByLabel('Your PIN').fill(PIN)
  await form.getByRole('button', { name: 'Show the code' }).click()
  const pairing = card.getByTestId('telegram-pairing')
  const code = (await pairing.getByLabel('The code').textContent()) ?? ''
  expect(code).toMatch(/^[A-HJKMNP-Z2-9]{8}$/)
  await expect(pairing.getByRole('link')).toHaveAttribute('href', `https://t.me/QuantaraTestBot?start=${code}`)

  // Your chat sends it, as the link does in one tap.
  const before = (await sent()).length
  await says(`/start ${code}`)
  await expect(card.getByRole('status')).toHaveText('Connected to @trader. Alerts come to that chat now.', { timeout: 10_000 })
  await expect(card.getByTestId('telegram-state')).toContainText('Alerts go to @trader, connected')
  const hello = await botSays('Connected.', before)
  expect(hello).toContain('/status')

  await card.getByRole('button', { name: 'Send a test' }).click()
  await expect(card.getByRole('status')).toHaveText('Sent. It should be in your chat now.')
  await botSays('A test from the trading service: alerts reach this chat.', before)
  expect(await page.content()).not.toContain(PIN)
  expect(errors).toEqual([])
})

test('/halt from your chat applies within a second, shows on every page, closes the entries gate, and the PIN resumes', async ({ page }) => {
  await signIn(page)
  await clean(page)
  await chatConnected(page)
  const errors = watchForErrors(page)
  await page.goto(`${DASH}/paper/journal`)
  await expect(page.getByTestId('halt-banner')).toHaveCount(0)

  const before = (await sent()).length
  const typed = Date.now()
  await says('/halt')
  await expect
    .poll(async () => (await call(page, 'GET', '/api/v1/halts')).body.environments.every((e: { halted: boolean }) => e.halted), {
      timeout: 1_000,
      intervals: [20],
    })
    .toBe(true)
  const took = Date.now() - typed
  console.log(`/halt to halted on the API: ${took} ms`)
  const reply = await botSays('Halted every environment', before)
  expect(reply).toContain('Resume from the dashboard with your PIN')

  // The banner, on this page and every other environment's, within the header's poll.
  const banner = page.getByTestId('halt-banner')
  await expect(banner).toContainText('Every environment is halted with /halt on Telegram since', { timeout: 10_000 })
  await page.getByRole('navigation', { name: 'Environment' }).getByRole('link', { name: 'Live' }).click()
  await expect(banner).toContainText('Every environment is halted')
  await page.goto(`${DASH}/virtual/health`)
  await expect(page.getByTestId('gate-entries')).toContainText('Halted, with every environment, with /halt on Telegram: resume with your PIN')

  // /status from the chat says so too, with no account code and no amount.
  const s0 = (await sent()).length
  await says('/status')
  const status = await botSays('Checks down:', s0)
  expect(status).toContain('Virtual: halted, with every environment, with /halt on Telegram')
  expect(status).not.toMatch(/\$|DU\d|U\d{5}/)

  // Only the dashboard resumes, with the PIN.
  await banner.getByRole('button', { name: 'Resume with your PIN' }).click()
  const form = banner.getByRole('form', { name: 'Resume every environment' })
  await form.getByLabel('Your PIN').fill(PIN)
  await form.getByRole('button', { name: 'Resume every environment' }).click()
  await expect(banner).toHaveCount(0)
  await expect(page.getByTestId('gate-entries')).not.toContainText('Halted', { timeout: 10_000 })
  expect(errors).toEqual([])
})

test('the header’s Halt needs no PIN, halts one environment alone, and fits a phone', async ({ page }) => {
  await signIn(page)
  await clean(page)
  const errors = watchForErrors(page)
  await page.setViewportSize({ width: 390, height: 844 })
  await page.goto(`${DASH}/live`)
  await page.getByRole('button', { name: 'Halt' }).click()
  const panel = page.getByRole('group', { name: 'Halt new entries' })
  await expect(panel).toContainText('No PIN needed; resuming takes your PIN.')
  const sideways = () => page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth)
  expect(await sideways()).toBe(0)
  await panel.getByLabel('Why (optional)').fill('Checking the open orders')
  await panel.getByRole('button', { name: 'Halt Live' }).click()
  const banner = page.getByTestId('halt-banner')
  await expect(banner).toContainText('Live is halted from the dashboard since')
  await expect(banner).toContainText('“Checking the open orders”')
  expect(await sideways()).toBe(0)
  const halts = await call(page, 'GET', '/api/v1/halts')
  expect(halts.body.environments).toEqual([
    { env: 'virtual', halted: false, by: null },
    { env: 'paper', halted: false, by: null },
    { env: 'live', halted: true, by: 'live' },
  ])
  // Paper isn't halted, so its pages show no banner.
  await page.getByRole('navigation', { name: 'Environment' }).getByRole('link', { name: 'Paper' }).click()
  await expect(page).toHaveURL(`${DASH}/paper/`)
  await expect(banner).toHaveCount(0)
  expect(errors).toEqual([])
})
