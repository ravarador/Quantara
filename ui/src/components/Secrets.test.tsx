// Settings → Secrets (Doc 10, 10.3): each secret shows only whether it is stored and when, storing and removing take
// the PIN, every refusal reads in words, and a value never stays on the page once it is sent.
import { expect, test } from 'vitest'
import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import { http } from 'msw'
import type { Env } from '../api/types.gen'
import { renderAt } from '../test/render'
import { server } from '../test/server'
import { PIN, secretChanges, secretsAvailable, STORED_AT, storedSecret, unreadableSecret } from '../test/alerts'
import { BASE, problem, signedIn } from '../test/fixtures'

const TOKEN = '123456789:AAH-d1zZ9x_EXAMPLE-only-for-tests_00'

async function open(env: Env = 'virtual') {
  signedIn(true)
  const view = renderAt(`/${env}/settings`)
  await screen.findByRole('heading', { level: 2, name: 'Secrets' })
  await waitFor(() => expect(screen.getAllByTestId(/^secret-/)).toHaveLength(4))
  return view
}

function item(name: string) {
  return screen.getByTestId(`secret-${name}`)
}

function form(name: RegExp) {
  return screen.getByRole('form', { name })
}

function fill(f: HTMLElement, label: RegExp, value: string) {
  fireEvent.change(within(f).getByLabelText(label), { target: { value } })
}

test('each secret says what it is for and whether it is stored, never its value', async () => {
  storedSecret('anthropic_api_key', '2026-11-28T10:00:00.000Z')
  await open()
  const lines = screen.getAllByTestId(/^secret-/).map((li) => li.querySelector('strong')?.textContent)
  expect(lines).toEqual(['Anthropic API key', 'Telegram bot token', 'healthchecks.io ping URL', 'Alpha Vantage API key'])
  expect(item('alphavantage_api_key').textContent).toContain('The earnings calendar each morning')
  expect(item('anthropic_api_key').textContent).toContain('Stored 2026-11-28 10:00:00')
  expect(within(item('anthropic_api_key')).getByRole('button', { name: 'Replace' })).toBeTruthy()
  expect(within(item('anthropic_api_key')).getByRole('button', { name: 'Remove' })).toBeTruthy()
  const tg = item('telegram_bot_token')
  expect(tg.textContent).toContain('Not stored')
  expect(tg.textContent).toContain('Alerts on your phone, and /status and /halt. Without it, alerts stay on the dashboard.')
  expect(within(tg).getByRole('button', { name: 'Store' })).toBeTruthy()
  expect(within(tg).queryByRole('button', { name: 'Remove' })).toBeNull()
  expect(tg.textContent).not.toContain('The service can')
  expect(screen.getByText(/Shared by all three environments/)).toBeTruthy()
})

test('each stored secret says whether the service can still read it (Doc 11, check 1)', async () => {
  storedSecret('anthropic_api_key', '2026-11-28T10:00:00.000Z')
  storedSecret('healthchecks_ping_url', '2026-11-28T10:05:00.000Z')
  unreadableSecret('healthchecks_ping_url')
  await open()
  expect(item('anthropic_api_key').textContent).toContain('The service can read it.')
  expect(within(item('anthropic_api_key')).queryByRole('alert')).toBeNull()
  const hc = item('healthchecks_ping_url')
  expect(within(hc).getByRole('alert').textContent).toBe(
    "The service can't read it: Windows won't decrypt it under the service's account. Replace it to store it again.",
  )
  expect(hc.textContent).toContain('Stored 2026-11-28 10:05:00')
  expect(within(hc).getByRole('button', { name: 'Replace' })).toBeTruthy()
  expect(item('telegram_bot_token').textContent).not.toContain('The service can')
})

test('storing the Telegram token takes the PIN, and the value leaves the page once it is sent', async () => {
  await open('paper')
  fireEvent.click(within(item('telegram_bot_token')).getByRole('button', { name: 'Store' }))
  const f = form(/^Store the Telegram bot token$/)
  const value = within(f).getByLabelText('The Telegram bot token') as HTMLInputElement
  // Dots on the screen, and nothing the browser should remember.
  expect(value.type).toBe('password')
  expect(value.autocomplete).toBe('off')
  const store = within(f).getByRole('button', { name: 'Store it' }) as HTMLButtonElement
  expect(store.disabled).toBe(true)
  fill(f, /^The Telegram bot token$/, TOKEN)
  expect(store.disabled).toBe(true)
  fill(f, /^Your PIN$/, PIN)
  expect(store.disabled).toBe(false)
  fireEvent.click(store)
  expect((await within(item('telegram_bot_token')).findByRole('status')).textContent).toBe(
    'Stored. The Telegram bot token is never shown again; you can replace or remove it.',
  )
  expect(secretChanges).toEqual([{ method: 'PUT', name: 'telegram_bot_token', body: { value: TOKEN, pin: PIN } }])
  expect(item('telegram_bot_token').textContent).toContain(`Stored 2026-11-29 15:00:00`)
  expect(STORED_AT).toBe('2026-11-29T15:00:00.000Z')
  expect(screen.queryByRole('form', { name: /Telegram/ })).toBeNull()
  expect(document.body.innerHTML).not.toContain(TOKEN)
  expect(document.body.innerHTML).not.toContain(PIN)
  // Replacing it starts from an empty box.
  fireEvent.click(within(item('telegram_bot_token')).getByRole('button', { name: 'Replace' }))
  const again = form(/^Replace the Telegram bot token$/)
  expect((within(again).getByLabelText('The new Telegram bot token') as HTMLInputElement).value).toBe('')
  expect((within(again).getByLabelText('Your PIN') as HTMLInputElement).value).toBe('')
})

test('a wrong PIN says so, clears the PIN and keeps the form open', async () => {
  await open()
  fireEvent.click(within(item('healthchecks_ping_url')).getByRole('button', { name: 'Store' }))
  const f = form(/^Store the healthchecks\.io ping URL$/)
  fill(f, /ping URL$/, 'https://hc-ping.com/abc')
  fill(f, /^Your PIN$/, '000000')
  fireEvent.click(within(f).getByRole('button', { name: 'Store it' }))
  expect((await within(item('healthchecks_ping_url')).findByRole('alert')).textContent).toBe(
    'Wrong PIN. Five wrong PINs in a row lock PIN actions for 15 minutes.',
  )
  expect((within(f).getByLabelText('Your PIN') as HTMLInputElement).value).toBe('')
  expect(item('healthchecks_ping_url').textContent).toContain('Not stored')
  await waitFor(() => expect(document.activeElement).toBe(within(f).getByLabelText('Your PIN')))
})

test('a value the service refuses is marked, with its reason', async () => {
  server.use(
    http.put(`${BASE}/api/v1/secrets/:name`, () =>
      Response.json(
        {
          type: 'about:blank',
          title: 'Invalid request',
          status: 422,
          code: 'VALIDATION',
          detail: "That isn't a bot token. BotFather's look like 123456789:AA… with 30 or more characters after the colon.",
          fields: ['value'],
        },
        { status: 422 },
      ),
    ),
  )
  await open()
  fireEvent.click(within(item('telegram_bot_token')).getByRole('button', { name: 'Store' }))
  const f = form(/^Store the Telegram bot token$/)
  fill(f, /^The Telegram bot token$/, 'not-a-token')
  fill(f, /^Your PIN$/, PIN)
  fireEvent.click(within(f).getByRole('button', { name: 'Store it' }))
  const value = within(f).getByLabelText(/^The Telegram bot token/) as HTMLInputElement
  await waitFor(() => expect(value.getAttribute('aria-invalid')).toBe('true'))
  expect(document.getElementById(value.getAttribute('aria-describedby')!)!.textContent).toMatch(/^That isn't a bot token\./)
  expect(within(item('telegram_bot_token')).queryByRole('alert')).toBeNull()
  // Typing again takes the mark off.
  fill(f, /^The Telegram bot token/, TOKEN)
  expect(value.getAttribute('aria-invalid')).toBe('false')
})

test('removing a secret asks first, takes the PIN and says what stops working', async () => {
  storedSecret('telegram_bot_token', '2026-11-28T10:00:00.000Z')
  await open('live')
  fireEvent.click(within(item('telegram_bot_token')).getByRole('button', { name: 'Remove' }))
  const f = form(/^Remove the Telegram bot token$/)
  expect(f.textContent).toContain('Remove the Telegram bot token? Alerts stay on the dashboard, and /status and /halt stop answering.')
  const yes = within(f).getByRole('button', { name: 'Yes, remove it' }) as HTMLButtonElement
  expect(yes.disabled).toBe(true)
  fill(f, /^Your PIN$/, PIN)
  fireEvent.click(yes)
  expect((await within(item('telegram_bot_token')).findByRole('status')).textContent).toBe('Removed the Telegram bot token.')
  expect(secretChanges).toEqual([{ method: 'DELETE', name: 'telegram_bot_token', body: { pin: PIN } }])
  expect(item('telegram_bot_token').textContent).toContain('Not stored')
})

test('going back sends nothing', async () => {
  storedSecret('telegram_bot_token', '2026-11-28T10:00:00.000Z')
  await open()
  fireEvent.click(within(item('telegram_bot_token')).getByRole('button', { name: 'Remove' }))
  fill(form(/^Remove the Telegram bot token$/), /^Your PIN$/, PIN)
  fireEvent.click(screen.getByRole('button', { name: 'Go back' }))
  expect(screen.queryByRole('form', { name: /Telegram/ })).toBeNull()
  fireEvent.click(within(item('telegram_bot_token')).getByRole('button', { name: 'Replace' }))
  fill(form(/^Replace the Telegram bot token$/), /^The new Telegram bot token$/, TOKEN)
  fireEvent.click(screen.getByRole('button', { name: 'Cancel' }))
  expect(screen.queryByRole('form', { name: /Telegram/ })).toBeNull()
  expect(secretChanges).toEqual([])
  expect(document.body.innerHTML).not.toContain(TOKEN)
})

test('a secret already removed elsewhere says so', async () => {
  storedSecret('anthropic_api_key', '2026-11-28T10:00:00.000Z')
  await open()
  storedSecret('anthropic_api_key', null)
  fireEvent.click(within(item('anthropic_api_key')).getByRole('button', { name: 'Remove' }))
  fill(form(/^Remove the Anthropic API key$/), /^Your PIN$/, PIN)
  fireEvent.click(screen.getByRole('button', { name: 'Yes, remove it' }))
  expect((await within(item('anthropic_api_key')).findByRole('alert')).textContent).toBe('The Anthropic API key was already removed.')
  await waitFor(() => expect(item('anthropic_api_key').textContent).toContain('Not stored'))
})

test('PIN actions locked: it says until when', async () => {
  server.use(
    http.put(`${BASE}/api/v1/secrets/:name`, () => problem(423, 'PIN_LOCKED', 'PIN actions are locked', 'Locked until 2026-11-29T15:15:00Z')),
  )
  await open()
  fireEvent.click(within(item('telegram_bot_token')).getByRole('button', { name: 'Store' }))
  const f = form(/^Store the Telegram bot token$/)
  fill(f, /^The Telegram bot token$/, TOKEN)
  fill(f, /^Your PIN$/, PIN)
  fireEvent.click(within(f).getByRole('button', { name: 'Store it' }))
  expect((await within(item('telegram_bot_token')).findByRole('alert')).textContent).toBe(
    'PIN actions are locked until 2026-11-29 15:15:00 after 5 wrong PINs.',
  )
})

test('with no secrets file, the page says nothing can be stored and offers nothing', async () => {
  secretsAvailable(false)
  await open()
  expect(screen.getByRole('note').textContent).toBe('This service has no secrets file, so nothing can be stored.')
  expect(within(screen.getByTestId('secrets')).queryAllByRole('button')).toEqual([])
})

test('the limits above work as before, beside the secrets', async () => {
  await open('paper')
  expect(screen.getByRole('heading', { level: 3 }).textContent).toBe('Paper main')
  expect(screen.getAllByRole('form')).toHaveLength(1)
})
