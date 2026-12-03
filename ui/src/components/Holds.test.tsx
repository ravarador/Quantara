// The hold panel on each environment's overview: what holds the bot that only you can clear, what to look at first,
// a clear that takes the PIN and goes only to this environment, and plain words when the day isn't running.
import { expect, test } from 'vitest'
import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import { renderAt } from '../test/render'
import { PIN } from '../test/alerts'
import { signedIn } from '../test/fixtures'
import { holdPosts, setHolds } from '../test/holds'
import { HOLD, holdName } from './Holds'

async function panel(env: string) {
  signedIn(true)
  renderAt(`/${env}`)
  const p = await screen.findByRole('region', { name: 'Holds' })
  await waitFor(() => expect(within(p).queryByText('Loading…')).toBeNull())
  return p
}

test('each hold the panel clears has a name and says what to check first', () => {
  expect(Object.keys(HOLD)).toEqual(['DRAWDOWN', 'STOP_UNCONFIRMED', 'ACTOR_FAULT'])
  for (const h of Object.values(HOLD)) {
    expect(h.name).not.toBe('')
    expect(h.check.length).toBeGreaterThan(40)
  }
  expect(holdName('DRAWDOWN')).toBe('The drawdown limit')
  expect(holdName('SOMETHING_NEW')).toBe('SOMETHING_NEW')
})

test('Virtual shows the drawdown limit, and a clear with the PIN goes to Virtual and empties the list', async () => {
  const p = await panel('virtual')
  expect(within(p).getByTestId('holds-state').textContent).toBe('The Virtual bot opens nothing until you clear this.')
  const item = within(p).getByTestId('hold-DRAWDOWN')
  expect(item.textContent).toContain('The drawdown limit.')
  expect(item.textContent).toContain('starts a new drawdown period')
  const button = within(item).getByRole('button', { name: 'Clear the drawdown limit' }) as HTMLButtonElement
  expect(button.disabled).toBe(true)
  const pin = within(p).getByLabelText('Your PIN, to clear a hold') as HTMLInputElement
  expect(pin.type).toBe('password')

  // A wrong PIN is refused, the box empties, and the hold stays.
  fireEvent.change(pin, { target: { value: '000000' } })
  fireEvent.click(button)
  expect((await within(p).findByRole('alert')).textContent).toBe('Wrong PIN. Five wrong PINs in a row lock PIN actions for 15 minutes.')
  expect(pin.value).toBe('')
  expect(within(p).getByTestId('hold-DRAWDOWN')).toBeTruthy()

  fireEvent.change(pin, { target: { value: PIN } })
  fireEvent.click(button)
  expect((await within(p).findByRole('status')).textContent).toBe(
    'Asked the bot to clear the drawdown limit. It leaves this list within a few seconds; if the bot refuses, Alerts says why.',
  )
  await waitFor(() =>
    expect(within(p).getByTestId('holds-state').textContent).toBe('Nothing holds the Virtual bot that you need to clear here.'),
  )
  expect(within(p).queryByRole('alert')).toBeNull()
  expect(holdPosts).toEqual([
    { env: 'virtual', body: { pin: '000000', hold: 'DRAWDOWN' } },
    { env: 'virtual', body: { pin: PIN, hold: 'DRAWDOWN' } },
  ])
})

test('two holds are listed in order, and each is cleared on its own', async () => {
  setHolds('paper', (v) => (v.holds = ['STOP_UNCONFIRMED', 'ACTOR_FAULT']))
  const p = await panel('paper')
  expect(within(p).getByTestId('holds-state').textContent).toBe('The Paper bot opens nothing until you clear these.')
  const items = within(p).getAllByRole('listitem')
  expect(items.map((i) => i.dataset.testid)).toEqual(['hold-STOP_UNCONFIRMED', 'hold-ACTOR_FAULT'])
  expect(items[0]!.textContent).toContain('Check at IBKR that every open position has its stop')
  fireEvent.change(within(p).getByLabelText('Your PIN, to clear a hold'), { target: { value: PIN } })
  fireEvent.click(within(p).getByRole('button', { name: 'Clear a fault in the account' }))
  await waitFor(() => expect(within(p).queryByTestId('hold-ACTOR_FAULT')).toBeNull())
  expect(within(p).getByTestId('hold-STOP_UNCONFIRMED')).toBeTruthy()
  expect(holdPosts).toEqual([{ env: 'paper', body: { pin: PIN, hold: 'ACTOR_FAULT' } }])
})

test('Paper with nothing held, and Live with no day, say so and offer nothing', async () => {
  let p = await panel('paper')
  expect(within(p).getByTestId('holds-state').textContent).toBe('Nothing holds the Paper bot that you need to clear here.')
  expect(within(p).queryByRole('button')).toBeNull()
  expect(within(p).queryByLabelText('Your PIN, to clear a hold')).toBeNull()
  screen.getByRole('region', { name: 'Holds' }).remove()
  p = await panel('live')
  expect(within(p).getByTestId('holds-state').textContent).toBe('Live’s trading day isn’t running, so nothing holds its bot here now.')
  expect(within(p).queryByRole('button')).toBeNull()
})

test('a refusal from the day reads as the API wrote it', async () => {
  const p = await panel('virtual')
  setHolds('virtual', (v) => (v.holds = []))
  fireEvent.change(within(p).getByLabelText('Your PIN, to clear a hold'), { target: { value: PIN } })
  fireEvent.click(within(p).getByRole('button', { name: 'Clear the drawdown limit' }))
  expect((await within(p).findByRole('alert')).textContent).toContain("DRAWDOWN isn't holding Virtual's bot now")
})
