// The emergency stop on every page (Doc 4, 4.3; RISK-4): halting from the header needs no PIN, the banner says who
// halted and since when on every page of a halted environment, a halt of another environment shows nowhere else,
// resuming takes the PIN, and a database that is away still lets you halt but not resume.
import { expect, test } from 'vitest'
import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import type { Env } from '../api/types.gen'
import { renderAt } from '../test/render'
import { PIN } from '../test/alerts'
import { signedIn } from '../test/fixtures'
import { databaseAway, haltPosts, halted } from '../test/halts'

async function open(env: Env = 'paper', page = '') {
  signedIn(true)
  const view = renderAt(`/${env}${page}`)
  await screen.findByRole('button', { name: 'Halt' })
  return view
}

function banner() {
  return screen.queryByTestId('halt-banner')
}

function panel() {
  return screen.getByRole('group', { name: 'Halt new entries' })
}

test('halting this environment from the header takes one click more and no PIN', async () => {
  await open('paper')
  expect(banner()).toBeNull()
  const button = screen.getByRole('button', { name: 'Halt' })
  expect(button.getAttribute('aria-expanded')).toBe('false')
  fireEvent.click(button)
  expect(button.getAttribute('aria-expanded')).toBe('true')
  const p = panel()
  expect(p.textContent).toContain('No PIN needed; resuming takes your PIN.')
  expect(within(p).queryByLabelText(/PIN/)).toBeNull()
  fireEvent.change(within(p).getByLabelText('Why (optional)'), { target: { value: '  Leaving for lunch ' } })
  fireEvent.click(within(p).getByRole('button', { name: 'Halt Paper' }))
  const b = await screen.findByTestId('halt-banner')
  expect(b.textContent).toContain('Paper is halted from the dashboard since 2026-11-29')
  expect(b.textContent).toContain('no new entries. Stops and targets stay at the broker.')
  expect(b.textContent).toContain('“Leaving for lunch”')
  expect(haltPosts).toEqual([{ path: 'halts', body: { scope: 'paper', reason: 'Leaving for lunch' } }])
  expect(screen.queryByRole('group', { name: 'Halt new entries' })).toBeNull()
})

test('halting every environment shows on every environment, and another environment s halt only on its own', async () => {
  halted('live', 'telegram', '/halt from Telegram')
  const view = await open('paper')
  expect(banner()).toBeNull()
  fireEvent.click(screen.getByRole('button', { name: 'Halt' }))
  fireEvent.click(within(panel()).getByRole('button', { name: 'Halt every environment' }))
  const b = await screen.findByTestId('halt-banner')
  expect(b.textContent).toContain('Every environment is halted from the dashboard')
  expect(haltPosts).toEqual([{ path: 'halts', body: { scope: 'all' } }])
  // With everything halted, there is nothing more to halt.
  fireEvent.click(screen.getByRole('button', { name: 'Halt' }))
  expect(panel().textContent).toContain('Every environment is halted already.')
  expect(within(panel()).queryByRole('button', { name: /^Halt / })).toBeNull()
  view.unmount()
})

test('a halt from Telegram shows on every page of its environment, and only there', async () => {
  halted('virtual', 'telegram', '/halt from Telegram')
  const view = await open('virtual', '/journal')
  const b = await screen.findByTestId('halt-banner')
  expect(b.textContent).toContain('Virtual is halted with /halt on Telegram since')
  // The service's own reason isn't repeated.
  expect(b.textContent).not.toContain('“')
  view.unmount()
  await open('paper', '/journal')
  await waitFor(() => expect(screen.queryByText('Loading…')).toBeNull())
  expect(banner()).toBeNull()
})

test('a halt sent from your phone shows on a page already open, without reloading it', async () => {
  await open('virtual')
  expect(banner()).toBeNull()
  halted('all', 'telegram', '/halt from Telegram')
  const b = await screen.findByTestId('halt-banner', {}, { timeout: 7_000 })
  expect(b.textContent).toContain('Every environment is halted with /halt on Telegram since')
}, 12_000)

test('resuming takes the PIN and says what went wrong in words', async () => {
  halted('all')
  await open('live', '/settings')
  const b = await screen.findByTestId('halt-banner')
  fireEvent.click(within(b).getByRole('button', { name: 'Resume with your PIN' }))
  const form = within(b).getByRole('form', { name: 'Resume every environment' })
  const pin = within(form).getByLabelText('Your PIN') as HTMLInputElement
  expect(pin.type).toBe('password')
  const go = within(form).getByRole('button', { name: 'Resume every environment' }) as HTMLButtonElement
  expect(go.disabled).toBe(true)
  fireEvent.change(pin, { target: { value: '111111' } })
  fireEvent.click(go)
  expect((await within(b).findByRole('alert')).textContent).toBe('Wrong PIN. Five wrong PINs in a row lock PIN actions for 15 minutes.')
  expect(pin.value).toBe('')
  fireEvent.change(pin, { target: { value: PIN } })
  fireEvent.click(go)
  await waitFor(() => expect(banner()).toBeNull())
  expect(haltPosts.map((p) => p.body)).toEqual([
    { scope: 'all', pin: '111111' },
    { scope: 'all', pin: PIN },
  ])
  expect(document.body.innerHTML).not.toContain(PIN)
})

test('with every environment and this one halted, resuming every environment leaves this one s own halt', async () => {
  halted('all')
  halted('paper', 'user', 'Earnings tomorrow')
  await open('paper')
  const b = await screen.findByTestId('halt-banner')
  expect(b.textContent).toContain('Every environment is halted')
  fireEvent.click(within(b).getByRole('button', { name: 'Resume with your PIN' }))
  fireEvent.change(within(b).getByLabelText('Your PIN'), { target: { value: PIN } })
  fireEvent.click(within(b).getByRole('button', { name: 'Resume every environment' }))
  await waitFor(() => expect(banner()?.textContent).toContain('Paper is halted from the dashboard'))
  expect(banner()?.textContent).toContain('“Earnings tomorrow”')
  expect(within(banner()!).getByRole('button', { name: 'Resume with your PIN' })).toBeTruthy()
})

test('with the database away a halt still applies, and resuming waits for it', async () => {
  databaseAway(true)
  await open('virtual')
  fireEvent.click(screen.getByRole('button', { name: 'Halt' }))
  fireEvent.click(within(panel()).getByRole('button', { name: 'Halt Virtual' }))
  const b = await screen.findByTestId('halt-banner')
  expect(b.textContent).toContain("The database isn't answering, so the halt is saved once it does. It applies already.")
  fireEvent.click(within(b).getByRole('button', { name: 'Resume with your PIN' }))
  fireEvent.change(within(b).getByLabelText('Your PIN'), { target: { value: PIN } })
  fireEvent.click(within(b).getByRole('button', { name: 'Resume Virtual' }))
  expect((await within(b).findByRole('alert')).textContent).toContain("The service can't reach its database right now.")
  expect(banner()).not.toBeNull()
})

test('nobody signed in sees no Halt button and no banner', async () => {
  halted('all')
  signedIn(false)
  renderAt('/virtual')
  await screen.findByRole('heading', { name: /sign in/i })
  expect(screen.queryByRole('button', { name: 'Halt' })).toBeNull()
  expect(banner()).toBeNull()
})
