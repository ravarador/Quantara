// The audit page: newest first a page at a time, any row by its number, and the chain check (Doc 10, 10.4).
import { expect, test } from 'vitest'
import { fireEvent, screen, within } from '@testing-library/react'
import { renderAt } from '../test/render'
import { AUDIT, asked, chainVerdict, signedIn, verdicts } from '../test/fixtures'

function seqs(): number[] {
  return screen.getAllByTestId(/^audit-row-/).map((r) => Number(r.dataset.testid!.slice('audit-row-'.length)))
}

const range = (from: number, to: number) => Array.from({ length: from - to + 1 }, (_, i) => from - i)

test('the newest 50 rows come first, and "Show older" adds the next 50 until there are none', async () => {
  signedIn(true)
  renderAt('/virtual/audit')
  await screen.findByTestId('audit-row-120')
  expect(seqs()).toEqual(range(120, 71))
  fireEvent.click(screen.getByRole('button', { name: 'Show older' }))
  await screen.findByTestId('audit-row-21')
  expect(seqs()).toEqual(range(120, 21))
  fireEvent.click(screen.getByRole('button', { name: 'Show older' }))
  await screen.findByTestId('audit-row-1')
  expect(seqs()).toEqual(range(120, 1))
  expect(screen.queryByRole('button', { name: 'Show older' })).toBeNull()
  expect(asked).toEqual(['audit limit=50', 'audit limit=50&before=71', 'audit limit=50&before=21'])
})

test('a row shows who did what, where, and the first 16 digits of its hash with all of it on hover', async () => {
  signedIn(true)
  renderAt('/paper/audit')
  const row = await screen.findByTestId('audit-row-120')
  const cells = [...row.querySelectorAll('th, td')].map((c) => c.textContent)
  expect(cells).toEqual(['120', '2026-11-28 09:02:00', 'User', 'Sign inSIGN_IN', 'All', '', 'UsernametraderViadashboardAs stored{"username":"trader","via":"dashboard"}', '0078ABABABABABAB'])
  // The details read as pairs, and the JSON as stored is one click away.
  const pairs = [...row.querySelectorAll('dl.pairs > div')].map((d) => [d.querySelector('dt')!.textContent, d.querySelector('dd')!.textContent])
  expect(pairs).toEqual([['Username', 'trader'], ['Via', 'dashboard']])
  expect(within(row).getByText('As stored').closest('details')!.open).toBe(false)
  expect(within(row).getByText('0078ABABABABABAB').closest('td')!.getAttribute('title')).toBe(AUDIT[119]!.rowHash)
})

test('any row can be found by its number, to compare its hash with the 5:00 PM summary', async () => {
  signedIn(true)
  renderAt('/live/audit')
  await screen.findByTestId('audit-row-120')
  const go = screen.getByRole('form', { name: 'Go to a row' })
  fireEvent.change(within(go).getByLabelText('Row number'), { target: { value: '7' } })
  fireEvent.click(within(go).getByRole('button', { name: 'Show' }))
  await screen.findByTestId('audit-row-7')
  expect(seqs()).toEqual(range(7, 1))
  expect(screen.getByTestId('audit-row-7').textContent).toContain('Paper')
  fireEvent.click(screen.getByRole('button', { name: 'Back to the newest' }))
  await screen.findByTestId('audit-row-120')
  expect(asked).toContain('audit limit=50&before=8')
})

test('a chain that checks out says how many rows and the newest hash', async () => {
  signedIn(true)
  renderAt('/virtual/audit')
  await screen.findByTestId('audit-row-120')
  fireEvent.click(screen.getByRole('button', { name: 'Check the chain' }))
  const said = await screen.findByRole('status')
  expect(said.textContent).toBe('The chain checks out: 120 rows, newest hash 0078ABABABABABAB, checked 2026-11-28 14:00:00.')
  expect(screen.queryByRole('alert')).toBeNull()
})

test('a broken chain names the first changed row and marks it and every row after it', async () => {
  signedIn(true)
  chainVerdict(verdicts.bad)
  renderAt('/virtual/audit')
  await screen.findByTestId('audit-row-120')
  fireEvent.click(screen.getByRole('button', { name: 'Check the chain' }))
  const said = await screen.findByRole('alert')
  expect(said.textContent).toMatch(/^Row 118 has been changed since it was written/)
  const marked = screen.getAllByTestId(/^audit-row-/).filter((r) => r.classList.contains('row-bad'))
  expect(marked.map((r) => r.dataset.testid)).toEqual(['audit-row-120', 'audit-row-119', 'audit-row-118'])
})
