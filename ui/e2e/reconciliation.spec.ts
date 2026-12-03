// The reconciliation page in a real browser (the Paper desk stage, part 5; Doc 5, 5.3; Doc 8, 8.8), against the real
// API: Paper's account with a difference open and a bot that waits for you, a check without the PIN, and the PIN
// for resolving it, marking shares as yours, clearing an order of yours and letting the bot run again. The trading
// day is the server's stand-in, so nothing here reaches IBKR.
import { expect, test } from '@playwright/test'
import { DASH, PIN, signIn, watchForErrors } from './helpers'

// One server serves every browser in a run (check.ps1 runs Chrome, then Edge), so each test starts from the stand-in
// days as seeded: Virtual held by the drawdown limit, Paper's bot waiting over the NVDA difference.
const CONTROL = 'http://127.0.0.1:18760'

async function resetDesks(): Promise<void> {
  const r = await fetch(`${CONTROL}/desks/reset`, { method: 'POST' })
  expect(r.status).toBe(204)
}

test.beforeEach(resetDesks)
test.afterEach(resetDesks)

test('Paper’s open difference is settled on the page, step by step, and the bot runs again', async ({ page }) => {
  await signIn(page)
  const errors = watchForErrors(page)
  await page.goto(`${DASH}/paper`)
  await page.getByRole('navigation', { name: 'Pages' }).getByRole('link', { name: 'Reconciliation' }).click()
  await expect(page).toHaveURL(`${DASH}/paper/reconciliation`)
  await expect(page.getByRole('heading', { level: 1, name: 'Paper reconciliation' })).toBeVisible()
  await expect(page).toHaveTitle('PAPER · Reconciliation · Trading')
  const standing = page.getByTestId('standing')
  await expect(standing).toHaveText('The Paper bot is waiting for you: a check found a difference.')
  await expect(page.getByTestId('account')).toHaveText('Account: paper test account (DU1234567 at IBKR).')
  const difference = page.getByTestId('difference-00000000-0000-0000-0000-000000007101')
  await expect(difference.locator('th, td').nth(1)).toHaveText('Shares, NVDA')
  await expect(difference.locator('td').nth(1)).toHaveText('10 shares')
  await expect(difference.locator('td').nth(2)).toHaveText('8 shares')
  const checks = page.getByTestId('check')
  await expect(checks).toHaveCount(2)
  await expect(checks.nth(0).locator('td').nth(1)).toHaveText('On the clock, every 5 minutes')
  await expect(checks.nth(0).locator('td').nth(2)).toHaveText('Differs: 1 new difference')
  await expect(checks.nth(1).locator('td').nth(2)).toHaveText('Agrees with IBKR')

  // A check needs no PIN, and its result arrives by itself.
  await page.getByRole('button', { name: 'Check now' }).click()
  await expect(page.getByTestId('done')).toHaveText('Asked for a check. Its result shows in the list of checks within a few seconds.')
  await expect(checks).toHaveCount(3, { timeout: 15_000 })
  await expect(checks.nth(0).locator('td').nth(1)).toHaveText('Asked for')

  // Resolving takes what you found and the PIN. A wrong PIN resolves nothing.
  const pin = page.getByLabel('Your PIN, for everything here but Check now')
  const resolve = difference.getByRole('button', { name: 'Resolve' })
  await expect(resolve).toBeDisabled()
  await page.getByLabel('What you found and did: Shares, NVDA').fill('IBKR sold 2 shares for a fee')
  await pin.fill(PIN === '000000' ? '000001' : '000000')
  await resolve.click()
  await expect(page.getByRole('alert')).toHaveText('Wrong PIN. Five wrong PINs in a row lock PIN actions for 15 minutes.')
  await expect(difference).toBeVisible()
  await pin.fill(PIN)
  await resolve.click()
  await expect(page.getByTestId('no-differences')).toHaveText('No difference is open.')
  await expect(pin).toHaveValue('')

  // 12 Apple shares are yours.
  const form = page.getByRole('form', { name: 'Mark shares as yours' })
  await form.getByLabel('Stock').fill('aapl')
  await form.getByLabel('Shares that are yours').fill('12')
  await form.getByLabel('Note').fill('bought by hand')
  await pin.fill(PIN)
  await form.getByRole('button', { name: 'Mark as mine' }).click()
  const mine = page.getByTestId('holding-AAPL')
  await expect(mine.locator('th, td').nth(0)).toHaveText('AAPL')
  await expect(mine.locator('th, td').nth(1)).toHaveText('12')
  await expect(mine.locator('th, td').nth(2)).toHaveText('bought by hand')

  // The order of yours that held Apple's entries back is gone.
  await expect(page.getByTestId('blocked').getByRole('listitem')).toHaveCount(1)
  await pin.fill(PIN)
  await page.getByRole('button', { name: 'My order for AAPL is gone' }).click()
  await expect(page.getByTestId('blocked')).toHaveCount(0)

  // And the bot may run again.
  await pin.fill(PIN)
  await page.getByRole('button', { name: 'Let the bot run again' }).click()
  await expect(standing).toHaveText('Paper’s trading day is running, and nothing here waits for you.')
  await expect(page.getByTestId('resume')).toHaveCount(0)

  // It is all still so after the page is loaded again: it was saved, not only shown.
  await page.reload()
  await expect(page.getByTestId('standing')).toHaveText('Paper’s trading day is running, and nothing here waits for you.')
  await expect(page.getByTestId('no-differences')).toBeVisible()
  await expect(page.getByTestId('holding-AAPL')).toBeVisible()
  // The browser logs the wrong PIN's 403 itself; nothing else went wrong.
  expect(errors).toEqual(['Failed to load resource: the server responded with a status of 403 (Forbidden)'])
})

test('Live has no account or day yet, and Virtual has no reconciliation page', async ({ page }) => {
  await signIn(page)
  const errors = watchForErrors(page)
  await page.goto(`${DASH}/live/reconciliation`)
  await expect(page.getByRole('heading', { level: 1, name: 'Live reconciliation' })).toBeVisible()
  await expect(page.getByTestId('standing')).toContainText('Live’s trading day isn’t running')
  await expect(page.getByTestId('account')).toHaveText('Live has no account yet.')
  await expect(page.getByRole('button', { name: 'Check now' })).toBeDisabled()

  const asked: string[] = []
  page.on('request', (r) => {
    if (r.url().includes('/reconciliation') && r.url().includes('/api/')) asked.push(r.url())
  })
  await page.getByRole('navigation', { name: 'Environment' }).getByRole('link', { name: 'Virtual' }).click()
  await expect(page).toHaveURL(`${DASH}/virtual/reconciliation`)
  await expect(page.getByRole('heading', { level: 1, name: 'Virtual reconciliation' })).toBeVisible()
  await expect(page.getByText(/Virtual has no reconciliation with IBKR/)).toBeVisible()
  expect(asked.filter((u) => u.includes('/env/virtual/'))).toEqual([])
  expect(errors).toEqual([])
})
