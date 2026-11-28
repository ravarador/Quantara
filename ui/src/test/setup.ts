// Every component test: the stand-in tradingd listens, unmocked requests fail the test, and each test starts with
// nobody signed in and a clean page.
import { afterAll, afterEach, beforeAll } from 'vitest'
import { cleanup } from '@testing-library/react'
import { resetFixtures } from './fixtures'
import { server } from './server'

beforeAll(() => server.listen({ onUnhandledFrame: 'error' }))
afterEach(() => {
  cleanup()
  server.resetHandlers()
  resetFixtures()
})
afterAll(() => server.close())
