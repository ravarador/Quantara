// The browser tests (Doc 13; Stage 5, B41): the built dashboard and the API, served by crates/api/examples/e2e.rs,
// in a real browser. Here on Linux only "chromium" runs; on the Windows PC, check.ps1 runs "chrome" and "msedge".
import { defineConfig } from '@playwright/test'
import { randomBytes, randomInt } from 'node:crypto'

// A fresh test password and PIN for each run, never written to a file. The test workers and the server inherit
// them from this process.
process.env.TRADING_E2E_PASSWORD ??= `pw-${randomBytes(12).toString('hex')}`
process.env.TRADING_E2E_PIN ??= testPin()

/** Six random digits the PIN rules accept: not one digit repeated, and not a run such as 123456. */
function testPin(): string {
  for (;;) {
    const p = String(randomInt(100_000, 1_000_000))
    const steps = [...p].slice(1).map((c, i) => Number(c) - Number(p[i]))
    if (![0, 1, -1].some((d) => steps.every((s) => s === d))) return p
  }
}

// Requests to these names go to this PC, so a page can be "another site" without a real domain. The proxy is
// switched off so the test traffic never leaves the machine.
const args = ['--host-resolver-rules=MAP attacker.test 127.0.0.1, MAP rebind.test 127.0.0.1', '--no-proxy-server']

export default defineConfig({
  testDir: './e2e',
  // One server with one user and its sign-in limits: the tests take turns.
  workers: 1,
  fullyParallel: false,
  forbidOnly: true,
  reporter: [['list']],
  timeout: 30_000,
  use: { trace: 'off' },
  webServer: {
    // The dashboard as it is now, then the server. cargo builds the example the first time, which takes a while.
    command: 'npm run build --silent && cargo run -q -p api --example e2e',
    url: 'http://127.0.0.1:18760/log',
    timeout: 600_000,
    reuseExistingServer: false,
    stdout: 'pipe',
  },
  projects: [
    {
      name: 'chromium',
      use: { browserName: 'chromium', launchOptions: { args, executablePath: process.env.PW_CHROMIUM_PATH || undefined } },
    },
    { name: 'chrome', use: { browserName: 'chromium', channel: 'chrome', launchOptions: { args } } },
    { name: 'msedge', use: { browserName: 'chromium', channel: 'msedge', launchOptions: { args } } },
  ],
})
