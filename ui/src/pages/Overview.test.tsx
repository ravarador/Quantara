// Each environment's overview lists its own accounts, with money as the API sent it.
import { expect, test } from 'vitest'
import { screen, within } from '@testing-library/react'
import { renderAt } from '../test/render'
import { price, shares } from '../components/Activity'
import { setActivity } from '../test/activity'
import { asked, signedIn } from '../test/fixtures'

test('Virtual shows its accounts as simulated, with the amount grouped but not rounded', async () => {
  signedIn(true)
  renderAt('/virtual')
  const row = (await screen.findByText('Virtual main')).closest('tr')!
  expect(within(row).getByText(/25,000\.00 CAD/)).toBeTruthy()
  expect(within(row).getByText('simulated')).toBeTruthy()
  expect(within(row).getByText('None: simulated in tradingd')).toBeTruthy()
  expect(asked).toEqual(['accounts virtual'])
})

test('Paper asks for Paper accounts only and shows the IBKR account', async () => {
  signedIn(true)
  renderAt('/paper')
  const row = (await screen.findByText('Paper main')).closest('tr')!
  expect(within(row).getByText('DUQ1234567')).toBeTruthy()
  expect(within(row).queryByText('simulated')).toBeNull()
  expect(asked).toEqual(['accounts paper'])
})

test('an environment with no accounts says so', async () => {
  signedIn(true)
  renderAt('/live')
  expect(await screen.findByText('There are no Live accounts yet.')).toBeTruthy()
})

test('with nothing open and nothing assigned the overview says so, and points at the journal', async () => {
  signedIn(true)
  renderAt('/virtual')
  expect((await screen.findByTestId('no-open-trades')).textContent).toContain('Virtual holds nothing right now')
  expect(screen.getByTestId('no-assignments').textContent).toContain('hasn’t assigned any stock')
  expect(screen.getByRole('link', { name: 'journal' }).getAttribute('href')).toBe('/virtual/journal')
})

test('an open trade shows with its shares, entry, stop and target, in New York time', async () => {
  signedIn(true)
  setActivity('virtual', (a) => {
    a.openTrades = [
      {
        tradeId: '77777777-7777-4777-8777-777777777777',
        accountName: 'Virtual main',
        botName: 'Momentum',
        symbol: 'NCLH',
        currency: 'USD',
        openedUtc: '2026-12-08T15:23:09Z',
        qty: '5.0000',
        avgEntryPrice: '18.240000',
        entryReason: 'TREND_PULLBACK',
        stop: '17.010000',
        target: '20.670000',
      },
    ]
  })
  renderAt('/virtual')
  const row = await screen.findByTestId('open-trade')
  const cells = within(row).getAllByRole('cell').map((c) => c.textContent)
  expect(within(row).getByRole('rowheader').textContent).toBe('NCLHsimulated')
  expect(cells).toEqual(['2026-12-08 10:23', 'Trend pullback', '5', '18.24 USD', '17.01', '20.67', 'Virtual mainMomentum'])
  expect(screen.queryByTestId('no-open-trades')).toBeNull()
})

test('assignments list the stocks with a strategy and their reasons, and fold away the ones left alone', async () => {
  signedIn(true)
  setActivity('paper', (a) => {
    a.assignments = [
      { symbol: 'CMCSA', strategy: 'BREAKOUT_SWING', version: 1, confidence: '0.600', explanation: '0.88% below its 20-day high', atUtc: '2026-12-08T14:00:20Z' },
      { symbol: 'NCLH', strategy: 'TREND_PULLBACK', version: 1, confidence: '0.4', explanation: null, atUtc: '2026-12-08T14:00:20Z' },
      { symbol: 'TSLA', strategy: 'NO_TRADE', version: null, confidence: '0.7', explanation: 'In a downtrend', atUtc: '2026-12-08T14:51:11Z' },
    ]
  })
  renderAt('/paper')
  const rows = await screen.findAllByTestId('assignment')
  const text = rows.map((r) => [within(r).getByRole('rowheader').textContent, ...within(r).getAllByRole('cell').map((c) => c.textContent)])
  expect(text).toEqual([
    ['CMCSA', 'Breakout swing', '60%', '2026-12-08 09:00', '0.88% below its 20-day high'],
    ['NCLH', 'Trend pullback', '40%', '2026-12-08 09:00', 'Not kept for this one'],
    ['TSLA', 'No trade', '70%', '2026-12-08 09:51', 'In a downtrend'],
  ])
  const folded = screen.getByTestId('left-alone')
  expect(within(folded).getByText('1 stock left alone (no trade)')).toBeTruthy()
  expect(within(folded).getAllByTestId('assignment')).toHaveLength(1)
  // An open trade on Paper is IBKR's paper money, not the simulator's.
  expect(screen.queryByText('simulated')).toBeNull()
})

test('when every stock was left alone the overview says nothing has a strategy', async () => {
  signedIn(true)
  setActivity('virtual', (a) => {
    a.assignments = [{ symbol: 'TSLA', strategy: 'NO_TRADE', version: null, confidence: null, explanation: 'In a downtrend', atUtc: '2026-12-08T14:51:11Z' }]
  })
  renderAt('/virtual')
  expect((await screen.findByTestId('none-assigned')).textContent).toContain('Claude left every one alone')
  expect(within(screen.getByTestId('assignment')).getAllByRole('cell')[1]!.textContent).toBe('—')
})

test('prices and shares drop the zeros the database pads them with, and nothing else', () => {
  expect(['17.010000', '18.2', '1234.500000', '20', '0.123400'].map(price)).toEqual(['17.01', '18.2', '1,234.50', '20', '0.1234'])
  expect(['5.0000', '2.5000', '1200.0000', '10', '100'].map(shares)).toEqual(['5', '2.5', '1,200', '10', '100'])
})
