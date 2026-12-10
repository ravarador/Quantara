// The stock screens in a real browser (Stage 5, B42; UNI-1 to UNI-3, UNI-6): a search typed as a person types it, a
// watchlist filled and emptied, an approval made, changed and revoked with its audit rows, Live asking before a
// revoke, and Apple's stored bars drawn under the Content-Security-Policy at desktop and phone width.
import { expect, test, type Page } from '@playwright/test'
import { call, DASH, signIn, watchForErrors } from './helpers'

/** What each environment trades with: its approvals, its trades and its accounts, as the API reports them. */
async function trading(page: Page) {
  const seen: Record<string, unknown> = {}
  for (const env of ['virtual', 'paper', 'live']) {
    for (const what of ['universe', 'trades', 'accounts']) {
      const r = await call(page, 'GET', `/api/v1/env/${env}/${what}`)
      expect(r.status, `${env} ${what}`).toBe(200)
      seen[`${env} ${what}`] = r.body
    }
  }
  return seen
}

/** Each run's own names, as the server keeps every list the tests make. */
const RUN = Date.now().toString(36)

test('the search finds stocks by symbol and by name, and never a delisted stock or a currency', async ({ page }) => {
  await signIn(page)
  await page.goto(`${DASH}/virtual/stocks`)
  const box = page.getByRole('searchbox', { name: 'Symbol or company name' })
  await box.pressSequentially('sh', { delay: 40 })
  const rows = page.getByTestId('result')
  await expect(rows).toHaveCount(2)
  await expect(rows.nth(0)).toContainText('SHOPShopify IncNYSE · USD')
  await expect(rows.nth(1)).toContainText('SHOPShopify IncTSX · CAD')
  await expect(page).toHaveURL(/\/virtual\/stocks\?q=sh$/)
  await box.fill('apple')
  await expect(rows).toHaveCount(1)
  await expect(rows.first()).toContainText('AAPLApple Inc')
  await box.fill('usd')
  await expect(page.getByText('No stock matches “usd”. If it trades, you can add it below.')).toBeVisible()
  // The address keeps the search, so back and reload show it again.
  await page.reload()
  await expect(box).toHaveValue('usd')
})

test('a stock added by hand is found by the search at once, and a second time is refused', async ({ page }) => {
  await signIn(page)
  await page.goto(`${DASH}/paper/stocks`)
  await page.getByText('Add a stock the search doesn’t find').click()
  const form = page.getByRole('form', { name: 'Add a stock' })
  const symbol = `T${RUN.slice(-5).toUpperCase()}`
  await form.getByLabel('Symbol').fill(symbol)
  await form.getByLabel('Exchange').fill('NYSE')
  await form.getByLabel('Company name (optional)').fill('Test Holdings')
  await form.getByRole('button', { name: 'Add stock' }).click()
  await expect(page.getByText(`Added ${symbol} (NYSE · USD).`)).toBeVisible()
  await expect(page.getByTestId('result')).toContainText(`${symbol}Test HoldingsNYSE · USD`)
  await form.getByLabel('Symbol').fill(symbol)
  await form.getByRole('button', { name: 'Add stock' }).click()
  await expect(page.getByRole('alert')).toHaveText(`Bad request: ${symbol} on NYSE in USD is already there.`)
  await expect(form.getByLabel('Symbol')).toHaveAttribute('aria-invalid', 'true')
})

test('a watchlist takes stocks on and off, and taking one off changes no approval, trade or account', async ({ page }) => {
  await signIn(page)
  // Apple is approved in Paper first, so taking it off a list has an approval it must leave alone.
  const bot = ((await call(page, 'GET', '/api/v1/env/paper/universe')).body.bots as { botId: string }[])[0]!.botId
  const apple = ((await call(page, 'GET', '/api/v1/instruments?q=AAPL')).body.stocks as { instrumentId: string }[])[0]!.instrumentId
  const approved = await call(page, 'POST', '/api/v1/env/paper/universe', {
    botId: bot,
    instrumentId: apple,
    scope: 'standing',
    canMonitor: true,
    canTrade: false,
  })
  expect(approved.status, JSON.stringify(approved.body)).toBe(201)
  const name = `Tech ${RUN}`
  await page.goto(`${DASH}/virtual/stocks?q=AAPL`)
  const create = page.getByRole('form', { name: 'New watchlist' })
  await create.getByLabel('New list').fill(name)
  await create.getByRole('button', { name: 'Create' }).click()
  const list = page.getByTestId('watchlist').filter({ has: page.getByRole('heading', { name: new RegExp(`^${name}`) }) })
  await expect(list).toContainText('No stocks on this list yet.')
  const row = page.getByTestId('result').first()
  await row.getByLabel('Watchlist for AAPL').selectOption({ label: name })
  await row.getByRole('button', { name: 'Add to list' }).click()
  await expect(row.getByText(`On ${name}`)).toBeVisible()
  await expect(list.getByTestId('item')).toHaveCount(1)
  await expect(list.getByTestId('item')).toContainText('AAPLApple IncNASDAQ · USD')
  // The same list in Live: watchlists aren't an environment's.
  await page.goto(`${DASH}/live/stocks`)
  await expect(list.getByTestId('item')).toContainText('AAPL')
  const before = await trading(page)
  await list.getByRole('button', { name: `Take AAPL off ${name}` }).click()
  await expect(page.getByText(`Took AAPL off ${name}. Its orders and positions are as they were.`)).toBeVisible()
  await expect(list).toContainText('No stocks on this list yet.')
  expect(await trading(page)).toEqual(before)
  const audit = await call(page, 'GET', '/api/v1/audit?limit=20')
  const actions = (audit.body.rows as { action: string }[]).map((r) => r.action)
  expect(actions.slice(0, 4)).toEqual(['WATCHLIST_ITEM_REMOVED', 'WATCHLIST_ITEM_ADDED', 'WATCHLIST_CREATED', 'UNIVERSE_APPROVED'])
  const entry = (approved.body as { entryId: string }).entryId
  expect((await call(page, 'DELETE', `/api/v1/env/paper/universe/${entry}`)).status).toBe(204)
})

test('an approval is made, its Trade permission changed, and revoked, each in its own environment and audited', async ({ page }) => {
  await signIn(page)
  await page.goto(`${DASH}/paper/stocks?q=MSFT`)
  await page.getByTestId('result').first().getByRole('button', { name: 'Approve…' }).click()
  const form = page.getByRole('form', { name: 'Approve MSFT' })
  await expect(form.getByLabel('Bot')).toHaveValue(/.+/)
  await expect(form.getByRole('checkbox', { name: /Trade/ })).not.toBeChecked()
  await form.getByRole('radio', { name: /Standing/ }).check()
  await form.getByRole('button', { name: 'Approve' }).click()
  await expect(page.getByText('Approved MSFT for paper momentum: standing, monitor only.')).toBeVisible()
  const row = page.getByTestId('approval').filter({ hasText: 'MSFT' })
  await expect(row).toContainText('paper momentumStanding')
  await row.getByRole('checkbox', { name: 'Trade MSFT for paper momentum' }).check()
  await expect(row.getByRole('checkbox', { name: 'Trade MSFT for paper momentum' })).toBeChecked()
  // Virtual and Live don't see Paper's approval.
  for (const env of ['virtual', 'live']) {
    const u = await call(page, 'GET', `/api/v1/env/${env}/universe`)
    expect((u.body.entries as { stock: { symbol: string } }[]).map((e) => e.stock.symbol)).not.toContain('MSFT')
  }
  const paper = await call(page, 'GET', '/api/v1/env/paper/universe')
  const id = (paper.body.entries as { entryId: string; stock: { symbol: string } }[]).find((e) => e.stock.symbol === 'MSFT')!.entryId
  const wrong = await call(page, 'DELETE', `/api/v1/env/live/universe/${id}`)
  expect([wrong.status, wrong.body.code, wrong.body.detail]).toEqual([409, 'ENV_MISMATCH', 'It belongs to paper'])
  await row.getByRole('button', { name: 'Revoke' }).click()
  await expect(page.getByTestId('approval').filter({ hasText: 'MSFT' })).toHaveCount(0)
  const audit = await call(page, 'GET', '/api/v1/audit?limit=20')
  const rows = (audit.body.rows as { action: string; env: string | null }[]).slice(0, 3).map((r) => `${r.action} ${r.env}`)
  expect(rows).toEqual(['UNIVERSE_REVOKED paper', 'UNIVERSE_CHANGED paper', 'UNIVERSE_APPROVED paper'])
})

test('revoking in Live asks first', async ({ page }) => {
  await signIn(page)
  await page.goto(`${DASH}/live/stocks?q=NVDA`)
  await page.getByTestId('result').first().getByRole('button', { name: 'Approve…' }).click()
  const form = page.getByRole('form', { name: 'Approve NVDA' })
  await form.getByRole('checkbox', { name: /Trade/ }).check()
  await expect(form.getByText('In Live, Trade lets the bot trade this stock with real money.')).toBeVisible()
  await form.getByRole('button', { name: 'Approve' }).click()
  const row = page.getByTestId('approval').filter({ hasText: 'NVDA' })
  await expect(row).toBeVisible()
  await row.getByRole('button', { name: 'Revoke' }).click()
  const ask = row.getByRole('group', { name: 'Revoke NVDA for live momentum in Live?' })
  await ask.getByRole('button', { name: 'Keep' }).click()
  await expect(row).toBeVisible()
  await row.getByRole('button', { name: 'Revoke' }).click()
  await row.getByRole('group').getByRole('button', { name: 'Revoke' }).click()
  await expect(page.getByTestId('approval').filter({ hasText: 'NVDA' })).toHaveCount(0)
})

test('Apple’s chart draws its stored bars under the Content-Security-Policy, with a tooltip on the pointer', async ({ page }) => {
  await signIn(page)
  const errors = watchForErrors(page)
  // No price has come: one server serves every browser's run, and it keeps the newest price of each stock.
  expect((await page.request.post('http://127.0.0.1:18760/market/forget')).status()).toBe(204)
  await page.setViewportSize({ width: 1200, height: 1400 })
  await page.goto(`${DASH}/virtual/stocks?q=AAPL`)
  await page.getByTestId('result').first().getByRole('link', { name: 'AAPL' }).click()
  await expect(page).toHaveURL(`${DASH}/virtual/stocks/AAPL?exchange=NASDAQ&currency=USD`)
  await expect(page.getByRole('heading', { level: 1 })).toHaveText('AAPL Apple Inc')
  await expect(page.getByTestId('quote')).toContainText('No live price yet.')
  const chart = page.getByTestId('price-chart')
  // First the close as a filled line in the rising colour, with the newest bar's label beside the price.
  await expect(chart).toHaveAttribute('data-drawn', 'line')
  await expect(page.getByTestId('price-label')).toHaveText('Stored')
  await expect(page.getByRole('navigation', { name: 'Range' }).getByRole('link', { name: '1Y' })).toHaveAttribute('aria-current', 'page')
  await expect(chart.getByTestId('close-line')).toHaveCSS('stroke', 'rgb(27, 127, 59)')
  await expect(chart.getByTestId('area')).toBeVisible()
  await expect(chart.locator('rect.volume')).toHaveCount(250)
  // Then candles with the averages, a click each.
  await page.getByRole('group', { name: 'Chart type' }).getByRole('button', { name: 'Candles' }).click()
  await page.getByLabel('Averages').check()
  await expect(chart).toHaveAttribute('data-drawn', 'candles')
  // Candles and lines take the stylesheet's colours, so a blocked style would leave them black.
  const fills = await chart.locator('rect:not(.volume)').evaluateAll((rs) => [...new Set(rs.map((r) => getComputedStyle(r).fill))])
  expect(fills.sort()).toEqual(['rgb(236, 70, 71)', 'rgb(37, 125, 224)'])
  await expect(chart.getByTestId('sma20')).toHaveCSS('stroke', 'rgb(244, 114, 48)')
  await expect(chart.getByTestId('sma50')).toHaveCSS('stroke', 'rgb(0, 184, 148)')
  const box = (await chart.boundingBox())!
  await page.mouse.move(box.x + box.width - 20, box.y + 80)
  const tip = chart.locator('xpath=..').getByRole('status')
  await expect(tip).toContainText(/USD/)
  await expect(tip).toContainText(/averages [\d,.]+ \(20\) · [\d,.]+ \(50\)/)
  const close = await page.getByTestId('last-close').textContent()
  await expect(tip).toContainText(close!.replace(' USD', ''))
  // A month is fewer days than the year, from a date in the address.
  await page.getByRole('navigation', { name: 'Range' }).getByRole('link', { name: '1M' }).click()
  await expect(page).toHaveURL(/from=\d{4}-\d\d-\d\d$/)
  await expect(page.getByRole('navigation', { name: 'Range' }).getByRole('link', { name: '1M' })).toHaveAttribute('aria-current', 'page')
  await page.getByRole('navigation', { name: 'Range' }).getByRole('link', { name: '1D' }).click()
  await expect(chart).toHaveAttribute('data-drawn', 'line')
  await expect(chart.locator('rect.volume')).toHaveCount(390)
  await expect(page.getByTestId('latest')).toContainText('Bar starting')
  await expect(page.getByTestId('latest')).toContainText(' 15:59')
  await page.getByRole('navigation', { name: 'Range' }).getByRole('link', { name: '1H' }).click()
  await expect(page.getByText('No stored bars for these dates.')).toBeVisible()
  expect(errors).toEqual([])
})

test('a symbol with two listings asks which one', async ({ page }) => {
  await signIn(page)
  await page.goto(`${DASH}/paper/stocks/shop`)
  await expect(page.getByText(/SHOP is listed on NYSE in USD and TSX in CAD/)).toBeVisible()
  await page.getByRole('link', { name: 'SHOP on TSX in CAD' }).click()
  await expect(page.getByText('TSX · CAD')).toBeVisible()
  await expect(page.getByText('No stored bars for these dates.')).toBeVisible()
})

test('at phone width neither stock page scrolls sideways or cuts off a control', async ({ page }) => {
  await signIn(page)
  await page.setViewportSize({ width: 390, height: 844 })
  for (const [path, ready] of [
    ['/virtual/stocks?q=s', 'result'],
    ['/virtual/stocks/AAPL?exchange=NASDAQ&currency=USD', 'price-chart'],
  ] as const) {
    await page.goto(`${DASH}${path}`)
    await expect(page.getByTestId(ready).first()).toBeVisible()
    const sideways = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth)
    expect(sideways, path).toBe(0)
    // Nor is any control cut off at the edge, outside the tables that scroll on their own.
    const cut = await page.evaluate(() =>
      [...document.querySelectorAll('main button, main input, main select, main a')]
        .filter((el) => el.closest('.scroll, details:not([open])') === null && el.getClientRects().length > 0)
        .filter((el) => el.getBoundingClientRect().right > document.documentElement.clientWidth)
        .map((el) => el.textContent || el.getAttribute('aria-label') || el.tagName),
    )
    expect(cut, path).toEqual([])
  }
  // The chart is drawn at 640 px until it has measured its box, so wait for the redraw at the phone's width.
  const tick = page.getByTestId('price-chart').locator('text.tick').first()
  await expect.poll(async () => (await tick.boundingBox())?.height ?? 0).toBeGreaterThan(9)
})

test('a stock’s price follows the market data as it comes, labelled delayed or live, and the chart asks again on a new bar', async ({ page }) => {
  const CONTROL = 'http://127.0.0.1:18760'
  await signIn(page)
  const errors = watchForErrors(page)
  const barsAsked: string[] = []
  page.on('request', (r) => {
    if (r.url().includes('/api/v1/market/MSFT/bars')) barsAsked.push(r.url())
  })
  expect((await page.request.post(`${CONTROL}/market/forget`)).status()).toBe(204)
  await page.goto(`${DASH}/paper/stocks/MSFT?exchange=NASDAQ&currency=USD`)
  await expect(page.getByRole('heading', { level: 1 })).toContainText('MSFT')
  await expect(page.getByTestId('quote')).toContainText('No live price yet.')
  await expect(page.getByTestId('streaming')).toHaveCount(0)
  await expect.poll(() => barsAsked.length).toBe(1)
  const post = (path: string, data: unknown) => page.request.post(`${CONTROL}${path}`, { data })
  // Another stock's price never shows here.
  expect((await post('/market/price', { symbol: 'AAPL', bid: '1', ask: '2', last: '1.5', atUtc: '2026-12-09T15:00:00Z', label: 'LIVE' })).status()).toBe(204)
  expect((await post('/market/price', { symbol: 'MSFT', bid: '410.10', ask: '410.20', last: '410.15', atUtc: '2026-12-09T15:00:05Z', label: 'DELAYED' })).status()).toBe(204)
  await expect(page.getByTestId('live-price')).toHaveText('410.15 USD')
  await expect(page.getByTestId('price-label')).toHaveText('Delayed')
  await expect(page.getByTestId('streaming')).toContainText('bid 410.10 · ask 410.20')
  await expect(page.getByTestId('streaming')).toContainText('Last trade at 10:00:05 New York')
  await expect(page.getByTestId('quote')).toHaveCount(0)
  await post('/market/price', { symbol: 'MSFT', bid: '411.00', ask: '411.04', last: '411.02', atUtc: '2026-12-09T15:00:06Z', label: 'LIVE' })
  await expect(page.getByTestId('live-price')).toHaveText('411.02 USD')
  await expect(page.getByTestId('price-label')).toHaveText('Live')
  // A complete minute bar: the chart asks for its bars again, once.
  await post('/market/bar', { symbol: 'MSFT', startUtc: '2026-12-09T15:00:00Z', label: 'LIVE' })
  await expect.poll(() => barsAsked.length, { timeout: 8000 }).toBe(2)
  // A page opened later has the newest price at once, from the quote route.
  await page.reload()
  await expect(page.getByTestId('live-price')).toHaveText('411.02 USD')
  expect(errors).toEqual([])
  await post('/market/forget', undefined)
})
