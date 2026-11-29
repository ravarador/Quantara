// The alerts page and the header's count (Doc 10, 10.9; NOT-1): what needs you first, acknowledging an event, the
// history with where each alert stands, and the count that follows on every page.
import { expect, test } from 'vitest'
import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import { http, HttpResponse } from 'msw'
import type { AlertView } from '../api/types.gen'
import { renderAt } from '../test/render'
import { server } from '../test/server'
import { acks, setAlerts, someAlerts } from '../test/alerts'
import { BASE, problem, signedIn } from '../test/fixtures'

async function open(path = '/virtual/alerts') {
  signedIn(true)
  const view = renderAt(path)
  await screen.findByRole('heading', { level: 1, name: 'Alerts' })
  await waitFor(() => expect(screen.queryByText('Loading…')).toBeNull())
  return view
}

function needsYou() {
  const list = screen.queryByRole('list', { name: 'Alerts that need you' })
  return list === null ? [] : within(list).getAllByRole('listitem')
}

function history(): string[][] {
  return screen.getAllByTestId(/^history-/).map((r) => [...r.querySelectorAll('td')].map((c) => c.textContent ?? ''))
}

function alertsLink() {
  return within(screen.getByRole('navigation', { name: 'Pages' })).getByRole('link', { name: /^Alerts/ })
}

test('with nothing raised, nothing needs you and the header shows no count', async () => {
  await open()
  expect(document.title).toBe('VIRTUAL · Alerts · Trading')
  expect(screen.getByTestId('nothing-needs-you').textContent).toBe('Nothing needs you right now.')
  expect(screen.getByText('No alerts yet.')).toBeTruthy()
  expect(needsYou()).toEqual([])
  expect(screen.queryByTestId('alert-count')).toBeNull()
  expect(alertsLink().textContent).toBe('Alerts')
})

test('what needs you comes first, worst first, and the history says where each alert stands', async () => {
  setAlerts(someAlerts())
  await open('/paper/alerts')
  const [db, pin] = needsYou()
  expect(needsYou()).toHaveLength(2)
  expect(pin!.textContent).toContain('Warning')
  expect(pin!.textContent).toContain('5 wrong PINs in a row, so PIN actions are locked for 15 minutes.')
  expect(pin!.textContent).toContain('since 2026-11-29 14:05:00')
  expect(within(pin!).getByRole('button', { name: 'Acknowledge' })).toBeTruthy()
  expect(db!.textContent).toContain('Critical')
  expect(db!.textContent).toContain('The database is down: login timeout')
  // A condition clears by itself, so it has nothing to acknowledge.
  expect(within(db!).queryByRole('button')).toBeNull()
  expect(db!.textContent).toContain('It clears by itself once it stops holding.')

  expect(history()).toEqual([
    ['2026-11-29 14:05:00', 'Warning', 'All', '5 wrong PINs in a row, so PIN actions are locked for 15 minutes.', 'Needs you'],
    ['2026-11-29 14:00:00', 'Critical', 'All', 'The database is down: login timeout', 'Still holds'],
    ['2026-11-29 13:00:00', 'Critical', 'Paper', 'Gateway (Paper) is down: IB Gateway refused the connection', 'Cleared 2026-11-29 13:02:30'],
    ['2026-11-28 09:00:00', 'Warning', 'All', 'Disk is low: 9 GB free', 'Raised before the last restart'],
  ])
  expect(screen.getByText(/The last 4 alerts, newest first/)).toBeTruthy()

  // The header counts them in the colour of the worst, and says it in words too.
  const count = screen.getByTestId('alert-count')
  expect(count.className).toContain('count-critical')
  expect(alertsLink().textContent).toBe('Alerts2, 2 need you')
})

test('an alert with an environment is marked with it', async () => {
  setAlerts([
    {
      ...someAlerts()[2]!,
      clearedUtc: null,
      active: true,
    },
  ])
  await open()
  const [gw] = needsYou()
  expect(within(gw!).getByText('Paper').className).toBe('env-tag env-tag-paper')
  expect(screen.getByTestId('alert-count').className).toContain('count-critical')
})

test('acknowledging an event takes it off the list and out of the count', async () => {
  setAlerts(someAlerts())
  await open()
  fireEvent.click(within(needsYou()[1]!).getByRole('button', { name: 'Acknowledge' }))
  await waitFor(() => expect(needsYou()).toHaveLength(1))
  expect(acks).toEqual(['aaaaaaaa-0000-4000-8000-000000000004'])
  expect(needsYou()[0]!.textContent).toContain('The database is down')
  expect(history()[0]![4]).toBe('Acknowledged 2026-11-29 14:10:00')
  await waitFor(() => expect(alertsLink().textContent).toBe('Alerts1, 1 needs you'))
})

test('a refused acknowledgement says why and leaves the alert where it is', async () => {
  setAlerts(someAlerts())
  server.use(http.post(`${BASE}/api/v1/alerts/:id/ack`, () => problem(404, 'NOT_FOUND', 'Not found', 'no such alert')))
  await open()
  fireEvent.click(within(needsYou()[1]!).getByRole('button', { name: 'Acknowledge' }))
  expect((await within(needsYou()[1]!).findByRole('alert')).textContent).toBe('Not found: no such alert')
  expect(needsYou()).toHaveLength(2)
})

test('a new alert shows on the page and in the count on its own', async () => {
  await open()
  expect(screen.queryByTestId('alert-count')).toBeNull()
  setAlerts([someAlerts()[1]!])
  await waitFor(() => expect(needsYou()).toHaveLength(1), { timeout: 7_000 })
  expect(screen.getByTestId('alert-count').textContent).toBe('1, 1 needs you')
}, 12_000)

test('the count follows you onto every page', async () => {
  setAlerts(someAlerts())
  signedIn(true)
  renderAt('/live/health')
  await screen.findByRole('heading', { level: 1, name: 'Live health' })
  await waitFor(() => expect(screen.getByTestId('alert-count').textContent).toBe('2, 2 need you'))
  fireEvent.click(alertsLink())
  await screen.findByRole('heading', { level: 1, name: 'Alerts' })
  await waitFor(() => expect(needsYou()).toHaveLength(2))
})

test('only warnings and information make an amber or grey count', async () => {
  const info: AlertView = { ...someAlerts()[0]!, alertId: 'bbbbbbbb-0000-4000-8000-000000000001', severity: 'info' }
  setAlerts([someAlerts()[0]!, info])
  await open()
  expect(screen.getByTestId('alert-count').className).toContain('count-warning')
  setAlerts([info])
  await waitFor(() => expect(screen.getByTestId('alert-count').className).toContain('count-info'), { timeout: 7_000 })
}, 12_000)

test('nobody signed in: the header asks for no alerts', async () => {
  let asked = 0
  server.use(
    http.get(`${BASE}/api/v1/alerts`, () => {
      asked += 1
      return HttpResponse.json({ active: [], recent: [] })
    }),
  )
  renderAt('/virtual')
  await screen.findByRole('form', { name: 'Sign in' })
  await new Promise((r) => setTimeout(r, 200))
  expect(asked).toBe(0)
})

test('with the database away, the alerts still show: the service keeps them in memory', async () => {
  setAlerts(someAlerts())
  server.use(http.get(`${BASE}/api/v1/auth/me`, () => problem(503, 'DB_UNAVAILABLE', "The database isn't answering")))
  signedIn(true)
  renderAt('/virtual/alerts')
  await screen.findByRole('heading', { level: 1, name: 'Alerts' })
  await waitFor(() => expect(needsYou()).toHaveLength(2))
  expect(screen.getAllByRole('alert')[0]!.textContent).toMatch(/can't reach its database/)
})

test('a page that can’t get the alerts says why', async () => {
  server.use(http.get(`${BASE}/api/v1/alerts`, () => problem(500, 'INTERNAL', 'Internal error', 'boom')))
  signedIn(true)
  renderAt('/virtual/alerts')
  await screen.findByRole('heading', { level: 1, name: 'Alerts' })
  expect((await screen.findByRole('alert')).textContent).toBe('Something went wrong in the service (boom). Its log has the details.')
})
