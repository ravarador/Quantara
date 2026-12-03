// The calibration page in a real browser (B64; Doc 9, 9.10): the real API adds up Paper's three shadowed orders of
// 2 December 2026, and the page shows the week, the two settings and the orders. Virtual has no report.
import { expect, test } from '@playwright/test'
import { DASH, signIn, watchForErrors } from './helpers'

test('the Paper week of 2 December shows what the simulator predicted next to IBKR', async ({ page }) => {
  await signIn(page)
  const errors = watchForErrors(page)
  await page.goto(`${DASH}/paper`)
  await page.getByRole('navigation', { name: 'Pages' }).getByRole('link', { name: 'Calibration' }).click()
  await expect(page).toHaveURL(`${DASH}/paper/calibration`)
  await expect(page.getByRole('heading', { level: 1, name: 'Paper calibration' })).toBeVisible()
  await page.getByLabel('Week ending (New York)').fill('2026-12-04')
  await expect(page.getByTestId('week')).toHaveText('2026-11-28 to 2026-12-04, New York days. Simulator version in force: sim-1.')

  // Acknowledged after 280 and 320 ms: the middle is 300. Two are too few for a suggestion.
  await expect(page.getByTestId('tuning-arrival_ms').locator('td')).toHaveText(['300 ms', '300 ms (from 280 to 320) over 2 orders', 'Needs 20 measurements, has 2'])
  await expect(page.getByTestId('tuning-stop_ms').locator('td')).toHaveText(['250 ms', '1 stop filled 400 ms later than predicted', 'Needs 20 measurements, has 1'])

  const v = page.getByTestId('version-sim-1')
  await expect(v.getByRole('heading', { level: 2 })).toHaveText('Simulator version sim-1 (in force now)')
  // Late by 150 and 400: the middle is 275. Worse by 0.02 and 0.05: 0.035, and 2.00 + 5.00 = 7.00 USD.
  await expect(v.locator('table').first().locator('td')).toHaveText([
    '3',
    '2',
    '1',
    '0',
    '0',
    '275 ms later (from 150 ms later to 400 ms later)',
    '0.035 USD worse (from 0.02 USD worse to 0.05 USD worse)',
    '7.00 USD worse',
    '280 predicted, 200 at IBKR',
  ])
  await expect(page.getByTestId('basis-sim-1-Queue').locator('th, td')).toHaveText(['Queue', '1', '0', 'No order to compare', 'No order to compare'])
  await expect(page.getByTestId('basis-sim-1-Stop').locator('th, td')).toHaveText(['Stop', '1', '1', '400 ms later', '0.05 USD worse'])

  // Live has shadowed nothing, and says so.
  await page.getByRole('navigation', { name: 'Environment' }).getByRole('link', { name: 'Live' }).click()
  await expect(page).toHaveURL(`${DASH}/live/calibration`)
  await expect(page.getByText('No Live order was shadowed in this week.')).toBeVisible()
  expect(errors).toEqual([])
})

test('Virtual has no calibration report and asks the API for none', async ({ page }) => {
  await signIn(page)
  const errors = watchForErrors(page)
  const asked: string[] = []
  page.on('request', (r) => {
    if (r.url().includes('/calibration') && r.url().includes('/api/')) asked.push(r.url())
  })
  await page.goto(`${DASH}/virtual/calibration`)
  await expect(page.getByRole('heading', { level: 1, name: 'Virtual calibration' })).toBeVisible()
  await expect(page.getByText(/Virtual has no calibration report/)).toBeVisible()
  await expect(page.getByLabel('Week ending (New York)')).toHaveCount(0)
  expect(asked).toEqual([])
  expect(errors).toEqual([])
})
