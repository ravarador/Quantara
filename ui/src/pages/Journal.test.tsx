// The journal (JRN-1, JRN-4): the rows the filters keep, the totals exactly as the API gives them, the filters in
// the address, the links to the review and the CSV export, and Virtual's simulated marks (criterion 8).
import { expect, test } from 'vitest'
import { act, fireEvent, screen, within } from '@testing-library/react'
import { http, HttpResponse } from 'msw'
import type { Env, Journal, Totals } from '../api/types.gen'
import { newYork } from '../format'
import { renderAt } from '../test/render'
import { server } from '../test/server'
import { asked, BASE, problem, signedIn } from '../test/fixtures'
import { expectedTotals, keep, shownTotals, totalsOf, TRADES } from '../test/journal'

const NAME: Record<Env, string> = { virtual: 'Virtual', paper: 'Paper', live: 'Live' }

async function open(path: string) {
  signedIn(true)
  const view = renderAt(path)
  const env = path.split('/')[1] as Env
  await screen.findByRole('heading', { level: 1, name: `${NAME[env]} journal` })
  return view
}

function rows() {
  return screen.queryAllByTestId('trade')
}

function cells(row: HTMLElement) {
  return [...row.querySelectorAll('th, td')].map((c) => c.textContent)
}

test('Virtual shows the first 100 trades, every one marked simulated, and "Show more" adds the rest', async () => {
  await open('/virtual/journal')
  await screen.findByTestId('totals')
  expect(document.title).toBe('VIRTUAL · Journal · Trading')
  expect(asked).toContain('trades virtual ')
  expect(rows()).toHaveLength(100)
  expect(shownTotals()).toEqual(expectedTotals(totalsOf(TRADES.virtual)))
  expect(screen.getByTestId('totals').textContent).toMatch(/^Every closed trade: 130 trades, net /)
  expect(within(screen.getByTestId('totals')).getByText('simulated')).toBeTruthy()
  expect(rows().every((r) => within(r).queryByText('simulated') !== null)).toBe(true)
  expect(screen.getByText(/Showing 100 of 130\./)).toBeTruthy()
  fireEvent.click(screen.getByRole('button', { name: 'Show 30 more' }))
  expect(rows()).toHaveLength(130)
  expect(screen.queryByText(/Showing/)).toBeNull()
  // The rows come as the API sorted them, oldest close first.
  expect(rows().map((r) => cells(r)[0])).toEqual(TRADES.virtual.map((t) => `${t.sessionDate} ${newYork(t.closedUtc).slice(11, 16)}`))
})

test('a row reads as one round trip, and its details say why it entered and left', async () => {
  await open('/virtual/journal')
  const first = (await screen.findAllByTestId('trade'))[0]!
  expect(cells(first)).toEqual([
    // 15:00 UTC is 10:00 in New York (EST), whatever zone this PC is in.
    '2026-11-02 10:00',
    'AAPL',
    'ORB v1',
    'Virtual main',
    '10',
    '187.25 → 188.5 USD',
    '1 h',
    '-18.00 USD',
    '-18.00 simulated',
    'STOP Details',
  ])
  expect(within(first).getByTestId('trade-net-cad').className).toContain('pnl-down')
  const toggle = within(first).getByRole('button', { name: 'Details' })
  expect(toggle.getAttribute('aria-expanded')).toBe('false')
  fireEvent.click(toggle)
  expect(toggle.getAttribute('aria-expanded')).toBe('true')
  const facts = document.querySelector('tr.details dl')!
  const pairs = [...facts.querySelectorAll('dt')].map((dt) => [dt.textContent, dt.nextElementSibling?.textContent])
  expect(pairs).toEqual([
    ['Opened', '2026-11-02 09:00:00 New York'],
    ['Closed', '2026-11-02 10:00:00 New York'],
    ['Why it entered', 'Broke the opening range on volume'],
    ['Why it exited', 'STOP (stop filled 2 cents through)'],
    ['Market regime at entry', 'TREND_UP'],
    ['Gross, fees, net', '-17.00 USD, 1.00 USD, -18.00 USD'],
    ['FX at close', '1.4012 CAD per USD'],
    ['Fees in CAD', '1.00 CAD'],
    ['Worst and best move while open', '-0.42 % and 1.3 %'],
    ['Fills', 'Simulated in tradingd, never sent to IBKR'],
  ])
  fireEvent.click(within(first).getByRole('button', { name: 'Hide' }))
  expect(document.querySelector('tr.details')).toBeNull()
})

test('Paper shows its trades with no simulated mark anywhere', async () => {
  await open('/paper/journal')
  await screen.findAllByTestId('trade')
  expect(document.title).toBe('PAPER · Journal · Trading')
  expect(rows()).toHaveLength(6)
  expect(shownTotals()).toEqual(expectedTotals(totalsOf(TRADES.paper)))
  expect(screen.queryByText('simulated')).toBeNull()
  expect(screen.queryByText(/Showing/)).toBeNull()
  // A CAD stock needs no rate; its details don't claim one is missing.
  const shop = rows().find((r) => cells(r)[1] === 'SHOP')!
  fireEvent.click(within(shop).getByRole('button', { name: 'Details' }))
  expect(screen.getByText('None needed')).toBeTruthy()
  expect(screen.queryByText('Fills')).toBeNull()
})

test('a trade with no CAD result yet is counted but says so, in its row and under the totals', async () => {
  await open('/virtual/journal')
  await screen.findByTestId('totals')
  expect(totalsOf(TRADES.virtual).withoutCad).toBe(4)
  expect(screen.getByTestId('total-without-cad').textContent).toBe(
    '4 trades have no CAD result yet (a USD trade with no closing rate), so they are counted but not in the amounts.',
  )
  expect(screen.getAllByText('none yet')).toHaveLength(4)
})

test('one such trade reads in the singular', async () => {
  await open('/virtual/journal?from=2026-11-08&to=2026-11-08')
  await screen.findAllByTestId('trade')
  expect(rows()).toHaveLength(5)
  expect(screen.getByTestId('totals').textContent).toMatch(/^Closed on 2026-11-08: 5 trades/)
  expect(screen.getByTestId('total-without-cad').textContent).toBe(
    '1 trade has no CAD result yet (a USD trade with no closing rate), so it is counted but not in the amounts.',
  )
  const none = rows().find((r) => within(r).queryByText('none yet') !== null)!
  fireEvent.click(within(none).getByRole('button', { name: 'Details' }))
  expect(screen.getByText('None recorded')).toBeTruthy()
})

test('the filters go into the address, in capitals, and the links and the export take the same filters', async () => {
  const { router } = await open('/virtual/journal')
  await screen.findByTestId('totals')
  const form = screen.getByRole('form', { name: 'Filters' })
  fireEvent.change(within(form).getByLabelText('Closed from'), { target: { value: '2026-11-05' } })
  fireEvent.change(within(form).getByLabelText('to'), { target: { value: '2026-11-20' } })
  fireEvent.change(within(form).getByLabelText('Strategy'), { target: { value: ' orb ' } })
  fireEvent.change(within(form).getByLabelText('Stock'), { target: { value: 'aapl' } })
  expect(within(form).queryByLabelText('Group by')).toBeNull()
  fireEvent.click(within(form).getByRole('button', { name: 'Show' }))
  const query = 'from=2026-11-05&to=2026-11-20&strategy=ORB&symbol=AAPL'
  expect(router.state.location.search).toBe(`?${query}`)
  // The fields show what was sent: trimmed, in capitals.
  expect((within(form).getByLabelText('Strategy') as HTMLInputElement).value).toBe('ORB')
  expect((within(form).getByLabelText('Stock') as HTMLInputElement).value).toBe('AAPL')
  await screen.findByText(/^Closed from 2026-11-05 to 2026-11-20, strategy ORB, stock AAPL:/)
  expect(asked.filter((a) => a.startsWith('trades'))).toEqual(['trades virtual ', `trades virtual ${query}`])
  const kept = keep(TRADES.virtual, { from: '2026-11-05', to: '2026-11-20', strategy: 'ORB', symbol: 'AAPL' })
  expect(kept.length).toBeGreaterThan(0)
  expect(rows()).toHaveLength(kept.length)
  expect(shownTotals()).toEqual(expectedTotals(totalsOf(kept)))
  expect(rows().every((r) => cells(r)[1] === 'AAPL' && cells(r)[2]!.startsWith('ORB v'))).toBe(true)
  expect(screen.getByRole('link', { name: 'Review these trades' }).getAttribute('href')).toBe(`/virtual/review?${query}`)
  const csv = screen.getByRole('link', { name: 'Download as CSV' })
  expect(csv.getAttribute('href')).toBe(`/api/v1/env/virtual/trades.csv?${query}`)
  expect(csv.hasAttribute('download')).toBe(true)

  fireEvent.click(within(form).getByRole('button', { name: 'Clear filters' }))
  expect(router.state.location.search).toBe('')
  await screen.findByText(/^Every closed trade:/)
  expect((within(form).getByLabelText('Stock') as HTMLInputElement).value).toBe('')
  expect(screen.getByRole('link', { name: 'Download as CSV' }).getAttribute('href')).toBe('/api/v1/env/virtual/trades.csv')
})

test('an address changed from outside the form shows in the form', async () => {
  const { router } = await open('/paper/journal?symbol=AAPL')
  await screen.findByText(/^stock AAPL:/)
  const stock = screen.getByLabelText('Stock') as HTMLInputElement
  expect(stock.value).toBe('AAPL')
  await act(() => router.navigate('/paper/journal?symbol=MSFT&from=2026-11-02'))
  await screen.findByText(/^Closed on or after 2026-11-02, stock MSFT:/)
  expect(stock.value).toBe('MSFT')
  expect((screen.getByLabelText('Closed from') as HTMLInputElement).value).toBe('2026-11-02')
  expect(shownTotals()).toEqual(expectedTotals(totalsOf(keep(TRADES.paper, { from: '2026-11-02', to: null, strategy: null, symbol: 'MSFT' }))))
})

test('the totals are the API’s, not a sum the page works out', async () => {
  server.use(
    http.get(`${BASE}/api/v1/env/paper/trades`, () => {
      const totals: Totals = { trades: 7, withoutCad: 0, wins: 4, losses: 3, netCad: '1234567.89', feesCad: '1000.10' }
      return HttpResponse.json({ env: 'paper', filters: { from: null, to: null, strategy: null, symbol: null }, trades: TRADES.paper, totals } satisfies Journal)
    }),
  )
  await open('/paper/journal')
  await screen.findAllByTestId('trade')
  expect(rows()).toHaveLength(6)
  expect(shownTotals()).toEqual({ trades: '7 trades', net: '+1,234,567.89 CAD', fees: '1,000.10 CAD', wins: '4', losses: '3', withoutCad: null })
  expect(screen.getByTestId('total-net').className).toContain('pnl-up')
})

test('no trades: the totals read zero and the page says nothing matches', async () => {
  await open('/live/journal')
  await screen.findByText('No closed trades match these filters.')
  expect(shownTotals()).toEqual({ trades: '0 trades', net: '0.00 CAD', fees: '0.00 CAD', wins: '0', losses: '0', withoutCad: null })
  expect(screen.getByTestId('total-net').className).toContain('pnl-flat')
  expect(screen.queryByRole('table')).toBeNull()
})

test('dates the wrong way round are refused with the API’s reason', async () => {
  await open('/paper/journal?from=2026-11-10&to=2026-11-01')
  expect((await screen.findByRole('alert')).textContent).toBe('Bad request: from (2026-11-10) is after to (2026-11-01)')
  expect(screen.queryByTestId('totals')).toBeNull()
})

test('too many trades for one page: the API says to choose fewer dates, and the page passes it on', async () => {
  server.use(
    http.get(`${BASE}/api/v1/env/virtual/trades`, () =>
      problem(422, 'VALIDATION', 'Bad request', 'More than 20000 trades match. Choose a shorter range of dates.'),
    ),
  )
  await open('/virtual/journal')
  expect((await screen.findByRole('alert')).textContent).toBe('Bad request: More than 20000 trades match. Choose a shorter range of dates.')
})

test('the database being away shows as that, not as an empty journal', async () => {
  server.use(http.get(`${BASE}/api/v1/env/virtual/trades`, () => problem(503, 'DB_UNAVAILABLE', 'Database unavailable')))
  await open('/virtual/journal')
  expect((await screen.findByRole('alert')).textContent).toMatch(/can't reach its database/)
  expect(screen.queryByText('No closed trades match these filters.')).toBeNull()
})
