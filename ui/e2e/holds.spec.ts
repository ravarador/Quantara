// The hold panel in a real browser (Doc 5, 5.3), against the real API: Virtual's stand-in day is held by the drawdown
// limit, a wrong PIN clears nothing, the PIN clears it, and the day drops it from the list by itself. Paper's day
// runs with nothing held, and Live has no day.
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

test('Virtual’s drawdown hold is cleared from the overview with the PIN', async ({ page }) => {
  await signIn(page)
  const errors = watchForErrors(page)
  await page.goto(`${DASH}/virtual`)
  const panel = page.getByRole('region', { name: 'Holds' })
  await expect(panel.getByRole('heading', { level: 2, name: 'Holds only you can clear' })).toBeVisible()
  await expect(panel.getByTestId('holds-state')).toHaveText('The Virtual bot opens nothing until you clear this.')
  const hold = panel.getByTestId('hold-DRAWDOWN')
  await expect(hold).toContainText('The drawdown limit.')
  const clear = hold.getByRole('button', { name: 'Clear the drawdown limit' })
  await expect(clear).toBeDisabled()
  const pin = panel.getByLabel('Your PIN, to clear a hold')
  await pin.fill(PIN === '000000' ? '000001' : '000000')
  await clear.click()
  await expect(panel.getByRole('alert')).toHaveText('Wrong PIN. Five wrong PINs in a row lock PIN actions for 15 minutes.')
  await expect(hold).toBeVisible()
  await pin.fill(PIN)
  await clear.click()
  await expect(panel.getByTestId('holds-state')).toHaveText('Nothing holds the Virtual bot that you need to clear here.', {
    timeout: 15_000,
  })
  await expect(panel.getByTestId('holds-done')).toContainText('Asked the bot to clear the drawdown limit.')

  // Paper's day runs with nothing held; Live has none.
  await page.goto(`${DASH}/paper`)
  await expect(page.getByRole('region', { name: 'Holds' }).getByTestId('holds-state')).toHaveText(
    'Nothing holds the Paper bot that you need to clear here.',
  )
  await page.goto(`${DASH}/live`)
  await expect(page.getByRole('region', { name: 'Holds' }).getByTestId('holds-state')).toHaveText(
    'Live’s trading day isn’t running, so nothing holds its bot here now.',
  )
  expect(errors).toEqual(['Failed to load resource: the server responded with a status of 403 (Forbidden)'])
})
