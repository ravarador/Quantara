// The dashboard in a real browser (Stage 5, B41): criterion 8's environment part (ENV-7), the sign-in page, and the
// health and audit pages against the real API. What jsdom can't show is checked here: the stylesheet applies under
// the Content-Security-Policy, the colours differ per environment, and the Live banner stays on screen.
import { expect, test, type Page } from '@playwright/test'
import { call, DASH, PASSWORD, signIn, signInWithForm, USER, watchForErrors } from './helpers'

type Env = 'virtual' | 'paper' | 'live'
const ENVS: Env[] = ['virtual', 'paper', 'live']
const LABEL: Record<Env, string> = { virtual: 'VIRTUAL', paper: 'PAPER', live: 'LIVE' }
const NAME: Record<Env, string> = { virtual: 'Virtual', paper: 'Paper', live: 'Live' }
// styles.css's --virtual, --paper and --live.
const COLOUR: Record<Env, string> = { virtual: 'rgb(31, 95, 191)', paper: 'rgb(184, 110, 0)', live: 'rgb(198, 40, 40)' }
const PAGES: [string, RegExp][] = [
  ['', /overview$/],
  ['journal', /journal$/],
  ['review', /review$/],
  ['health', /health$/],
  ['audit', /^Audit log$/],
  ['settings', /settings$/],
  ['not/a/page', /^No such page$/],
]

async function expectEnvironment(page: Page, env: Env) {
  const badge = page.getByTestId('env-badge')
  await expect(badge).toBeVisible()
  await expect(badge).toHaveAttribute('data-env', env)
  await expect(badge).toContainText(LABEL[env])
  await expect(badge).toHaveCSS('background-color', COLOUR[env])
  await expect(page.locator('.topbar')).toHaveCSS('border-bottom-color', COLOUR[env])
  await expect(page).toHaveTitle(new RegExp(`^${LABEL[env]} · `))
  const banner = page.getByTestId('live-banner')
  if (env === 'live') {
    await expect(banner).toBeVisible()
    await expect(banner).toHaveCSS('background-color', COLOUR.live)
    await expect(banner).toContainText('real money')
  } else {
    await expect(banner).toHaveCount(0)
  }
}

test('signing in through the page opens the page that was asked for', async ({ page }) => {
  const errors = watchForErrors(page)
  await page.goto(`${DASH}/paper/health`)
  await expect(page.getByRole('heading', { level: 1, name: 'Sign in' })).toBeVisible()
  await expectEnvironment(page, 'paper')
  await signInWithForm(page, `${PASSWORD}-wrong`)
  await expect(page.getByRole('alert')).toHaveText('Wrong username or password.')
  await expect(page.getByLabel('Password')).toHaveValue('')
  await signInWithForm(page)
  await expect(page.getByRole('heading', { level: 1, name: 'Paper health' })).toBeVisible()
  await expect(page.getByText(USER, { exact: true })).toBeVisible()
  await expectEnvironment(page, 'paper')
  // The browser logs each refused request; the two 401s (who is signed in, the wrong password) are the only errors.
  expect(errors.filter((e) => !/status of 401 \(Unauthorized\)/.test(e))).toEqual([])
})

test('every page shows its environment, in all three', async ({ page }) => {
  await signIn(page)
  // From here on, signed in: no request is refused and nothing breaks the policy.
  const errors = watchForErrors(page)
  for (const env of ENVS) {
    for (const [rest, heading] of PAGES) {
      await page.goto(`${DASH}/${env}/${rest}`)
      await expect(page.getByRole('heading', { level: 1, name: heading })).toBeVisible()
      await expectEnvironment(page, env)
    }
  }
  expect(errors).toEqual([])
})

test('the switcher moves to the same page in another environment, and every mark follows', async ({ page }) => {
  await signIn(page)
  await page.goto(`${DASH}/virtual/audit`)
  await expect(page.getByRole('heading', { level: 1, name: 'Audit log' })).toBeVisible()
  for (const env of ['live', 'paper', 'virtual'] as const) {
    await page.getByRole('navigation', { name: 'Environment' }).getByRole('link', { name: NAME[env] }).click()
    await expect(page).toHaveURL(`${DASH}/${env}/audit`)
    await expectEnvironment(page, env)
  }
})

test('the Live banner stays on screen while the page scrolls', async ({ page }) => {
  await page.setViewportSize({ width: 800, height: 320 })
  await signIn(page)
  await page.goto(`${DASH}/live/health`)
  await expect(page.getByRole('heading', { level: 1, name: 'Live health' })).toBeVisible()
  await page.mouse.wheel(0, 5_000)
  await expect.poll(() => page.evaluate(() => window.scrollY)).toBeGreaterThan(100)
  const box = await page.getByTestId('live-banner').boundingBox()
  expect(box?.y).toBe(0)
  await expect(page.getByTestId('live-banner')).toBeInViewport()
})

test('a page opened straight from its address, or reloaded, keeps its environment', async ({ page }) => {
  await signIn(page)
  await page.goto(`${DASH}/live/audit`)
  await expect(page.getByRole('heading', { level: 1, name: 'Audit log' })).toBeVisible()
  await page.reload()
  await expect(page.getByRole('heading', { level: 1, name: 'Audit log' })).toBeVisible()
  await expectEnvironment(page, 'live')
})

test('the bare address opens Virtual, and an unknown environment shows no environment at all', async ({ page }) => {
  await signIn(page)
  await page.goto(`${DASH}/`)
  await expect(page).toHaveURL(`${DASH}/virtual`)
  await expectEnvironment(page, 'virtual')
  await page.goto(`${DASH}/Live/health`)
  await expect(page.getByRole('heading', { level: 1 })).toHaveText("There's no environment called “Live”")
  await expect(page.getByTestId('env-badge')).toHaveCount(0)
  await expect(page.getByTestId('live-banner')).toHaveCount(0)
})

test('the overview lists only its own environment’s account', async ({ page }) => {
  await signIn(page)
  await page.goto(`${DASH}/virtual`)
  const row = page.getByRole('row', { name: /virtual test account/ })
  await expect(row).toContainText('25,000.00 CAD')
  await expect(row).toContainText('simulated')
  await expect(page.getByRole('row', { name: /paper test account/ })).toHaveCount(0)
  await page.goto(`${DASH}/paper`)
  await expect(page.getByRole('row', { name: /paper test account/ })).toContainText('DU1234567')
  await expect(page.getByRole('row', { name: /virtual test account/ })).toHaveCount(0)
})

test('the health page shows what the service reported, and why each gate is blocked', async ({ page }) => {
  await signIn(page)
  await page.goto(`${DASH}/paper/health`)
  await expect(page.getByTestId('check-database')).toContainText('Healthy')
  await expect(page.getByTestId('check-gateway.paper')).toContainText('no IB Gateway in the browser tests')
  await expect(page.getByTestId('check-gateway.live')).toHaveCount(0)
  await expect(page.getByTestId('gate-sending')).toContainText('blocked')
  await expect(page.getByTestId('gate-sending')).toContainText('Gateway (Paper) is down: no IB Gateway in the browser tests')
  await page.goto(`${DASH}/virtual/health`)
  await expect(page.getByTestId('check-account.virtual')).toContainText('Healthy')
  await expect(page.getByTestId('gate-sending')).toContainText('open')
})

test('the audit page shows this run’s sign-ins, and the chain checks out', async ({ page }) => {
  await page.goto(`${DASH}/virtual/audit`)
  await signInWithForm(page)
  await expect(page.getByRole('heading', { level: 1, name: 'Audit log' })).toBeVisible()
  const newest = page.locator('[data-testid^="audit-row-"]').first()
  await expect(newest).toContainText('SIGN_IN')
  await expect(newest).toContainText('"via":"dashboard"')
  // In plain words too: the action, and the details as pairs with the JSON as stored a click away.
  await expect(newest).toContainText('Sign in')
  await expect(newest.locator('dl.pairs')).toContainText('Via')
  await expect(newest.locator('dl.pairs')).toContainText('dashboard')
  await expect(newest.locator('details.raw-json code')).toBeHidden()
  await newest.getByText('As stored').click()
  await expect(newest.locator('details.raw-json code')).toBeVisible()
  const full = await newest.locator('td.hash').getAttribute('title')
  expect(full).toMatch(/^[0-9A-F]{64}$/)
  await expect(newest.locator('td.hash')).toHaveText(full!.slice(0, 16))
  await page.getByRole('button', { name: 'Check the chain' }).click()
  await expect(page.getByRole('status')).toContainText('The chain checks out')
  await expect(page.getByRole('status')).toContainText(full!.slice(0, 16))
})

test('signing out ends the session and shows the sign-in page in the same environment', async ({ page, context }) => {
  await signIn(page)
  const before = (await context.cookies(DASH)).find((c) => c.name === 'tsid')
  expect(before).toBeDefined()
  await page.goto(`${DASH}/live`)
  await page.getByRole('button', { name: 'Sign out' }).click()
  await expect(page.getByRole('heading', { level: 1, name: 'Sign in' })).toBeVisible()
  await expectEnvironment(page, 'live')
  expect((await context.cookies(DASH)).find((c) => c.name === 'tsid')).toBeUndefined()
  // The old session is gone on the server too, not only from this browser: a copy of its cookie no longer works.
  await context.addCookies([before!])
  expect((await call(page, 'GET', '/api/v1/auth/me')).status).toBe(401)
  await page.reload()
  await expect(page.getByRole('heading', { level: 1, name: 'Sign in' })).toBeVisible()
})

test('the overview shows what the bot holds and what Claude assigned, in its own environment only', async ({ page }) => {
  await signIn(page)
  const errors = watchForErrors(page)
  await page.goto(`${DASH}/virtual`)
  const trade = page.getByTestId('open-trade')
  await expect(trade).toHaveCount(1)
  await expect(trade.getByRole('rowheader')).toContainText('NCLH')
  await expect(trade.getByRole('rowheader')).toContainText('simulated')
  await expect(trade.getByRole('cell')).toContainText(['Trend pullback', '5', '18.24 USD', '17.01', '20.67'])
  // The two with a strategy are listed; the one left alone is folded away until it is opened.
  const shown = page.getByTestId('assignment').filter({ visible: true })
  await expect(shown).toHaveCount(2)
  await expect(shown.nth(0)).toContainText('CMCSA')
  await expect(shown.nth(0)).toContainText('Breakout swing')
  await expect(shown.nth(0)).toContainText('60%')
  await expect(shown.nth(0)).toContainText('0.88% below its 20-day high.')
  await expect(shown.nth(1)).toContainText('NCLH')
  await page.getByText('1 stock left alone (no trade)').click()
  await expect(shown).toHaveCount(3)
  await expect(shown.nth(2)).toContainText('In a downtrend, below its 50-day average.')
  // Paper has neither.
  await page.goto(`${DASH}/paper`)
  await expect(page.getByTestId('no-open-trades')).toContainText('Paper holds nothing right now')
  await expect(page.getByTestId('no-assignments')).toBeVisible()
  await expect(page.getByTestId('open-trade')).toHaveCount(0)
  expect(errors).toEqual([])
})
