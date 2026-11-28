// Signing in and out from the page, and what the page says when the service refuses (Doc 4, 4.3 and 4.7).
import { expect, test } from 'vitest'
import { fireEvent, screen, within } from '@testing-library/react'
import { http } from 'msw'
import { renderAt } from '../test/render'
import { server } from '../test/server'
import { BASE, PASSWORD, USER, problem, signedIn } from '../test/fixtures'

function fill(username: string, password: string) {
  const form = screen.getByRole('form', { name: 'Sign in' })
  fireEvent.change(within(form).getByLabelText('Username'), { target: { value: username } })
  fireEvent.change(within(form).getByLabelText('Password'), { target: { value: password } })
  fireEvent.click(within(form).getByRole('button', { name: 'Sign in' }))
}

test('signing in opens the page that was asked for', async () => {
  renderAt('/paper/audit')
  await screen.findByRole('form', { name: 'Sign in' })
  expect(screen.queryByRole('navigation', { name: 'Pages' })).toBeNull()
  fill(USER, PASSWORD)
  await screen.findByRole('heading', { level: 1, name: 'Audit log' })
  expect(screen.getByText(USER)).toBeTruthy()
  expect(screen.getByRole('navigation', { name: 'Pages' })).toBeTruthy()
})

test('a wrong password says so, clears the password and keeps the username', async () => {
  renderAt('/virtual')
  await screen.findByRole('form', { name: 'Sign in' })
  fill(USER, 'not it')
  expect((await screen.findByRole('alert')).textContent).toBe('Wrong username or password.')
  expect((screen.getByLabelText('Password') as HTMLInputElement).value).toBe('')
  expect((screen.getByLabelText('Username') as HTMLInputElement).value).toBe(USER)
  expect(document.activeElement).toBe(screen.getByLabelText('Password'))
})

test('the boxes ask the browser for the saved username and password', async () => {
  renderAt('/virtual')
  await screen.findByRole('form', { name: 'Sign in' })
  expect(screen.getByLabelText('Username').getAttribute('autocomplete')).toBe('username')
  expect(screen.getByLabelText('Password').getAttribute('autocomplete')).toBe('current-password')
  expect(screen.getByLabelText('Password').getAttribute('type')).toBe('password')
})

test('too many wrong sign-ins says how long to wait', async () => {
  renderAt('/virtual')
  await screen.findByRole('form', { name: 'Sign in' })
  fill(USER, 'too many')
  expect((await screen.findByRole('alert')).textContent).toBe('Too many wrong sign-ins. Wait 2 minutes and try again.')
})

test('a database that is away gets its own message, not a wrong password', async () => {
  server.use(http.post(`${BASE}/api/v1/auth/login`, () => problem(503, 'DB_UNAVAILABLE', "The database isn't answering")))
  renderAt('/virtual')
  await screen.findByRole('form', { name: 'Sign in' })
  fill(USER, PASSWORD)
  expect((await screen.findByRole('alert')).textContent).toMatch(/can't reach its database/)
})

test('signing out goes back to the sign-in page, in the same environment', async () => {
  signedIn(true)
  renderAt('/live/health')
  await screen.findByRole('heading', { level: 1, name: 'Live health' })
  fireEvent.click(screen.getByRole('button', { name: 'Sign out' }))
  await screen.findByRole('form', { name: 'Sign in' })
  expect(screen.getByTestId('env-badge').dataset.env).toBe('live')
  expect(screen.getByTestId('live-banner')).toBeTruthy()
  expect(screen.queryByText(USER)).toBeNull()
})

test('a session that ends while a page is open shows the sign-in page', async () => {
  signedIn(true)
  renderAt('/paper')
  await screen.findByRole('heading', { level: 1, name: 'Paper overview' })
  await screen.findByText('Paper main')
  // The service restarted, say: every session is gone.
  signedIn(false)
  fireEvent.click(screen.getByRole('link', { name: 'Health' }))
  await screen.findByRole('form', { name: 'Sign in' })
  expect(screen.getByTestId('env-badge').dataset.env).toBe('paper')
})

test("a service that isn't running is named as the problem", async () => {
  server.use(http.get(`${BASE}/api/v1/auth/me`, () => Response.error()))
  renderAt('/virtual')
  expect((await screen.findByRole('alert', {}, { timeout: 5_000 })).textContent).toBe(
    "The service isn't answering. Check that tradingd is running.",
  )
  expect(screen.getByTestId('env-badge').dataset.env).toBe('virtual')
})
