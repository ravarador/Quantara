// The backtest page in a real browser (B65; BT-1 to BT-4): the real API runs Apple's stored sessions of 16 to 20
// November 2026 through the engine with AI off. The result leads with what a backtest can't know, shows what the data
// covered and the strategy next to its Virtual and Paper journals, and a stock that isn't listed is refused in words.
import { expect, test } from '@playwright/test'
import { DASH, signIn, watchForErrors } from './helpers'

test('a backtest of stored sessions runs and shows its notes, its data and the comparison', async ({ page }) => {
  await signIn(page)
  const errors = watchForErrors(page)
  await page.goto(`${DASH}/virtual`)
  await page.getByRole('navigation', { name: 'Pages' }).getByRole('link', { name: 'Backtest' }).click()
  await expect(page).toHaveURL(`${DASH}/virtual/backtest`)
  await expect(page.getByRole('heading', { level: 1, name: 'Backtest' })).toBeVisible()
  const form = page.getByRole('form', { name: 'Backtest' })
  // The strategies are the build's own catalogue, without NO_TRADE.
  await expect(form.getByLabel('Strategy').locator('option')).toHaveText(['ORB v1', 'VWAP_RECLAIM v1', 'TREND_PULLBACK v1', 'BREAKOUT_SWING v1'])
  await form.getByLabel('First session').fill('2026-11-16')
  await form.getByLabel('Last session').fill('2026-11-20')
  await form.getByLabel('USD.CAD for every session').fill('1.40')
  await form.getByLabel('Symbol').fill('aapl')
  await form.locator('summary').click()
  await form.getByLabel(/^range_minutes/).fill('5')
  await form.getByLabel(/^rel_volume/).fill('1.0')
  await form.getByRole('button', { name: 'Run the backtest' }).click()

  const result = page.getByTestId('result')
  await expect(result.getByRole('heading', { level: 2 }).first()).toHaveText('2026-11-16 to 2026-11-20: 5 sessions')
  const notes = page.getByTestId('notes')
  await expect(notes).toContainText('AI is off')
  await expect(notes).toContainText('Survivorship: only stocks in today')
  await expect(notes).toContainText('One USD.CAD rate, 1.4, is used for every session')
  await expect(page.getByTestId('start')).toHaveText('100,000.00 CAD')
  await expect(page.getByTestId('covered').locator('th, td')).toHaveText(['AAPL', 'ORB v1', '1,950', '60', 'None'])
  await expect(page.getByTestId('day')).toHaveCount(5)
  await expect(page.getByTestId('day').first().locator('th')).toHaveText('2026-11-16')
  // The comparison has the three places for the one strategy version run.
  await expect(page.getByTestId('comparison').locator('tbody tr')).toHaveCount(3)
  await expect(page.getByTestId('compare-ORB-backtest').locator('th')).toHaveText('ORB v1')
  await expect(page.getByTestId('compare-ORB-virtual').locator('td').first()).toHaveText('Virtual')
  await expect(page.getByTestId('compare-ORB-paper').locator('td').first()).toHaveText('Paper')
  // The closed trades the figures count are the rows listed.
  const count = Number(await page.getByTestId('total-trades').textContent())
  await expect(page.getByTestId('trade')).toHaveCount(count)
  await expect(page.getByTestId('compare-ORB-backtest').locator('td').nth(2)).toHaveText(String(count))
  expect(errors).toEqual([])

  // The same run again gives the same account, to the cent: nothing is stored and nothing is random.
  const end = await page.getByTestId('end').textContent()
  await form.getByRole('button', { name: 'Run the backtest' }).click()
  await expect(form.getByRole('button', { name: 'Run the backtest' })).toBeEnabled()
  await expect(page.getByTestId('end')).toHaveText(end ?? '')
})

test('a stock that is not in the list is refused in words, and nothing is shown as a result', async ({ page }) => {
  await signIn(page)
  await page.goto(`${DASH}/paper/backtest`)
  const form = page.getByRole('form', { name: 'Backtest' })
  await form.getByLabel('First session').fill('2026-11-16')
  await form.getByLabel('Last session').fill('2026-11-20')
  await form.getByLabel('USD.CAD for every session').fill('1.40')
  await form.getByLabel('Symbol').fill('TSLA')
  await form.getByRole('button', { name: 'Run the backtest' }).click()
  await expect(page.getByTestId('refused')).toHaveText("Bad request: TSLA isn't a US stock in the stock list. Add it in Stocks first.")
  await expect(page.getByTestId('result')).toHaveCount(0)
  // A range with no stored 1-minute bars is refused too.
  await form.getByLabel('Symbol').fill('MSFT')
  await form.getByRole('button', { name: 'Run the backtest' }).click()
  await expect(page.getByTestId('refused')).toContainText('No stock has stored 1-minute bars from 2026-11-16 to 2026-11-20')
})
