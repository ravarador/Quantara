// The calibration page (Doc 9, 9.10; B64): the shadow simulator's predictions next to IBKR's fills for a week, what
// that says about the two settings Paper can tune, and no report in Virtual.
import { expect, test } from 'vitest'
import { fireEvent, screen, within } from '@testing-library/react'
import { http } from 'msw'
import { renderAt } from '../test/render'
import { asked, BASE, problem, signedIn } from '../test/fixtures'
import { calibrationReport, EMPTY, WEEK } from '../test/calibration'
import { server } from '../test/server'
import { lateWords, worseWords } from './Calibration'

const cells = (row: HTMLElement) => [...row.querySelectorAll('th, td')].map((c) => c.textContent)

test('earlier and later, better and worse, in words', () => {
  expect(lateWords('175')).toBe('175 ms later')
  expect(lateWords('-100')).toBe('100 ms earlier')
  expect(lateWords('0')).toBe('0 ms later')
  expect(lateWords('12500.5')).toBe('12,500.5 ms later')
  expect(worseWords('0.05')).toBe('0.05 USD worse')
  expect(worseWords('-0.01')).toBe('0.01 USD better')
  expect(worseWords('-1234.50')).toBe('1,234.50 USD better')
})

test('the Paper week: its days, both settings, and a suggestion only with enough measurements', async () => {
  signedIn(true)
  renderAt('/paper/calibration')
  await screen.findByRole('heading', { level: 1, name: 'Paper calibration' })
  expect((await screen.findByTestId('week')).textContent).toBe('2026-11-28 to 2026-12-04, New York days. Simulator version in force: sim-1.')
  expect(document.title).toBe('PAPER · Calibration · Trading')
  expect(asked).toContain('calibration paper')
  expect(cells(screen.getByTestId('tuning-arrival_ms'))).toEqual([
    'arrival_msFrom sending an order to IBKR’s acknowledgement',
    '300 ms',
    '110.5 ms (from 101 to 120) over 20 orders',
    '111 ms',
  ])
  expect(cells(screen.getByTestId('tuning-stop_ms'))).toEqual([
    'stop_msFrom a stop’s trigger to its fill',
    '250 ms',
    '2 stops filled 300 ms later than predicted (from 200 ms later to 400 ms later)',
    'Needs 20 measurements, has 2',
  ])
  expect(screen.getByText(/Paper can’t tune impact_ticks or queue_fraction/)).toBeTruthy()
  expect((screen.getByLabelText('Week ending (New York)') as HTMLInputElement).value).toBe('2026-12-04')
})

test('the orders of a version: how many filled where, how late, how much worse, and by rule', async () => {
  signedIn(true)
  renderAt('/paper/calibration')
  const v = await screen.findByTestId('version-sim-1')
  expect(within(v).getByRole('heading', { level: 2 }).textContent).toBe('Simulator version sim-1 (in force now)')
  const rows = [...v.querySelector('table')!.querySelectorAll('tr')].map((r) => cells(r))
  expect(rows).toEqual([
    ['Orders', '10'],
    ['Both filled', '4'],
    ['Only the simulator filled', '1'],
    ['Only IBKR filled', '2'],
    ['Neither filled', '3'],
    ['IBKR’s first fill, against the prediction', '175 ms later (from 100 ms earlier to 400 ms later)'],
    ['IBKR’s price a share, against the prediction', '0.01 USD worse (from 0.01 USD better to 0.05 USD worse)'],
    ['That, over the shares IBKR filled', '6.50 USD worse'],
    ['Shares filled', '1,530 predicted, 460 at IBKR'],
  ])
  expect(cells(screen.getByTestId('basis-sim-1-Marketable'))).toEqual([
    'Marketable',
    '2',
    '2',
    '25 ms later (from 100 ms earlier to 150 ms later)',
    '0.005 USD worse (from 0.01 USD better to 0.02 USD worse)',
  ])
  expect(cells(screen.getByTestId('basis-sim-1-Queue'))).toEqual(['Queue', '1', '0', 'No order to compare', 'No order to compare'])
  expect(cells(screen.getByTestId('basis-sim-1-Stop'))).toEqual([
    'Stop',
    '2',
    '2',
    '300 ms later (from 200 ms later to 400 ms later)',
    '0.025 USD worse (from 0 USD worse to 0.05 USD worse)',
  ])
})

test('another week is asked for by its last day, and an earlier simulator version is named as one', async () => {
  signedIn(true)
  calibrationReport((_env, to) =>
    to === null
      ? WEEK
      : {
          ...WEEK,
          from: '2026-11-21',
          versions: [{ ...WEEK.versions[0]!, version: 'sim-0', current: false, orders: 1, both: 1, lateMs: { count: 1, median: '-40', min: '-40', max: '-40' } }],
          arrival: { ...WEEK.arrival, measured: { count: 1, median: '250', min: '250', max: '250' }, suggestedMs: null },
          stop: { ...WEEK.stop, measured: { count: 20, median: '0', min: '-5', max: '5' }, suggestedMs: 250 },
        },
  )
  renderAt('/paper/calibration')
  await screen.findByTestId('version-sim-1')
  fireEvent.change(screen.getByLabelText('Week ending (New York)'), { target: { value: '2026-11-27' } })
  const v = await screen.findByTestId('version-sim-0')
  expect(asked.filter((a) => a.startsWith('calibration'))).toEqual(['calibration paper', 'calibration paper 2026-11-27'])
  expect(screen.getByTestId('week').textContent).toBe('2026-11-21 to 2026-11-27, New York days. Simulator version in force: sim-1.')
  expect(within(v).getByRole('heading', { level: 2 }).textContent).toBe('Simulator version sim-0 (an earlier version)')
  expect(screen.queryByTestId('version-sim-1')).toBeNull()
  // One measurement has no range, and a suggestion equal to the setting says so.
  expect(v.textContent).toContain('IBKR’s first fill, against the prediction40 ms earlier')
  expect(v.textContent).not.toContain('40 ms earlier (from')
  expect(cells(screen.getByTestId('tuning-arrival_ms')).slice(2)).toEqual(['250 ms over 1 order', 'Needs 20 measurements, has 1'])
  expect(cells(screen.getByTestId('tuning-stop_ms')).slice(2)).toEqual([
    '20 stops filled 0 ms later than predicted (from 5 ms earlier to 5 ms later)',
    '250 ms, as it is now',
  ])
  expect((screen.getByLabelText('Week ending (New York)') as HTMLInputElement).value).toBe('2026-11-27')
})

test('a week with no shadowed order says so, in Live without the Paper note', async () => {
  signedIn(true)
  calibrationReport(() => EMPTY)
  renderAt('/live/calibration')
  await screen.findByRole('heading', { level: 1, name: 'Live calibration' })
  expect((await screen.findByText('No Live order was shadowed in this week.')).tagName).toBe('P')
  expect(asked).toContain('calibration live')
  expect(cells(screen.getByTestId('tuning-arrival_ms')).slice(2)).toEqual(['Nothing measured this week', 'Needs 20 measurements, has 0'])
  expect(cells(screen.getByTestId('tuning-stop_ms')).slice(2)).toEqual(['Nothing measured this week', 'Needs 20 measurements, has 0'])
  expect(screen.queryByText(/Paper can’t tune/)).toBeNull()
  expect(screen.queryByTestId(/^version-/)).toBeNull()
})

test('Virtual has no report and asks for none', async () => {
  signedIn(true)
  renderAt('/virtual/calibration')
  await screen.findByRole('heading', { level: 1, name: 'Virtual calibration' })
  expect(screen.getByText(/Virtual has no calibration report/)).toBeTruthy()
  expect(screen.queryByLabelText('Week ending (New York)')).toBeNull()
  // Give a request the time to leave, if one were made.
  await new Promise((r) => setTimeout(r, 50))
  expect(asked.filter((a) => a.startsWith('calibration'))).toEqual([])
})

test('a database that is away is said, not shown as an empty week', async () => {
  signedIn(true)
  server.use(http.get(`${BASE}/api/v1/env/:env/calibration`, () => problem(503, 'DB_UNAVAILABLE', 'Database unavailable')))
  renderAt('/paper/calibration')
  const said = await screen.findByRole('alert', undefined, { timeout: 5000 })
  expect(said.textContent).toMatch(/can't reach its database/)
  expect(screen.queryByText(/was shadowed/)).toBeNull()
  expect(screen.queryByTestId('tuning-arrival_ms')).toBeNull()
})

test('the menu has the page, inside the environment', async () => {
  signedIn(true)
  renderAt('/paper/calibration')
  await screen.findByRole('heading', { level: 1, name: 'Paper calibration' })
  const link = within(screen.getByRole('navigation', { name: 'Pages' })).getByRole('link', { name: 'Calibration' })
  expect(link.getAttribute('href')).toBe('/paper/calibration')
  expect(link.getAttribute('aria-current')).toBe('page')
})
