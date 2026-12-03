// The backtest page (B65; BT-1 to BT-4): the form sends what was typed, the result says first what a backtest can't
// know, and every figure on it is the service's.
import { expect, test } from 'vitest'
import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import { renderAt } from '../test/render'
import { signedIn } from '../test/fixtures'
import { alterResult, backtestPosts, CHOICES, refuseBacktests } from '../test/backtests'
import type { BacktestResult } from '../api/types.gen'
import { change, rangeOf, requestOf, type Draft } from './Backtest'

function type(label: string | RegExp, value: string, within_: HTMLElement = document.body) {
  fireEvent.change(within(within_).getByLabelText(label), { target: { value } })
}

async function form(): Promise<HTMLElement> {
  return screen.findByRole('form', { name: 'Backtest' })
}

function fillBasics() {
  type('First session', '2026-11-16')
  type('Last session', '2026-11-20')
  type('USD.CAD for every session', '1.40')
}

function row(testid: string): (string | null)[] {
  return [...screen.getByTestId(testid).querySelectorAll('th, td')].map((c) => c.textContent)
}

test('the form sends what was typed and the result leads with what a backtest cannot know', async () => {
  signedIn(true)
  renderAt('/virtual/backtest')
  const f = await form()
  expect(screen.getByRole('heading', { level: 1 }).textContent).toBe('Backtest')
  expect(document.title).toBe('VIRTUAL · Backtest · Trading')
  expect([...within(f).getByLabelText('Strategy').querySelectorAll('option')].map((o) => o.textContent)).toEqual(['ORB v1', 'BREAKOUT_SWING v2'])
  expect((within(f).getByLabelText('Half spread, USD') as HTMLInputElement).value).toBe('0.01')
  expect((within(f).getByLabelText('Starting capital, CAD') as HTMLInputElement).value).toBe('100000')
  expect(screen.getByText(/At most 60 finished sessions and 3 stocks a run/)).toBeTruthy()
  // Each parameter shows its default and its range.
  const range = within(f).getByLabelText(/^range_minutes/) as HTMLInputElement
  expect(range.placeholder).toBe('15')
  expect(within(f).getByText('5 to 30 in steps of 5')).toBeTruthy()
  expect(within(f).getByText('0.5 to 2 in steps of 0.5, or 0 for off')).toBeTruthy()

  fillBasics()
  type('Symbol', ' aapl ')
  type(/^range_minutes/, '5')
  fireEvent.click(within(f).getByRole('button', { name: 'Run the backtest' }))
  const result = await screen.findByTestId('result')
  expect(backtestPosts).toEqual([
    {
      from: '2026-11-16',
      to: '2026-11-20',
      startingCapitalCad: '100000',
      usdCad: '1.40',
      halfSpread: '0.01',
      stocks: [{ symbol: 'AAPL', strategy: 'ORB', params: { range_minutes: '5' } }],
    },
  ])
  expect(within(result).getAllByRole('heading', { level: 2 })[0]!.textContent).toBe('2026-11-16 to 2026-11-20: 5 sessions')
  // The notes come before any figure.
  const notes = screen.getByTestId('notes')
  expect([...notes.querySelectorAll('li')].map((l) => l.textContent)).toEqual([
    'AI is off: every stock ran the strategy and parameters you chose, each session.',
    'Survivorship: only stocks in today’s stock list can be tested.',
    '1 trade was still open after the last session.',
  ])
  expect(notes.compareDocumentPosition(screen.getByTestId('totals')) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
  // The account's change is the ending equity less the start; the trades' net is the service's own total.
  expect(screen.getByTestId('start').textContent).toBe('100,000.00 CAD')
  expect(screen.getByTestId('end').textContent).toBe('101,090.40 CAD')
  expect(screen.getByTestId('change').textContent).toBe('+1,090.40 CAD')
  expect(screen.getByTestId('change').className).toBe('pnl-up')
  expect(screen.getByTestId('total-trades').textContent).toBe('2')
  expect(screen.getByTestId('total-net').textContent).toBe('+1,124.75 CAD')
  expect(screen.getByTestId('total-fees').textContent).toBe('5.60 CAD')
  expect(screen.getByTestId('win-rate').textContent).toBe('50.0 %')
  // The trades, as the journal lists them.
  const trades = screen.getAllByTestId('trade').map((r) => [...r.querySelectorAll('th, td')].map((c) => c.textContent))
  expect(trades).toEqual([
    ['2026-11-16 11:15', 'AAPL', 'ORB v1', '1,200', '1,150.25 to 1,152.5', '1 h 15 min', '+1,340.10', 'TARGET'],
    ['2026-11-17 11:15', 'AAPL', 'ORB v1', '1,200', '1,150.25 to 1,152.5', '1 h 15 minovernight', '-215.35', 'STOP'],
  ])
  expect(screen.getAllByTestId('day').map((r) => [...r.querySelectorAll('th, td')].map((c) => c.textContent))).toEqual([
    ['2026-11-16', '+1,340.10 CAD', '101,340.10 CAD', '0'],
    ['2026-11-17', '-249.70 CAD', '101,090.40 CAD', '1'],
  ])
  expect(row('covered')).toEqual(['AAPL', 'ORB v1', '1,950', '60', 'None'])
  expect(screen.queryByTestId('alerts')).toBeNull()
})

test('each strategy version stands next to its Virtual and Paper results', async () => {
  signedIn(true)
  renderAt('/paper/backtest')
  const f = await form()
  fillBasics()
  type('Symbol', 'AAPL')
  fireEvent.click(within(f).getByRole('button', { name: 'Run the backtest' }))
  await screen.findByTestId('result')
  expect(row('compare-ORB-backtest')).toEqual(['ORB v1', 'Backtest', '2026-11-16 to 2026-11-17', '2', '50.0 %', '+1,124.75 CAD', '6.22', '+562.38 CAD', '1 h 15 min'])
  const virtual = row('compare-ORB-virtual')
  expect(virtual.slice(0, 3)).toEqual(['Virtual', '2026-11-02', '4'])
  const paper = row('compare-ORB-paper')
  expect(paper).toEqual(['Paper', 'No trades yet', '0', '—', '0.00 CAD', '—', '—', '—'])
  expect(screen.getByTestId('comparison').querySelectorAll('tbody tr').length).toBe(3)
})

test('stocks are added up to the most a run takes, each with its own strategy and parameters', async () => {
  signedIn(true)
  renderAt('/virtual/backtest')
  const f = await form()
  fillBasics()
  const add = within(f).getByRole('button', { name: 'Add a stock' }) as HTMLButtonElement
  expect(within(f).queryByRole('button', { name: /^Remove/ })).toBeNull()
  fireEvent.click(add)
  fireEvent.click(add)
  expect(add.disabled).toBe(true)
  let stocks = screen.getAllByTestId('stock')
  expect(stocks.length).toBe(CHOICES.maxStocks)
  type('Symbol', 'AAPL', stocks[0]!)
  type('Symbol', 'msft', stocks[1]!)
  type('Symbol', 'GONE', stocks[2]!)
  // A parameter typed for one strategy doesn't follow the stock to another.
  type(/^range_minutes/, '10', stocks[1]!)
  type('Strategy', 'BREAKOUT_SWING', stocks[1]!)
  expect(within(stocks[1]!).queryByLabelText(/^range_minutes/)).toBeNull()
  // And it is gone, not waiting to come back when the strategy does.
  type('Strategy', 'ORB', stocks[1]!)
  expect((within(stocks[1]!).getByLabelText(/^range_minutes/) as HTMLInputElement).value).toBe('')
  type('Strategy', 'BREAKOUT_SWING', stocks[1]!)
  type(/^max_days/, '3', stocks[1]!)
  fireEvent.click(within(f).getByRole('button', { name: 'Remove GONE' }))
  stocks = screen.getAllByTestId('stock')
  expect(stocks.length).toBe(2)
  expect(add.disabled).toBe(false)
  fireEvent.click(within(f).getByRole('button', { name: 'Run the backtest' }))
  await screen.findByTestId('result')
  expect(backtestPosts[0]!.stocks).toEqual([
    { symbol: 'AAPL', strategy: 'ORB', params: {} },
    { symbol: 'MSFT', strategy: 'BREAKOUT_SWING', params: { max_days: '3' } },
  ])
  // Sessions a stock had no bars for are called out.
  const covered = screen.getAllByTestId('covered').map((r) => [...r.querySelectorAll('th, td')].map((c) => c.textContent))
  expect(covered[1]).toEqual(['MSFT', 'BREAKOUT_SWING v2', '1,560', '20', '2026-11-17'])
  expect(screen.getAllByTestId('covered')[1]!.querySelector('td.warn')!.textContent).toBe('2026-11-17')
  expect(screen.getAllByTestId('covered')[0]!.querySelector('td.warn')).toBeNull()
  expect(row('compare-BREAKOUT_SWING-backtest').slice(0, 4)).toEqual(['BREAKOUT_SWING v2', 'Backtest', 'No trades yet', '0'])
  expect(screen.getByTestId('comparison').querySelectorAll('tbody tr').length).toBe(6)
})

test('a form that cannot run says everything that is wrong and asks the service for nothing', async () => {
  signedIn(true)
  renderAt('/virtual/backtest')
  const f = await form()
  type('Starting capital, CAD', 'lots')
  type('Half spread, USD', '-1')
  type(/^range_minutes/, 'five')
  const firstStock = screen.getByTestId('stock')
  fireEvent.click(within(f).getByRole('button', { name: 'Add a stock' }))
  fireEvent.click(within(f).getByRole('button', { name: 'Run the backtest' }))
  const problems = await screen.findByTestId('form-problems')
  expect(problems.getAttribute('role')).toBe('alert')
  expect([...problems.querySelectorAll('li')].map((l) => l.textContent)).toEqual([
    'Choose the first and the last session.',
    'The starting capital must be a number, such as 100000.',
    'USD.CAD must be a number, such as 1.40.',
    'The half spread must be a number, such as 0.01.',
    'Stock 1 has no symbol.',
    'Stock 1: range_minutes must be a number, 5 to 30 in steps of 5.',
    'Stock 2 has no symbol.',
  ])
  expect(backtestPosts).toEqual([])
  expect(screen.queryByTestId('result')).toBeNull()
  // Put right, the problems go and the run is sent.
  fillBasics()
  type('Starting capital, CAD', '50000')
  type('Half spread, USD', '')
  type(/^range_minutes/, '', firstStock)
  const stocks = screen.getAllByTestId('stock')
  type('Symbol', 'AAPL', stocks[0]!)
  type('Symbol', 'aapl', stocks[1]!)
  fireEvent.click(within(f).getByRole('button', { name: 'Run the backtest' }))
  expect([...screen.getByTestId('form-problems').querySelectorAll('li')].map((l) => l.textContent)).toEqual(['AAPL is listed twice.'])
  type('Symbol', 'MSFT', stocks[1]!)
  type('First session', '2026-11-21')
  fireEvent.click(within(f).getByRole('button', { name: 'Run the backtest' }))
  expect([...screen.getByTestId('form-problems').querySelectorAll('li')].map((l) => l.textContent)).toEqual(['The first session is after the last.'])
  type('First session', '2026-11-16')
  fireEvent.click(within(f).getByRole('button', { name: 'Run the backtest' }))
  await screen.findByTestId('result')
  expect(screen.queryByTestId('form-problems')).toBeNull()
  // An empty half spread is left to the service's default.
  expect(backtestPosts).toEqual([
    {
      from: '2026-11-16',
      to: '2026-11-20',
      startingCapitalCad: '50000',
      usdCad: '1.40',
      stocks: [
        { symbol: 'AAPL', strategy: 'ORB', params: {} },
        { symbol: 'MSFT', strategy: 'ORB', params: {} },
      ],
    },
  ])
})

test("a run the service refuses shows its reason and never an earlier run's figures", async () => {
  signedIn(true)
  renderAt('/virtual/backtest')
  const f = await form()
  fillBasics()
  type('Symbol', 'AAPL')
  fireEvent.click(within(f).getByRole('button', { name: 'Run the backtest' }))
  await screen.findByTestId('result')
  refuseBacktests('TSLA isn\'t a US stock in the stock list. Add it in Stocks first.')
  type('Symbol', 'TSLA')
  fireEvent.click(within(f).getByRole('button', { name: 'Run the backtest' }))
  const refused = await screen.findByTestId('refused')
  expect(refused.getAttribute('role')).toBe('alert')
  expect(refused.textContent).toBe("Bad request: TSLA isn't a US stock in the stock list. Add it in Stocks first.")
  expect(screen.queryByTestId('result')).toBeNull()
  // And a good run after it shows again.
  refuseBacktests(null)
  type('Symbol', 'AAPL')
  fireEvent.click(within(f).getByRole('button', { name: 'Run the backtest' }))
  await screen.findByTestId('result')
  expect(screen.queryByTestId('refused')).toBeNull()
  expect(backtestPosts.length).toBe(3)
})

test('a run with no closed trade, a loss and alerts says so', async () => {
  signedIn(true)
  alterResult((r: BacktestResult) => ({
    ...r,
    sessions: 1,
    trades: [],
    endingEquityCad: '99999.95',
    stats: { ...r.stats, totals: { ...r.stats.totals, trades: 0, netCad: '0.00', feesCad: '0.00' } },
    alerts: ['Daily loss limit reached', 'Daily loss limit reached'],
  }))
  renderAt('/live/backtest')
  const f = await form()
  fillBasics()
  type('Symbol', 'AAPL')
  fireEvent.click(within(f).getByRole('button', { name: 'Run the backtest' }))
  const result = await screen.findByTestId('result')
  expect(within(result).getAllByRole('heading', { level: 2 })[0]!.textContent).toBe('2026-11-16 to 2026-11-20: 1 session')
  expect(screen.getByTestId('no-trades').textContent).toBe('No trade closed in these sessions.')
  expect(screen.queryByTestId('trades')).toBeNull()
  expect(screen.getByTestId('change').textContent).toBe('-0.05 CAD')
  expect(screen.getByTestId('change').className).toBe('pnl-down')
  expect([...screen.getByTestId('alerts').querySelectorAll('li')].map((l) => l.textContent)).toEqual(['Daily loss limit reached', 'Daily loss limit reached'])
})

test('the button waits while a run is going, and a second click sends nothing more', async () => {
  signedIn(true)
  renderAt('/virtual/backtest')
  const f = await form()
  fillBasics()
  type('Symbol', 'AAPL')
  const button = within(f).getByRole('button', { name: 'Run the backtest' }) as HTMLButtonElement
  fireEvent.click(button)
  // The answer can come a moment later, so what shows while it is awaited is read in one look.
  await waitFor(() => {
    expect(button.textContent).toBe('Running…')
    expect(button.disabled).toBe(true)
    expect(screen.getByRole('status').textContent).toContain('Running.')
    fireEvent.submit(f)
  })
  await screen.findByTestId('result')
  expect(button.textContent).toBe('Run the backtest')
  expect(backtestPosts.length).toBe(1)
})

test('the change of the account is exact to the cent', () => {
  const r = (start: string, end: string) => change({ startingCapitalCad: start, endingEquityCad: end } as BacktestResult)
  expect(r('100000.00', '101090.40')).toBe('1090.40')
  expect(r('100000.00', '99999.95')).toBe('-0.05')
  expect(r('100000.00', '100000.00')).toBe('0.00')
  expect(r('9007199254740993.01', '9007199254740994.02')).toBe('1.01')
  expect(r('1000.00', '0.07')).toBe('-999.93')
})

test('a request is built only from a form with nothing wrong', () => {
  const d: Draft = {
    from: '2026-11-16',
    to: '2026-11-16',
    startingCapitalCad: ' 25000.50 ',
    usdCad: '1.4',
    halfSpread: ' 0.02 ',
    stocks: [{ symbol: 'nvda', strategy: 'BREAKOUT_SWING', params: { max_days: ' 4 ', range_minutes: '10' } }],
  }
  // A parameter of another strategy, left from before, is never sent.
  expect(requestOf(d, CHOICES)).toEqual({
    body: {
      from: '2026-11-16',
      to: '2026-11-16',
      startingCapitalCad: '25000.50',
      usdCad: '1.4',
      halfSpread: '0.02',
      stocks: [{ symbol: 'NVDA', strategy: 'BREAKOUT_SWING', params: { max_days: '4' } }],
    },
  })
  expect(requestOf({ ...d, stocks: [{ symbol: 'NVDA', strategy: 'MARTINGALE', params: {} }] }, CHOICES)).toEqual({ problems: ['NVDA has no strategy.'] })
  expect(requestOf({ ...d, usdCad: '1,40' }, CHOICES)).toEqual({ problems: ['USD.CAD must be a number, such as 1.40.'] })
  expect(rangeOf(CHOICES.strategies[0]!.params[1]!)).toBe('0.5 to 2 in steps of 0.5, or 0 for off')
})
