// The watches from outside the PC in a real browser (Stage 5, B43 part 3; NOT-2; Doc 10, 10.9; Doc 11, 11.10). The
// service's real heartbeat pings a stand-in for healthchecks.io on 127.0.0.1:18780 once the ping URL is stored, and
// its real backup watch reads a status file the tests write through 18760. The health page shows both; a check
// healthchecks.io doesn't know warns the dashboard, and a copy that keeps failing raises the backup alert until a
// copy works again (Doc 11's check 9). Each test leaves no URL stored, pings answered and the copy working.
import { expect, test, type Page } from '@playwright/test'
import { call, DASH, PIN, signIn, watchForErrors } from './helpers'

const CONTROL = 'http://127.0.0.1:18760'
// Shaped like a real ping URL, and only ever used here. The uuid is the secret part.
const UUID = '0e2e0e2e-5f1c-4c2e-9e2e-000000000b43'
const URL = `https://hc-ping.com/${UUID}`

type Pinged = { path: string; body: string }

async function pings(): Promise<Pinged[]> {
  return (await fetch(`${CONTROL}/healthchecks/pings`)).json()
}

async function healthchecksAnswers(code: number): Promise<void> {
  const r = await fetch(`${CONTROL}/healthchecks/answer`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ code }),
  })
  expect(r.status).toBe(204)
}

/** The scheduled copy finished `minutesAgo`, as it writes its status file. */
async function copyFinished(minutesAgo: number, ok: boolean, errors: string[] = []): Promise<void> {
  const r = await fetch(`${CONTROL}/backup/status`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ minutesAgo, ok, errors }),
  })
  expect(r.status).toBe(204)
}

function needsYou(page: Page) {
  return page.getByRole('list', { name: 'Alerts that need you' }).getByRole('listitem')
}

/** No ping URL, pings counted, a copy that works, and no event of ours waiting. */
async function clean(page: Page): Promise<void> {
  await healthchecksAnswers(200)
  await copyFinished(0, true)
  const gone = await call(page, 'DELETE', '/api/v1/secrets/healthchecks_ping_url', { pin: PIN })
  expect([200, 404]).toContain(gone.status)
  const list = await call(page, 'GET', '/api/v1/alerts')
  for (const a of (list.body as { active: { alertId: string; kind: string; key: string }[] }).active) {
    if (a.kind === 'event' && a.key === 'security.secret') await call(page, 'POST', `/api/v1/alerts/${a.alertId}/ack`)
  }
}

test.beforeEach(async ({ page }) => {
  await signIn(page)
  await clean(page)
})

test.afterEach(async ({ page }) => {
  await clean(page)
})

test('storing the ping URL starts the heartbeat, the health page shows it, and the URL never comes back', async ({ page }) => {
  const errors = watchForErrors(page)
  const bodies: string[] = []
  page.on('response', async (r) => {
    if (r.url().startsWith(`${DASH}/api/`)) bodies.push(await r.text().catch(() => ''))
  })
  await page.goto(`${DASH}/virtual/health`)
  const heartbeat = page.getByTestId('watch-heartbeat')
  await expect(heartbeat).toContainText('Not set up')
  await expect(heartbeat).toContainText('Nothing emails you if the service stops.')
  await heartbeat.getByRole('link', { name: 'Settings' }).click()
  await expect(page).toHaveURL(`${DASH}/virtual/settings`)

  const before = (await pings()).length
  const item = page.getByTestId('secret-healthchecks_ping_url')
  await item.getByRole('button', { name: 'Store' }).click()
  const form = item.getByRole('form')
  await form.getByLabel(/ping URL$/).fill(URL)
  await form.getByLabel('Your PIN').fill(PIN)
  await form.getByRole('button', { name: 'Store it' }).click()
  await expect(item.getByRole('status')).toContainText('Stored.')

  // Storing it pings at once, at the URL's own path, saying the service runs.
  await expect.poll(async () => (await pings()).slice(before), { timeout: 5_000 }).toContainEqual({
    path: `/${UUID}`,
    body: expect.stringMatching(/^e2e \d+\.\d+\.\d+ is running$/),
  })
  await page.getByRole('navigation', { name: 'Pages' }).getByRole('link', { name: 'Health' }).click()
  await expect(heartbeat.locator('.state')).toHaveText('Pinging', { timeout: 7_000 })
  await expect(heartbeat).toContainText(/Last ping \d{4}-\d\d-\d\d \d\d:\d\d:\d\d\./)
  await expect(heartbeat.locator('.state')).toHaveClass(/state-healthy/)

  expect(await page.content()).not.toContain(UUID)
  expect(bodies.length).toBeGreaterThan(3)
  expect(bodies.filter((b) => b.includes(UUID))).toEqual([])
  expect(errors).toEqual([])
})

test('a check healthchecks.io doesn’t know warns the dashboard at once, and a counted ping clears it', async ({ page }) => {
  await healthchecksAnswers(404)
  expect((await call(page, 'PUT', '/api/v1/secrets/healthchecks_ping_url', { value: URL, pin: PIN })).status).toBe(200)
  await page.goto(`${DASH}/virtual/health`)
  const heartbeat = page.getByTestId('watch-heartbeat')
  await expect(heartbeat.locator('.state')).toHaveText('Not taken', { timeout: 7_000 })
  await expect(heartbeat).toContainText("healthchecks.io doesn't know this check (404)")

  await page.getByRole('navigation', { name: 'Pages' }).getByRole('link', { name: /^Alerts/ }).click()
  const warning = needsYou(page).filter({ hasText: "healthchecks.io isn't taking the heartbeat" })
  await expect(warning).toHaveCount(1, { timeout: 10_000 })
  await expect(warning).toContainText('Warning')
  expect(await warning.textContent()).not.toContain(UUID)

  // healthchecks.io counts pings again; storing the URL again pings at once, and the warning goes.
  await healthchecksAnswers(200)
  expect((await call(page, 'PUT', '/api/v1/secrets/healthchecks_ping_url', { value: URL, pin: PIN })).status).toBe(200)
  await expect(warning).toHaveCount(0, { timeout: 15_000 })
})

test('check 9: a copy off the PC that keeps failing raises the backup alert, and a copy that works clears it', async ({ page }) => {
  // Each step waits for the service's read of the file (every second here) and then the page's next ask (every 5 s).
  test.setTimeout(60_000)
  await page.goto(`${DASH}/virtual/health`)
  // The backups on the PC, as the monitor reads msdb, are running.
  const backups = page.getByTestId('watch-backups')
  await expect(backups.locator('.state')).toHaveText('Running', { timeout: 7_000 })
  await expect(backups).toContainText('Last full backup 5 h ago, last log backup 6 min ago. The backup key expires on 2036-12-31.')
  const backup = page.getByTestId('watch-backup')
  await expect(backup.locator('.state')).toHaveText('Working', { timeout: 7_000 })
  await expect(backup).toContainText('2 files copied.')

  // One failed copy shows, but isn't the alert yet.
  const errors = ["E:\\TradingBackup isn't there"]
  await copyFinished(0, false, errors)
  await expect(backup.locator('.state')).toHaveText('Failed last time', { timeout: 7_000 })
  await expect(backup).toContainText('The alert comes if it keeps failing for 10 minutes.')
  await copyFinished(0, true)
  await expect(backup.locator('.state')).toHaveText('Working', { timeout: 7_000 })

  // The backup folder on the drive was renamed, and the copies have failed since a run 11 minutes ago.
  await copyFinished(11, false, errors)
  const message = "The backup copy off the PC has failed for 11 min: E:\\TradingBackup isn't there"
  await expect(backup.locator('.state')).toHaveText('Needs you', { timeout: 7_000 })
  await expect(backup.locator('.state')).toHaveClass(/state-down/)
  await expect(backup).toContainText(message)

  await page.getByRole('navigation', { name: 'Pages' }).getByRole('link', { name: /^Alerts/ }).click()
  const alert = needsYou(page).filter({ hasText: message })
  await expect(alert).toHaveCount(1, { timeout: 10_000 })
  await expect(alert).toContainText('Warning')

  // The folder's name is put back and the next copy works: the alert clears on its own.
  await copyFinished(0, true)
  await expect(alert).toHaveCount(0, { timeout: 15_000 })
  await page.getByRole('navigation', { name: 'Pages' }).getByRole('link', { name: 'Health' }).click()
  await expect(backup.locator('.state')).toHaveText('Working', { timeout: 7_000 })
})
