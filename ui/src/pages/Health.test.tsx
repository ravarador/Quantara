// The health page: this environment's gates with every reason, and the checks it depends on.
import { expect, test } from 'vitest'
import { screen, within } from '@testing-library/react'
import { http, HttpResponse } from 'msw'
import { renderAt } from '../test/render'
import { server } from '../test/server'
import { BASE, STATUS, problem, signedIn } from '../test/fixtures'

function keys(): string[] {
  return screen.getAllByTestId(/^check-/).map((r) => r.dataset.testid!.slice('check-'.length))
}

test('Paper shows both its gates blocked, with every reason, and only the checks Paper depends on', async () => {
  signedIn(true)
  renderAt('/paper/health')
  await screen.findByRole('heading', { level: 1, name: 'Paper health' })
  const entries = screen.getByTestId('gate-entries')
  expect(within(entries).getByRole('heading').textContent).toBe('New entries: blocked')
  expect(within(entries).getAllByRole('listitem').map((li) => li.textContent)).toEqual([
    'Market data: nothing has reported it yet',
    'Gateway (Paper) is down: IB Gateway refused the connection',
  ])
  const sending = screen.getByTestId('gate-sending')
  expect(within(sending).getByRole('heading').textContent).toBe('Exits, stops and cancels: blocked')
  expect(keys()).toEqual(['database', 'marketData', 'clock', 'disk', 'gateway.paper', 'account.paper', 'reconciled.paper'])
})

test('Virtual has no Gateway check, and its sending gate is open', async () => {
  signedIn(true)
  renderAt('/virtual/health')
  await screen.findByRole('heading', { level: 1, name: 'Virtual health' })
  expect(keys()).toEqual(['database', 'marketData', 'clock', 'disk', 'account.virtual', 'reconciled.virtual'])
  const sending = screen.getByTestId('gate-sending')
  expect(within(sending).getByRole('heading').textContent).toBe('Exits, stops and cancels: open')
  expect(within(sending).queryAllByRole('listitem')).toEqual([])
})

test('each check reads its state, its age and its limit', async () => {
  signedIn(true)
  renderAt('/live/health')
  await screen.findByRole('heading', { level: 1, name: 'Live health' })
  const cells = (key: string) => [...screen.getByTestId(`check-${key}`).querySelectorAll('th, td')].map((c) => c.textContent)
  expect(cells('database')).toEqual(['Database', 'Healthy', '5 s ago', '30 s', ''])
  expect(cells('marketData')).toEqual(['Market data', 'No report yet', '—', '10 s', ''])
  expect(cells('disk')).toEqual(['Disk', 'Degraded', '2 s ago', '10 min', '9 GB free'])
  expect(cells('gateway.live')).toEqual(['Gateway (Live)', 'Too old', '1 min 35 s ago', '30 s', ''])
  expect(cells('reconciled.live')).toEqual(['Reconciliation (Live)', 'Dated in the future', '—', '30 s', ''])
  expect(screen.getByText(/tradingd 0\.1\.0, running since 2026-11-28 13:00:00/)).toBeTruthy()
})

test('the page asks again on its own, and shows the change', async () => {
  signedIn(true)
  let answers = 0
  server.use(
    http.get(`${BASE}/api/v1/status`, () => {
      answers += 1
      const s = structuredClone(STATUS)
      if (answers > 1) s.checks[0] = { ...s.checks[0]!, state: 'down', detail: 'login timeout' }
      return HttpResponse.json(s)
    }),
  )
  renderAt('/virtual/health')
  await screen.findByRole('heading', { level: 1, name: 'Virtual health' })
  expect(screen.getByTestId('check-database').textContent).toContain('Healthy')
  await screen.findByText('login timeout', {}, { timeout: 7_000 })
  expect(screen.getByTestId('check-database').textContent).toContain('Down')
}, 12_000)

test('with the database away, the health page still shows, under the database message', async () => {
  signedIn(true)
  server.use(http.get(`${BASE}/api/v1/auth/me`, () => problem(503, 'DB_UNAVAILABLE', "The database isn't answering")))
  renderAt('/paper/health')
  await screen.findByRole('heading', { level: 1, name: 'Paper health' })
  expect(screen.getByRole('alert').textContent).toMatch(/can't reach its database/)
  expect(screen.getByTestId('env-badge').dataset.env).toBe('paper')
})
