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

/** The page with `change` made to the status the service sends. */
async function healthWith(change: (s: typeof STATUS) => void, env: 'virtual' | 'live' = 'virtual') {
  const s = structuredClone(STATUS)
  change(s)
  server.use(http.get(`${BASE}/api/v1/status`, () => HttpResponse.json(s)))
  renderAt(`/${env}/health`)
  await screen.findByRole('heading', { level: 1, name: `${env === 'live' ? 'Live' : 'Virtual'} health` })
}

const cells = (testId: string) => [...screen.getByTestId(testId).querySelectorAll('th, td')].map((c) => c.textContent)

test('the heartbeat and the backup copy show how the service is watched from outside the PC', async () => {
  signedIn(true)
  renderAt('/virtual/health')
  await screen.findByRole('heading', { level: 2, name: 'Watched from outside the PC' })
  expect(cells('watch-heartbeat')).toEqual([
    'Heartbeat',
    'Pinging',
    'Every minute, so a stopped service emails you. Last ping 2026-11-30 14:59:30.',
  ])
  expect(cells('watch-backup')).toEqual(['Backup copy', 'Working', 'Last copy 2026-11-30 14:55:00, 2 files copied.'])
})

test('without the ping URL the heartbeat says nothing emails you, and links to Settings', async () => {
  signedIn(true)
  await healthWith((s) => {
    s.heartbeat = { configured: false, lastPingUtc: null, failing: false, why: [], answered: false, problem: null }
  }, 'live')
  expect(cells('watch-heartbeat').slice(0, 2)).toEqual(['Heartbeat', 'Not set up'])
  const row = screen.getByTestId('watch-heartbeat')
  expect(row.textContent).toContain('Nothing emails you if the service stops.')
  // The same environment's Settings: the heartbeat is the service's, so any would do, but the page stays in Live.
  expect(within(row).getByRole('link', { name: 'Settings' }).getAttribute('href')).toBe('/live/settings')
})

test('a heartbeat on /fail lists why, and one healthchecks.io refuses says what it answered', async () => {
  signedIn(true)
  await healthWith((s) => {
    s.heartbeat = {
      configured: true,
      lastPingUtc: '2026-11-30T15:00:00Z',
      failing: true,
      why: ['Virtual: entries suspended for 6 min: Database is down: login failed'],
      answered: true,
      problem: null,
    }
  })
  const row = screen.getByTestId('watch-heartbeat')
  expect(within(row).getByText('Pinging /fail').className).toBe('state state-down')
  expect(within(row).getAllByRole('listitem').map((li) => li.textContent)).toEqual([
    'Virtual: entries suspended for 6 min: Database is down: login failed',
  ])
  expect(row.textContent).toContain('healthchecks.io emails you')
})

test('a ping healthchecks.io did not take shows its answer', async () => {
  signedIn(true)
  const problem = "healthchecks.io doesn't know this check (404): the check was deleted, or the URL was copied wrong"
  await healthWith((s) => {
    s.heartbeat = { configured: true, lastPingUtc: '2026-11-30T15:00:00Z', failing: false, why: [], answered: false, problem }
  })
  expect(cells('watch-heartbeat')).toEqual([
    'Heartbeat',
    'Not taken',
    `healthchecks.io didn't take it: ${problem}. Last ping 2026-11-30 15:00:00.`,
  ])
})

test('a copy that failed once says so, before any alert', async () => {
  signedIn(true)
  await healthWith((s) => {
    s.backupCopy = {
      finishedUtc: '2026-11-30T14:55:00Z',
      ok: false,
      copied: 0,
      errors: ["E:\\TradingBackup isn't there"],
      problem: null,
      checkedUtc: '2026-11-30T14:59:00Z',
    }
  })
  expect(cells('watch-backup')).toEqual([
    'Backup copy',
    'Failed last time',
    "The copy at 2026-11-30 14:55:00 failed: E:\\TradingBackup isn't there. The alert comes if it keeps failing for 10 minutes.",
  ])
})

test('a backup copy alert shows its words as needing you', async () => {
  signedIn(true)
  const problem = "The backup copy off the PC has failed for 12 min: E:\\TradingBackup isn't there"
  await healthWith((s) => {
    s.backupCopy = { ...s.backupCopy!, ok: false, problem }
  })
  expect(cells('watch-backup')).toEqual(['Backup copy', 'Needs you', `${problem} Last copy 2026-11-30 14:55:00.`])
  expect(within(screen.getByTestId('watch-backup')).getByText('Needs you').className).toBe('state state-down')
})

test('before the backups are set up there is no backup row', async () => {
  signedIn(true)
  await healthWith((s) => {
    s.backupCopy = null
  })
  expect(screen.getByTestId('watch-heartbeat')).toBeTruthy()
  expect(screen.queryByTestId('watch-backup')).toBeNull()
})
