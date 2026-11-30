// Live arming in a real browser (Stage 5, B44; ENV-5; criterion 9): Live starts disarmed and its entries gate is
// closed; arming takes ARM LIVE typed exactly and the PIN, and opens the gate until 5:00 PM in New York; disarming
// takes one click and no PIN; the audit log keeps both. Each test leaves Live disarmed.
import { expect, test, type Page } from '@playwright/test'
import { call, DASH, PIN, signIn, watchForErrors } from './helpers'

async function disarm(page: Page): Promise<void> {
  expect((await call(page, 'POST', '/api/v1/env/live/disarm')).status).toBe(200)
}

async function liveGate(page: Page): Promise<{ open: boolean; reasons: string[] }> {
  const s = await call(page, 'GET', '/api/v1/status')
  expect(s.status).toBe(200)
  return s.body.environments.find((g: { env: string }) => g.env === 'live').entries
}

test.afterEach(async ({ page }) => {
  await disarm(page)
})

test('arming Live takes ARM LIVE and the PIN, and disarming takes one click', async ({ page }) => {
  await signIn(page)
  const errors = watchForErrors(page)
  await disarm(page)
  await page.goto(`${DASH}/live`)
  const banner = page.getByTestId('arming')
  await expect(banner).toContainText("Live is disarmed: it can't open positions. Stops and exits still work.")
  expect((await liveGate(page)).reasons).toContain("Live isn't armed: arm it with your PIN and ARM LIVE")

  await banner.getByRole('button', { name: 'Arm Live…' }).click()
  const form = page.getByRole('form', { name: 'Arm Live' })
  await form.getByLabel('Your PIN').fill(PIN)
  await form.getByLabel('Type ARM LIVE').fill('arm live')
  await expect(form.getByRole('button', { name: 'Arm Live' })).toBeDisabled()
  await expect(form).toContainText('Type ARM LIVE exactly, in capitals.')
  await form.getByLabel('Type ARM LIVE').fill('ARM LIVE')
  await form.getByRole('button', { name: 'Arm Live' }).click()
  await expect(banner).toContainText('Live is armed until 5:00 PM in New York')
  await expect(banner).toContainText('Armed by tester')
  expect((await liveGate(page)).reasons).not.toContain("Live isn't armed: arm it with your PIN and ARM LIVE")

  // Every Live page shows it, and Paper's never does.
  await page.goto(`${DASH}/live/journal`)
  await expect(banner).toContainText('Live is armed')
  await page.goto(`${DASH}/paper`)
  await expect(page.getByRole('button', { name: 'Halt' })).toBeVisible()
  await expect(banner).toHaveCount(0)

  await page.goto(`${DASH}/live`)
  await banner.getByRole('button', { name: 'Disarm Live' }).click()
  await expect(banner).toContainText('Live is disarmed')
  expect((await liveGate(page)).reasons).toContain("Live isn't armed: arm it with your PIN and ARM LIVE")

  const audit = await call(page, 'GET', '/api/v1/audit?limit=20')
  expect(audit.status).toBe(200)
  const actions = (audit.body.rows as { action: string }[]).map((r) => r.action)
  expect(actions.slice(0, 2)).toEqual(['LIVE_DISARMED', 'LIVE_ARMED'])
  expect(errors).toEqual([])
})

test('a wrong PIN arms nothing', async ({ page }) => {
  await signIn(page)
  await page.goto(`${DASH}/live`)
  const banner = page.getByTestId('arming')
  await banner.getByRole('button', { name: 'Arm Live…' }).click()
  const form = page.getByRole('form', { name: 'Arm Live' })
  await form.getByLabel('Type ARM LIVE').fill('ARM LIVE')
  await form.getByLabel('Your PIN').fill(PIN === '000000' ? '111111' : '000000')
  await form.getByRole('button', { name: 'Arm Live' }).click()
  await expect(banner.getByRole('alert')).toContainText('Wrong PIN.')
  await expect(form.getByLabel('Your PIN')).toHaveValue('')
  expect((await call(page, 'GET', '/api/v1/env/live/arming')).body.armed).toBe(false)
})
