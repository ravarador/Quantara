// The promotion page (B63; ENV-6; Doc 12, 12.9): the verdict first, every blocker at once, then the PIN.
import { expect, test } from 'vitest'
import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import { renderAt } from '../test/render'
import { signedIn } from '../test/fixtures'
import { PIN } from '../test/alerts'
import {
  atWrite,
  blockedCheck,
  BOT_V,
  BOT_V2,
  goodCheck,
  PAPER_ACCOUNT_2,
  promotionAsks,
  promotionPosts,
  setCheck,
} from '../test/promotions'
import { when } from '../format'
import { blockers } from './Promote'

const CHECKED = when('2026-12-02T15:00:00.000Z')

function cells(id: string): (string | null)[] {
  return [...screen.getByTestId(`gate-${id}`).querySelectorAll('th, td')].map((c) => c.textContent)
}

test('a bot that passes shows the verdict, every item with its figures, and only then the PIN', async () => {
  signedIn(true)
  renderAt('/virtual/promote')
  const verdict = await screen.findByTestId('verdict')
  expect(screen.getByRole('heading', { level: 1 }).textContent).toBe('Promote from Virtual to Paper')
  expect(verdict.getAttribute('role')).toBe('status')
  expect(verdict.textContent).toBe(`“Momentum” can be promoted to Paper: every item that must pass has passed. Checked ${CHECKED}.`)
  expect(screen.getAllByTestId(/^gate-/).map((r) => r.dataset.testid)).toEqual(
    ['C1', 'C2', 'C3', 'C4', 'C5', 'C6', 'V1', 'F1', 'F2'].map((i) => `gate-${i}`),
  )
  expect(cells('V1')).toEqual(['V1', 'At least 10 sessions running and 20 round trips in Virtual', 'Passed', '10 sessions and 20 round trips.'])
  // A figure that is only shown never reads as failed, whatever it says.
  expect(cells('F2')[2]).toBe('Shown only')
  expect(screen.getByText(`Round trips and sessions count from ${when('2026-10-30T00:00:00.000Z')}.`)).toBeTruthy()
  const form = screen.getByRole('form', { name: 'Promote to Paper' })
  expect((within(form).getByRole('button', { name: 'Promote to Paper' }) as HTMLButtonElement).disabled).toBe(true)
  expect(promotionAsks).toEqual(['from=virtual'])
  expect(promotionPosts).toEqual([])
})

test('a blocked bot lists every reason at once and offers no PIN box', async () => {
  signedIn(true)
  setCheck('virtual', { ...blockedCheck(), problems: ['There is no Paper account yet: run tradingctl account add-paper first.'], targets: [] })
  renderAt('/virtual/promote')
  const verdict = await screen.findByTestId('verdict')
  expect(verdict.getAttribute('role')).toBe('alert')
  expect(verdict.querySelector('p')!.textContent).toBe(`“Momentum” can't be promoted to Paper yet. 3 things are in the way. Checked ${CHECKED}.`)
  expect([...verdict.querySelectorAll('li')].map((l) => l.textContent)).toEqual([
    'There is no Paper account yet: run tradingctl account add-paper first.',
    'C3: 2 Critical alerts are open.',
    'V1: 7 of 10 sessions and 12 of 20 round trips.',
  ])
  expect(cells('C3')[2]).toBe('Not yet')
  expect(cells('C1')[2]).toBe('Passed')
  expect(screen.queryByRole('form')).toBeNull()
  expect(screen.queryByLabelText('Your PIN')).toBeNull()
})

test('what is in the way never counts a figure that is only shown', () => {
  const c = blockedCheck()
  expect(blockers(c)).toEqual(['C3: 2 Critical alerts are open.', 'V1: 7 of 10 sessions and 12 of 20 round trips.'])
  expect(blockers(goodCheck())).toEqual([])
})

test('promoting sends the bot, the name, the note and the PIN, and says what was made', async () => {
  signedIn(true)
  renderAt('/virtual/promote')
  const form = await screen.findByRole('form', { name: 'Promote to Paper' })
  fireEvent.change(within(form).getByLabelText('Name of the Paper bot'), { target: { value: ' Paper one ' } })
  fireEvent.change(within(form).getByLabelText('Note for the record'), { target: { value: 'ten good sessions' } })
  fireEvent.change(within(form).getByLabelText('Your PIN'), { target: { value: PIN } })
  fireEvent.click(within(form).getByRole('button', { name: 'Promote to Paper' }))
  const said = await screen.findByTestId('promoted')
  expect(said.textContent).toBe(
    'Promoted: the Paper bot “Paper one” was made with 3 strategy assignments and 1 universe entry. It is flat and has not started.',
  )
  expect(promotionPosts).toEqual([{ from: 'virtual', pin: PIN, botId: BOT_V, botName: 'Paper one', note: 'ten good sessions' }])
  // Done once: no form to send it again, and no verdict contradicting what was just made.
  expect(screen.queryByRole('form')).toBeNull()
  expect(screen.queryByTestId('verdict')).toBeNull()
})

test('a wrong PIN says so, empties the box and promotes nothing', async () => {
  signedIn(true)
  renderAt('/virtual/promote')
  const form = await screen.findByRole('form', { name: 'Promote to Paper' })
  const box = within(form).getByLabelText('Your PIN') as HTMLInputElement
  fireEvent.change(box, { target: { value: '000000' } })
  fireEvent.click(within(form).getByRole('button', { name: 'Promote to Paper' }))
  const said = await screen.findByText('Wrong PIN. Five wrong PINs in a row lock PIN actions for 15 minutes.')
  expect(said.getAttribute('role')).toBe('alert')
  expect(box.value).toBe('')
  expect(screen.queryByTestId('promoted')).toBeNull()
  expect(screen.getByRole('form', { name: 'Promote to Paper' })).toBeTruthy()
})

test('a promotion refused where it is written shows the verdict the service decided on', async () => {
  signedIn(true)
  renderAt('/virtual/promote')
  const form = await screen.findByRole('form', { name: 'Promote to Paper' })
  // An alert opened after the page was shown.
  atWrite({ ...blockedCheck(), checkedUtc: '2026-12-02T15:05:00.000Z' })
  fireEvent.change(within(form).getByLabelText('Your PIN'), { target: { value: PIN } })
  fireEvent.click(within(form).getByRole('button', { name: 'Promote to Paper' }))
  await waitFor(() => expect(screen.getByTestId('verdict').getAttribute('role')).toBe('alert'))
  const verdict = screen.getByTestId('verdict')
  expect(verdict.querySelector('p')!.textContent).toBe(
    `Refused: “Momentum” can't be promoted to Paper yet. 2 things are in the way. Checked ${when('2026-12-02T15:05:00.000Z')}.`,
  )
  expect([...verdict.querySelectorAll('li')].map((l) => l.textContent)).toEqual([
    'C3: 2 Critical alerts are open.',
    'V1: 7 of 10 sessions and 12 of 20 round trips.',
  ])
  expect(cells('C3')[2]).toBe('Not yet')
  expect(screen.queryByRole('form')).toBeNull()
  expect(screen.queryByTestId('promoted')).toBeNull()
})

test('with two bots and two accounts, each is chosen and the check asked again for the choice', async () => {
  signedIn(true)
  const c = goodCheck()
  c.bots.push({ ...c.bots[0]!, botId: BOT_V2, name: 'Swing' })
  c.targets.push({ accountId: PAPER_ACCOUNT_2, name: 'Paper second' })
  setCheck('virtual', c)
  renderAt('/virtual/promote')
  const verdict = await screen.findByTestId('verdict')
  expect([...verdict.querySelectorAll('li')].map((l) => l.textContent)).toEqual([
    'Virtual has more than one bot: choose which one to promote.',
    'Paper has more than one account: choose which one the bot goes to.',
  ])
  expect(verdict.querySelector('p')!.textContent).toMatch(/^Nothing can be promoted yet\. 2 things are in the way\./)
  fireEvent.change(screen.getByLabelText('Bot'), { target: { value: BOT_V2 } })
  await waitFor(() => expect(screen.getByTestId('verdict').textContent).toMatch(/^“Swing” can't be promoted to Paper yet\. 1 thing is in the way\./))
  fireEvent.change(screen.getByLabelText('Paper account'), { target: { value: PAPER_ACCOUNT_2 } })
  const form = await screen.findByRole('form', { name: 'Promote to Paper' })
  expect(promotionAsks).toEqual(['from=virtual', `from=virtual&botId=${BOT_V2}`, `from=virtual&botId=${BOT_V2}&toAccountId=${PAPER_ACCOUNT_2}`])
  fireEvent.change(within(form).getByLabelText('Your PIN'), { target: { value: PIN } })
  fireEvent.click(within(form).getByRole('button', { name: 'Promote to Paper' }))
  await screen.findByTestId('promoted')
  expect(promotionPosts).toEqual([{ from: 'virtual', pin: PIN, botId: BOT_V2, toAccountId: PAPER_ACCOUNT_2 }])
})

test("Paper's page checks Paper to Live, and Live's says it is the last step and asks nothing", async () => {
  signedIn(true)
  const paper = renderAt('/paper/promote')
  const verdict = await screen.findByTestId('verdict')
  expect(screen.getByRole('heading', { level: 1 }).textContent).toBe('Promote from Paper to Live')
  expect([...verdict.querySelectorAll('li')].map((l) => l.textContent)).toEqual(['There is no bot in Paper to promote.'])
  expect(promotionAsks).toEqual(['from=paper'])
  paper.unmount()
  renderAt('/live/promote')
  await screen.findByText(/Live is the last step/)
  expect(promotionAsks).toEqual(['from=paper'])
  expect(screen.queryByRole('form')).toBeNull()
})

test('"Check again" asks the service for a fresh verdict', async () => {
  signedIn(true)
  setCheck('virtual', blockedCheck())
  renderAt('/virtual/promote')
  await screen.findByTestId('verdict')
  expect(screen.queryByRole('form')).toBeNull()
  setCheck('virtual', goodCheck())
  fireEvent.click(screen.getByRole('button', { name: 'Check again' }))
  await screen.findByRole('form', { name: 'Promote to Paper' })
  expect(promotionAsks).toEqual(['from=virtual', 'from=virtual'])
})

test('the menu has the page in every environment', async () => {
  signedIn(true)
  renderAt('/virtual/promote')
  const link = await screen.findByRole('link', { name: 'Promote' })
  expect(link.getAttribute('href')).toBe('/virtual/promote')
  expect(link.getAttribute('aria-current')).toBe('page')
})
