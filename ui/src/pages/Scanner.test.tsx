// The scanner screen (B52): the morning's list waits for your approval, for its day or standing, with Monitor and Trade;
// a refusal for the universe cap shows; earnings dates are entered and withdrawn, with a warning when the feed failed;
// splits and dividends are entered by hand; and the filters save.
import { beforeEach, expect, test } from 'vitest'
import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import { http, HttpResponse } from 'msw'
import type {
  CorporateAction,
  EarningsDate,
  EarningsList,
  NewCorporateAction,
  NewEarnings,
  ScannerSettings,
  StockSearch,
  Suggestion,
  SuggestionApproval,
  SuggestionsView,
} from '../api/types.gen'
import { renderAt } from '../test/render'
import { server } from '../test/server'
import { BASE, problem, signedIn } from '../test/fixtures'
import { AAPL, MSFT } from '../test/stocks'

const TODAY = '2026-12-01'

function suggestion(id: number, stock: typeof AAPL, rank: number, status = 'PENDING', date = TODAY): Suggestion {
  return {
    suggestionId: `70000000-0000-4000-8000-${String(id).padStart(12, '0')}`,
    env: 'virtual',
    botId: '60000000-0000-4000-8000-000000000001',
    botName: 'Virtual momentum',
    tradingDate: date,
    stock,
    scanCode: 'HOT_BY_VOLUME',
    rank,
    metrics: { atrPct: '2.1' },
    reason: `Hot by volume #${rank}; ATR 2.1%`,
    status,
    decidedUtc: null,
    createdUtc: '2026-12-01T13:30:00Z',
  }
}

const state = {
  suggestions: [] as Suggestion[],
  count: 0,
  cap: 45,
  calls: [] as string[],
  dates: [] as EarningsDate[],
  failed: false,
  actions: [] as CorporateAction[],
  settings: null as ScannerSettings | null,
}

const DEFAULTS: ScannerSettings = {
  scanCodes: ['HOT_BY_VOLUME', 'TOP_PERC_GAIN', 'MOST_ACTIVE'],
  location: 'STK.US.MAJOR',
  minPriceUsd: '5',
  maxPriceUsd: '500',
  minAvgDollarVolumeUsd: '20000000',
  minAtrPct: '1.5',
  maxAtrPct: '10',
  skipEarningsWithinDays: 2,
  maxSuggestions: 45,
  universeCap: 45,
}

beforeEach(() => {
  state.suggestions = [suggestion(1, AAPL, 1), suggestion(2, MSFT, 2)]
  state.count = 0
  state.cap = 45
  state.calls = []
  state.dates = [
    { stock: MSFT, date: '2027-01-27', timing: 'UNKNOWN', source: 'ALPHAVANTAGE', retrievedUtc: '2026-12-01T13:00:00Z' },
  ]
  state.failed = false
  state.actions = []
  state.settings = { ...DEFAULTS }
  server.use(
    http.get(`${BASE}/api/v1/env/:env/scanner/suggestions`, ({ params }) =>
      HttpResponse.json({
        env: params.env as 'virtual',
        date: TODAY,
        today: TODAY,
        suggestions: state.suggestions,
        universeCount: state.count,
        universeCap: state.cap,
      } satisfies SuggestionsView),
    ),
    http.post(`${BASE}/api/v1/env/:env/scanner/suggestions/:id/approve`, async ({ params, request }) => {
      const body = (await request.json()) as SuggestionApproval
      state.calls.push(`approve ${String(params.id).slice(-1)} ${JSON.stringify(body)}`)
      if (state.count >= state.cap) {
        return HttpResponse.json(
          {
            type: 'about:blank',
            title: 'Bad request',
            status: 422,
            code: 'VALIDATION',
            detail: `The universe is full: ${state.cap} stocks are monitored that day across the three environments.`,
            fields: ['canMonitor'],
          },
          { status: 422 },
        )
      }
      const s = state.suggestions.find((x) => x.suggestionId === params.id)!
      s.status = body.scope === 'day' ? 'APPROVED_DAY' : 'APPROVED_STANDING'
      state.count += 1
      return HttpResponse.json({}, { status: 201 })
    }),
    http.post(`${BASE}/api/v1/env/:env/scanner/suggestions/:id/reject`, ({ params }) => {
      state.calls.push(`reject ${String(params.id).slice(-1)}`)
      state.suggestions.find((x) => x.suggestionId === params.id)!.status = 'REJECTED'
      return new HttpResponse(null, { status: 204 })
    }),
    http.get(`${BASE}/api/v1/earnings`, () =>
      HttpResponse.json({
        from: TODAY,
        dates: state.dates,
        lastFetchUtc: '2026-12-01T13:00:00Z',
        lastFetchFailed: state.failed,
      } satisfies EarningsList),
    ),
    http.get(`${BASE}/api/v1/instruments`, ({ request }) => {
      const q = new URL(request.url).searchParams.get('q') ?? ''
      const stocks = [AAPL, MSFT].filter((s) => s.symbol.startsWith(q))
      return HttpResponse.json({ q, stocks, more: false } satisfies StockSearch)
    }),
    http.post(`${BASE}/api/v1/earnings`, async ({ request }) => {
      const body = (await request.json()) as NewEarnings
      state.calls.push(`earnings ${JSON.stringify(body)}`)
      if (body.date < TODAY) {
        return HttpResponse.json(
          { type: 'about:blank', title: 'Bad request', status: 422, code: 'VALIDATION', detail: 'That date has already passed in New York.', fields: ['date'] },
          { status: 422 },
        )
      }
      const stock = [AAPL, MSFT].find((s) => s.instrumentId === body.instrumentId)!
      const d: EarningsDate = { stock, date: body.date, timing: body.timing, source: 'MANUAL', retrievedUtc: '2026-12-01T15:00:00Z' }
      state.dates = [...state.dates, d].sort((a, b) => a.date.localeCompare(b.date))
      return HttpResponse.json(d)
    }),
    http.delete(`${BASE}/api/v1/earnings/:id/:date`, ({ params }) => {
      state.calls.push(`withdraw ${String(params.date)}`)
      state.dates = state.dates.filter((d) => !(d.stock.instrumentId === params.id && d.date === params.date && d.source === 'MANUAL'))
      return new HttpResponse(null, { status: 204 })
    }),
    http.get(`${BASE}/api/v1/corporate-actions`, () => HttpResponse.json(state.actions)),
    http.post(`${BASE}/api/v1/corporate-actions`, async ({ request }) => {
      const body = (await request.json()) as NewCorporateAction
      state.calls.push(`action ${JSON.stringify(body)}`)
      const stock = [AAPL, MSFT].find((s) => s.instrumentId === body.instrumentId)!
      const a: CorporateAction = {
        actionId: '80000000-0000-4000-8000-000000000001',
        stock,
        kind: body.kind,
        exDate: body.exDate,
        payDate: body.payDate ?? null,
        splitRatio: body.splitRatio ?? null,
        cashPerShare: body.cashPerShare ?? null,
        currency: body.currency ?? null,
        source: 'MANUAL',
        recordedUtc: '2026-12-01T15:00:00Z',
      }
      state.actions.push(a)
      return HttpResponse.json(a, { status: 201 })
    }),
    http.get(`${BASE}/api/v1/env/:env/scanner/settings`, () => HttpResponse.json(state.settings)),
    http.put(`${BASE}/api/v1/env/:env/scanner/settings`, async ({ request }) => {
      const body = (await request.json()) as ScannerSettings
      state.calls.push(`settings ${body.minPriceUsd} ${body.universeCap}`)
      if (body.universeCap > 87) return problem(422, 'VALIDATION', 'Bad request', 'The universe cap must be from 1 to 87 stocks.')
      state.settings = body
      return HttpResponse.json(body)
    }),
  )
})

async function open() {
  signedIn(true)
  const view = renderAt('/virtual/scanner')
  await screen.findByRole('heading', { level: 1, name: 'Virtual scanner' })
  await screen.findAllByTestId('suggestion')
  return view
}

function rows() {
  return screen.queryAllByTestId('suggestion').map((r) => [...r.querySelectorAll('th, td')].slice(0, 4).map((c) => c.textContent))
}

test('the morning’s list waits for you, and each suggestion is approved for its day or standing, or rejected', async () => {
  await open()
  expect(document.title).toBe('VIRTUAL · Scanner · Trading')
  expect(rows()).toEqual([
    ['AAPL NASDAQ · USD', 'Virtual momentum', '#1 · Hot by volume #1; ATR 2.1%', 'Waiting for you'],
    ['MSFT NASDAQ · USD', 'Virtual momentum', '#2 · Hot by volume #2; ATR 2.1%', 'Waiting for you'],
  ])
  expect(screen.getByTestId('universe').textContent).toContain('0 of 45 stocks are watched on 2026-12-01')
  const [aapl, msft] = screen.getAllByTestId('suggestion') as [HTMLElement, HTMLElement]
  // AAPL for today, monitored only.
  fireEvent.click(within(aapl).getByLabelText('Trade'))
  fireEvent.click(within(aapl).getByRole('button', { name: 'Approve for 2026-12-01' }))
  await waitFor(() => expect(rows()[0]![3]).toBe('Approved for the day'))
  expect(state.calls).toEqual(['approve 1 {"scope":"day","canMonitor":true,"canTrade":false}'])
  expect(screen.getByTestId('universe').textContent).toContain('1 of 45')
  // MSFT rejected; no buttons are left on decided rows.
  fireEvent.click(within(msft).getByRole('button', { name: 'Reject' }))
  await waitFor(() => expect(rows()[1]![3]).toBe('Rejected'))
  expect(state.calls[1]).toBe('reject 2')
  expect(screen.queryAllByRole('button', { name: /Approve/ })).toEqual([])
})

test('turning Monitor off turns Trade off too, and a full universe is refused with the cap', async () => {
  state.count = 45
  await open()
  const [aapl] = screen.getAllByTestId('suggestion') as [HTMLElement]
  fireEvent.click(within(aapl).getByLabelText('Monitor'))
  expect((within(aapl).getByLabelText('Trade') as HTMLInputElement).checked).toBe(false)
  expect((within(aapl).getByLabelText('Trade') as HTMLInputElement).disabled).toBe(true)
  fireEvent.click(within(aapl).getByLabelText('Monitor'))
  fireEvent.click(within(aapl).getByRole('button', { name: 'Approve standing' }))
  expect(await within(aapl).findByRole('alert')).toHaveProperty('textContent', expect.stringContaining('The universe is full: 45 stocks'))
  expect(state.calls).toEqual(['approve 1 {"scope":"standing","canMonitor":true,"canTrade":false}'])
  expect(rows()[0]![3]).toBe('Waiting for you')
})

test('a past day’s suggestions can’t be decided', async () => {
  state.suggestions = [suggestion(3, AAPL, 1, 'PENDING', '2026-11-30')]
  await open()
  expect(rows()[0]![3]).toBe('Waiting for you')
  expect(screen.queryAllByRole('button', { name: /Approve|Reject/ })).toEqual([])
})

test('in Live, Trade on a suggestion warns that it is real money', async () => {
  signedIn(true)
  renderAt('/live/scanner')
  await screen.findByRole('heading', { level: 1, name: 'Live scanner' })
  const [aapl] = (await screen.findAllByTestId('suggestion')) as [HTMLElement]
  expect(within(aapl).getByText('In Live, Trade lets the bot trade AAPL with real money.')).toBeTruthy()
  fireEvent.click(within(aapl).getByLabelText('Trade'))
  expect(within(aapl).queryByText(/real money/)).toBeNull()
})

test('earnings dates: yours are entered and withdrawn, a past date is refused, and a failed feed is shown', async () => {
  await open()
  const table = () => screen.queryAllByTestId('earnings').map((r) => [...r.querySelectorAll('th, td')].slice(0, 4).map((c) => c.textContent))
  await waitFor(() => expect(table()).toEqual([['2027-01-27', 'MSFT', 'Time not known', 'Alpha Vantage']]))
  const form = screen.getByRole('form', { name: 'Enter an earnings date' })
  fireEvent.change(within(form).getByLabelText('Symbol'), { target: { value: 'aapl' } })
  fireEvent.change(within(form).getByLabelText('Date (New York)'), { target: { value: '2026-11-27' } })
  fireEvent.click(within(form).getByRole('button', { name: 'Enter date' }))
  expect(await screen.findByText(/That date has already passed/)).toBeTruthy()
  fireEvent.change(within(form).getByLabelText('Date (New York)'), { target: { value: '2027-01-28' } })
  fireEvent.change(within(form).getByLabelText('When'), { target: { value: 'BMO' } })
  fireEvent.click(within(form).getByRole('button', { name: 'Enter date' }))
  await waitFor(() =>
    expect(table()).toEqual([
      ['2027-01-27', 'MSFT', 'Time not known', 'Alpha Vantage'],
      ['2027-01-28', 'AAPL', 'Before the open', 'You'],
    ]),
  )
  expect(state.calls).toContain(`earnings {"instrumentId":"${AAPL.instrumentId}","date":"2027-01-28","timing":"BMO"}`)
  // Only yours can be withdrawn.
  expect(screen.getAllByRole('button', { name: 'Withdraw' })).toHaveLength(1)
  fireEvent.click(screen.getByRole('button', { name: 'Withdraw' }))
  await waitFor(() => expect(table()).toHaveLength(1))
  expect(state.calls).toContain('withdraw 2027-01-28')
  // A symbol nobody knows is caught before anything is sent.
  fireEvent.change(within(form).getByLabelText('Symbol'), { target: { value: 'ZZZZ' } })
  fireEvent.change(within(form).getByLabelText('Date (New York)'), { target: { value: '2027-01-29' } })
  fireEvent.click(within(form).getByRole('button', { name: 'Enter date' }))
  expect(await screen.findByText(/No US-dollar stock ZZZZ is known/)).toBeTruthy()
})

test('a failed earnings fetch warns you to enter held stocks’ dates by hand', async () => {
  state.failed = true
  await open()
  expect(await screen.findByText(/The newest earnings fetch failed/)).toBeTruthy()
})

test('a split and a dividend are entered by hand, each with its own fields', async () => {
  await open()
  expect(await screen.findByText('None entered yet.')).toBeTruthy()
  const form = screen.getByRole('form', { name: 'Enter a split or a dividend' })
  fireEvent.change(within(form).getByLabelText('Symbol'), { target: { value: 'MSFT' } })
  fireEvent.change(within(form).getByLabelText('Ex-date'), { target: { value: '2027-01-11' } })
  fireEvent.change(within(form).getByLabelText('New shares for each old one'), { target: { value: '4' } })
  fireEvent.click(within(form).getByRole('button', { name: 'Enter' }))
  expect(await screen.findByText('Split: 4 new shares for each old one')).toBeTruthy()
  fireEvent.change(within(form).getByLabelText('What'), { target: { value: 'DIVIDEND' } })
  expect(within(form).queryByLabelText('New shares for each old one')).toBeNull()
  fireEvent.change(within(form).getByLabelText('Symbol'), { target: { value: 'AAPL' } })
  fireEvent.change(within(form).getByLabelText('Ex-date'), { target: { value: '2027-02-08' } })
  fireEvent.change(within(form).getByLabelText('USD a share'), { target: { value: '0.26' } })
  fireEvent.change(within(form).getByLabelText('Pay date'), { target: { value: '2027-02-12' } })
  fireEvent.click(within(form).getByRole('button', { name: 'Enter' }))
  expect(await screen.findByText('Dividend: 0.26 USD a share, paid 2027-02-12')).toBeTruthy()
  expect(state.calls.filter((c) => c.startsWith('action'))).toEqual([
    `action {"instrumentId":"${MSFT.instrumentId}","kind":"SPLIT","exDate":"2027-01-11","splitRatio":"4"}`,
    `action {"instrumentId":"${AAPL.instrumentId}","kind":"DIVIDEND","exDate":"2027-02-08","payDate":"2027-02-12","cashPerShare":"0.26","currency":"USD"}`,
  ])
})

test('the filters save, and a refusal is shown', async () => {
  await open()
  const form = await screen.findByRole('form', { name: 'Scanner filters' })
  expect((within(form).getByRole('button', { name: 'Save filters' }) as HTMLButtonElement).disabled).toBe(true)
  fireEvent.change(within(form).getByLabelText('Lowest price (USD)'), { target: { value: '10' } })
  fireEvent.change(within(form).getByLabelText('Universe cap, all environments (stocks)'), { target: { value: '90' } })
  fireEvent.click(within(form).getByRole('button', { name: 'Save filters' }))
  expect(await screen.findByText(/The universe cap must be from 1 to 87 stocks/)).toBeTruthy()
  fireEvent.change(within(form).getByLabelText('Universe cap, all environments (stocks)'), { target: { value: '40' } })
  fireEvent.click(within(form).getByRole('button', { name: 'Save filters' }))
  expect(await screen.findByText('Saved. The next morning’s scan uses them.')).toBeTruthy()
  expect(state.calls.filter((c) => c.startsWith('settings'))).toEqual(['settings 10 90', 'settings 10 40'])
  expect(state.settings?.universeCap).toBe(40)
})
