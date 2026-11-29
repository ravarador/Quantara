// The stocks screen (UNI-1 to UNI-3): search by symbol or name with the text in the address, a stock added by hand,
// watchlists that only ever take stocks on and off, and approvals with Monitor and Trade as separate permissions, a
// confirmation before revoking one in Live, and each environment's own bots.
import { expect, test } from 'vitest'
import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import { http, HttpResponse } from 'msw'
import type { Env, StockSearch, Watchlist } from '../api/types.gen'
import { renderAt } from '../test/render'
import { server } from '../test/server'
import { BASE, problem, signedIn } from '../test/fixtures'
import { AAPL, BOTS, entry, MSFT, SHOP_CA, setEntries, setWatchlists, stockCalls, TODAY } from '../test/stocks'
import { SEARCH_DELAY_MS } from './Stocks'

const NAME: Record<Env, string> = { virtual: 'Virtual', paper: 'Paper', live: 'Live' }

async function open(path: string) {
  signedIn(true)
  const view = renderAt(path)
  const env = path.split('/')[1] as Env
  await screen.findByRole('heading', { level: 1, name: `${NAME[env]} stocks` })
  return view
}

function type(text: string) {
  fireEvent.change(screen.getByRole('searchbox', { name: 'Symbol or company name' }), { target: { value: text } })
}

function results() {
  return screen.queryAllByTestId('result').map((r) => [...r.querySelectorAll('th, td')].slice(0, 3).map((c) => c.textContent))
}

function approvals() {
  return screen.queryAllByTestId('approval').map((r) => [...r.querySelectorAll('th, td')].slice(0, 3).map((c) => c.textContent))
}

test('the search asks once typing pauses, lists symbols before names, and keeps its text in the address', async () => {
  const { router } = await open('/virtual/stocks')
  expect(document.title).toBe('VIRTUAL · Stocks · Trading')
  expect(screen.getByText(/Type a symbol, such as AAPL/)).toBeTruthy()
  // A pause shorter than the search's wait asks nothing; only the text typed last is searched for.
  type('s')
  await new Promise((done) => setTimeout(done, SEARCH_DELAY_MS / 2))
  expect(stockCalls.filter((c) => c.startsWith('search'))).toEqual([])
  type('sh')
  await screen.findAllByTestId('result')
  expect(results()).toEqual([
    ['SHOP', 'Shopify Inc', 'NYSE · USD'],
    ['SHOP', 'Shopify Inc', 'TSX · CAD'],
  ])
  expect(stockCalls.filter((c) => c.startsWith('search'))).toEqual(['search sh'])
  expect(router.state.location.search).toBe('?q=sh')
  const link = within(screen.getAllByTestId('result')[1]!).getByRole('link', { name: 'SHOP' })
  expect(link.getAttribute('href')).toBe('/virtual/stocks/SHOP?exchange=TSX&currency=CAD')
  type('micro')
  await waitFor(() => expect(results()).toEqual([['MSFT', 'Microsoft Corp', 'NASDAQ · USD']]))
  type('zzz')
  expect(await screen.findByText('No stock matches “zzz”. If it trades, you can add it below.')).toBeTruthy()
  type('')
  expect(await screen.findByText(/Type a symbol, such as AAPL/)).toBeTruthy()
  expect(router.state.location.search).toBe('')
})

test('a link with the search in its address shows the results at once', async () => {
  await open('/paper/stocks?q=AAPL')
  await screen.findAllByTestId('result')
  expect(results()).toEqual([['AAPL', 'Apple Inc', 'NASDAQ · USD']])
  expect((screen.getByRole('searchbox') as HTMLInputElement).value).toBe('AAPL')
})

test('when the address changes, by a link or Back, the box and the results follow it', async () => {
  const { router } = await open('/paper/stocks?q=AAPL')
  await screen.findAllByTestId('result')
  await router.navigate('/paper/stocks?q=micro')
  await waitFor(() => expect(results()).toEqual([['MSFT', 'Microsoft Corp', 'NASDAQ · USD']]))
  expect((screen.getByRole('searchbox') as HTMLInputElement).value).toBe('micro')
  await router.navigate(-1)
  await waitFor(() => expect((screen.getByRole('searchbox') as HTMLInputElement).value).toBe('AAPL'))
  await waitFor(() => expect(results()).toEqual([['AAPL', 'Apple Inc', 'NASDAQ · USD']]))
})

test('a stock the search doesn’t find can be added by hand, once', async () => {
  await open('/virtual/stocks')
  fireEvent.click(screen.getByText('Add a stock the search doesn’t find'))
  const form = screen.getByRole('form', { name: 'Add a stock' })
  fireEvent.change(within(form).getByLabelText('Symbol'), { target: { value: 'nflx' } })
  fireEvent.change(within(form).getByLabelText('Company name (optional)'), { target: { value: 'Netflix Inc' } })
  fireEvent.click(within(form).getByRole('button', { name: 'Add stock' }))
  expect(await screen.findByText('Added NFLX (NASDAQ · USD).')).toBeTruthy()
  expect(stockCalls).toContain('add {"symbol":"nflx","exchange":"NASDAQ","currency":"USD","name":"Netflix Inc"}')
  // The search shows it at once.
  await waitFor(() => expect(results()).toEqual([['NFLX', 'Netflix Inc', 'NASDAQ · USD']]))
  fireEvent.change(within(form).getByLabelText('Symbol'), { target: { value: 'AAPL' } })
  fireEvent.click(within(form).getByRole('button', { name: 'Add stock' }))
  expect((await screen.findByRole('alert')).textContent).toBe('Bad request: AAPL on NASDAQ in USD is already there.')
  expect(within(form).getByLabelText('Symbol').getAttribute('aria-invalid')).toBe('true')
  expect(within(form).getByLabelText('Exchange').getAttribute('aria-invalid')).toBe('false')
})

test('watchlists are created, filled from the search, renamed, and emptied without touching anything else', async () => {
  await open('/virtual/stocks')
  expect(await screen.findByText('No watchlists yet.')).toBeTruthy()
  const create = screen.getByRole('form', { name: 'New watchlist' })
  fireEvent.change(within(create).getByLabelText('New list'), { target: { value: 'Tech' } })
  fireEvent.click(within(create).getByRole('button', { name: 'Create' }))
  expect(await screen.findByRole('heading', { level: 3, name: /^Tech/ })).toBeTruthy()
  fireEvent.change(within(create).getByLabelText('New list'), { target: { value: 'tech' } })
  fireEvent.click(within(create).getByRole('button', { name: 'Create' }))
  expect((await screen.findByRole('alert')).textContent).toBe('Bad request: There is already a watchlist called "tech".')

  type('AAPL')
  const row = (await screen.findAllByTestId('result'))[0]!
  fireEvent.click(within(row).getByRole('button', { name: 'Add to list' }))
  expect(await within(row).findByText('On Tech')).toBeTruthy()
  const list = screen.getByTestId('watchlist')
  await waitFor(() => expect(within(list).getAllByTestId('item').map((i) => i.querySelector('th')!.textContent)).toEqual(['AAPL']))
  expect(within(list).getByRole('link', { name: 'AAPL' }).getAttribute('href')).toBe('/virtual/stocks/AAPL?exchange=NASDAQ&currency=USD')

  fireEvent.click(within(list).getByRole('button', { name: 'Rename' }))
  fireEvent.change(within(list).getByLabelText('Name'), { target: { value: 'Big tech' } })
  fireEvent.click(within(list).getByRole('button', { name: 'Save' }))
  expect(await screen.findByRole('heading', { level: 3, name: /^Big tech/ })).toBeTruthy()

  fireEvent.click(within(screen.getByTestId('watchlist')).getByRole('button', { name: 'Take AAPL off Big tech' }))
  expect(await screen.findByText('Took AAPL off Big tech. Its orders and positions are as they were.')).toBeTruthy()
  expect(await screen.findByText('No stocks on this list yet. Add them from the search.')).toBeTruthy()
  expect(stockCalls.filter((c) => !c.startsWith('search') && !c.startsWith('universe'))).toEqual([
    'create Tech',
    'create tech',
    'list-add Tech AAPL',
    'rename 80000000-0000-4000-8000-000000000001 Big tech',
    'list-remove Big tech AAPL',
  ])
})

test('a stock goes on the list chosen for it, and a rename that is cancelled keeps the old name', async () => {
  const list = (n: number, name: string): Watchlist => ({
    watchlistId: `80000000-0000-4000-8000-00000000009${n}`,
    name,
    createdUtc: '2026-11-01T15:00:00Z',
    items: [],
  })
  setWatchlists([list(1, 'Canada'), list(2, 'Tech')])
  await open('/virtual/stocks?q=AAPL')
  const row = (await screen.findAllByTestId('result'))[0]!
  const choose = within(row).getByLabelText('Watchlist for AAPL') as HTMLSelectElement
  expect([...choose.options].map((o) => o.textContent)).toEqual(['Canada', 'Tech'])
  fireEvent.change(choose, { target: { value: list(2, 'Tech').watchlistId } })
  fireEvent.click(within(row).getByRole('button', { name: 'Add to list' }))
  expect(await within(row).findByText('On Tech')).toBeTruthy()
  expect(stockCalls.filter((c) => c.startsWith('list-add'))).toEqual(['list-add Tech AAPL'])

  const canada = screen.getAllByTestId('watchlist')[0]!
  fireEvent.click(within(canada).getByRole('button', { name: 'Rename' }))
  fireEvent.change(within(canada).getByLabelText('Name'), { target: { value: 'Not this' } })
  fireEvent.click(within(canada).getByRole('button', { name: 'Cancel' }))
  fireEvent.click(within(canada).getByRole('button', { name: 'Rename' }))
  expect((within(canada).getByLabelText('Name') as HTMLInputElement).value).toBe('Canada')
  expect(stockCalls.filter((c) => c.startsWith('rename'))).toEqual([])
})

test('a search with more matches than it shows says so', async () => {
  server.use(
    http.get(`${BASE}/api/v1/instruments`, () =>
      HttpResponse.json({ q: 'a', stocks: [AAPL, MSFT], more: true } satisfies StockSearch),
    ),
  )
  await open('/virtual/stocks?q=a')
  await screen.findAllByTestId('result')
  expect(screen.getByText('More stocks match. Type more of the symbol or name to narrow them down.')).toBeTruthy()
})

test('approving a stock picks a bot, a day or standing, and Monitor and Trade, and Trade needs Monitor', async () => {
  await open('/virtual/stocks?q=AAPL')
  expect(await screen.findByText(`No stock is approved in Virtual for ${TODAY} (today).`)).toBeTruthy()
  fireEvent.click(within((await screen.findAllByTestId('result'))[0]!).getByRole('button', { name: 'Approve…' }))
  const form = await screen.findByRole('form', { name: 'Approve AAPL' })
  await within(form).findByLabelText('Bot')
  expect([...within(form).getByLabelText('Bot').querySelectorAll('option')].map((o) => o.textContent)).toEqual(['Comparison', 'Virtual momentum'])
  expect((within(form).getByLabelText('Day (New York)') as HTMLInputElement).value).toBe(TODAY)
  const monitor = within(form).getByRole('checkbox', { name: /Monitor/ }) as HTMLInputElement
  const trade = within(form).getByRole('checkbox', { name: /Trade/ }) as HTMLInputElement
  expect([monitor.checked, trade.checked]).toEqual([true, true])
  fireEvent.click(monitor)
  expect([monitor.checked, trade.checked, trade.disabled]).toEqual([false, false, true])
  fireEvent.click(monitor)
  expect([monitor.checked, trade.checked, trade.disabled]).toEqual([true, false, false])
  fireEvent.click(trade)
  fireEvent.change(within(form).getByLabelText('Bot'), { target: { value: BOTS.virtual[1]!.botId } })
  fireEvent.click(within(form).getByRole('button', { name: 'Approve' }))
  expect(await screen.findByText(`Approved AAPL for Virtual momentum: ${TODAY} only, monitor and trade.`)).toBeTruthy()
  expect(screen.queryByRole('form', { name: 'Approve AAPL' })).toBeNull()
  await waitFor(() => expect(approvals()).toEqual([['AAPL NASDAQ · USD', 'Virtual momentum', `${TODAY} only`]]))
  expect(stockCalls.filter((c) => c.startsWith('approve'))).toEqual([
    `approve virtual {"botId":"${BOTS.virtual[1]!.botId}","instrumentId":"${AAPL.instrumentId}","scope":"day","date":"${TODAY}","canMonitor":true,"canTrade":true}`,
  ])

  // Standing sends no date, and a refusal stays on the form.
  fireEvent.click(within(screen.getAllByTestId('result')[0]!).getByRole('button', { name: 'Approve…' }))
  const again = await screen.findByRole('form', { name: 'Approve AAPL' })
  await within(again).findByLabelText('Bot')
  fireEvent.click(within(again).getByRole('radio', { name: /Standing/ }))
  expect(within(again).queryByLabelText('Day (New York)')).toBeNull()
  fireEvent.click(within(again).getByRole('button', { name: 'Approve' }))
  expect(await screen.findByText('Approved AAPL for Comparison: standing, monitor and trade.')).toBeTruthy()
  expect(stockCalls.filter((c) => c.startsWith('approve'))[1]).toBe(
    `approve virtual {"botId":"${BOTS.virtual[0]!.botId}","instrumentId":"${AAPL.instrumentId}","scope":"standing","canMonitor":true,"canTrade":true}`,
  )
  fireEvent.click(within(screen.getAllByTestId('result')[0]!).getByRole('button', { name: 'Approve…' }))
  const third = await screen.findByRole('form', { name: 'Approve AAPL' })
  await within(third).findByLabelText('Bot')
  fireEvent.click(within(third).getByRole('radio', { name: /Standing/ }))
  fireEvent.click(within(third).getByRole('button', { name: 'Approve' }))
  expect((await within(third).findByRole('alert')).textContent).toBe('Bad request: This bot already has a standing approval for this stock.')
  fireEvent.click(within(third).getByRole('button', { name: 'Cancel' }))
  expect(screen.queryByRole('form', { name: 'Approve AAPL' })).toBeNull()
})

test('in Paper, Trade starts off and only Paper’s bots are offered', async () => {
  await open('/paper/stocks?q=MSFT')
  fireEvent.click(within((await screen.findAllByTestId('result'))[0]!).getByRole('button', { name: 'Approve…' }))
  const paper = await screen.findByRole('form', { name: 'Approve MSFT' })
  await within(paper).findByLabelText('Bot')
  expect((within(paper).getByRole('checkbox', { name: /Trade/ }) as HTMLInputElement).checked).toBe(false)
  expect([...within(paper).getByLabelText('Bot').querySelectorAll('option')].map((o) => o.textContent)).toEqual(['Paper momentum'])
})

test('Live warns before a bot may trade real money', async () => {
  await open('/live/stocks?q=MSFT')
  fireEvent.click(within((await screen.findAllByTestId('result'))[0]!).getByRole('button', { name: 'Approve…' }))
  const form = await screen.findByRole('form', { name: 'Approve MSFT' })
  await within(form).findByLabelText('Bot')
  const trade = within(form).getByRole('checkbox', { name: /Trade/ }) as HTMLInputElement
  expect(trade.checked).toBe(false)
  expect(within(form).queryByText(/real money/)).toBeNull()
  fireEvent.click(trade)
  expect(within(form).getByText('In Live, Trade lets the bot trade this stock with real money.')).toBeTruthy()
})

test('an environment with no bots says so instead of offering a form', async () => {
  server.use(
    http.get(`${BASE}/api/v1/env/:env/universe`, () =>
      Response.json({ env: 'paper', date: TODAY, today: TODAY, bots: [], entries: [] }),
    ),
  )
  await open('/paper/stocks?q=AAPL')
  fireEvent.click(within((await screen.findAllByTestId('result'))[0]!).getByRole('button', { name: 'Approve…' }))
  expect(await screen.findByText('Paper has no bots yet, so there is no bot to approve a stock for.')).toBeTruthy()
})

test('the Monitor and Trade boxes of an approval change it, and Trade needs Monitor', async () => {
  setEntries([
    entry('virtual', AAPL, BOTS.virtual[1]!),
    entry('virtual', SHOP_CA, BOTS.virtual[0]!, { scope: 'day', tradingDate: TODAY, canTrade: false }),
    entry('paper', MSFT, BOTS.paper[0]!),
  ])
  await open('/virtual/stocks')
  await screen.findAllByTestId('approval')
  expect(approvals()).toEqual([
    ['AAPL NASDAQ · USD', 'Virtual momentum', 'Standing'],
    ['SHOP TSX · CAD', 'Comparison', `${TODAY} only`],
  ])
  const trade = screen.getByRole('checkbox', { name: 'Trade SHOP for Comparison' }) as HTMLInputElement
  expect(trade.checked).toBe(false)
  fireEvent.click(trade)
  await waitFor(() => expect((screen.getByRole('checkbox', { name: 'Trade SHOP for Comparison' }) as HTMLInputElement).checked).toBe(true))
  fireEvent.click(screen.getByRole('checkbox', { name: 'Monitor AAPL for Virtual momentum' }))
  await waitFor(() => expect((screen.getByRole('checkbox', { name: 'Trade AAPL for Virtual momentum' }) as HTMLInputElement).disabled).toBe(true))
  expect((screen.getByRole('checkbox', { name: 'Trade AAPL for Virtual momentum' }) as HTMLInputElement).checked).toBe(false)
  // The boxes change at the click; the request follows.
  await waitFor(() =>
    expect(stockCalls.filter((c) => c.startsWith('permissions'))).toEqual([
      'permissions virtual {"canMonitor":true,"canTrade":true}',
      'permissions virtual {"canMonitor":false,"canTrade":false}',
    ]),
  )
  // Revoking outside Live needs no second step, once the row's change has its answer.
  const revoke = within(screen.getAllByTestId('approval')[1]!).getByRole('button', { name: 'Revoke' }) as HTMLButtonElement
  await waitFor(() => expect(revoke.disabled).toBe(false))
  fireEvent.click(revoke)
  await waitFor(() => expect(approvals()).toEqual([['AAPL NASDAQ · USD', 'Virtual momentum', 'Standing']]))
})

test('a box shows the change at once, and a refused change puts it back with the reason', async () => {
  setEntries([entry('virtual', SHOP_CA, BOTS.virtual[0]!, { canTrade: false })])
  let answer: (() => void) | undefined
  server.use(
    http.put(`${BASE}/api/v1/env/:env/universe/:entryId`, () => new Promise<Response>((done) => {
      answer = () => done(problem(503, 'DB_UNAVAILABLE', 'The database is not reachable'))
    })),
  )
  await open('/virtual/stocks')
  await screen.findAllByTestId('approval')
  const trade = () => screen.getByRole('checkbox', { name: 'Trade SHOP for Comparison' }) as HTMLInputElement
  fireEvent.click(trade())
  // Ticked straight away, and held while the answer is awaited.
  expect(trade().checked).toBe(true)
  await waitFor(() => expect(answer).toBeDefined())
  expect(trade().checked).toBe(true)
  expect(trade().disabled).toBe(true)
  answer!()
  await waitFor(() => expect(trade().checked).toBe(false))
  expect(trade().disabled).toBe(false)
  expect(screen.getByTestId('approval').textContent).toMatch(/can't reach its database/)
})

test('revoking in Live asks first, and Keep leaves it', async () => {
  const live = entry('live', AAPL, BOTS.live[0]!)
  setEntries([live])
  await open('/live/stocks')
  const row = (await screen.findAllByTestId('approval'))[0]!
  fireEvent.click(within(row).getByRole('button', { name: 'Revoke' }))
  const ask = within(row).getByRole('group', { name: 'Revoke AAPL for Live momentum in Live?' })
  fireEvent.click(within(ask).getByRole('button', { name: 'Keep' }))
  expect(stockCalls.filter((c) => c.startsWith('revoke'))).toEqual([])
  fireEvent.click(within(row).getByRole('button', { name: 'Revoke' }))
  fireEvent.click(within(within(row).getByRole('group')).getByRole('button', { name: 'Revoke' }))
  expect(await screen.findByText(`No stock is approved in Live for ${TODAY} (today).`)).toBeTruthy()
  expect(stockCalls.filter((c) => c.startsWith('revoke'))).toEqual([`revoke live ${live.entryId}`])
})

test('another day shows the approvals in force that day', async () => {
  setEntries([entry('virtual', MSFT, BOTS.virtual[0]!, { scope: 'day', tradingDate: '2026-12-01' })])
  await open('/virtual/stocks')
  expect(await screen.findByText(`No stock is approved in Virtual for ${TODAY} (today).`)).toBeTruthy()
  fireEvent.change(screen.getByLabelText('On the day'), { target: { value: '2026-12-01' } })
  await waitFor(() => expect(approvals()).toEqual([['MSFT NASDAQ · USD', 'Comparison', '2026-12-01 only']]))
  fireEvent.click(screen.getByRole('button', { name: 'Today' }))
  expect(await screen.findByText(`No stock is approved in Virtual for ${TODAY} (today).`)).toBeTruthy()
})

test('a database that is away shows on each part of the page', async () => {
  setWatchlists([])
  server.use(
    http.get(`${BASE}/api/v1/env/:env/universe`, () => problem(503, 'DB_UNAVAILABLE', "The database isn't answering")),
    http.get(`${BASE}/api/v1/watchlists`, () => problem(503, 'DB_UNAVAILABLE', "The database isn't answering")),
  )
  await open('/virtual/stocks')
  await waitFor(() => expect(screen.getAllByRole('alert')).toHaveLength(2))
  expect(screen.getAllByRole('alert').map((a) => a.textContent)).toEqual([
    "The service can't reach its database right now. It keeps trying; this page will catch up when it answers.",
    "The service can't reach its database right now. It keeps trying; this page will catch up when it answers.",
  ])
})

test('a read turned away for the request rate asks again once its Retry-After has passed', async () => {
  let asked = 0
  const times: number[] = []
  server.use(
    // Each request's time, then the stand-in's own answer.
    http.get(`${BASE}/api/v1/env/:env/universe`, () => {
      times.push(Date.now())
    }),
    http.get(
      `${BASE}/api/v1/env/:env/universe`,
      () => {
        asked++
        return new HttpResponse(JSON.stringify({ type: 'about:blank', title: 'Too many requests', status: 429, code: 'RATE_LIMITED', detail: null }), {
          status: 429,
          headers: { 'Content-Type': 'application/problem+json', 'Retry-After': '1' },
        })
      },
      { once: true },
    ),
  )
  await open('/virtual/stocks')
  expect(await screen.findByText(`No stock is approved in Virtual for ${TODAY} (today).`, undefined, { timeout: 3000 })).toBeTruthy()
  expect(asked).toBe(1)
  expect(screen.queryByRole('alert')).toBeNull()
  // Asked again once, a second later, as Retry-After says.
  expect(times).toHaveLength(2)
  expect(times[1]! - times[0]!).toBeGreaterThanOrEqual(950)
})

test('a change turned away for the request rate is sent again once its Retry-After has passed, and happens once', async () => {
  setEntries([entry('virtual', SHOP_CA, BOTS.virtual[0]!, { canTrade: false })])
  const times: number[] = []
  server.use(
    http.put(`${BASE}/api/v1/env/:env/universe/:entryId`, () => {
      times.push(Date.now())
    }),
    http.put(
      `${BASE}/api/v1/env/:env/universe/:entryId`,
      () =>
        new HttpResponse(JSON.stringify({ type: 'about:blank', title: 'Too many requests', status: 429, code: 'RATE_LIMITED', detail: null }), {
          status: 429,
          headers: { 'Content-Type': 'application/problem+json', 'Retry-After': '1' },
        }),
      { once: true },
    ),
  )
  await open('/virtual/stocks')
  await screen.findAllByTestId('approval')
  const trade = () => screen.getByRole('checkbox', { name: 'Trade SHOP for Comparison' }) as HTMLInputElement
  fireEvent.click(trade())
  await waitFor(() => expect(trade().disabled).toBe(false), { timeout: 3000 })
  expect(trade().checked).toBe(true)
  expect(screen.queryByRole('alert')).toBeNull()
  // Sent twice, a second apart, and done once.
  expect(times).toHaveLength(2)
  expect(times[1]! - times[0]!).toBeGreaterThanOrEqual(950)
  expect(stockCalls.filter((c) => c.startsWith('permissions'))).toEqual(['permissions virtual {"canMonitor":true,"canTrade":true}'])
})

test('a change refused for anything else is not sent again', async () => {
  setEntries([entry('virtual', SHOP_CA, BOTS.virtual[0]!, { canTrade: false })])
  let sent = 0
  server.use(
    http.put(`${BASE}/api/v1/env/:env/universe/:entryId`, () => {
      sent++
      return problem(503, 'DB_UNAVAILABLE', 'The database is not reachable')
    }),
  )
  await open('/virtual/stocks')
  await screen.findAllByTestId('approval')
  fireEvent.click(screen.getByRole('checkbox', { name: 'Trade SHOP for Comparison' }))
  await screen.findByRole('alert')
  await new Promise((done) => setTimeout(done, 1200))
  expect(sent).toBe(1)
})

test('a read the API slows for two minutes says so and doesn’t wait', async () => {
  let asked = 0
  server.use(
    http.get(`${BASE}/api/v1/watchlists`, () => {
      asked++
      return new HttpResponse(JSON.stringify({ type: 'about:blank', title: 'Too many requests', status: 429, code: 'RATE_LIMITED', detail: null }), {
        status: 429,
        headers: { 'Content-Type': 'application/problem+json', 'Retry-After': '120' },
      })
    }),
  )
  await open('/virtual/stocks')
  expect((await screen.findByRole('alert')).textContent).toBe('Too many requests. Wait 2 minutes and try again.')
  expect(asked).toBe(1)
})

test('the menu has the stocks page in every environment', async () => {
  await open('/live/stocks')
  expect(screen.getByRole('link', { name: 'Stocks' }).getAttribute('href')).toBe('/live/stocks')
  expect(screen.getByRole('link', { name: 'Stocks' }).getAttribute('aria-current')).toBe('page')
})
