// The promotion page in a real browser (B63; ENV-6; Doc 12, 12.9): the real API judges the server's Virtual bot, which
// has ten whole sessions and twenty round trips behind it. The verdict comes first, a wrong PIN promotes nothing,
// the right one makes the Paper bot once, and the audit page shows it.
import { expect, test } from '@playwright/test'
import { DASH, PIN, signIn, watchForErrors } from './helpers'

// One server serves every browser in a run, so each test leaves the bot not promoted.
const CONTROL = 'http://127.0.0.1:18760'

async function resetPromotions(): Promise<void> {
  const r = await fetch(`${CONTROL}/promotions/reset`, { method: 'POST' })
  expect(r.status).toBe(204)
}

// The server's Paper Gateway is down, a Critical alert, which C3 rightly counts: these tests bring it up and leave it
// down again for the alert and health tests.
async function paperGateway(up: boolean): Promise<void> {
  const r = await fetch(`${CONTROL}/gateway/paper`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ up }),
  })
  expect(r.status).toBe(204)
}

test.beforeEach(async () => {
  await resetPromotions()
  await paperGateway(true)
})
test.afterEach(async () => {
  await resetPromotions()
  await paperGateway(false)
})

test('the verdict shows every item, and promoting with the PIN makes the Paper bot once', async ({ page }) => {
  await signIn(page)
  const errors = watchForErrors(page)
  await page.goto(`${DASH}/virtual`)
  await page.getByRole('navigation', { name: 'Pages' }).getByRole('link', { name: 'Promote' }).click()
  await expect(page).toHaveURL(`${DASH}/virtual/promote`)
  await expect(page.getByRole('heading', { level: 1, name: 'Promote from Virtual to Paper' })).toBeVisible()
  const verdict = page.getByTestId('verdict')
  await expect(verdict).toContainText('“Momentum” can be promoted to Paper: every item that must pass has passed.')
  for (const id of ['C1', 'C2', 'C3', 'C4', 'C5', 'C6', 'V1']) await expect(page.getByTestId(`gate-${id}`).locator('td').nth(1)).toHaveText('Passed')
  for (const id of ['F1', 'F2']) await expect(page.getByTestId(`gate-${id}`).locator('td').nth(1)).toHaveText('Shown only')
  await expect(page.getByTestId('gate-V1')).toContainText('10')
  await expect(page.getByTestId('gate-V1')).toContainText('20')
  expect(errors).toEqual([])

  // A wrong PIN promotes nothing. (The browser logs the 403 itself, so errors aren't checked from here on.)
  const form = page.getByRole('form', { name: 'Promote to Paper' })
  const wrong = PIN === '135790' ? '246801' : '135790'
  await form.getByLabel('Your PIN').fill(wrong)
  await form.getByRole('button', { name: 'Promote to Paper' }).click()
  await expect(page.getByRole('alert').filter({ hasText: 'Wrong PIN' })).toBeVisible()
  await expect(form.getByLabel('Your PIN')).toHaveValue('')
  await expect(page.getByTestId('promoted')).toHaveCount(0)

  await form.getByLabel('Note for the record').fill('browser test')
  await form.getByLabel('Your PIN').fill(PIN)
  await form.getByRole('button', { name: 'Promote to Paper' }).click()
  await expect(page.getByTestId('promoted')).toContainText('Promoted: the Paper bot “Momentum (Paper)” was made')
  await expect(page.getByTestId('promoted')).toContainText('It is flat and has not started.')
  await expect(form).toHaveCount(0)

  // Asked again, the service says the bot was promoted already, and offers no PIN box.
  await page.reload()
  await expect(page.getByTestId('verdict')).toContainText('This bot was promoted to Paper already.')
  await expect(page.getByRole('form', { name: 'Promote to Paper' })).toHaveCount(0)

  // The record on the audit page, and the new bot waiting on Paper's page for its own gate.
  await page.getByRole('navigation', { name: 'Pages' }).getByRole('link', { name: 'Audit' }).click()
  const newest = page.locator('[data-testid^="audit-row-"]').first()
  await expect(newest).toContainText('BOT_PROMOTED')
  await expect(newest).toContainText('"note":"browser test"')
  await page.goto(`${DASH}/paper/promote`)
  await expect(page.getByRole('heading', { level: 1, name: 'Promote from Paper to Live' })).toBeVisible()
  await expect(page.getByTestId('verdict')).toContainText("“Momentum (Paper)” can't be promoted to Live yet")
  await expect(page.getByTestId('gate-L6').locator('td').nth(1)).toHaveText('Not yet')
  await expect(page.getByRole('form', { name: 'Promote to Live' })).toHaveCount(0)
  await expect(page.getByTestId('live-banner')).toHaveCount(0)
})

test("Live's page says it is the last step and offers nothing to send", async ({ page }) => {
  await signIn(page)
  const errors = watchForErrors(page)
  await page.goto(`${DASH}/live/promote`)
  await expect(page.getByTestId('live-banner')).toBeVisible()
  await expect(page.getByText('Live is the last step')).toBeVisible()
  await expect(page.getByLabel('Your PIN')).toHaveCount(0)
  expect(errors).toEqual([])
})
