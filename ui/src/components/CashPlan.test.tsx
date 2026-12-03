// Settings → Cash plan (Doc 8, 8.10): Paper and Live show the USD to hold before the open, 0 is off, a change takes
// the PIN, what can't be used is refused before anything is sent, and Virtual has no card.
import { expect, test } from 'vitest'
import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import { renderAt } from '../test/render'
import { PIN } from '../test/alerts'
import { signedIn } from '../test/fixtures'
import { cashPlan } from '../test/reconciliation'
import { amountProblem } from './CashPlan'

async function open(env: string) {
  signedIn(true)
  renderAt(`/${env}/settings`)
  const card = await screen.findByRole('region', { name: 'Cash plan' })
  await waitFor(() => expect(within(card).queryByText('Loading…')).toBeNull())
  return card
}

function fill(card: HTMLElement, amount: string, pin: string) {
  const change = within(card).queryByRole('button', {
    name: 'Change the amount',
  })
  if (change !== null) fireEvent.click(change)
  const form = within(card).getByRole('form', { name: 'Cash plan' })
  fireEvent.change(within(form).getByLabelText('USD to hold before the open'), {
    target: { value: amount },
  })
  fireEvent.change(within(form).getByLabelText('Your PIN'), {
    target: { value: pin },
  })
  fireEvent.click(within(form).getByRole('button', { name: 'Save' }))
}

test('the amount is whole dollars from 0 to ten million', () => {
  expect(amountProblem('30000')).toBeNull()
  expect(amountProblem(' 30,000 ')).toBeNull()
  expect(amountProblem('0')).toBeNull()
  expect(amountProblem('10000000')).toBeNull()
  expect(amountProblem('10000001')).toBe('That is more than USD 10,000,000.')
  for (const bad of ['', '-5', '30000.5', 'lots', '1e5']) expect(amountProblem(bad)).toContain('whole US dollars')
})

test('paper starts off, and a change with the PIN is saved and shown', async () => {
  const card = await open('paper')
  expect(within(card).getByRole('heading', { level: 2, name: 'Cash plan' })).toBeTruthy()
  expect(screen.getByTestId('cash-plan-state').textContent).toBe(
    'Off: no USD.CAD order is sent. Entries spend only the USD the account holds.',
  )
  // The form, and its PIN box, only once you ask to change it.
  expect(within(card).queryByRole('form')).toBeNull()
  fill(card, '30,000', '000000')
  const pin = within(card).getByLabelText('Your PIN') as HTMLInputElement
  expect(pin.type).toBe('password')
  expect((await within(card).findByRole('alert')).textContent).toBe('Wrong PIN. Five wrong PINs in a row lock PIN actions for 15 minutes.')
  expect(pin.value).toBe('')
  fill(card, '30,000', PIN)
  expect((await within(card).findByRole('status')).textContent).toBe('Saved. The account aims to hold USD 30,000 before the open.')
  expect(screen.getByTestId('cash-plan-state').textContent).toBe('The account aims to hold USD 30,000 before the open.')
  expect(within(card).queryByRole('alert')).toBeNull()
  expect(within(card).queryByRole('form')).toBeNull()
  expect(cashPlan.puts).toEqual([
    { env: 'paper', body: { usdAmount: '30000', pin: '000000' } },
    { env: 'paper', body: { usdAmount: '30000', pin: PIN } },
  ])
  expect(cashPlan.amounts.live).toBe('0')
  // 0 turns it off again.
  fill(card, '0', PIN)
  expect((await within(card).findByRole('status')).textContent).toBe('Saved. The cash plan is off.')
})

test('what cannot be used, or no PIN, sends nothing', async () => {
  const card = await open('live')
  fill(card, '30000.50', PIN)
  expect((await within(card).findByRole('alert')).textContent).toContain('whole US dollars')
  fill(card, '30000', '')
  expect((await within(card).findByRole('alert')).textContent).toBe('Enter your PIN to change the cash plan.')
  expect(cashPlan.puts).toEqual([])
  fireEvent.click(within(card).getByRole('button', { name: 'Cancel' }))
  expect(within(card).queryByRole('form')).toBeNull()
  expect(within(card).getByRole('button', { name: 'Change the amount' })).toBeTruthy()
})

test('virtual has no cash plan card', async () => {
  signedIn(true)
  renderAt('/virtual/settings')
  await screen.findByRole('heading', { level: 1 })
  await screen.findByTestId('telegram')
  expect(screen.queryByRole('region', { name: 'Cash plan' })).toBeNull()
})
