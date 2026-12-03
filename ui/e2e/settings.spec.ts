// The Settings page in a real browser (Stage 5, B42; Doc 7, 7.7): a lowering applies at once and shows on the audit
// page, a Live raise asks to confirm and for the PIN and then waits with its countdown, and the waiting change can be
// cancelled.
import { expect, test, type Page } from '@playwright/test'
import { DASH, PIN, signIn } from './helpers'

function row(page: Page, key: string) {
  return page.getByTestId(`limit-${key}`)
}

/** The value in effect, as the page shows it. */
async function inEffect(page: Page, key: string): Promise<string> {
  return (await row(page, key).locator('td').first().textContent()) ?? ''
}

test('lowering a Paper limit applies at once, and its audit row says what changed', async ({ page }) => {
  await signIn(page)
  await page.goto(`${DASH}/paper/settings`)
  await expect(page.getByRole('heading', { level: 1, name: 'Paper settings' })).toBeVisible()
  const was = Number(await inEffect(page, 'maxOpenPositions'))
  await row(page, 'maxOpenPositions').getByRole('textbox').fill(String(was - 1))
  await expect(row(page, 'maxOpenPositions')).toContainText('Lowers risk: applies now')
  await expect(page.getByLabel('Your PIN')).toHaveCount(0)
  await page.getByRole('button', { name: 'Save changes' }).click()
  await expect(page.getByRole('status')).toHaveText('Saved. It applies now.')
  await expect(row(page, 'maxOpenPositions').locator('td').first()).toHaveText(String(was - 1))
  await page.getByRole('navigation', { name: 'Pages' }).getByRole('link', { name: 'Audit' }).click()
  const newest = page.locator('[data-testid^="audit-row-"]').first()
  await expect(newest).toContainText('LIMITS_CHANGED')
  await expect(newest).toContainText(`"maxOpenPositions":{"from":${was},"to":${was - 1}}`)
})

test('a Live raise asks to confirm and for the PIN, then waits 15 minutes with its countdown, and can be cancelled', async ({ page }) => {
  await signIn(page)
  await page.goto(`${DASH}/live/settings`)
  await expect(page.getByRole('heading', { level: 1, name: 'Live settings' })).toBeVisible()
  await expect(page.getByTestId('live-banner')).toBeVisible()
  const was = Number(await inEffect(page, 'maxTradesPerDay'))
  await row(page, 'maxTradesPerDay').getByRole('textbox').fill(String(was + 5))
  await expect(page.getByTestId('limits-summary')).toHaveText('1 change: 1 raises risk, needs your PIN and waits 15 min 5 s.')
  const save = page.getByRole('button', { name: 'Save changes' })
  await expect(save).toBeDisabled()
  await page.getByLabel('Your PIN').fill(PIN)
  await save.click()
  const confirm = page.getByRole('alertdialog', { name: 'Confirm the Live change' })
  await expect(confirm).toContainText('Live trades real money at IBKR')
  await confirm.getByRole('button', { name: 'Yes, change Live’s limits' }).click()
  await expect(page.getByRole('status')).toContainText('The raises apply at')
  const waiting = page.getByTestId('pending')
  await expect(waiting).toContainText(/\(in 1[45] min \d+ s\)/)
  await expect(waiting).toContainText(`Max entries a day: ${was} → ${was + 5}`)
  expect(await inEffect(page, 'maxTradesPerDay')).toBe(String(was))
  await waiting.getByRole('button', { name: 'Cancel the waiting change' }).click()
  await expect(page.getByRole('status')).toHaveText('Cancelled the waiting change. The limits in effect stay as they are.')
  await expect(page.getByTestId('pending')).toHaveCount(0)
  expect(await inEffect(page, 'maxTradesPerDay')).toBe(String(was))
})

test('a Virtual raise applies at once without the PIN', async ({ page }) => {
  await signIn(page)
  await page.goto(`${DASH}/virtual/settings`)
  const was = Number(await inEffect(page, 'maxTradesPerDay'))
  await row(page, 'maxTradesPerDay').getByRole('textbox').fill(String(was + 1))
  await expect(page.getByLabel('Your PIN')).toHaveCount(0)
  await page.getByRole('button', { name: 'Save changes' }).click()
  await expect(page.getByRole('status')).toHaveText('Saved. It applies now.')
  await expect(row(page, 'maxTradesPerDay').locator('td').first()).toHaveText(String(was + 1))
})

test('the cash plan amount is set for Paper with the PIN, shows on the audit page, and Virtual has none', async ({ page }) => {
  await signIn(page)
  await page.goto(`${DASH}/paper/settings`)
  const card = page.getByRole('region', { name: 'Cash plan' })
  await expect(card.getByTestId('cash-plan-state')).toBeVisible()
  await card.getByRole('button', { name: 'Change the amount' }).click()
  await card.getByLabel('USD to hold before the open').fill('30000')
  await card.getByLabel('Your PIN').fill(PIN)
  await card.getByRole('button', { name: 'Save' }).click()
  await expect(card.getByRole('status')).toHaveText('Saved. The account aims to hold USD 30,000 before the open.')
  await page.reload()
  await expect(page.getByRole('region', { name: 'Cash plan' }).getByTestId('cash-plan-state')).toHaveText(
    'The account aims to hold USD 30,000 before the open.',
  )
  await page.getByRole('navigation', { name: 'Pages' }).getByRole('link', { name: 'Audit' }).click()
  const newest = page.locator('[data-testid^="audit-row-"]').first()
  await expect(newest).toContainText('CASH_PLAN_CHANGED')
  await expect(newest).toContainText('"usdAmount":"30000"')
  // Put back as it was, so the other tests see Paper's cash plan off.
  await page.goto(`${DASH}/paper/settings`)
  const again = page.getByRole('region', { name: 'Cash plan' })
  await again.getByRole('button', { name: 'Change the amount' }).click()
  await again.getByLabel('USD to hold before the open').fill('0')
  await again.getByLabel('Your PIN').fill(PIN)
  await again.getByRole('button', { name: 'Save' }).click()
  await expect(again.getByRole('status')).toHaveText('Saved. The cash plan is off.')
  await page.goto(`${DASH}/virtual/settings`)
  await expect(page.getByRole('heading', { level: 1, name: 'Virtual settings' })).toBeVisible()
  await expect(page.getByRole('region', { name: 'Cash plan' })).toHaveCount(0)
})

test('the simulator settings are saved with the PIN as a new version, the calibration report starts from them, and the defaults are sim-1 again', async ({ page }) => {
  await signIn(page)
  await page.goto(`${DASH}/virtual/settings`)
  const card = page.getByRole('region', { name: 'Simulator' })
  await expect(card.getByTestId('simulator-version')).toHaveText('Version sim-1: the built-in defaults.')
  await card.getByRole('button', { name: 'Change the settings' }).click()
  await card.getByRole('button', { name: 'Fill from the top of the book' }).click()
  await card.getByLabel('Order arrival (ms)').fill('120')
  await expect(card.getByTestId('simulator-warning')).toContainText('its count of 10 starts again')
  await card.getByLabel('Your PIN').fill(PIN)
  await card.getByRole('button', { name: 'Save' }).click()
  await expect(card.getByRole('status')).toContainText(/^Saved as version sim-[0-9a-f]{8}\./)
  const version = ((await card.getByTestId('simulator-version').textContent()) ?? '').match(/sim-[0-9a-f]{8}/)?.[0] ?? ''
  expect(version).not.toBe('')
  await page.reload()
  await expect(page.getByRole('region', { name: 'Simulator' }).getByTestId('sim-arrivalMs')).toContainText('120')

  // Paper's calibration report: the version in force is the new one, and its arrival_ms starts from 120.
  await page.goto(`${DASH}/paper/calibration`)
  await expect(page.getByTestId('week')).toContainText(`Simulator version in force: ${version}.`)
  await expect(page.getByTestId('tuning-arrival_ms').locator('td').first()).toHaveText('120 ms')

  await page.getByRole('navigation', { name: 'Pages' }).getByRole('link', { name: 'Audit' }).click()
  const newest = page.locator('[data-testid^="audit-row-"]').first()
  await expect(newest).toContainText('SIM_SETTINGS_CHANGED')
  await expect(newest).toContainText('"arrivalMs":120')

  // Back to the built-in defaults: sim-1 again, so the other tests see the report as it was.
  await page.goto(`${DASH}/virtual/settings`)
  const again = page.getByRole('region', { name: 'Simulator' })
  await again.getByRole('button', { name: 'Change the settings' }).click()
  await again.getByRole('button', { name: 'Built-in defaults' }).click()
  await again.getByLabel('Your PIN').fill(PIN)
  await again.getByRole('button', { name: 'Save' }).click()
  await expect(again.getByTestId('simulator-version')).toHaveText('Version sim-1: the built-in defaults.')
  await page.goto(`${DASH}/paper/settings`)
  await expect(page.getByRole('heading', { level: 1, name: 'Paper settings' })).toBeVisible()
  await expect(page.getByRole('region', { name: 'Simulator' })).toHaveCount(0)
})
