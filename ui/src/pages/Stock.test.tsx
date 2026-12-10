// A stock's page (UNI-6): its stored bars as the API gives them, with the latest close and change, the moving
// averages, a table with the same values, the bar sizes and dates in the address, the quote that isn't there yet,
// and a symbol with two listings asking which one.
import { expect, test } from 'vitest'
import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import { http, HttpResponse } from 'msw'
import type { Env, LivePrice, Quote, StockSearch } from '../api/types.gen'
import { renderAt } from '../test/render'
import { server } from '../test/server'
import { BASE, signedIn } from '../test/fixtures'
import { AAPL, dayBars, dropSockets, followed, push, SHOP_CA, SHOP_US, setBars, stockCalls } from '../test/stocks'
import { newer, socketUrl } from '../live'
import { daysBefore, rangeOf } from '../stocks'

const PRICE: LivePrice = { symbol: 'AAPL', bid: '159.4', ask: '159.6', last: '159.5', atUtc: '2026-03-02T15:00:05Z', label: 'DELAYED' }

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
  expect(screen.getByTestId('last-close').textContent).toBe('159 USD')
  expect(screen.getByTestId('last-change').textContent).toBe('+1 (+0.63 %)')
  expect(screen.getByTestId('price-label').textContent).toBe('Stored')
  expect(screen.getByTestId('latest').querySelector('.as-of')!.textContent).toBe('Stored Close of 2026-03-01')
  expect(tiles()).toEqual([
    ['Open', '158'],
    ['High', '160'],
    ['Low', '157'],
    ['Volume', '60,000'],
  ])
  expect(screen.getByTestId('last-change').className).toBe('move pnl-up')
  expect((await screen.findByTestId('quote')).textContent).toMatch(/^No live price yet\. No price has come from IBKR's market data/)
  // The close as a filled line at first, without the averages; candles and the averages are a click away.
  const chart = screen.getByTestId('price-chart')
  expect(chart.getAttribute('data-drawn')).toBe('line')
  expect(chart.querySelector('[data-testid="area"]')).not.toBeNull()
  expect(chart.querySelector('[data-testid="close-line"]')!.getAttribute('class')).toBe('close-up')
  expect(chart.querySelector('[data-testid="sma20"]')).toBeNull()
  expect(chart.querySelectorAll('rect.volume')).toHaveLength(60)
  fireEvent.click(screen.getByLabelText('Volume'))
  expect(chart.querySelectorAll('rect.volume')).toHaveLength(0)
  fireEvent.click(screen.getByLabelText('Volume'))
  fireEvent.click(within(screen.getByRole('group', { name: 'Chart type' })).getByRole('button', { name: 'Candles' }))
  fireEvent.click(screen.getByLabelText('Averages'))
  expect(chart.getAttribute('data-drawn')).toBe('candles')
  expect(chart.querySelector('[data-testid="area"]')).toBeNull()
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
  fireEvent.click(screen.getByLabelText('Averages'))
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
  const sizes = screen.getByRole('navigation', { name: 'Range' })
  expect(within(sizes).getAllByRole('link').map((l) => l.textContent)).toEqual(['1H', '1D', '1M', '3M', '1Y'])
  expect(within(sizes).getByRole('link', { name: '1Y' }).getAttribute('aria-current')).toBe('page')
  expect((screen.getByText('Custom dates').closest('details') as HTMLDetailsElement).open).toBe(false)
  // A month and three months are days from a date; the hour and the day are the shorter bars.
  expect(within(sizes).getByRole('link', { name: '1M' }).getAttribute('href')).toMatch(/\?exchange=NASDAQ&currency=USD&from=\d{4}-\d\d-\d\d$/)
  expect(within(sizes).getByRole('link', { name: '1H' }).getAttribute('href')).toMatch(/interval=5s$/)
  fireEvent.click(within(sizes).getByRole('link', { name: '1D' }))
  expect(await screen.findByText('No stored bars for these dates.')).toBeTruthy()
  expect(router.state.location.search).toBe('?exchange=NASDAQ&currency=USD&interval=1m')
  expect(within(sizes).getByRole('link', { name: '1D' }).getAttribute('aria-current')).toBe('page')
  const dates = screen.getByRole('form', { name: 'Dates' })
  fireEvent.change(within(dates).getByLabelText('From'), { target: { value: '2026-11-27' } })
  fireEvent.change(within(dates).getByLabelText('To'), { target: { value: '2026-11-27' } })
  fireEvent.click(within(dates).getByRole('button', { name: 'Show' }))
  await waitFor(() => expect(stockCalls).toContain('bars AAPL exchange=NASDAQ&currency=USD&interval=1m&from=2026-11-27&to=2026-11-27'))
  expect(router.state.location.search).toBe('?exchange=NASDAQ&currency=USD&interval=1m&from=2026-11-27&to=2026-11-27')
  fireEvent.click(within(screen.getByRole('form', { name: 'Dates' })).getByRole('button', { name: 'Latest bars' }))
  await waitFor(() => expect(router.state.location.search).toBe('?exchange=NASDAQ&currency=USD&interval=1m'))
})

test('dates of your own light no stretch and keep the date boxes open', async () => {
  await open('/virtual/stocks/AAPL?exchange=NASDAQ&currency=USD&from=2026-01-05&to=2026-02-01', 'AAPL')
  await screen.findByTestId('price-chart')
  const sizes = screen.getByRole('navigation', { name: 'Range' })
  expect(within(sizes).getAllByRole('link').filter((l) => l.getAttribute('aria-current') === 'page')).toEqual([])
  expect((screen.getByText('Custom dates').closest('details') as HTMLDetailsElement).open).toBe(true)
})

test('a bar size the page doesn’t know is a day chart', async () => {
  await open('/virtual/stocks/AAPL?exchange=NASDAQ&currency=USD&interval=1h', 'AAPL')
  await screen.findByTestId('price-chart')
  expect(stockCalls.filter((c) => c.startsWith('bars'))).toEqual(['bars AAPL exchange=NASDAQ&currency=USD&interval=1d'])
  const sizes = screen.getByRole('navigation', { name: 'Range' })
  expect(within(sizes).getByRole('link', { name: '1Y' }).getAttribute('aria-current')).toBe('page')
})

test('a fall reads in the falling colour', async () => {
  const bars = dayBars(3)
  setBars(AAPL, [...bars.slice(0, 2), { ...bars[2]!, close: '99.5', change: '-1.5', changePct: '-1.49' }])
  await open('/virtual/stocks/AAPL?exchange=NASDAQ&currency=USD', 'AAPL')
  expect((await screen.findByTestId('last-change')).textContent).toBe('-1.5 (-1.49 %)')
  expect(screen.getByTestId('last-change').className).toBe('move pnl-down')
  // And the stretch's line, whose last close is under its first.
  expect(screen.getByTestId('close-line').getAttribute('class')).toBe('close-down')
})

test('a first bar with nothing before it reads as no change', async () => {
  setBars(AAPL, dayBars(1))
  await open('/virtual/stocks/AAPL?exchange=NASDAQ&currency=USD', 'AAPL')
  expect((await screen.findByTestId('last-change')).textContent).toBe('—')
  expect(screen.getByTestId('last-change').className).toBe('move')
})

test('once quotes are available the note about them goes', async () => {
  let asked = false
  server.use(
    http.get(`${BASE}/api/v1/market/:symbol/quote`, () => {
      asked = true
      return HttpResponse.json({ stock: AAPL, available: true, reason: null, price: PRICE } satisfies Quote)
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

test('a stretch is found from the address, and a month back is a date', () => {
  expect(daysBefore('2026-03-01', 30)).toBe('2026-01-30')
  expect(daysBefore('2026-01-01', 1)).toBe('2025-12-31')
  expect(rangeOf('1d', '', '', '2026-03-01')).toBe('1y')
  expect(rangeOf('1d', '2026-01-30', '', '2026-03-01')).toBe('1m')
  expect(rangeOf('1d', '2025-11-30', '', '2026-03-01')).toBe('3m')
  expect(rangeOf('1m', '', '', '2026-03-01')).toBe('1d')
  expect(rangeOf('5s', '', '', '2026-03-01')).toBe('1h')
  expect(rangeOf('1d', '2026-01-30', '2026-02-10', '2026-03-01')).toBeNull()
  expect(rangeOf('1m', '2026-02-27', '', '2026-03-01')).toBeNull()
})

test('a delayed or live newest bar says so beside the price', async () => {
  const bars = dayBars(3)
  setBars(AAPL, [...bars.slice(0, 2), { ...bars[2]!, label: 'DELAYED' }])
  await open('/virtual/stocks/AAPL?exchange=NASDAQ&currency=USD', 'AAPL')
  expect((await screen.findByTestId('price-label')).textContent).toBe('Delayed')
  expect(screen.getByTestId('price-label').className).toBe('badge badge-delayed')
})

test('the price the quote route has is shown with its label and time, over the newest stored bar', async () => {
  server.use(http.get(`${BASE}/api/v1/market/:symbol/quote`, () => HttpResponse.json({ stock: AAPL, available: true, reason: null, price: PRICE } satisfies Quote)))
  await open('/virtual/stocks/AAPL?exchange=NASDAQ&currency=USD', 'AAPL')
  expect((await screen.findByTestId('live-price')).textContent).toBe('159.5 USD')
  expect(screen.getByTestId('price-label').textContent).toBe('Delayed')
  expect(screen.getByTestId('streaming').textContent).toBe('159.5 USD bid 159.4 · ask 159.6Delayed Last trade at 10:00:05 New York')
  // The stored bar still reads beneath it, with its own label.
  expect(screen.getByTestId('last-close').textContent).toBe('159 USD')
  expect(screen.getByTestId('bar-label').textContent).toBe('Stored')
  expect(screen.queryByTestId('quote')).toBeNull()
})

test('the page follows its symbol: a newer quote replaces the price, and another stock’s or an older one doesn’t', async () => {
  await open('/paper/stocks/AAPL?exchange=NASDAQ&currency=USD', 'AAPL')
  await screen.findByTestId('price-chart')
  await waitFor(() => expect(followed).toEqual(['AAPL']))
  expect(screen.queryByTestId('streaming')).toBeNull()
  expect(screen.getByTestId('quote')).toBeTruthy()
  push('quote', { ...PRICE, last: null, label: 'LIVE' })
  expect((await screen.findByTestId('live-price')).textContent).toBe('159.4 USD')
  expect(screen.getByTestId('price-label').textContent).toBe('Live')
  expect(screen.getByTestId('streaming').textContent).toContain('Bid at 10:00:05 New York')
  expect(screen.queryByTestId('quote')).toBeNull()
  push('quote', { ...PRICE, symbol: 'MSFT', last: '410', atUtc: '2026-03-02T15:00:09Z' })
  push('quote', { ...PRICE, last: '150', atUtc: '2026-03-02T15:00:01Z' })
  push('quote', { ...PRICE, last: '160.25', atUtc: '2026-03-02T15:00:07Z', label: 'LIVE' })
  await waitFor(() => expect(screen.getByTestId('live-price').textContent).toBe('160.25 USD'))
})

test('a complete minute bar makes the chart ask for its bars again, and only this stock’s', async () => {
  await open('/paper/stocks/AAPL?exchange=NASDAQ&currency=USD', 'AAPL')
  await screen.findByTestId('price-chart')
  await waitFor(() => expect(followed).toEqual(['AAPL']))
  const asked = () => stockCalls.filter((c) => c.startsWith('bars')).length
  expect(asked()).toBe(1)
  push('bar', { symbol: 'MSFT', startUtc: '2026-03-02T15:00:00Z', label: 'LIVE' })
  push('bar', { symbol: 'AAPL', startUtc: '2026-03-02T15:00:00Z', label: 'LIVE' })
  await waitFor(() => expect(asked()).toBe(2), { timeout: 4000 })
  await new Promise((done) => setTimeout(done, 300))
  expect(asked()).toBe(2)
})

test('a dropped connection is opened again and follows the symbol again', async () => {
  await open('/paper/stocks/AAPL?exchange=NASDAQ&currency=USD', 'AAPL')
  await waitFor(() => expect(followed).toEqual(['AAPL']))
  dropSockets()
  await waitFor(() => expect(followed).toEqual(['AAPL', 'AAPL']), { timeout: 4000 })
  push('quote', PRICE)
  expect((await screen.findByTestId('live-price')).textContent).toBe('159.5 USD')
})

test('a price that came while the connection was down shows once it is open again, from the quote route', async () => {
  await open('/paper/stocks/AAPL?exchange=NASDAQ&currency=USD', 'AAPL')
  await waitFor(() => expect(followed).toEqual(['AAPL']))
  expect(await screen.findByTestId('quote')).toBeTruthy()
  // The service took a price that no page was sent.
  server.use(http.get(`${BASE}/api/v1/market/:symbol/quote`, () => HttpResponse.json({ stock: AAPL, available: true, reason: null, price: PRICE } satisfies Quote)))
  dropSockets()
  await waitFor(() => expect(screen.getByTestId('live-price').textContent).toBe('159.5 USD'), { timeout: 4000 })
})

test('the socket’s address follows the page’s, and the newer of two prices wins', () => {
  expect(socketUrl('http://127.0.0.1:8740')).toBe('ws://127.0.0.1:8740/api/v1/ws')
  expect(socketUrl('https://trading.example')).toBe('wss://trading.example/api/v1/ws')
  const later = { ...PRICE, atUtc: '2026-03-02T15:00:09Z' }
  expect(newer(PRICE, later)).toBe(later)
  expect(newer(later, PRICE)).toBe(later)
  expect(newer(null, PRICE)).toBe(PRICE)
  expect(newer(PRICE, null)).toBe(PRICE)
  expect(newer(null, null)).toBeNull()
})
