// Each environment's overview lists its own accounts, with money as the API sent it.
import { expect, test } from 'vitest'
import { screen, within } from '@testing-library/react'
import { renderAt } from '../test/render'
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
