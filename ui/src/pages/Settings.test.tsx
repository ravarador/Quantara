// The Settings page's limits (Doc 7, 7.7): what each change does before it is saved, the PIN only for a Paper or
// Live raise, Live's confirmation, the waiting change with its countdown, and every refusal the API can give.
import { expect, test } from 'vitest'
import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import { http, HttpResponse } from 'msw'
import type { Env, LimitsSaved, LimitsView } from '../api/types.gen'
import { renderAt } from '../test/render'
import { server } from '../test/server'
import { BASE, DB_NOW, limitPosts, limitsView, problem, savedNow, setLimits, signedIn, USER } from '../test/fixtures'
import { BROKER_DEFAULTS, VIRTUAL_DEFAULTS } from '../test/limits'

async function open(env: Env) {
  signedIn(true)
  const view = renderAt(`/${env}/settings`)
  await screen.findByRole('heading', { level: 1, name: `${env[0]!.toUpperCase()}${env.slice(1)} settings` })
  await screen.findByRole('form')
  return view
}

function row(key: string) {
  return screen.getByTestId(`limit-${key}`)
}

function type(key: string, value: string) {
  fireEvent.change(within(row(key)).getByRole('textbox'), { target: { value } })
}

function summary() {
  return screen.getByTestId('limits-summary').textContent
}

function saveButton() {
  return screen.getByRole('button', { name: 'Save changes' }) as HTMLButtonElement
}

const PIN = '482913'

test('each limit shows with its unit, the value in effect and the rule for this environment', async () => {
  await open('paper')
  expect(document.title).toBe('PAPER · Settings · Trading')
  expect(screen.getByText(/Raising one takes your PIN and waits 15 minutes and 5 seconds/)).toBeTruthy()
  expect(screen.getByRole('heading', { level: 3 }).textContent).toBe('Paper main')
  const cells = (key: string) => [...row(key).querySelectorAll('th, td')].map((c) => c.textContent)
  expect(cells('riskPerTradePct')[0]).toBe('Risk per trade (% of equity)The loss if the stop fills at its price')
  expect(cells('riskPerTradePct')[1]).toBe('0.5 % of equity')
  expect(cells('maxOrderValueCad')[1]).toBe('20,000 CAD')
  expect(cells('allowWeekendHolds')[1]).toBe('On')
  expect(cells('entryCutoffMinutes')[1]).toBe('15 minutes before the close')
  expect(screen.getAllByRole('row')).toHaveLength(18)
  expect(summary()).toBe('No changes yet.')
  expect(saveButton().disabled).toBe(true)
  expect(screen.queryByLabelText('Your PIN')).toBeNull()
})

test('lowering a Paper limit applies at once and asks for no PIN', async () => {
  await open('paper')
  type('maxOpenPositions', '3')
  expect(row('maxOpenPositions').textContent).toContain('Lowers risk: applies now')
  expect(summary()).toBe('1 change: 1 lowers risk and applies now.')
  expect(screen.queryByLabelText('Your PIN')).toBeNull()
  fireEvent.click(saveButton())
  expect((await screen.findByRole('status')).textContent).toBe('Saved. It applies now.')
  expect(limitPosts).toEqual([
    { env: 'paper', body: { accountId: '22222222-2222-4222-8222-222222222222', changes: { maxOpenPositions: 3 } } },
  ])
})

test('raising a Paper limit asks for the PIN and says when it applies', async () => {
  server.use(
    http.post(`${BASE}/api/v1/env/paper/limits`, async ({ request }) => {
      const body = (await request.json()) as { changes: object; pin?: string }
      limitPosts.push({ env: 'paper', body: body as never })
      const saved: LimitsSaved = {
        ...savedNow(limitsView('paper'), {}),
        sets: [],
        tightened: [],
        loosened: ['maxTradesPerDay'],
        coolingOff: true,
        effectiveFromUtc: '2026-11-30T15:15:05Z',
      }
      return HttpResponse.json(saved, { status: 202 })
    }),
  )
  await open('paper')
  type('maxTradesPerDay', '20')
  expect(row('maxTradesPerDay').textContent).toContain('Raises risk: waits 15 min')
  expect(summary()).toBe('1 change: 1 raises risk, needs your PIN and waits 15 min 5 s.')
  const pin = screen.getByLabelText('Your PIN') as HTMLInputElement
  expect(pin.type).toBe('password')
  expect(saveButton().disabled).toBe(true)
  fireEvent.change(pin, { target: { value: PIN } })
  fireEvent.click(saveButton())
  expect((await screen.findByRole('status')).textContent).toBe(
    'Saved. The raises apply at 2026-11-30 15:15:05, after the 15-minute wait.',
  )
  expect(limitPosts[0]!.body).toEqual({ accountId: '22222222-2222-4222-8222-222222222222', changes: { maxTradesPerDay: 20 }, pin: PIN })
  // The PIN doesn't stay in the form.
  expect(screen.queryByLabelText('Your PIN')).toBeNull()
})

test('a change that lowers one limit and raises another says both, and a raise of a looser-when-lower limit counts as a raise', async () => {
  await open('live')
  type('maxOpenPositions', '4')
  type('minPriceUsd', '2.5')
  fireEvent.click(within(row('holdThroughEarnings')).getByRole('checkbox'))
  expect(row('minPriceUsd').textContent).toContain('Raises risk')
  expect(row('holdThroughEarnings').textContent).toContain('Raises risk')
  expect(summary()).toBe('3 changes: 1 lowers risk and applies now; 2 raise risk, need your PIN and wait 15 min 5 s.')
  expect(screen.getByLabelText('Your PIN')).toBeTruthy()
})

test('Virtual raises apply at once without a PIN', async () => {
  await open('virtual')
  expect(screen.getByText(/Every change applies at once/)).toBeTruthy()
  type('maxTradesPerDay', '60')
  expect(row('maxTradesPerDay').textContent).toContain('Raises risk')
  expect(row('maxTradesPerDay').textContent).not.toContain('waits')
  expect(summary()).toBe('1 change: 1 raises risk and applies now.')
  expect(screen.queryByLabelText('Your PIN')).toBeNull()
  fireEvent.click(saveButton())
  await screen.findByRole('status')
  expect(limitPosts[0]!.body.changes).toEqual({ maxTradesPerDay: 60 })
  expect(limitPosts[0]!.body.pin).toBeUndefined()
})

test('Live asks to confirm before it saves, and going back saves nothing', async () => {
  await open('live')
  type('maxOpenPositions', '4')
  fireEvent.click(saveButton())
  const confirm = screen.getByRole('alertdialog', { name: 'Confirm the Live change' })
  expect(confirm.textContent).toContain('Live trades real money at IBKR')
  fireEvent.click(within(confirm).getByRole('button', { name: 'Go back' }))
  expect(screen.queryByRole('alertdialog')).toBeNull()
  expect(limitPosts).toEqual([])
  fireEvent.click(saveButton())
  fireEvent.click(screen.getByRole('button', { name: 'Yes, change Live’s limits' }))
  await screen.findByRole('status')
  expect(limitPosts).toHaveLength(1)
  expect(limitPosts[0]!.env).toBe('live')
})

test('values outside the database’s ranges are refused on the page, field by field', async () => {
  await open('paper')
  const cases: [string, string, string][] = [
    ['riskPerTradePct', '6', 'Risk per trade must be more than 0 and at most 5'],
    ['riskPerTradePct', '0', 'Risk per trade must be more than 0 and at most 5'],
    ['riskPerTradePct', '0.505', 'Risk per trade can have at most 2 decimal places'],
    ['riskPerTradePct', '1e1', 'Risk per trade must be a number, such as 0.5'],
    ['maxOpenPositions', '5.5', 'Max open positions must be a whole number'],
    ['maxHoldingDays', '0', 'Max holding days must be from 1 to 60'],
    ['maxOrderValueCad', '', 'Max order value is needed'],
  ]
  for (const [key, value, says] of cases) {
    type(key, value)
    expect(row(key).querySelector('.field-problem')?.textContent).toBe(says)
    expect(within(row(key)).getByRole('textbox').getAttribute('aria-invalid')).toBe('true')
    expect(saveButton().disabled).toBe(true)
    type(key, key === 'maxOrderValueCad' ? '20000' : key === 'riskPerTradePct' ? '0.5' : key === 'maxOpenPositions' ? '5' : '5')
  }
  // The same value written another way is no change.
  type('riskPerTradePct', '0.50')
  type('maxOrderValueCad', '020000.0')
  expect(summary()).toBe('No changes yet.')
})

test('a wrong PIN, a locked PIN and a refused value each say what to do', async () => {
  let answer: () => Response = () => problem(403, 'PIN_INVALID', 'Wrong PIN')
  server.use(http.post(`${BASE}/api/v1/env/paper/limits`, () => answer()))
  await open('paper')
  type('maxTradesPerDay', '20')
  const pin = screen.getByLabelText('Your PIN') as HTMLInputElement
  fireEvent.change(pin, { target: { value: '000000' } })
  fireEvent.click(saveButton())
  expect((await screen.findByRole('alert')).textContent).toBe('Wrong PIN. Five wrong PINs in a row lock PIN actions for 15 minutes.')
  expect(pin.value).toBe('')
  answer = () => problem(423, 'PIN_LOCKED', 'PIN actions are locked after 5 wrong PINs', 'Locked until 2026-11-30T15:15:00Z')
  fireEvent.change(pin, { target: { value: PIN } })
  fireEvent.click(saveButton())
  await waitFor(() => expect(screen.getByRole('alert').textContent).toBe('PIN actions are locked until 2026-11-30 15:15:00 after 5 wrong PINs. You can still lower limits.'))
  answer = () =>
    HttpResponse.json(
      { type: 'about:blank', title: 'Bad request', status: 422, code: 'VALIDATION', detail: 'Max entries a day must be a whole number from 1 to 500.', fields: ['maxTradesPerDay'] },
      { status: 422 },
    )
  fireEvent.change(pin, { target: { value: PIN } })
  fireEvent.click(saveButton())
  await waitFor(() => expect(screen.getByRole('alert').textContent).toBe('Max entries a day must be a whole number from 1 to 500.'))
  expect(row('maxTradesPerDay').querySelector('.field-problem')?.textContent).toBe('The service refused this value')
  type('maxTradesPerDay', '21')
  expect(row('maxTradesPerDay').querySelector('.field-problem')).toBeNull()
})

test('the PIN box appears when the service asks for the PIN the page didn’t expect', async () => {
  let first = true
  server.use(
    http.post(`${BASE}/api/v1/env/paper/limits`, async ({ request }) => {
      const body = (await request.json()) as { changes: object; pin?: string }
      if (first) {
        first = false
        return problem(403, 'PIN_REQUIRED', 'This action needs your PIN')
      }
      limitPosts.push({ env: 'paper', body: body as never })
      return HttpResponse.json(savedNow(limitsView('paper'), body.changes))
    }),
  )
  await open('paper')
  type('maxOpenPositions', '3')
  fireEvent.click(saveButton())
  expect((await screen.findByRole('alert')).textContent).toBe('This change raises a limit, so it needs your PIN.')
  fireEvent.change(screen.getByLabelText('Your PIN'), { target: { value: PIN } })
  fireEvent.click(saveButton())
  await screen.findByRole('status')
  expect(limitPosts[0]!.body.pin).toBe(PIN)
})

function waitingView(): LimitsView {
  const v = limitsView('paper')
  v.accounts[0]!.pending = [
    {
      limitSetId: 'p-2',
      values: { ...BROKER_DEFAULTS, maxTradesPerDay: 20, holdThroughEarnings: true },
      effectiveFromUtc: '2026-11-30T15:15:05Z',
      createdUtc: DB_NOW,
      createdBy: USER,
      reason: null,
    },
  ]
  return v
}

test('a waiting change shows when it applies, what it changes, and can be cancelled', async () => {
  setLimits('paper', waitingView())
  await open('paper')
  const note = screen.getByTestId('pending')
  expect(note.textContent).toContain('A change is waiting. It applies at 2026-11-30 15:15:05 (in 15 min 5 s).')
  expect(within(note).getAllByRole('listitem').map((li) => li.textContent)).toEqual([
    'Max entries a day: 10 → 20',
    'Hold through earnings: Off → On',
  ])
  type('maxOpenPositions', '4')
  expect(screen.getByText('Saving this replaces the change that is waiting.')).toBeTruthy()
  fireEvent.click(within(note).getByRole('button', { name: 'Cancel the waiting change' }))
  expect((await screen.findByRole('status')).textContent).toBe('Cancelled the waiting change. The limits in effect stay as they are.')
  expect(limitPosts[0]!.body).toEqual({ accountId: '22222222-2222-4222-8222-222222222222', changes: {} })
})

test('a waiting change that starts makes the page ask for the limits again', async () => {
  const v = waitingView()
  v.accounts[0]!.pending[0]!.effectiveFromUtc = '2026-11-30T15:00:01Z'
  setLimits('paper', v)
  let asks = 0
  server.use(
    http.get(`${BASE}/api/v1/env/paper/limits`, () => {
      asks += 1
      if (asks === 1) return HttpResponse.json(v)
      const after = limitsView('paper')
      after.accounts[0]!.effective!.values = { ...BROKER_DEFAULTS, maxTradesPerDay: 20 }
      after.accounts[0]!.effective!.limitSetId = 'p-2'
      return HttpResponse.json(after)
    }),
  )
  await open('paper')
  expect(screen.getByTestId('pending')).toBeTruthy()
  await waitFor(() => expect(screen.queryByTestId('pending')).toBeNull(), { timeout: 4_000 })
  expect(row('maxTradesPerDay').querySelectorAll('td')[0]!.textContent).toBe('20')
  expect((within(row('maxTradesPerDay')).getByRole('textbox') as HTMLInputElement).value).toBe('20')
})

test('an account with no limits gets a full first set, from the defaults when there are any', async () => {
  const v = limitsView('virtual')
  v.accounts[0]!.effective = null
  v.accounts[0]!.defaults = VIRTUAL_DEFAULTS
  setLimits('virtual', v)
  await open('virtual')
  expect(screen.getByText(/This account has no limits yet, so the engine refuses every entry/)).toBeTruthy()
  expect((within(row('maxOrderValueCad')).getByRole('textbox') as HTMLInputElement).value).toBe('6200')
  expect(summary()).toBe('A first set of all 17 limits. It applies at once.')
  fireEvent.click(saveButton())
  await screen.findByRole('status')
  expect(Object.keys(limitPosts[0]!.body.changes)).toHaveLength(17)
  expect(limitPosts[0]!.body.changes).toEqual(VIRTUAL_DEFAULTS)
})

test('a Paper account with no limits and no defaults starts empty and needs the PIN', async () => {
  const v = limitsView('paper')
  v.accounts[0]!.effective = null
  setLimits('paper', v)
  await open('paper')
  expect((within(row('maxOrderValueCad')).getByRole('textbox') as HTMLInputElement).value).toBe('')
  expect(row('maxOrderValueCad').querySelector('.field-problem')?.textContent).toBe('Max order value is needed')
  expect(saveButton().disabled).toBe(true)
  expect(summary()).toBe('A first set of all 17 limits. It applies at once and takes your PIN.')
  expect(screen.getByLabelText('Your PIN')).toBeTruthy()
})

test('the menu has Settings, inside the environment', async () => {
  signedIn(true)
  renderAt('/live/health')
  await screen.findByRole('heading', { level: 1, name: 'Live health' })
  fireEvent.click(within(screen.getByRole('navigation', { name: 'Pages' })).getByRole('link', { name: 'Settings' }))
  await screen.findByRole('heading', { level: 1, name: 'Live settings' })
})

test('the database being away shows the service’s own message', async () => {
  server.use(http.get(`${BASE}/api/v1/env/paper/limits`, () => problem(503, 'DB_UNAVAILABLE', "The database isn't answering")))
  signedIn(true)
  renderAt('/paper/settings')
  expect((await screen.findByRole('alert')).textContent).toMatch(/can't reach its database/)
})
