// The scanner screen (B52): the morning's list waits for your approval, for its day or standing, with Monitor and Trade;
// a refusal for the universe cap shows; earnings dates are entered and withdrawn, with a warning when the feed failed;
// splits and dividends are entered by hand; the filters save; Claude's picks are switched on (with the PIN outside
// Virtual), each verdict shows with its reason, and the picks report sets the picks beside the stocks passed on.
import { beforeEach, expect, test } from 'vitest'
import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import { http, HttpResponse } from 'msw'
import type {
  CorporateAction,
  EarningsDate,
  EarningsList,
  NewCorporateAction,
  NewEarnings,
  PicksReport,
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
    ai: null,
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
  report: null as PicksReport | null,
}

const NO_REPORT: PicksReport = {
  env: 'virtual',
  from: '2026-11-02',
  to: TODAY,
  picked: { count: 0, measured: 0, up: 0, avgMovePct: null },
  passed: { count: 0, measured: 0, up: 0, avgMovePct: null },
  edgePct: null,
  days: [],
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
  aiPicks: false,
  aiMaxPicks: 15,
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
  state.report = { ...NO_REPORT }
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
    http.put(`${BASE}/api/v1/env/:env/scanner/settings`, async ({ params, request }) => {
      const body = (await request.json()) as ScannerSettings
      const picks = body.aiPicks !== state.settings?.aiPicks || body.aiMaxPicks !== state.settings.aiMaxPicks
      state.calls.push(picks ? `picks ${String(params.env)} ${body.aiPicks} ${body.aiMaxPicks} ${body.pin ?? 'no PIN'}` : `settings ${body.minPriceUsd} ${body.universeCap}`)
      if (body.universeCap > 87) return problem(422, 'VALIDATION', 'Bad request', 'The universe cap must be from 1 to 87 stocks.')
      if (params.env !== 'virtual' && body.aiPicks && !state.settings?.aiPicks && body.pin !== '2468') {
        return problem(403, 'PIN_INVALID', 'Forbidden', 'Wrong PIN.')
      }
      const { pin: _pin, ...kept } = body
      state.settings = kept
      return HttpResponse.json(kept)
    }),
    http.get(`${BASE}/api/v1/env/:env/scanner/picks-report`, () => HttpResponse.json(state.report)),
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

test('Virtual’s and Paper’s pages tell of the strong stocks in a pullback, and Live’s, whose Trend Pullback doesn’t look for them, doesn’t', async () => {
  const view = await open()
  const text = () => document.querySelector('main')!.textContent
  await screen.findByRole('form', { name: 'Scanner filters' })
  expect(text()).toContain(
    'at 8:30 the scanner suggests stocks for Virtual’s bots. The strong stocks in a pullback, which Trend Pullback looks for, come first and are usually here before that. Nothing is watched',
  )
  expect(text()).toContain('filters go for the strong stocks in a pullback too')
  view.unmount()
  const paper = renderAt('/paper/scanner')
  await screen.findByRole('form', { name: 'Scanner filters' })
  expect(text()).toContain('at 8:30 the scanner suggests stocks for Paper’s bots. The strong stocks in a pullback')
  expect(text()).toContain('filters go for the strong stocks in a pullback too')
  paper.unmount()
  signedIn(true)
  renderAt('/live/scanner')
  await screen.findByRole('form', { name: 'Scanner filters' })
  expect(text()).toContain('at 8:30 the scanner suggests stocks for Live’s bots. Nothing is watched')
  expect(text()).not.toContain('pullback')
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

test('Claude’s picks are switched on in Virtual without the PIN, and a filter edit doesn’t put the switch back', async () => {
  await open()
  const form = await screen.findByRole('form', { name: 'Claude’s picks' })
  const save = within(form).getByRole('button', { name: 'Save' }) as HTMLButtonElement
  expect(save.disabled).toBe(true)
  // A filter edit begun before the switch changes.
  const filters = screen.getByRole('form', { name: 'Scanner filters' })
  fireEvent.change(within(filters).getByLabelText('Lowest price (USD)'), { target: { value: '10' } })
  fireEvent.click(within(form).getByLabelText(/Let Claude approve its picks in Virtual/))
  fireEvent.change(within(form).getByLabelText('Most picks a day'), { target: { value: '8' } })
  expect(within(form).queryByLabelText('Your PIN')).toBeNull()
  fireEvent.click(save)
  expect(await screen.findByText('Saved. Claude picks Virtual’s stocks from the next list that waits.')).toBeTruthy()
  fireEvent.click(within(filters).getByRole('button', { name: 'Save filters' }))
  await waitFor(() => expect(state.calls.filter((c) => /^(picks|settings)/.test(c))).toEqual(['picks virtual true 8 no PIN', 'settings 10 45']))
  expect(state.settings).toMatchObject({ aiPicks: true, aiMaxPicks: 8, minPriceUsd: '10' })
})

test('turning Claude’s picks on in Live takes your PIN and warns that it is real money; turning them off doesn’t', async () => {
  signedIn(true)
  renderAt('/live/scanner')
  const form = await screen.findByRole('form', { name: 'Claude’s picks' })
  const save = within(form).getByRole('button', { name: 'Save' }) as HTMLButtonElement
  fireEvent.click(within(form).getByLabelText(/Let Claude approve its picks in Live/))
  expect(screen.getByText('In Live, a stock Claude picks is traded with real money.')).toBeTruthy()
  expect(save.disabled).toBe(true)
  fireEvent.change(within(form).getByLabelText('Your PIN'), { target: { value: '1111' } })
  fireEvent.click(save)
  expect(await screen.findByText(/Wrong PIN/)).toBeTruthy()
  expect(state.settings?.aiPicks).toBe(false)
  fireEvent.change(within(form).getByLabelText('Your PIN'), { target: { value: '2468' } })
  fireEvent.click(save)
  expect(await screen.findByText('Saved. Claude picks Live’s stocks from the next list that waits.')).toBeTruthy()
  expect(within(form).queryByLabelText('Your PIN')).toBeNull()
  fireEvent.click(within(form).getByLabelText(/Let Claude approve its picks in Live/))
  expect(within(form).queryByLabelText('Your PIN')).toBeNull()
  fireEvent.click(save)
  expect(await screen.findByText('Saved. Every suggestion in Live waits for you.')).toBeTruthy()
  expect(state.calls).toEqual(['picks live true 15 1111', 'picks live true 15 2468', 'picks live false 15 no PIN'])
})

test('each of Claude’s verdicts shows with its reason: a pick that was approved, one that wasn’t, and a pass', async () => {
  const at = '2026-12-01T13:45:10Z'
  state.suggestions = [
    { ...suggestion(1, AAPL, 1, 'APPROVED_DAY'), ai: { verdict: 'PICK', rank: 1, reason: 'Steady climb on rising volume.', decidedUtc: at } },
    { ...suggestion(2, MSFT, 2), ai: { verdict: 'PASS', rank: null, reason: 'Range too tight today.', decidedUtc: at } },
    { ...suggestion(3, AAPL, 3), ai: { verdict: 'PICK', rank: 2, reason: 'Strong open.', decidedUtc: at } },
  ]
  await open()
  expect(screen.getAllByTestId('verdict').map((v) => v.textContent)).toEqual([
    'Claude picked it, #1 of its picks: Steady climb on rising volume.',
    'Claude passed on it: Range too tight today.',
    'Claude picked it, #2 of its picks, but it wasn’t approved, so it waits for you: Strong open.',
  ])
  // A pass and an unapproved pick can still be approved by you; the approved pick has nothing left to decide.
  const [picked, passed, waiting] = screen.getAllByTestId('suggestion')
  expect(within(picked!).queryByRole('button')).toBeNull()
  expect(within(passed!).getByRole('button', { name: `Approve for ${TODAY}` })).toBeTruthy()
  expect(within(waiting!).getByRole('button', { name: 'Reject' })).toBeTruthy()
})

test('the picks report is hidden until Claude has judged a stock, then sets its picks beside the stocks passed on', async () => {
  const view = await open()
  await screen.findByRole('form', { name: 'Claude’s picks' })
  expect(screen.queryByRole('heading', { name: 'How Claude’s picks did' })).toBeNull()
  view.unmount()
  state.report = {
    ...NO_REPORT,
    picked: { count: 3, measured: 2, up: 2, avgMovePct: '1.25' },
    passed: { count: 4, measured: 3, up: 1, avgMovePct: '-0.4' },
    edgePct: '1.65',
    days: [
      {
        date: TODAY,
        picked: { count: 1, measured: 0, up: 0, avgMovePct: null },
        passed: { count: 1, measured: 0, up: 0, avgMovePct: null },
        stocks: [
          { symbol: 'NVDA', verdict: 'PICK', rank: 1, status: 'PENDING', movePct: null },
          { symbol: 'AMD', verdict: 'PASS', rank: null, status: 'PENDING', movePct: null },
        ],
      },
      {
        date: '2026-11-30',
        picked: { count: 2, measured: 2, up: 2, avgMovePct: '1.25' },
        passed: { count: 3, measured: 3, up: 1, avgMovePct: '-0.4' },
        stocks: [
          { symbol: 'AAPL', verdict: 'PICK', rank: 1, status: 'APPROVED_DAY', movePct: '2' },
          { symbol: 'MSFT', verdict: 'PICK', rank: 2, status: 'APPROVED_DAY', movePct: '0.5' },
          { symbol: 'TSLA', verdict: 'PASS', rank: null, status: 'EXPIRED', movePct: '-1.7' },
        ],
      },
    ],
  }
  await open()
  await screen.findByRole('heading', { name: 'How Claude’s picks did' })
  expect(screen.getAllByTestId('picks-side').map((r) => [...r.querySelectorAll('th, td')].map((c) => c.textContent))).toEqual([
    ['Claude’s picks', '3', '2', '2 of 2', '+1.25%'],
    ['Passed on', '4', '3', '1 of 3', '−0.40%'],
  ])
  expect(screen.getByTestId('picks-edge').textContent).toBe(
    'So far the picks did 1.65 percentage points better on average than the stocks passed on.',
  )
  expect(screen.getAllByTestId('picks-day').map((r) => [...r.querySelectorAll('th, td')].map((c) => c.textContent))).toEqual([
    [TODAY, 'NVDA not known yet (not approved)', 'AMD not known yet'],
    ['2026-11-30', 'AAPL +2.00%, MSFT +0.50%', 'TSLA −1.70%'],
  ])
})
