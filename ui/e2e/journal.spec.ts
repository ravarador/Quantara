// The journal and the review in a real browser (Stage 5, B42; Doc 4): criterion 10 through the page as a person uses
// it (filters typed into the form, the links between the two pages), the CSV export adding up to the same totals,
// Virtual's simulated marks, and the charts drawing under the Content-Security-Policy.
import { readFile } from 'node:fs/promises'
import { expect, test, type Page } from '@playwright/test'
import { call, DASH, signIn, watchForErrors } from './helpers'

type Totals = { trades: number; withoutCad: number; wins: number; losses: number; netCad: string; feesCad: string }

/** "1234" cents → "+12.34 CAD", as the totals line reads. */
function cad(amount: string): string {
  const grouped = amount.replace(/^(-?)(\d+)/, (_, s: string, d: string) => `${s}${d.replace(/\B(?=(\d{3})+(?!\d))/g, ',')}`)
  if (amount.startsWith('-') || /^0+\.0+$/.test(amount)) return `${grouped} CAD`
  return `+${grouped} CAD`
}

async function totalsOnPage(page: Page) {
  const box = page.getByTestId('totals')
  await expect(box).toBeVisible()
  await expect(page.locator('.refreshing')).toHaveCount(0)
  return {
    line: (await box.locator('p').first().textContent()) ?? '',
    trades: (await page.getByTestId('total-trades').textContent()) ?? '',
    net: (await page.getByTestId('total-net').textContent()) ?? '',
    fees: (await page.getByTestId('total-fees').textContent()) ?? '',
    wins: (await page.getByTestId('total-wins').textContent()) ?? '',
    losses: (await page.getByTestId('total-losses').textContent()) ?? '',
  }
}

function asShown(t: Totals) {
  return {
    trades: t.trades === 1 ? '1 trade' : `${t.trades} trades`,
    net: cad(t.netCad),
    fees: `${cad(t.feesCad).replace(/^\+/, '')}`,
    wins: String(t.wins),
    losses: String(t.losses),
  }
}

/** Types the filters into the journal's form, as a person would, and waits for the answer. */
async function filter(page: Page, f: { from?: string; to?: string; strategy?: string; symbol?: string }) {
  const form = page.getByRole('form', { name: 'Filters' })
  await form.getByRole('button', { name: 'Clear filters' }).click()
  if (f.from) await form.getByLabel('Closed from').fill(f.from)
  if (f.to) await form.getByLabel('to', { exact: true }).fill(f.to)
  if (f.strategy) await form.getByLabel('Strategy').fill(f.strategy)
  if (f.symbol) await form.getByLabel('Stock').fill(f.symbol)
  await form.getByRole('button', { name: 'Show' }).click()
}

/** What the totals line says the filters kept, once the answer for them has come. */
function described(f: { from?: string; to?: string; strategy?: string; symbol?: string }): string {
  const parts: string[] = []
  if (f.from && f.to) parts.push(f.from === f.to ? `Closed on ${f.from}` : `Closed from ${f.from} to ${f.to}`)
  else if (f.from) parts.push(`Closed on or after ${f.from}`)
  else if (f.to) parts.push(`Closed on or before ${f.to}`)
  if (f.strategy) parts.push(`strategy ${f.strategy.toUpperCase()}`)
  if (f.symbol) parts.push(`stock ${f.symbol.toUpperCase()}`)
  return `${parts.length === 0 ? 'Every closed trade' : parts.join(', ')}:`
}

const FILTERS = [
  {},
  { from: '2026-11-10' },
  { to: '2026-11-18' },
  { from: '2026-11-05', to: '2026-11-20' },
  { strategy: 'orb' },
  { symbol: 'aapl' },
  { from: '2026-11-04', to: '2026-11-25', strategy: 'vwap_reclaim', symbol: 'msft' },
  { symbol: 'TSLA' },
]
const GROUPINGS = ['Stock', 'Market regime at entry', 'Weekday of entry', 'Intraday or overnight', 'Strategy']

test('criterion 10: for every filter typed into the journal, the review shows the same totals, as the API works them out', async ({ page }) => {
  await signIn(page)
  const errors = watchForErrors(page)
  for (const env of ['virtual', 'paper'] as const) {
    for (const [i, f] of FILTERS.entries()) {
      await page.goto(`${DASH}/${env}/journal`)
      await filter(page, f)
      await expect(page.getByTestId('totals').locator('p').first()).toContainText(described(f))
      const query = new URL(page.url()).search
      const journal = await totalsOnPage(page)
      const api = (await call(page, 'GET', `/api/v1/env/${env}/trades${query}`)).body as { totals: Totals; trades: unknown[] }
      expect({ ...journal, line: undefined }, `${env} journal ${query}`).toEqual({ ...asShown(api.totals), line: undefined })
      await expect(page.getByTestId('trade')).toHaveCount(api.trades.length)

      await page.getByRole('link', { name: 'Review these trades' }).click()
      await expect(page.getByRole('heading', { level: 1, name: /review$/ })).toBeVisible()
      expect(await totalsOnPage(page), `${env} review ${query}`).toEqual(journal)
      const review = (await call(page, 'GET', `/api/v1/env/${env}/performance${query}`)).body as { total: { totals: Totals } }
      expect(review.total.totals).toEqual(api.totals)

      const grouping = GROUPINGS[i % GROUPINGS.length]!
      await page.getByLabel('Group by').selectOption({ label: grouping })
      await page.getByRole('button', { name: 'Show' }).click()
      await expect(page.getByRole('heading', { level: 2, name: `By ${grouping.toLowerCase()}` })).toBeVisible()
      expect(await totalsOnPage(page), `${env} review by ${grouping} ${query}`).toEqual(journal)
      const inGroups = await page.getByTestId('group').evaluateAll((rows) => rows.reduce((n, r) => n + Number(r.querySelector('td')?.textContent), 0))
      expect(inGroups).toBe(api.totals.trades)
    }
  }
  expect(errors).toEqual([])
})

/** The CSV's rows as fields, for a file with no quoted line breaks. */
function parseCsv(text: string): string[][] {
  return text
    .split('\r\n')
    .filter((l) => l !== '')
    .map((line) => {
      const out: string[] = []
      let field = ''
      let quoted = false
      for (let k = 0; k < line.length; k++) {
        const c = line[k]!
        if (quoted) {
          if (c === '"' && line[k + 1] === '"') {
            field += '"'
            k++
          } else if (c === '"') quoted = false
          else field += c
        } else if (c === '"') quoted = true
        else if (c === ',') {
          out.push(field)
          field = ''
        } else field += c
      }
      out.push(field)
      return out
    })
}

function cents(s: string): bigint {
  const m = /^(-?)(\d+)\.(\d{2})$/.exec(s)
  if (m === null) throw new Error(`not to the cent: ${s}`)
  const c = BigInt(m[2]!) * 100n + BigInt(m[3]!)
  return m[1] === '-' ? -c : c
}

test('the CSV export holds the journal’s trades and adds up to its totals', async ({ page }) => {
  await signIn(page)
  await page.goto(`${DASH}/virtual/journal`)
  await filter(page, { from: '2026-11-05', to: '2026-11-22' })
  await expect(page.getByTestId('totals').locator('p').first()).toContainText(described({ from: '2026-11-05', to: '2026-11-22' }))
  const query = new URL(page.url()).search
  const api = (await call(page, 'GET', `/api/v1/env/virtual/trades${query}`)).body as { totals: Totals }
  await expect(page.getByTestId('total-trades')).toHaveText(`${api.totals.trades} trades`)
  const [download] = await Promise.all([page.waitForEvent('download'), page.getByRole('link', { name: 'Download as CSV' }).click()])
  expect(download.suggestedFilename()).toBe('trades-virtual-2026-11-05-to-2026-11-22.csv')
  const text = await readFile((await download.path())!, 'utf8')
  expect(text.charCodeAt(0)).toBe(0xfeff) // the BOM, so Excel reads it as UTF-8
  const [head, ...rows] = parseCsv(text.slice(1))
  expect(head).toHaveLength(27)
  expect(rows).toHaveLength(api.totals.trades)
  const col = (name: string) => head!.indexOf(name)
  const net = rows.map((r) => r[col('Net P&L (CAD)')]!).filter((v) => v !== '')
  expect(net.reduce((a, v) => a + cents(v), 0n)).toBe(cents(api.totals.netCad))
  const fees = rows.map((r) => r[col('Fees (CAD)')]!).filter((v) => v !== '')
  expect(fees.reduce((a, v) => a + cents(v), 0n)).toBe(cents(api.totals.feesCad))
  expect(rows.every((r) => r[col('Environment')] === 'VIRTUAL' && r[col('Simulated')] === 'yes')).toBe(true)
  expect(rows.map((r) => r[col('Session date (New York)')]!).every((d) => d >= '2026-11-05' && d <= '2026-11-22')).toBe(true)
})

test('Virtual marks every trade and the equity as simulated; Paper marks none', async ({ page }) => {
  await signIn(page)
  await page.goto(`${DASH}/virtual/journal`)
  const rows = page.getByTestId('trade')
  await expect(rows).toHaveCount(36)
  for (const r of await rows.all()) await expect(r.locator('.tag', { hasText: 'simulated' })).toBeVisible()
  await expect(page.getByTestId('totals').locator('.tag')).toHaveText('simulated')
  await page.goto(`${DASH}/virtual/review`)
  await expect(page.getByText('simulated', { exact: true })).toHaveCount(2)

  await page.goto(`${DASH}/paper/journal`)
  await expect(page.getByTestId('trade')).toHaveCount(12)
  await expect(page.getByText('simulated', { exact: true })).toHaveCount(0)
  await page.goto(`${DASH}/paper/review`)
  await expect(page.getByTestId('figures')).toBeVisible()
  await expect(page.getByText('simulated', { exact: true })).toHaveCount(0)
})

test('the charts draw under the Content-Security-Policy, and their tooltips follow the pointer', async ({ page }) => {
  await signIn(page)
  const errors = watchForErrors(page)
  await page.setViewportSize({ width: 1200, height: 1600 })
  await page.goto(`${DASH}/paper/review`)
  const daily = page.getByTestId('daily-chart')
  await expect(daily).toBeVisible()
  // Bars are coloured by the stylesheet's tokens, so a blocked style would leave them black.
  const fills = await daily.locator('path').evaluateAll((ps) => [...new Set(ps.map((p) => getComputedStyle(p).fill))])
  expect(fills.sort()).toEqual(['rgb(236, 70, 71)', 'rgb(37, 125, 224)'])
  const box = (await daily.boundingBox())!
  await page.mouse.move(box.x + box.width - 30, box.y + box.height / 2)
  const tip = daily.locator('xpath=..').getByRole('status')
  await expect(tip).toContainText(/CAD from \d+ trades?/)
  await page.mouse.move(box.x + box.width / 2, box.y - 40)
  await expect(tip).toHaveCount(0)

  const equity = page.getByTestId('equity-chart')
  await expect(equity).toBeVisible()
  const ebox = (await equity.boundingBox())!
  await page.mouse.move(ebox.x + ebox.width - 20, ebox.y + ebox.height / 2)
  await expect(equity.locator('xpath=..').getByRole('status')).toContainText('2026-11-27')
  await expect(equity.locator('path').first()).toHaveCSS('stroke-width', '2px')
  // The same values as a table, for anyone who can't read the chart.
  await page.getByText('Show as a table').last().click()
  await expect(page.getByTestId('equity-table')).toBeVisible()
  expect(errors).toEqual([])
})

test('dates the wrong way round are refused with the API’s reason, and a strategy no one uses keeps nothing', async ({ page }) => {
  await signIn(page)
  await page.goto(`${DASH}/paper/journal`)
  await filter(page, { from: '2026-11-20', to: '2026-11-02' })
  await expect(page.getByRole('alert')).toHaveText('Bad request: from (2026-11-20) is after to (2026-11-02)')
  await filter(page, { strategy: 'NOSUCH' })
  await expect(page.getByText('No closed trades match these filters.')).toBeVisible()
  await expect(page.getByTestId('total-trades')).toHaveText('0 trades')
})

test('at phone width neither page scrolls sideways, and the chart text stays readable', async ({ page }) => {
  await signIn(page)
  await page.setViewportSize({ width: 390, height: 844 })
  for (const path of ['/virtual/journal', '/virtual/review', '/paper/review']) {
    await page.goto(`${DASH}${path}`)
    await expect(page.getByTestId('totals')).toBeVisible()
    const sideways = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth)
    expect(sideways, path).toBe(0)
  }
  // The chart is drawn at its own width, so its 11 px labels are 11 px on screen. It is drawn at 640 px until it has
  // measured its box, so wait for the redraw at the phone's width.
  const tick = page.getByTestId('daily-chart').locator('text.tick').first()
  await expect.poll(async () => (await tick.boundingBox())?.height ?? 0).toBeGreaterThan(9)
})

test('a stock’s symbol in the journal opens its chart page', async ({ page }) => {
  await signIn(page)
  const errors = watchForErrors(page)
  await page.goto(`${DASH}/paper/journal`)
  const first = page.getByTestId('trade').first()
  const symbol = (await first.locator('th a.stock-link').textContent()) ?? ''
  expect(symbol).toMatch(/^[A-Z]+$/)
  await first.locator('th a.stock-link').click()
  await expect(page).toHaveURL(new RegExp(`/paper/stocks/${symbol}\\?currency=`))
  await expect(page.getByRole('heading', { level: 1 })).toContainText(symbol)
  expect(errors).toEqual([])
})
