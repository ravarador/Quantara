// Criterion 8's environment part (ENV-7): every page, signed in or not, shows which environment it belongs to,
// and every Live page carries the red banner.
import { describe, expect, test } from 'vitest'
import { fireEvent, screen, waitFor } from '@testing-library/react'
import { renderAt } from './test/render'
import { signedIn } from './test/fixtures'
import { ENV_LABEL, ENV_MEANING, ENVS } from './env'
import type { Env } from './api/types.gen'

/** Each page by its path after /{env}, and the heading that shows it has loaded. */
const PAGES: [string, RegExp][] = [
  ['', /overview$/],
  ['alerts', /^Alerts$/],
  ['journal', /journal$/],
  ['review', /review$/],
  ['promote', /^Promote/],
  ['backtest', /^Backtest/],
  ['health', /health$/],
  ['audit', /^Audit log$/],
  ['settings', /settings$/],
  ['no/such/page', /^No such page$/],
]

async function expectEnvironment(env: Env) {
  const badge = screen.getByTestId('env-badge')
  expect(badge.dataset.env).toBe(env)
  expect(badge.textContent).toContain(ENV_LABEL[env])
  expect(badge.textContent).toContain(ENV_MEANING[env])
  expect(badge.getAttribute('aria-label')).toBe(`Environment: ${env[0]!.toUpperCase()}${env.slice(1)}`)
  // The frame's colour comes from the environment too.
  expect(badge.closest('.shell')?.className).toContain(`shell-${env}`)
  if (env === 'live') expect(screen.getByTestId('live-banner').textContent).toMatch(/real money/i)
  else expect(screen.queryByTestId('live-banner')).toBeNull()
  // The tab's title names it as well, so a background tab can't be mistaken either.
  await waitFor(() => expect(document.title.startsWith(`${ENV_LABEL[env]} · `)).toBe(true))
}

describe.each(ENVS)('in %s', (env) => {
  test.each(PAGES)('the page /%s shows the environment once signed in', async (rest, heading) => {
    signedIn(true)
    renderAt(`/${env}/${rest}`)
    await screen.findByRole('heading', { level: 1, name: heading })
    await expectEnvironment(env)
  })

  test('the sign-in page shows the environment too', async () => {
    renderAt(`/${env}/health`)
    await screen.findByRole('form', { name: 'Sign in' })
    await expectEnvironment(env)
    expect(document.title).toBe(`${ENV_LABEL[env]} · Sign in · Trading`)
  })
})

test('the bare address opens Virtual, where nothing can reach IBKR', async () => {
  signedIn(true)
  const { router } = renderAt('/')
  await screen.findByRole('heading', { level: 1, name: 'Virtual overview' })
  expect(router.state.location.pathname).toBe('/virtual')
  await expectEnvironment('virtual')
})

test.each(['LIVE', 'Live', 'prod', 'virtual-x'])('the path /%s/health is no environment, so no page pretends to be one', async (text) => {
  signedIn(true)
  renderAt(`/${text}/health`)
  await screen.findByRole('heading', { level: 1, name: `There's no environment called “${text}”` })
  expect(screen.queryByTestId('env-badge')).toBeNull()
  expect(screen.queryByTestId('live-banner')).toBeNull()
  expect(screen.getAllByRole('link').map((a) => a.getAttribute('href'))).toEqual(['/virtual', '/paper', '/live'])
})

test('switching environment keeps the page and changes every mark', async () => {
  signedIn(true)
  const { router } = renderAt('/paper/health')
  await screen.findByRole('heading', { level: 1, name: 'Paper health' })
  const switcher = screen.getByRole('navigation', { name: 'Environment' })
  expect(switcher.querySelector('[aria-current="true"]')?.textContent).toBe('Paper')
  fireEvent.click(screen.getByRole('link', { name: 'Live' }))
  await screen.findByRole('heading', { level: 1, name: 'Live health' })
  expect(router.state.location.pathname).toBe('/live/health')
  await expectEnvironment('live')
  expect(switcher.querySelector('[aria-current="true"]')?.textContent).toBe('Live')
})

test('the menu links stay inside the environment', async () => {
  signedIn(true)
  renderAt('/live')
  await screen.findByRole('heading', { level: 1, name: 'Live overview' })
  const menu = screen.getByRole('navigation', { name: 'Pages' })
  expect([...menu.querySelectorAll('a')].map((a) => a.getAttribute('href'))).toEqual(['/live', '/live/alerts', '/live/stocks', '/live/scanner', '/live/journal', '/live/review', '/live/promote', '/live/backtest', '/live/calibration', '/live/reconciliation', '/live/health', '/live/audit', '/live/settings'])
})
