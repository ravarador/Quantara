// Settings → Telegram (NOT-1; Doc 10, 10.9): what the card says in each state, connecting with the PIN and a code
// that the page waits on, the test message, and disconnecting with the PIN.
import { expect, test } from 'vitest'
import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import { renderAt } from '../test/render'
import { PIN } from '../test/alerts'
import { signedIn } from '../test/fixtures'
import { CODE, haltPosts, setTelegram } from '../test/halts'

async function open() {
  signedIn(true)
  const view = renderAt('/virtual/settings')
  const card = await screen.findByTestId('telegram')
  await waitFor(() => expect(within(card).queryByText('Loading…')).toBeNull())
  return { view, card }
}

function state() {
  return screen.getByTestId('telegram-state').textContent
}

test('without the token the card sends you to Secrets, and offers nothing to connect', async () => {
  const { card } = await open()
  expect(within(card).getByRole('heading', { level: 2, name: 'Telegram' })).toBeTruthy()
  expect(state()).toBe('Store the Telegram bot token in Secrets below first. BotFather gives it to you when you make the bot.')
  expect(within(card).queryByRole('button')).toBeNull()
})

test('a refused token shows what Telegram said, and connecting waits for the bot', async () => {
  setTelegram({ tokenStored: true, problem: 'Telegram refused the bot token. Replace it in Settings → Secrets with the one BotFather gives you.' })
  const { card } = await open()
  expect(state()).toBe('Checking the token with Telegram…')
  expect(screen.getByTestId('telegram-problem').textContent).toContain('Telegram refused the bot token.')
  expect((within(card).getByRole('button', { name: 'Connect your chat' }) as HTMLButtonElement).disabled).toBe(true)
})

test('connecting takes the PIN, shows the code and the link, and says so once your chat sends it', async () => {
  setTelegram({ tokenStored: true, bot: '@QuantaraBot' })
  const { card } = await open()
  expect(state()).toBe('No chat connected to @QuantaraBot yet, so alerts stay on the dashboard.')
  fireEvent.click(within(card).getByRole('button', { name: 'Connect your chat' }))
  const form = within(card).getByRole('form', { name: 'Connect a Telegram chat' })
  const pin = within(form).getByLabelText('Your PIN') as HTMLInputElement
  expect(pin.type).toBe('password')
  fireEvent.change(pin, { target: { value: '000000' } })
  fireEvent.click(within(form).getByRole('button', { name: 'Show the code' }))
  expect((await within(card).findByRole('alert')).textContent).toBe('Wrong PIN. Five wrong PINs in a row lock PIN actions for 15 minutes.')
  expect(pin.value).toBe('')
  fireEvent.change(pin, { target: { value: PIN } })
  fireEvent.click(within(form).getByRole('button', { name: 'Show the code' }))
  const pairing = await within(card).findByTestId('telegram-pairing')
  const link = within(pairing).getByRole('link') as HTMLAnchorElement
  expect(link.href).toBe(`https://t.me/QuantaraBot?start=${CODE}`)
  expect(link.target).toBe('_blank')
  expect(link.rel).toBe('noopener noreferrer')
  expect(pairing.textContent).toContain(`send /start ${CODE} to @QuantaraBot`)
  expect(within(pairing).getByLabelText('The code').textContent).toBe(CODE)
  expect(pairing.textContent).toContain('Waiting for your message…')
  expect(haltPosts).toEqual([
    { path: 'telegram/connect', body: { pin: '000000' } },
    { path: 'telegram/connect', body: { pin: PIN } },
  ])
  expect(document.body.innerHTML).not.toContain(PIN)

  // Your chat sends the code: the next poll, every 2 seconds while a code waits, shows it connected.
  setTelegram({ chat: { name: '@trader', connectedUtc: '2026-11-29T15:35:00.000Z' }, pairing: null })
  expect((await within(card).findByRole('status', {}, { timeout: 4_000 })).textContent).toBe(
    'Connected to @trader. Alerts come to that chat now.',
  )
  expect(state()).toContain('Alerts go to @trader, connected 2026-11-29')
  expect(within(card).queryByTestId('telegram-pairing')).toBeNull()
})

test('a connected chat can get a test message and be disconnected with the PIN', async () => {
  setTelegram({ tokenStored: true, bot: '@QuantaraBot', chat: { name: '@trader', connectedUtc: '2026-11-29T15:35:00.000Z' } })
  const { card } = await open()
  expect(state()).toMatch(/^Alerts go to @trader, connected 2026-11-29 \d\d:\d\d:\d\d\. \/status and \/halt work from that chat only\.$/)
  fireEvent.click(within(card).getByRole('button', { name: 'Send a test' }))
  expect((await within(card).findByRole('status')).textContent).toBe('Sent. It should be in your chat now.')

  fireEvent.click(within(card).getByRole('button', { name: 'Disconnect' }))
  const form = within(card).getByRole('form', { name: 'Disconnect Telegram' })
  expect(form.textContent).toContain('Disconnect @trader? Alerts stay on the dashboard, and /status and /halt stop answering.')
  const go = within(form).getByRole('button', { name: 'Yes, disconnect' }) as HTMLButtonElement
  expect(go.disabled).toBe(true)
  fireEvent.change(within(form).getByLabelText('Your PIN'), { target: { value: PIN } })
  fireEvent.click(go)
  expect((await within(card).findByRole('status')).textContent).toBe(
    'Disconnected. Alerts stay on the dashboard, and /status and /halt stop answering.',
  )
  expect(state()).toBe('No chat connected to @QuantaraBot yet, so alerts stay on the dashboard.')
  expect(haltPosts.map((p) => p.path)).toEqual(['telegram/test', 'telegram/disconnect'])
})
