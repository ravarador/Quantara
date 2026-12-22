// Settings → Simulator (Doc 9, 9.10): Virtual's settings page shows the version and the settings in force, the
// form starts from them, the top-of-book preset changes only impact and queue, a change takes the PIN and warns
// that the promotion count starts again, what can't be used sends nothing, and Paper and Live have no card.
import { expect, test } from 'vitest'
import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import { renderAt } from '../test/render'
import { PIN } from '../test/alerts'
import { signedIn } from '../test/fixtures'
import { simulator } from '../test/simulator'
import { DEFAULTS, problems } from './Simulator'

async function open() {
  signedIn(true)
  renderAt('/virtual/settings')
  const card = await screen.findByRole('region', { name: 'Simulator' })
  await waitFor(() => expect(within(card).queryByText('Loading…')).toBeNull())
  return card
}

const input = (form: HTMLElement, label: string) => within(form).getByLabelText(label) as HTMLInputElement

test('each setting is checked against the service’s ranges', () => {
  expect(problems(DEFAULTS)).toEqual({})
  expect(problems({ ...DEFAULTS, arrivalMs: '10000', tafMax: '9.79', queueFraction: '0.5' })).toEqual({})
  expect(problems({ ...DEFAULTS, arrivalMs: '10001' })).toEqual({ arrivalMs: 'At most 10000.' })
  expect(problems({ ...DEFAULTS, stopMs: '2.5' })).toEqual({ stopMs: 'Enter a whole number.' })
  expect(problems({ ...DEFAULTS, impactTicks: '21' })).toEqual({ impactTicks: 'At most 20.' })
  expect(problems({ ...DEFAULTS, queueFraction: '1.01' })).toEqual({ queueFraction: 'At most 1.' })
  expect(problems({ ...DEFAULTS, secRate: '-0.1' })).toEqual({ secRate: 'Enter a number, such as 0.5.' })
  expect(problems({ ...DEFAULTS, tafPerShare: '' })).toEqual({ tafPerShare: 'Enter a number, such as 0.5.' })
  expect(problems({ ...DEFAULTS, tafMax: '100.5' })).toEqual({ tafMax: 'At most 100.' })
  expect(problems({ ...DEFAULTS, catPerShare: '1e-6' })).toEqual({ catPerShare: 'Enter a number, such as 0.5.' })
})

test('virtual shows the defaults, and the top-of-book preset with the PIN saves a new version', async () => {
  const card = await open()
  expect(screen.getByTestId('simulator-version').textContent).toBe('Version sim-2: the built-in defaults.')
  expect(within(screen.getByTestId('sim-tafMax')).getByText('No cap')).toBeTruthy()
  expect(within(screen.getByTestId('sim-impactTicks')).getByText('1')).toBeTruthy()
  expect(within(card).queryByRole('form')).toBeNull()
  fireEvent.click(within(card).getByRole('button', { name: 'Change the settings' }))
  const form = within(card).getByRole('form', { name: 'Simulator settings' })
  expect(input(form, 'Order arrival (ms)').value).toBe('300')
  expect(screen.getByTestId('simulator-warning').textContent).toContain('its count of 10 starts again')
  fireEvent.click(within(form).getByRole('button', { name: 'Fill from the top of the book' }))
  expect(input(form, 'Price impact (ticks)').value).toBe('0')
  expect(input(form, 'Queue ahead (0 to 1)').value).toBe('0')
  expect(input(form, 'Order arrival (ms)').value).toBe('300')
  fireEvent.change(input(form, 'FINRA TAF cap (USD a trade)'), { target: { value: '9.79' } })
  fireEvent.change(input(form, 'Your PIN'), { target: { value: '000000' } })
  fireEvent.click(within(form).getByRole('button', { name: 'Save' }))
  expect((await within(card).findByRole('alert')).textContent).toBe('Wrong PIN. Five wrong PINs in a row lock PIN actions for 15 minutes.')
  expect(input(form, 'Your PIN').value).toBe('')
  fireEvent.change(input(form, 'Your PIN'), { target: { value: PIN } })
  fireEvent.click(within(form).getByRole('button', { name: 'Save' }))
  expect((await within(card).findByRole('status')).textContent).toBe(
    'Saved as version sim-0a1b2c3d. Virtual uses it now, or from the next open if it has orders booked in a session open now.',
  )
  expect(screen.getByTestId('simulator-version').textContent).toBe('Version sim-0a1b2c3d: settings you saved.')
  expect(within(screen.getByTestId('sim-tafMax')).getByText('9.79')).toBeTruthy()
  expect(simulator.puts[1]).toEqual({
    arrivalMs: 300,
    stopMs: 250,
    impactTicks: 0,
    queueFraction: '0',
    secRate: '0.0000206',
    tafPerShare: '0',
    tafMax: '9.79',
    catPerShare: '0.000003',
    plan: 'TIERED',
    pin: PIN,
  })

  // The built-in defaults again: back to sim-2.
  fireEvent.click(within(card).getByRole('button', { name: 'Change the settings' }))
  const again = within(card).getByRole('form', { name: 'Simulator settings' })
  fireEvent.click(within(again).getByRole('button', { name: 'Built-in defaults' }))
  expect(input(again, 'FINRA TAF cap (USD a trade)').value).toBe('')
  fireEvent.change(input(again, 'Your PIN'), { target: { value: PIN } })
  fireEvent.click(within(again).getByRole('button', { name: 'Save' }))
  await waitFor(() => expect(screen.getByTestId('simulator-version').textContent).toBe('Version sim-2: the built-in defaults.'))
  expect(simulator.puts[2]?.tafMax).toBeNull()
})

test('the price plan is Tiered until you pick Fixed', async () => {
  const card = await open()
  expect(within(screen.getByTestId('sim-plan')).getByText('Tiered')).toBeTruthy()
  fireEvent.click(within(card).getByRole('button', { name: 'Change the settings' }))
  const form = within(card).getByRole('form', { name: 'Simulator settings' })
  const plan = within(form).getByLabelText('IBKR price plan') as HTMLSelectElement
  expect(plan.value).toBe('TIERED')
  fireEvent.change(plan, { target: { value: 'FIXED' } })
  fireEvent.change(input(form, 'Your PIN'), { target: { value: PIN } })
  fireEvent.click(within(form).getByRole('button', { name: 'Save' }))
  await waitFor(() => expect(within(screen.getByTestId('sim-plan')).getByText('Fixed')).toBeTruthy())
  expect(simulator.puts[0]?.plan).toBe('FIXED')

  // The built-in defaults put it back.
  fireEvent.click(within(card).getByRole('button', { name: 'Change the settings' }))
  const again = within(card).getByRole('form', { name: 'Simulator settings' })
  fireEvent.click(within(again).getByRole('button', { name: 'Built-in defaults' }))
  expect((within(again).getByLabelText('IBKR price plan') as HTMLSelectElement).value).toBe('TIERED')
})

test('what cannot be used, or no PIN, sends nothing, and a refusal marks its setting', async () => {
  const card = await open()
  fireEvent.click(within(card).getByRole('button', { name: 'Change the settings' }))
  const form = within(card).getByRole('form', { name: 'Simulator settings' })
  fireEvent.change(input(form, 'Price impact (ticks)'), { target: { value: '25' } })
  expect(within(form).getByText('At most 20.')).toBeTruthy()
  fireEvent.change(input(form, 'Your PIN'), { target: { value: PIN } })
  fireEvent.click(within(form).getByRole('button', { name: 'Save' }))
  expect((await within(card).findByRole('alert')).textContent).toBe('Fix the settings marked below first.')
  fireEvent.change(input(form, 'Price impact (ticks)'), { target: { value: '2' } })
  fireEvent.change(input(form, 'Your PIN'), { target: { value: '' } })
  fireEvent.click(within(form).getByRole('button', { name: 'Save' }))
  expect((await within(card).findByRole('alert')).textContent).toBe('Enter your PIN to change the simulator.')
  expect(simulator.puts).toEqual([])

  // The service's own refusal names the setting, and editing it again clears the mark.
  fireEvent.change(input(form, 'Your PIN'), { target: { value: PIN } })
  fireEvent.change(input(form, 'Order arrival (ms)'), { target: { value: '9999' } })
  fireEvent.click(within(form).getByRole('button', { name: 'Save' }))
  expect(await within(form).findByText('The service refused this value.')).toBeTruthy()
  expect(within(card).getByRole('alert').textContent).toContain('arrivalMs must be 0 to 10000 milliseconds')
  expect(simulator.puts.length).toBe(1)
  expect(simulator.view.version).toBe('sim-2')
  fireEvent.change(input(form, 'Order arrival (ms)'), { target: { value: '400' } })
  expect(within(form).queryByText('The service refused this value.')).toBeNull()
  fireEvent.click(within(form).getByRole('button', { name: 'Cancel' }))
  expect(within(card).queryByRole('form')).toBeNull()
})

test('paper and live have no simulator card', async () => {
  signedIn(true)
  renderAt('/paper/settings')
  await screen.findByRole('region', { name: 'Cash plan' })
  expect(screen.queryByRole('region', { name: 'Simulator' })).toBeNull()
})
