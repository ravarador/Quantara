// The reconciliation page (the Paper desk stage, part 5; Doc 5, 5.3; Doc 8, 8.8): how the account stands against
// IBKR with the open differences first, a check without the PIN, and the PIN for everything that lets the bot trade
// again or changes what it believes it owns. Virtual has no page.
import { expect, test } from 'vitest'
import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import { renderAt } from '../test/render'
import { asked, signedIn } from '../test/fixtures'
import { PIN } from '../test/alerts'
import { DIFF_CASH, DIFF_SHARES, emptyScreen, paperScreen, reconPosts, setScreen } from '../test/reconciliation'
import { when } from '../format'
import { resultWords, standing } from './Reconciliation'

const cells = (row: Element) => [...row.querySelectorAll('th, td')].map((c) => c.textContent)
const pinBox = () => screen.getByLabelText('Your PIN, for everything here but Check now') as HTMLInputElement
const typePin = (pin: string) => fireEvent.change(pinBox(), { target: { value: pin } })
const button = (name: string) => screen.getByRole('button', { name }) as HTMLButtonElement

test('what a check came to, and how the day stands, in words', () => {
  const check = (result: string | null, diffCount: number) => ({ ...paperScreen().checks[0]!, result, diffCount })
  expect(resultWords(check('OK', 0))).toBe('Agrees with IBKR')
  expect(resultWords(check('MISMATCH', 1))).toBe('Differs: 1 new difference')
  expect(resultWords(check('MISMATCH', 3))).toBe('Differs: 3 new differences')
  expect(resultWords(check('MISMATCH', 0))).toBe('Differs, as already listed')
  expect(resultWords(check('FAILED', 0))).toBe('IBKR couldn’t be read')
  expect(resultWords(check(null, 0))).toBe('Not finished')

  const v = (change: Partial<ReturnType<typeof paperScreen>>) => ({ ...paperScreen(), mismatch: false, unexpected: false, ...change })
  expect(standing('paper', v({}))).toEqual({ text: 'Paper’s trading day is running, and nothing here waits for you.', waits: false })
  expect(standing('paper', v({ mismatch: true }))).toEqual({ text: 'The Paper bot is waiting for you: a check found a difference.', waits: true })
  expect(standing('live', v({ unexpected: true }))).toEqual({
    text: 'The Live bot is waiting for you: a check found shares or a fill that none of its orders explains.',
    waits: true,
  })
  expect(standing('paper', v({ mismatch: true, unexpected: true })).text).toBe(
    'The Paper bot is waiting for you: a check found a difference, and shares or a fill that none of its orders explains.',
  )
  // A day that isn't running waits for nobody, whatever it last said.
  expect(standing('live', v({ running: false, mismatch: true }))).toEqual({
    text: 'Live’s trading day isn’t running, so nothing can be checked against IBKR now. What you resolve or mark here is read when it starts.',
    waits: false,
  })
})

test('the Paper page: how it stands, the open differences first, your shares, and the last checks', async () => {
  signedIn(true)
  renderAt('/paper/reconciliation')
  const state = await screen.findByTestId('standing')
  expect(screen.getByRole('heading', { level: 1 }).textContent).toBe('Paper reconciliation')
  expect(document.title).toBe('PAPER · Reconciliation · Trading')
  expect(asked).toContain('reconciliation paper')
  expect(state.textContent).toBe('The Paper bot is waiting for you: a check found a difference.')
  expect(state.className).toContain('verdict-bad')
  expect(screen.getByTestId('account').textContent).toBe('Account: Paper main (DUQ1234567 at IBKR).')

  // The differences come before everything else you can act on.
  const headings = screen.getAllByRole('heading', { level: 2 }).map((h) => h.textContent)
  expect(headings).toEqual(['Open differences', 'Stocks waiting on an order of yours', 'Shares that are yours', 'The last checks'])
  expect(cells(screen.getByTestId(`difference-${DIFF_SHARES}`)).slice(0, 4)).toEqual([when('2026-12-03T15:05:00Z'), 'Shares, NVDA', '10 shares', '8 shares'])
  expect(cells(screen.getByTestId(`difference-${DIFF_CASH}`)).slice(0, 4)).toEqual([when('2026-12-03T15:10:00Z'), 'Cash', 'USD 100000', 'USD 100100'])
  expect(within(screen.getByTestId('blocked')).getAllByRole('listitem').map((li) => li.textContent)).toEqual(['AAPL My order is gone'])
  expect(cells(screen.getByTestId('holding-MSFT')).slice(0, 4)).toEqual(['MSFT', '1,250.5', 'bought by hand', `${when('2026-12-02T14:00:00Z')} by trader`])
  expect(screen.getAllByTestId('check').map(cells)).toEqual([
    [when('2026-12-03T15:10:00Z'), 'Asked for', 'Differs: 1 new difference'],
    [when('2026-12-03T15:05:00Z'), 'On the clock, every 5 minutes', 'Differs: 2 new differences'],
    [when('2026-12-03T13:00:00Z'), 'At the start', 'Agrees with IBKR'],
    [when('2026-12-02T21:00:00Z'), 'At the close', 'IBKR couldn’t be read'],
  ])

  // Without the PIN only a check can be asked for.
  expect(button('Check now').disabled).toBe(false)
  for (const name of ['Take IBKR’s figure', 'Let the bot run again', 'My order for AAPL is gone', 'No MSFT shares are mine any more', 'Mark as mine'])
    expect(button(name).disabled, name).toBe(true)
  expect(screen.getAllByRole('button', { name: 'Resolve' }).every((b) => (b as HTMLButtonElement).disabled)).toBe(true)
})

test('Check now asks without the PIN', async () => {
  signedIn(true)
  renderAt('/paper/reconciliation')
  await screen.findByTestId('standing')
  fireEvent.click(button('Check now'))
  expect((await screen.findByTestId('done')).textContent).toBe('Asked for a check. Its result shows in the list of checks within a few seconds.')
  expect(reconPosts).toEqual([{ env: 'paper', what: 'check', body: null }])
  // The day carries it out a moment later, so the page asks again at once and then every second, not in 5 seconds.
  const reads = () => asked.filter((a) => a === 'reconciliation paper').length
  await waitFor(() => expect(reads()).toBe(2))
  await waitFor(() => expect(reads()).toBeGreaterThanOrEqual(4), { timeout: 3_500, interval: 100 })
})

test('resolving a difference takes a note and the PIN, and a wrong PIN says so and resolves nothing', async () => {
  signedIn(true)
  renderAt('/paper/reconciliation')
  await screen.findByTestId('standing')
  const note = screen.getByLabelText('What you found and did: Shares, NVDA') as HTMLInputElement
  const resolve = () => within(screen.getByTestId(`difference-${DIFF_SHARES}`)).getByRole('button', { name: 'Resolve' }) as HTMLButtonElement

  // The PIN alone isn't enough: it needs what you found.
  typePin('000000')
  expect(resolve().disabled).toBe(true)
  fireEvent.change(note, { target: { value: '   ' } })
  expect(resolve().disabled).toBe(true)
  fireEvent.change(note, { target: { value: '  IBKR sold 2 for a fee  ' } })
  expect(resolve().disabled).toBe(false)
  fireEvent.click(resolve())
  expect((await screen.findByRole('alert')).textContent).toBe('Wrong PIN. Five wrong PINs in a row lock PIN actions for 15 minutes.')
  expect(pinBox().value).toBe('')
  expect(screen.queryByTestId('done')).toBeNull()
  expect(screen.getByTestId(`difference-${DIFF_SHARES}`)).toBeTruthy()
  expect(note.value).toBe('  IBKR sold 2 for a fee  ')

  typePin(PIN)
  fireEvent.click(resolve())
  await waitFor(() => expect(screen.queryByTestId(`difference-${DIFF_SHARES}`)).toBeNull())
  expect(screen.getByTestId('done').textContent).toBe('Resolved. The next check runs now, and writes the difference down again if IBKR still shows it.')
  expect(screen.queryByRole('alert')).toBeNull()
  expect(pinBox().value).toBe('')
  expect(screen.getByTestId(`difference-${DIFF_CASH}`)).toBeTruthy()
  expect(reconPosts.map((p) => [p.what, p.body])).toEqual([
    [`resolve ${DIFF_SHARES}`, { pin: '000000', note: 'IBKR sold 2 for a fee' }],
    [`resolve ${DIFF_SHARES}`, { pin: PIN, note: 'IBKR sold 2 for a fee' }],
  ])
})

test('taking IBKR’s cash figure, clearing an order of yours and letting the bot run again each take the PIN', async () => {
  signedIn(true)
  renderAt('/paper/reconciliation')
  await screen.findByTestId('standing')

  typePin(PIN)
  fireEvent.click(button('Take IBKR’s figure'))
  expect((await screen.findByTestId('done')).textContent).toBe('Taking IBKR’s figure. The next check runs now and should agree; resolve the cash difference once it does.')
  // One PIN, one action: the next one asks for it again.
  expect(pinBox().value).toBe('')
  expect(button('My order for AAPL is gone').disabled).toBe(true)

  typePin(PIN)
  fireEvent.click(button('My order for AAPL is gone'))
  await waitFor(() => expect(screen.queryByTestId('blocked')).toBeNull())
  expect(screen.queryByRole('heading', { level: 2, name: 'Stocks waiting on an order of yours' })).toBeNull()

  typePin(PIN)
  fireEvent.click(button('Let the bot run again'))
  await waitFor(() => expect(screen.getByTestId('standing').textContent).toBe('Paper’s trading day is running, and nothing here waits for you.'))
  expect(screen.getByTestId('standing').className).toContain('verdict-good')
  expect(screen.queryByTestId('resume')).toBeNull()
  expect(reconPosts.map((p) => [p.env, p.what, p.body])).toEqual([
    ['paper', 'cash', { pin: PIN }],
    ['paper', 'clear', { pin: PIN, symbol: 'AAPL' }],
    ['paper', 'resume', { pin: PIN }],
  ])
})

test('marking shares as yours, a stock that isn’t on file, and none any more', async () => {
  signedIn(true)
  renderAt('/paper/reconciliation')
  await screen.findByTestId('standing')
  const form = screen.getByRole('form', { name: 'Mark shares as yours' })
  const box = (name: string) => within(form).getByLabelText(name) as HTMLInputElement

  typePin(PIN)
  fireEvent.change(box('Stock'), { target: { value: ' zzzz ' } })
  expect(button('Mark as mine').disabled).toBe(true)
  fireEvent.change(box('Shares that are yours'), { target: { value: '12' } })
  fireEvent.click(button('Mark as mine'))
  expect((await screen.findByRole('alert')).textContent).toContain('no US stock ZZZZ is on file: add it on the Stocks page first')
  // What you typed stays, to correct.
  expect(box('Stock').value).toBe(' zzzz ')

  typePin(PIN)
  fireEvent.change(box('Stock'), { target: { value: 'aapl' } })
  fireEvent.change(box('Note'), { target: { value: ' mine ' } })
  fireEvent.click(button('Mark as mine'))
  const row = await screen.findByTestId('holding-AAPL')
  expect(cells(row).slice(0, 3)).toEqual(['AAPL', '12', 'mine'])
  expect(screen.queryByRole('alert')).toBeNull()
  expect(box('Stock').value).toBe('')
  expect(box('Shares that are yours').value).toBe('')
  expect(box('Note').value).toBe('')

  typePin(PIN)
  fireEvent.click(button('No MSFT shares are mine any more'))
  await waitFor(() => expect(screen.queryByTestId('holding-MSFT')).toBeNull())
  expect(screen.getByTestId('holding-AAPL')).toBeTruthy()
  expect(reconPosts.map((p) => p.body)).toEqual([
    { pin: PIN, symbol: 'zzzz', qty: '12' },
    { pin: PIN, symbol: 'aapl', qty: '12', note: 'mine' },
    { pin: PIN, symbol: 'MSFT', qty: '0' },
  ])
})

test('a day that isn’t running: nothing to check with, and what you mark is still saved', async () => {
  signedIn(true)
  setScreen('paper', (v) => {
    v.running = false
    v.mismatch = false
    v.blockedByYourOrders = []
  })
  renderAt('/paper/reconciliation')
  const state = await screen.findByTestId('standing')
  expect(state.textContent).toBe('Paper’s trading day isn’t running, so nothing can be checked against IBKR now. What you resolve or mark here is read when it starts.')
  expect(state.className).toContain('verdict-good')
  expect(button('Check now').disabled).toBe(true)
  typePin(PIN)
  expect(button('Take IBKR’s figure').disabled).toBe(true)
  expect(screen.queryByTestId('resume')).toBeNull()
  expect(button('No MSFT shares are mine any more').disabled).toBe(false)
  fireEvent.click(button('No MSFT shares are mine any more'))
  expect((await screen.findByTestId('no-holdings')).textContent).toBe('None are marked.')
})

test('Live with no account says so, and what was typed for Paper never goes to Live', async () => {
  signedIn(true)
  const { router } = renderAt('/paper/reconciliation')
  await screen.findByTestId('standing')
  typePin(PIN)
  await router.navigate('/live/reconciliation')
  await waitFor(() => expect(screen.getByRole('heading', { level: 1 }).textContent).toBe('Live reconciliation'))
  expect((await screen.findByTestId('account')).textContent).toBe('Live has no account yet.')
  expect(pinBox().value).toBe('')
  expect(screen.getByTestId('no-differences').textContent).toBe('No difference is open.')
  expect(screen.getByTestId('no-holdings')).toBeTruthy()
  expect(screen.getByTestId('no-checks').textContent).toBe('No check has run yet.')
  expect(screen.queryByTestId('cash')).toBeNull()
  expect(asked).toContain('reconciliation live')
  expect(emptyScreen('live').running).toBe(false)
})

test('Virtual has no reconciliation page and asks the API for none', async () => {
  signedIn(true)
  renderAt('/virtual/reconciliation')
  await screen.findByRole('heading', { level: 1, name: 'Virtual reconciliation' })
  expect(screen.getByText(/Virtual has no reconciliation with IBKR/)).toBeTruthy()
  expect(screen.queryByRole('button', { name: 'Check now' })).toBeNull()
  expect(asked.filter((a) => a.startsWith('reconciliation'))).toEqual([])
})
