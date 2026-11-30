// Alerts and secrets in a real browser (Stage 5, B43 part 1; Doc 10, 10.3 and 10.9). Paper's Gateway being down is an
// alert, which the header counts on every page. Storing the Telegram token from Settings takes the PIN, the API never
// sends it back, and it raises a security alert you acknowledge. Removing it asks first. Both pages fit a phone.
import { expect, test, type Page } from '@playwright/test'
import { call, DASH, PIN, signIn, watchForErrors } from './helpers'

// Shaped like BotFather's, and only ever used here.
const TOKEN = '123456789:AAH-d1zZ9x_EXAMPLE-only-for-e2e_000'

function needsYou(page: Page) {
  return page.getByRole('list', { name: 'Alerts that need you' }).getByRole('listitem')
}

function alertsLink(page: Page) {
  return page.getByRole('navigation', { name: 'Pages' }).getByRole('link', { name: /^Alerts/ })
}

/**
 * Acknowledges every event that still needs you. The server lives for the whole run, and check.ps1 runs these tests in
 * Chrome and then in Edge against it, so an event the first browser's tests left (the removal test stores the token
 * through the API, which raises one) would still be on the list in the second.
 */
async function acknowledgeEvents(page: Page): Promise<void> {
  const list = await call(page, 'GET', '/api/v1/alerts')
  expect(list.status).toBe(200)
  const { active } = list.body as { active: { alertId: string; kind: string }[] }
  for (const a of active.filter((x) => x.kind === 'event')) {
    expect((await call(page, 'POST', `/api/v1/alerts/${a.alertId}/ack`)).status).toBe(200)
  }
}

/** Every answer the API gave this page, as text, to check none of them holds the token. */
function answers(page: Page): string[] {
  const bodies: string[] = []
  page.on('response', async (r) => {
    if (r.url().startsWith(`${DASH}/api/`)) bodies.push(await r.text().catch(() => ''))
  })
  return bodies
}

test('Paper’s Gateway being down is an alert, counted in the header on every page', async ({ page }) => {
  await signIn(page)
  const errors = watchForErrors(page)
  await page.goto(`${DASH}/virtual/health`)
  // The alert loop looks at the health board every 5 s, and the header asks every 5 s.
  const count = page.getByTestId('alert-count')
  await expect(count).toBeVisible({ timeout: 15_000 })
  await expect(count).toHaveClass(/count-critical/)
  await expect(alertsLink(page)).toHaveAccessibleName(/^Alerts ?, \d+ needs? you$/)
  await alertsLink(page).click()
  await expect(page.getByRole('heading', { level: 1, name: 'Alerts' })).toBeVisible()
  await expect(page).toHaveTitle('VIRTUAL · Alerts · Trading')
  const gateway = needsYou(page).filter({ hasText: 'Gateway (Paper) is down' })
  await expect(gateway).toHaveCount(1)
  await expect(gateway).toContainText('Critical')
  await expect(gateway.locator('.env-tag')).toHaveText('Paper')
  await expect(gateway).toContainText('Gateway (Paper) is down: no IB Gateway in the browser tests')
  // A condition clears by itself once the Gateway is back, so there is nothing to acknowledge.
  await expect(gateway.getByRole('button')).toHaveCount(0)
  // The count is on the other environments' pages too.
  await page.getByRole('navigation', { name: 'Environment' }).getByRole('link', { name: 'Live' }).click()
  await expect(page).toHaveURL(`${DASH}/live/alerts`)
  await expect(page.getByTestId('alert-count')).toBeVisible()
  expect(errors).toEqual([])
})

test('storing the Telegram token takes the PIN, never comes back, and raises a security alert to acknowledge', async ({ page }) => {
  await signIn(page)
  // Start from nothing stored and no event waiting, whatever the tests before this one left.
  await call(page, 'DELETE', '/api/v1/secrets/telegram_bot_token', { pin: PIN })
  await acknowledgeEvents(page)
  const errors = watchForErrors(page)
  const bodies = answers(page)
  await page.goto(`${DASH}/paper/settings`)
  const item = page.getByTestId('secret-telegram_bot_token')
  await expect(item).toContainText('Not stored')
  await item.getByRole('button', { name: 'Store' }).click()
  const form = page.getByRole('form', { name: 'Store the Telegram bot token' })
  const value = form.getByLabel(/^The Telegram bot token/)
  await expect(value).toHaveAttribute('type', 'password')

  // A value with a space is refused before the PIN is even checked, with the reason by the box.
  await value.fill('not a token')
  await form.getByLabel('Your PIN').fill(PIN)
  await form.getByRole('button', { name: 'Store it' }).click()
  await expect(value).toHaveAttribute('aria-invalid', 'true')
  await expect(form).toContainText("It can't contain spaces or line breaks.")

  // A wrong PIN is refused too.
  await value.fill(TOKEN)
  await form.getByLabel('Your PIN').fill('000000')
  await form.getByRole('button', { name: 'Store it' }).click()
  await expect(item.getByRole('alert')).toHaveText('Wrong PIN. Five wrong PINs in a row lock PIN actions for 15 minutes.')
  await expect(form.getByLabel('Your PIN')).toHaveValue('')

  await form.getByLabel('Your PIN').fill(PIN)
  await form.getByRole('button', { name: 'Store it' }).click()
  await expect(item.getByRole('status')).toHaveText('Stored. The Telegram bot token is never shown again; you can replace or remove it.')
  await expect(item).toContainText(/Stored \d{4}-\d\d-\d\d \d\d:\d\d:\d\d/)
  await expect(page.getByRole('form', { name: /Telegram/ })).toHaveCount(0)

  // After a reload the page knows only that it is stored, and when.
  await page.reload()
  await expect(page.getByTestId('secret-telegram_bot_token')).toContainText(/Stored \d{4}-/)
  await expect(page.getByTestId('secret-telegram_bot_token').getByRole('button', { name: 'Replace' })).toBeVisible()
  expect(await page.content()).not.toContain(TOKEN)

  // The change is a security alert, which waits for you.
  await alertsLink(page).click()
  const stored = needsYou(page).filter({ hasText: 'The Telegram bot token was stored from Settings.' })
  await expect(stored).toHaveCount(1)
  await expect(stored).toContainText('Warning')
  await stored.getByRole('button', { name: 'Acknowledge' }).click()
  await expect(stored).toHaveCount(0)
  const row = page.locator('[data-testid^="history-"]').filter({ hasText: 'The Telegram bot token was stored from Settings.' }).first()
  await expect(row).toContainText(/Acknowledged \d{4}-/)

  // And the audit log has the change, by name only.
  await page.getByRole('navigation', { name: 'Pages' }).getByRole('link', { name: 'Audit' }).click()
  const newest = page.locator('[data-testid^="audit-row-"]').first()
  await expect(newest).toContainText('SECRET_STORED')
  await expect(newest).toContainText('"name":"telegram_bot_token"')

  expect(bodies.length).toBeGreaterThan(5)
  expect(bodies.filter((b) => b.includes(TOKEN))).toEqual([])
  // The browser logs each refusal it was shown, and there were exactly two: the value with a space, the wrong PIN.
  expect(errors).toEqual([
    'Failed to load resource: the server responded with a status of 422 (Unprocessable Entity)',
    'Failed to load resource: the server responded with a status of 403 (Forbidden)',
  ])
})

test('removing the token asks first, takes the PIN and says what stops working', async ({ page }) => {
  await signIn(page)
  const errors = watchForErrors(page)
  const put = await call(page, 'PUT', '/api/v1/secrets/telegram_bot_token', { value: TOKEN, pin: PIN })
  expect(put.status).toBe(200)
  await page.goto(`${DASH}/live/settings`)
  const item = page.getByTestId('secret-telegram_bot_token')
  // Doc 11's check 1 reads this line after a restart of the service, then of Windows.
  await expect(item).toContainText('The service can read it.')
  await item.getByRole('button', { name: 'Remove' }).click()
  const confirm = page.getByRole('form', { name: 'Remove the Telegram bot token' })
  await expect(confirm).toContainText('Alerts stay on the dashboard, and /status and /halt stop answering.')
  const yes = confirm.getByRole('button', { name: 'Yes, remove it' })
  await expect(yes).toBeDisabled()
  await confirm.getByLabel('Your PIN').fill(PIN)
  await yes.click()
  await expect(item.getByRole('status')).toHaveText('Removed the Telegram bot token.')
  await expect(item).toContainText('Not stored')
  await page.getByRole('navigation', { name: 'Pages' }).getByRole('link', { name: 'Audit' }).click()
  await expect(page.locator('[data-testid^="audit-row-"]').first()).toContainText('SECRET_REMOVED')
  expect(errors).toEqual([])
})

test('the alerts and the secrets fit a phone’s width', async ({ page }) => {
  await signIn(page)
  const errors = watchForErrors(page)
  await page.setViewportSize({ width: 390, height: 844 })
  await page.goto(`${DASH}/paper/alerts`)
  await expect(needsYou(page).filter({ hasText: 'Gateway (Paper) is down' })).toHaveCount(1, { timeout: 15_000 })
  await expect(page.getByTestId('alert-count')).toBeVisible()
  const sideways = () => page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth)
  expect(await sideways()).toBeLessThanOrEqual(0)
  // Each alert of the history stacks, so what happened reads across the width, not one word to a line.
  const message = page.locator('[data-testid^="history-"]').filter({ hasText: 'Gateway (Paper) is down' }).first().locator('td').nth(3)
  const width = (await message.boundingBox())!.width
  expect(width).toBeGreaterThan(250)
  await page.goto(`${DASH}/paper/settings`)
  const item = page.getByTestId('secret-healthchecks_ping_url')
  await item.getByRole('button', { name: /^(Store|Replace)$/ }).click()
  const form = item.getByRole('form')
  await expect(form.getByLabel('Your PIN')).toBeVisible()
  // The boxes and the buttons stay inside the screen.
  for (const control of [form.getByLabel('Your PIN'), form.getByLabel(/ping URL$/), form.getByRole('button', { name: /it$/ })]) {
    const box = (await control.boundingBox())!
    expect(box.x + box.width).toBeLessThanOrEqual(390)
  }
  expect(await sideways()).toBeLessThanOrEqual(0)
  expect(errors).toEqual([])
})
