// Live's arming on every Live page (ENV-5; criterion 9): disarmed until you arm it with ARM LIVE typed exactly and
// your PIN, armed until 5:00 PM in New York, disarmed with one click and no PIN, and a restart of the service shows
// as disarmed on a page already open. Virtual and Paper never show it.
import { expect, test } from 'vitest'
import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import type { Env } from '../api/types.gen'
import { renderAt } from '../test/render'
import { PIN } from '../test/alerts'
import { signedIn } from '../test/fixtures'
import { armed, armingDatabaseAway, armingPosts, disarmed, UNTIL } from '../test/arming'
import { when } from '../format'

async function open(env: Env = 'live', page = '') {
  signedIn(true)
  const view = renderAt(`/${env}${page}`)
  await screen.findByRole('button', { name: 'Halt' })
  return view
}

const banner = () => screen.findByTestId('arming')
const form = () => screen.getByRole('form', { name: 'Arm Live' })

test('Live starts disarmed, and arming takes ARM LIVE exactly and the PIN', async () => {
  await open()
  const b = await banner()
  expect(b.textContent).toContain("Live is disarmed: it can't open positions. Stops and exits still work.")
  fireEvent.click(within(b).getByRole('button', { name: 'Arm Live…' }))
  const f = form()
  const submit = within(f).getByRole('button', { name: 'Arm Live' }) as HTMLButtonElement
  expect(submit.disabled).toBe(true)
  // ARM LIVE alone isn't enough: it takes the PIN too.
  fireEvent.change(within(f).getByLabelText('Type ARM LIVE'), { target: { value: 'ARM LIVE' } })
  expect(submit.disabled).toBe(true)
  fireEvent.change(within(f).getByLabelText('Your PIN'), { target: { value: PIN } })
  for (const typo of ['arm live', 'ARM  LIVE', 'ARM LIVE ', 'ARMLIVE']) {
    fireEvent.change(within(f).getByLabelText('Type ARM LIVE'), { target: { value: typo } })
    expect(submit.disabled, typo).toBe(true)
    expect(f.textContent).toContain('Type ARM LIVE exactly, in capitals.')
  }
  fireEvent.submit(f)
  expect(armingPosts).toEqual([])
  fireEvent.change(within(f).getByLabelText('Type ARM LIVE'), { target: { value: 'ARM LIVE' } })
  expect(submit.disabled).toBe(false)
  fireEvent.click(submit)
  await waitFor(() => expect(screen.getByTestId('arming').textContent).toContain('Live is armed until 5:00 PM in New York'))
  expect(screen.getByTestId('arming').textContent).toContain(`(${when(UNTIL)} here), or until the service restarts`)
  expect(screen.getByTestId('arming').textContent).toContain('Armed by ravni')
  expect(armingPosts).toEqual([{ path: 'arm', body: { confirm: 'ARM LIVE', pin: PIN } }])
})

test('a wrong PIN arms nothing and empties the PIN box', async () => {
  await open()
  fireEvent.click(within(await banner()).getByRole('button', { name: 'Arm Live…' }))
  fireEvent.change(within(form()).getByLabelText('Type ARM LIVE'), { target: { value: 'ARM LIVE' } })
  fireEvent.change(within(form()).getByLabelText('Your PIN'), { target: { value: '000000' } })
  fireEvent.click(within(form()).getByRole('button', { name: 'Arm Live' }))
  expect(await screen.findByRole('alert')).toHaveProperty('textContent', 'Wrong PIN. Five wrong PINs in a row lock PIN actions for 15 minutes.')
  expect((within(form()).getByLabelText('Your PIN') as HTMLInputElement).value).toBe('')
  expect(screen.getByTestId('arming').textContent).toContain('Live is disarmed')
})

test('arming with the database away is refused, and says why', async () => {
  armingDatabaseAway(true)
  await open()
  fireEvent.click(within(await banner()).getByRole('button', { name: 'Arm Live…' }))
  fireEvent.change(within(form()).getByLabelText('Type ARM LIVE'), { target: { value: 'ARM LIVE' } })
  fireEvent.change(within(form()).getByLabelText('Your PIN'), { target: { value: PIN } })
  fireEvent.click(within(form()).getByRole('button', { name: 'Arm Live' }))
  const alert = await screen.findByRole('alert')
  expect(alert.textContent).toMatch(/database/i)
  expect(screen.getByTestId('arming').textContent).toContain('Live is disarmed')
})

test('disarming takes one click and no PIN, and works with the database away', async () => {
  armed()
  armingDatabaseAway(true)
  await open('live', '/journal')
  const b = await banner()
  expect(b.textContent).toContain('Live is armed')
  expect(within(b).queryByLabelText(/PIN/)).toBeNull()
  fireEvent.click(within(b).getByRole('button', { name: 'Disarm Live' }))
  await waitFor(() => expect(screen.getByTestId('arming').textContent).toContain('Live is disarmed'))
  expect(screen.getByTestId('arming').textContent).toContain("The database isn't answering, so the disarm is saved once it does.")
  expect(armingPosts).toEqual([{ path: 'disarm', body: null }])
})

test('a restart of the service shows as disarmed on a page already open', async () => {
  armed()
  await open()
  await waitFor(() => expect(screen.getByTestId('arming').textContent).toContain('Live is armed'))
  disarmed()
  await waitFor(() => expect(screen.getByTestId('arming').textContent).toContain('Live is disarmed'), { timeout: 7_000 })
}, 10_000)

test('Virtual and Paper never show arming', async () => {
  const view = await open('virtual')
  await waitFor(() => expect(screen.queryByText('Loading…')).toBeNull())
  expect(screen.queryByTestId('arming')).toBeNull()
  view.unmount()
  await open('paper')
  await waitFor(() => expect(screen.queryByText('Loading…')).toBeNull())
  expect(screen.queryByTestId('arming')).toBeNull()
})
