// The scanner screen in a real browser (Stage 5, B52; UNI-4): the morning's list waits for you, an approved suggestion
// becomes an approval on the stocks page with its audit row, a rejected one is never watched, and the page draws
// under the Content-Security-Policy with no console error.
import { expect, test } from '@playwright/test'
import { call, DASH, signIn, watchForErrors } from './helpers'

// One server serves every browser in a run (check.ps1 runs Chrome, then Edge), so each test leaves the list as it
// found it: both suggestions waiting, and nothing approved from them.
const CONTROL = 'http://127.0.0.1:18760'

async function resetScanner(): Promise<void> {
  const r = await fetch(`${CONTROL}/scanner/reset`, { method: 'POST' })
  expect(r.status).toBe(204)
}

test.afterEach(async () => {
  await resetScanner()
})

test('the morning’s list waits for your approval, and only what you approve is watched', async ({ page }) => {
  await signIn(page)
  const errors = watchForErrors(page)
  await page.goto(`${DASH}/virtual/scanner`)
  await expect(page.getByRole('heading', { level: 1, name: 'Virtual scanner' })).toBeVisible()
  const rows = page.getByTestId('suggestion')
  await expect(rows).toHaveCount(2)
  await expect(rows.nth(0)).toContainText('NVDA')
  await expect(rows.nth(0)).toContainText('Waiting for you')
  const before = await call(page, 'GET', '/api/v1/env/virtual/universe')
  expect(before.body.entries.some((e: { stock: { symbol: string } }) => e.stock.symbol === 'NVDA')).toBe(false)

  // NVDA for today, monitored and traded; SHOP rejected.
  await rows.nth(0).getByRole('button', { name: /^Approve for / }).click()
  await expect(rows.nth(0)).toContainText('Approved for the day')
  await rows.nth(1).getByRole('button', { name: 'Reject' }).click()
  await expect(rows.nth(1)).toContainText('Rejected')
  await expect(page.getByTestId('universe')).toContainText(/^\d+ of 45 stocks are watched/)

  const after = await call(page, 'GET', '/api/v1/env/virtual/universe')
  const symbols = after.body.entries.map((e: { stock: { symbol: string } }) => e.stock.symbol)
  expect(symbols).toContain('NVDA')
  expect(symbols).not.toContain('SHOP')
  const audit = await call(page, 'GET', '/api/v1/audit?limit=20')
  const actions = audit.body.rows.map((r: { action: string }) => r.action)
  expect(actions).toContain('UNIVERSE_APPROVED')
  expect(actions).toContain('SCANNER_REJECTED')

  // The approval shows on the stocks page.
  await page.goto(`${DASH}/virtual/stocks`)
  await expect(page.getByTestId('approval').filter({ hasText: 'NVDA' })).toHaveCount(1)
  expect(errors).toEqual([])
})

test('at phone width the scanner page doesn’t scroll sideways or cut off a control', async ({ page }) => {
  await signIn(page)
  await page.setViewportSize({ width: 390, height: 844 })
  await page.goto(`${DASH}/virtual/scanner`)
  await expect(page.getByTestId('suggestion').first()).toBeVisible()
  await expect(page.getByRole('form', { name: 'Scanner filters' })).toBeVisible()
  const sideways = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth)
  expect(sideways).toBe(0)
  const cut = await page.evaluate(() =>
    [...document.querySelectorAll('main button, main input, main select, main a')]
      .filter((el) => el.closest('.scroll, details:not([open])') === null && el.getClientRects().length > 0)
      .filter((el) => el.getBoundingClientRect().right > document.documentElement.clientWidth)
      .map((el) => el.textContent || el.getAttribute('aria-label') || el.tagName),
  )
  expect(cut).toEqual([])
})
