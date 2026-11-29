// A stock's page (UNI-6): its stored bars as the API gives them, with the latest close and change, the moving
// averages, a table with the same values, the bar sizes and dates in the address, the quote that isn't there yet,
// and a symbol with two listings asking which one.
import { expect, test } from 'vitest'
import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import { http, HttpResponse } from 'msw'
import type { Env, Quote, StockSearch } from '../api/types.gen'
import { renderAt } from '../test/render'
import { server } from '../test/server'
import { BASE, signedIn } from '../test/fixtures'
import { AAPL, dayBars, SHOP_CA, SHOP_US, setBars, stockCalls } from '../test/stocks'

async function open(path: string, symbol: string) {
  signedIn(true)
  const view = renderAt(path)
  await screen.findByRole('heading', { level: 1, name: new RegExp(`^${symbol}`) })
  return view
}

function tiles() {
  return [...screen.getByTestId('latest').querySelectorAll('.tile')].map((t) => [t.querySelector('dt')!.textContent, t.querySelector('dd')!.textContent])
}

test('a stock shows its newest stored bars, the latest close and change, and no quote yet', async () => {
  await open('/virtual/stocks/AAPL?exchange=NASDAQ&currency=USD', 'AAPL')
  expect(document.title).toBe('VIRTUAL · AAPL · Trading')
  expect(await screen.findByRole('heading', { level: 1, name: 'AAPL Apple Inc' })).toBeTruthy()
  expect(await screen.findByText('NASDAQ · USD')).toBeTruthy()
  await screen.findByTestId('latest')
  expect(tiles()).toEqual([
    ['Last stored close', '159 USD'],
    ['Change from the bar before', '+1 (+0.63 %)'],
    ['Volume', '60,000'],
    ['Day', '2026-03-01 historical'],
  ])
  expect(screen.getByTestId('last-change').className).toBe('pnl-up')
  expect((await screen.findByTestId('quote')).textContent).toMatch(/^Quotes are not available yet\. Quotes come from IBKR's market data/)
  const chart = screen.getByTestId('price-chart')
  expect(chart.getAttribute('data-drawn')).toBe('candles')
  expect(chart.querySelectorAll('rect:not(.volume)')).toHaveLength(60)
  expect(chart.querySelector('[data-testid="sma20"]')?.getAttribute('d')?.split('L')).toHaveLength(41)
  expect(chart.querySelector('[data-testid="sma50"]')?.getAttribute('d')?.split('L')).toHaveLength(11)
  const rows = within(screen.getByTestId('bars-table')).getAllByRole('row')
  expect(rows).toHaveLength(61)
  expect([...rows[60]!.querySelectorAll('td')].map((c) => c.textContent)).toEqual([
    '2026-03-01',
    '158',
    '160',
    '157',
    '159',
    '+1 (+0.63 %)',
    '60,000',
    '149.5',
    '134.5',
  ])
  expect([...rows[1]!.querySelectorAll('td')].map((c) => c.textContent).slice(5)).toEqual(['—', '1,000', '—', '—'])
  expect(stockCalls).toContain('bars AAPL exchange=NASDAQ&currency=USD&interval=1d')
})

test('the tooltip follows the keys and shows every figure of the bar', async () => {
  await open('/paper/stocks/AAPL?exchange=NASDAQ&currency=USD', 'AAPL')
  const chart = await screen.findByTestId('price-chart')
  fireEvent.focus(chart)
  const tip = await screen.findByRole('status')
  expect(tip.textContent).toBe('2026-03-01159 USD +1 (+0.63 %)open 158 · high 160 · low 157volume 60,000averages 149.5 (20) · 134.5 (50)')
  fireEvent.keyDown(chart, { key: 'Home' })
  expect(screen.getByRole('status').textContent).toBe('2026-01-01100 USDopen 99 · high 101 · low 98volume 1,000')
  fireEvent.keyDown(chart, { key: 'Escape' })
  expect(screen.queryByRole('status')).toBeNull()
})

test('the bar size and the dates are in the address, and a size with no stored bars says so', async () => {
  const { router } = await open('/virtual/stocks/AAPL?exchange=NASDAQ&currency=USD', 'AAPL')
  await screen.findByTestId('price-chart')
  const sizes = screen.getByRole('navigation', { name: 'Bar size' })
  expect(within(sizes).getByRole('link', { name: 'Days' }).getAttribute('aria-current')).toBe('page')
  fireEvent.click(within(sizes).getByRole('link', { name: 'Minutes' }))
  expect(await screen.findByText('No stored bars for these dates.')).toBeTruthy()
  expect(router.state.location.search).toBe('?exchange=NASDAQ&currency=USD&interval=1m')
  expect(within(sizes).getByRole('link', { name: 'Minutes' }).getAttribute('aria-current')).toBe('page')
  const dates = screen.getByRole('form', { name: 'Dates' })
  fireEvent.change(within(dates).getByLabelText('From'), { target: { value: '2026-11-27' } })
  fireEvent.change(within(dates).getByLabelText('To'), { target: { value: '2026-11-27' } })
  fireEvent.click(within(dates).getByRole('button', { name: 'Show' }))
  await waitFor(() => expect(stockCalls).toContain('bars AAPL exchange=NASDAQ&currency=USD&interval=1m&from=2026-11-27&to=2026-11-27'))
  expect(router.state.location.search).toBe('?exchange=NASDAQ&currency=USD&interval=1m&from=2026-11-27&to=2026-11-27')
  fireEvent.click(within(screen.getByRole('form', { name: 'Dates' })).getByRole('button', { name: 'Latest bars' }))
  await waitFor(() => expect(router.state.location.search).toBe('?exchange=NASDAQ&currency=USD&interval=1m'))
})

test('a bar size the page doesn’t know is a day chart', async () => {
  await open('/virtual/stocks/AAPL?exchange=NASDAQ&currency=USD&interval=1h', 'AAPL')
  await screen.findByTestId('price-chart')
  expect(stockCalls.filter((c) => c.startsWith('bars'))).toEqual(['bars AAPL exchange=NASDAQ&currency=USD&interval=1d'])
  const sizes = screen.getByRole('navigation', { name: 'Bar size' })
  expect(within(sizes).getByRole('link', { name: 'Days' }).getAttribute('aria-current')).toBe('page')
})

test('a fall reads in the falling colour', async () => {
  const bars = dayBars(3)
  setBars(AAPL, [...bars.slice(0, 2), { ...bars[2]!, close: '99.5', change: '-1.5', changePct: '-1.49' }])
  await open('/virtual/stocks/AAPL?exchange=NASDAQ&currency=USD', 'AAPL')
  expect((await screen.findByTestId('last-change')).textContent).toBe('-1.5 (-1.49 %)')
  expect(screen.getByTestId('last-change').className).toBe('pnl-down')
})

test('a first bar with nothing before it reads as no change', async () => {
  setBars(AAPL, dayBars(1))
  await open('/virtual/stocks/AAPL?exchange=NASDAQ&currency=USD', 'AAPL')
  expect((await screen.findByTestId('last-change')).textContent).toBe('—')
  expect(screen.getByTestId('last-change').className).toBe('')
})

test('once quotes are available the note about them goes', async () => {
  let asked = false
  server.use(
    http.get(`${BASE}/api/v1/market/:symbol/quote`, () => {
      asked = true
      return HttpResponse.json({ stock: AAPL, available: true, reason: null } satisfies Quote)
    }),
  )
  await open('/virtual/stocks/AAPL?exchange=NASDAQ&currency=USD', 'AAPL')
  await screen.findByTestId('price-chart')
  await waitFor(() => expect(asked).toBe(true))
  await new Promise((done) => setTimeout(done, 50))
  expect(screen.queryByTestId('quote')).toBeNull()
})

test('the listings offered are only the symbol’s own, not every stock the search finds', async () => {
  server.use(
    http.get(`${BASE}/api/v1/instruments`, () =>
      HttpResponse.json({ q: 'SHOP', stocks: [SHOP_US, SHOP_CA, { ...SHOP_US, instrumentId: '50000000-0000-4000-8000-000000000099', symbol: 'SHOPX', name: 'Shopx Ltd' }], more: false } satisfies StockSearch),
    ),
  )
  await open('/paper/stocks/SHOP', 'SHOP')
  await waitFor(() => expect(screen.getAllByRole('link', { name: /^SHOP/ })).toHaveLength(2))
  expect(screen.getAllByRole('link', { name: /^SHOP/ }).map((l) => l.textContent)).toEqual(['SHOP on NYSE in USD', 'SHOP on TSX in CAD'])
})

test('a symbol with two listings asks which one, and each link names its listing', async () => {
  const env: Env = 'live'
  await open(`/${env}/stocks/SHOP`, 'SHOP')
  expect(await screen.findByText('SHOP is listed on NYSE in USD and TSX in CAD: choose one with exchange and currency. Which one?')).toBeTruthy()
  const links = await screen.findAllByRole('link', { name: /^SHOP on / })
  expect(links.map((l) => [l.textContent, l.getAttribute('href')])).toEqual([
    ['SHOP on NYSE in USD', '/live/stocks/SHOP?exchange=NYSE&currency=USD'],
    ['SHOP on TSX in CAD', '/live/stocks/SHOP?exchange=TSX&currency=CAD'],
  ])
  fireEvent.click(links[1]!)
  expect(await screen.findByText('TSX · CAD')).toBeTruthy()
  expect(await screen.findByText('No stored bars for these dates.')).toBeTruthy()
})

test('a symbol nobody has stored says so', async () => {
  signedIn(true)
  renderAt('/virtual/stocks/ZZZ')
  await waitFor(() => expect(screen.getAllByRole('alert').map((a) => a.textContent)).toContain('No such stock'))
  expect(screen.getByRole('link', { name: 'All Virtual stocks' }).getAttribute('href')).toBe('/virtual/stocks')
})
