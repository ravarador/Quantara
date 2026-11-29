// The review (JRN-2, JRN-3): the figures and groups as the API gives them, the grouping in the address, the links
// back to the journal, the two charts with their tables, and criterion 10 as the person sees it: for every filter,
// the review's totals read exactly as the journal's.
import { expect, test } from 'vitest'
import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import { http, HttpResponse } from 'msw'
import type { Env, GroupBy, Review, Stats } from '../api/types.gen'
import { renderAt } from '../test/render'
import { server } from '../test/server'
import { asked, BASE, problem, signedIn } from '../test/fixtures'
import { expectedTotals, keep, reviewOf, shownTotals, totalsOf, TRADES } from '../test/journal'
import { GROUP_BY } from '../trades'

const NAME: Record<Env, string> = { virtual: 'Virtual', paper: 'Paper', live: 'Live' }
const NO_FILTERS = { from: null, to: null, strategy: null, symbol: null }

async function open(path: string) {
  signedIn(true)
  const view = renderAt(path)
  const env = path.split('/')[1] as Env
  await screen.findByRole('heading', { level: 1, name: `${NAME[env]} review` })
  await screen.findByTestId('totals')
  return view
}

function groups() {
  return screen.getAllByTestId('group').map((r) => {
    const link = r.querySelector('th a')
    return { label: r.querySelector('th')!.textContent, href: link === null ? null : link.getAttribute('href'), trades: r.querySelector('td')!.textContent }
  })
}

function tiles() {
  return [...screen.getByTestId('figures').querySelectorAll('.tile')].map((t) => [t.querySelector('dt')!.textContent, t.querySelector('dd')!.textContent])
}

function answer(env: Env, total: Partial<Stats>): Review {
  const r = reviewOf(env, NO_FILTERS, 'strategy')
  return { ...r, total: { ...r.total, ...total } }
}

test('Virtual opens grouped by strategy, with the totals, the figures and each group linking to its trades', async () => {
  await open('/virtual/review')
  expect(document.title).toBe('VIRTUAL · Review · Trading')
  expect(asked.filter((a) => !a.startsWith('accounts')).sort()).toEqual(['equity virtual ', 'performance virtual groupBy=strategy'])
  const want = reviewOf('virtual', NO_FILTERS, 'strategy')
  expect(shownTotals()).toEqual(expectedTotals(want.total.totals))
  expect(screen.getByTestId('totals').textContent).toMatch(/^Every closed trade: 130 trades/)
  expect(screen.getByRole('heading', { level: 2, name: 'By strategy' })).toBeTruthy()
  expect(groups()).toEqual([
    { label: 'ORB v1', href: '/virtual/journal?strategy=ORB', trades: String(want.groups[0]!.stats.totals.trades) },
    { label: 'ORB v2', href: '/virtual/journal?strategy=ORB', trades: String(want.groups[1]!.stats.totals.trades) },
    { label: 'VWAP_RECLAIM v1', href: '/virtual/journal?strategy=VWAP_RECLAIM', trades: String(want.groups[2]!.stats.totals.trades) },
    { label: 'No strategy', href: null, trades: String(want.groups[3]!.stats.totals.trades) },
  ])
  expect(groups().reduce((n, g) => n + Number(g.trades), 0)).toBe(130)
  // Virtual's money is simulated: the totals and the equity both say so.
  expect(screen.getAllByText('simulated')).toHaveLength(2)
  expect(screen.getByRole('link', { name: 'Open these trades in the journal' }).getAttribute('href')).toBe('/virtual/journal')
})

test('the figures read as the API gives them: percent, factor, signed amounts and the drawdown as a loss', async () => {
  const total: Partial<Stats> = {
    totals: { trades: 8, withoutCad: 1, wins: 2, losses: 3, netCad: '4.43', feesCad: '19.47' },
    winRatePct: '28.6',
    grossWinCad: '40.00',
    grossLossCad: '-30.00',
    avgWinCad: '20.00',
    avgLossCad: '-10.00',
    profitFactor: '1.33',
    expectancyCad: '0.63',
    maxDrawdownCad: '10.01',
    avgHoldingMinutes: 579,
    overnight: 1,
  }
  server.use(http.get(`${BASE}/api/v1/env/paper/performance`, () => HttpResponse.json(answer('paper', total))))
  await open('/paper/review')
  expect(tiles()).toEqual([
    ['Win rate', '28.6 %'],
    ['Profit factor', '1.33'],
    ['Average trade', '+0.63 CAD'],
    ['Average win', '+20.00 CAD'],
    ['Average loss', '-10.00 CAD'],
    ['Gross wins', '+40.00 CAD'],
    ['Gross losses', '-30.00 CAD'],
    ['Max drawdown', '-10.01 CAD'],
    ['Average hold', '9 h 39 min'],
    ['Held overnight', '1'],
  ])
  expect(shownTotals()).toEqual({
    trades: '8 trades',
    net: '+4.43 CAD',
    fees: '19.47 CAD',
    wins: '2',
    losses: '3',
    withoutCad: '1 trade has no CAD result yet (a USD trade with no closing rate), so it is counted but not in the amounts.',
  })
  expect(screen.queryByText('simulated')).toBeNull()
})

test('with no losing trade the profit factor says so, and with no trades every figure is a dash', async () => {
  const wins: Partial<Stats> = {
    totals: { trades: 2, withoutCad: 0, wins: 2, losses: 0, netCad: '12.00', feesCad: '2.00' },
    winRatePct: '100.0',
    avgLossCad: null,
    profitFactor: null,
    maxDrawdownCad: '0.00',
  }
  server.use(http.get(`${BASE}/api/v1/env/paper/performance`, () => HttpResponse.json(answer('paper', wins))))
  await open('/paper/review')
  expect(screen.getByTestId('profit-factor').textContent).toBe('No losses')
  expect(screen.getByTestId('drawdown').textContent).toBe('0.00 CAD')
  expect(screen.getByTestId('win-rate').textContent).toBe('100.0 %')
  expect(tiles()[4]).toEqual(['Average loss', '—'])
})

test('no trades: dashes, zero totals, and no groups or days', async () => {
  await open('/live/review')
  expect(tiles()).toEqual([
    ['Win rate', '—'],
    ['Profit factor', '—'],
    ['Average trade', '—'],
    ['Average win', '—'],
    ['Average loss', '—'],
    ['Gross wins', '0.00 CAD'],
    ['Gross losses', '0.00 CAD'],
    ['Max drawdown', '0.00 CAD'],
    ['Average hold', '—'],
    ['Held overnight', '0'],
  ])
  expect(screen.getByText('No closed trades match these filters.')).toBeTruthy()
  expect(screen.getByText('No closed trades on these days.')).toBeTruthy()
  expect(await screen.findByText('No daily snapshots for these dates yet.')).toBeTruthy()
})

test('the grouping goes into the address; a stock group links to its stock with the other filters kept', async () => {
  const { router } = await open('/virtual/review?from=2026-11-05')
  const form = screen.getByRole('form', { name: 'Filters' })
  const select = within(form).getByLabelText('Group by') as HTMLSelectElement
  expect([...select.options].map((o) => o.textContent)).toEqual(GROUP_BY.map((g) => g.label))
  expect(select.value).toBe('strategy')
  fireEvent.change(select, { target: { value: 'stock' } })
  fireEvent.click(within(form).getByRole('button', { name: 'Show' }))
  expect(router.state.location.search).toBe('?from=2026-11-05&groupBy=stock')
  await screen.findByRole('heading', { level: 2, name: 'By stock' })
  expect(asked).toContain('performance virtual from=2026-11-05&groupBy=stock')
  expect(groups().map((g) => [g.label, g.href])).toEqual(
    ['AAPL', 'MSFT', 'NVDA', 'SHOP'].map((s) => [s, `/virtual/journal?from=2026-11-05&symbol=${s}`]),
  )
  // Clearing the filters keeps the grouping.
  fireEvent.click(within(form).getByRole('button', { name: 'Clear filters' }))
  expect(router.state.location.search).toBe('?groupBy=stock')
  await screen.findByText(/^Every closed trade:/)
  expect(groups()[0]!.href).toBe('/virtual/journal?symbol=AAPL')
})

test.each(['regime', 'weekday', 'overnight'] as GroupBy[])('grouped by %s, the groups have no journal filter, so no link', async (by) => {
  await open(`/virtual/review?groupBy=${by}`)
  const label = GROUP_BY.find((g) => g.key === by)!.label
  expect(screen.getByRole('heading', { level: 2, name: `By ${label.toLowerCase()}` })).toBeTruthy()
  const want = reviewOf('virtual', NO_FILTERS, by).groups
  expect(groups()).toEqual(want.map((g) => ({ label: g.label, href: null, trades: String(g.stats.totals.trades) })))
  expect(want.length).toBeGreaterThan(1)
})

test('an unknown grouping falls back to strategy', async () => {
  await open('/paper/review?groupBy=moon')
  expect(screen.getByRole('heading', { level: 2, name: 'By strategy' })).toBeTruthy()
  expect(asked).toContain('performance paper groupBy=strategy')
})

test('the equity takes only the dates: the strategy and stock filters are not sent for it', async () => {
  await open('/paper/review?from=2026-11-24&strategy=ORB&symbol=AAPL')
  expect(asked).toContain('performance paper from=2026-11-24&strategy=ORB&symbol=AAPL&groupBy=strategy')
  expect(asked).toContain('equity paper from=2026-11-24')
  const table = await screen.findByTestId('equity-table')
  const rows = [...table.querySelectorAll('tbody tr')].map((r) => [...r.querySelectorAll('td')].map((c) => c.textContent))
  expect(rows.map((r) => `${r[0]} ${r[1]}`)).toEqual([
    '2026-11-24 Paper main',
    '2026-11-25 Paper main',
    '2026-11-26 Paper main',
    '2026-11-27 Paper main',
    '2026-11-25 Paper swing',
    '2026-11-26 Paper swing',
    '2026-11-27 Paper swing',
  ])
  expect(rows[1]).toEqual(['2026-11-25', 'Paper main', '9,985.00', '-55.00', '-3.10', '4.20', '0.00 %'])
  // Two accounts: a legend names each line.
  expect([...screen.getByRole('list', { name: 'Accounts' }).querySelectorAll('li')].map((li) => li.textContent)).toEqual(['Paper main', 'Paper swing'])
})

test('one account needs no legend; the chart title names it', async () => {
  await open('/virtual/review')
  const chart = await screen.findByTestId('equity-chart')
  expect(chart.querySelector('title')!.textContent).toBe('Equity in CAD by day, 2026-11-23 to 2026-11-27')
  expect(screen.queryByRole('list', { name: 'Accounts' })).toBeNull()
})

test('the equity chart’s tooltip follows the keyboard and gives each account’s value', async () => {
  await open('/paper/review')
  const chart = await screen.findByTestId('equity-chart')
  const figure = chart.closest('figure')!
  fireEvent.focus(chart)
  const tip = within(figure).getByRole('status')
  expect(tip.textContent).toBe('2026-11-2710,090.00 CAD Paper main5,010.00 CAD Paper swing')
  fireEvent.keyDown(chart, { key: 'Home' })
  expect(within(figure).getByRole('status').textContent).toBe('2026-11-2310,000.00 CAD Paper main— Paper swing')
  fireEvent.keyDown(chart, { key: 'ArrowRight' })
  expect(within(figure).getByRole('status').textContent).toMatch(/^2026-11-24/)
  fireEvent.keyDown(chart, { key: 'Escape' })
  expect(within(figure).queryByRole('status')).toBeNull()
})

test('each day’s result: a column per day, a tooltip on the keyboard, and the same values in the table', async () => {
  await open('/virtual/review')
  const want = reviewOf('virtual', NO_FILTERS, 'strategy').daily
  expect(want).toHaveLength(26)
  const chart = screen.getByTestId('daily-chart')
  const figure = chart.closest('figure')!
  expect(chart.querySelectorAll('rect.hit')).toHaveLength(26)
  const ups = [...chart.querySelectorAll('path')].filter((p) => p.getAttribute('fill') === 'var(--viz-up)').length
  const downs = [...chart.querySelectorAll('path')].filter((p) => p.getAttribute('fill') === 'var(--viz-down)').length
  expect(ups).toBe(want.filter((d) => !d.netCad.startsWith('-') && d.netCad !== '0.00').length)
  expect(downs).toBe(want.filter((d) => d.netCad.startsWith('-')).length)
  fireEvent.focus(chart)
  const last = want[want.length - 1]!
  expect(within(figure).getByRole('status').textContent).toMatch(new RegExp(`^${last.date}.* CAD from 5 trades$`))
  fireEvent.keyDown(chart, { key: 'ArrowLeft' })
  expect(within(figure).getByRole('status').textContent).toMatch(new RegExp(`^${want[want.length - 2]!.date}`))
  fireEvent.pointerEnter(chart.querySelectorAll('rect.hit')[0]!)
  expect(within(figure).getByRole('status').textContent).toMatch(new RegExp(`^${want[0]!.date}`))
  fireEvent.pointerLeave(chart)
  expect(within(figure).queryByRole('status')).toBeNull()
  const table = screen.getByTestId('daily-table')
  expect([...table.querySelectorAll('tbody tr')].map((r) => r.querySelector('td')!.textContent)).toEqual(want.map((d) => d.date))
})

test('the review failing leaves the equity standing', async () => {
  server.use(http.get(`${BASE}/api/v1/env/paper/performance`, () => problem(503, 'DB_UNAVAILABLE', 'Database unavailable')))
  signedIn(true)
  renderAt('/paper/review')
  expect((await screen.findByRole('alert')).textContent).toMatch(/can't reach its database/)
  expect(await screen.findByTestId('equity-chart')).toBeTruthy()
  expect(screen.queryByTestId('totals')).toBeNull()
})

test('the equity failing leaves the review standing', async () => {
  server.use(http.get(`${BASE}/api/v1/env/virtual/equity-curve`, () => problem(500, 'INTERNAL', 'Internal error', 'snapshot query failed')))
  await open('/virtual/review')
  expect((await screen.findByRole('alert')).textContent).toBe('Something went wrong in the service (snapshot query failed). Its log has the details.')
  expect(screen.getByTestId('groups')).toBeTruthy()
})

/** The filters a person might try, as they'd sit in the address: none, each alone, together, and ones that keep nothing. */
const COMBOS = [
  '',
  'from=2026-11-05',
  'to=2026-11-12',
  'from=2026-11-05&to=2026-11-12',
  'from=2026-11-08&to=2026-11-08',
  'strategy=ORB',
  'strategy=VWAP_RECLAIM&symbol=MSFT',
  'symbol=SHOP',
  'from=2026-11-10&strategy=ORB&symbol=AAPL',
  'from=2026-11-03&to=2026-11-20&symbol=NVDA',
  'symbol=TSLA',
  'from=2026-12-20',
]

function filtersOf(query: string) {
  const q = new URLSearchParams(query)
  return { from: q.get('from'), to: q.get('to'), strategy: q.get('strategy'), symbol: q.get('symbol') }
}

/** Waits until the page shows an answer for this query, not the one before it. */
async function settled(env: Env) {
  await waitFor(() => expect(document.querySelector('.refreshing')).toBeNull())
  await screen.findByTestId('totals')
  expect(screen.getByTestId('totals').closest('section')!.querySelector('h1')!.textContent).toMatch(new RegExp(`^${NAME[env]} `))
}

test.each(['virtual', 'paper'] as Env[])(
  'criterion 10 in %s: for every filter, the review’s totals read as the journal’s, by every grouping',
  async (env) => {
    signedIn(true)
    for (const [i, query] of COMBOS.entries()) {
      const want = expectedTotals(totalsOf(keep(TRADES[env], filtersOf(query))))
      const { router, unmount } = renderAt(`/${env}/journal${query === '' ? '' : `?${query}`}`)
      await screen.findByRole('heading', { level: 1, name: `${NAME[env]} journal` })
      await screen.findByTestId('totals')
      const journal = { what: screen.getByTestId('totals').textContent, totals: shownTotals() }
      expect(journal.totals, `journal ${query}`).toEqual(want)

      // The journal's link opens the review on the same trades.
      fireEvent.click(screen.getByRole('link', { name: 'Review these trades' }))
      await screen.findByRole('heading', { level: 1, name: `${NAME[env]} review` })
      await settled(env)
      expect(screen.getByTestId('totals').textContent, `review ${query}`).toBe(journal.what)
      expect(shownTotals(), `review ${query}`).toEqual(want)

      // Another grouping changes the groups, never the totals.
      const by = GROUP_BY[(i % (GROUP_BY.length - 1)) + 1]!
      fireEvent.change(screen.getByLabelText('Group by'), { target: { value: by.key } })
      fireEvent.click(screen.getByRole('button', { name: 'Show' }))
      await screen.findByRole('heading', { level: 2, name: `By ${by.label.toLowerCase()}` })
      await waitFor(() => expect(asked).toContain(`performance ${env} ${query === '' ? '' : `${query}&`}groupBy=${by.key}`))
      await settled(env)
      expect(shownTotals(), `review by ${by.key} ${query}`).toEqual(want)
      const shownGroups = screen.queryAllByTestId('group').reduce((n, r) => n + Number(r.querySelector('td')!.textContent), 0)
      expect(shownGroups, `the ${by.key} groups of ${query} hold every trade`).toBe(totalsOf(keep(TRADES[env], filtersOf(query))).trades)

      // And the review's link goes back to the same journal.
      fireEvent.click(screen.getByRole('link', { name: 'Open these trades in the journal' }))
      await screen.findByRole('heading', { level: 1, name: `${NAME[env]} journal` })
      await screen.findByTestId('totals')
      expect(router.state.location.search).toBe(query === '' ? '' : `?${query}`)
      expect(shownTotals(), `journal again ${query}`).toEqual(want)
      unmount()
    }
    // Every query was asked of both, with the same filters.
    for (const query of COMBOS) {
      expect(asked).toContain(`trades ${env} ${query}`)
      expect(asked).toContain(`performance ${env} ${query === '' ? '' : `${query}&`}groupBy=strategy`)
    }
  },
  30_000,
)
