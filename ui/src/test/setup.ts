// Every component test: the stand-in tradingd listens, unmocked requests fail the test, and each test starts with
// nobody signed in and a clean page.
import { afterAll, afterEach, beforeAll } from 'vitest'
import { cleanup } from '@testing-library/react'
import { resetAlerts } from './alerts'
import { resetArming } from './arming'
import { resetBacktests } from './backtests'
import { resetCalibration } from './calibration'
import { resetFixtures } from './fixtures'
import { resetHalts } from './halts'
import { resetHolds } from './holds'
import { resetActivity } from './activity'
import { resetPromotions } from './promotions'
import { resetReconciliation } from './reconciliation'
import { server } from './server'
import { resetSimulator } from './simulator'
import { resetStocks } from './stocks'

beforeAll(() => server.listen({ onUnhandledFrame: 'error' }))
afterEach(() => {
  cleanup()
  server.resetHandlers()
  resetFixtures()
  resetStocks()
  resetAlerts()
  resetHalts()
  resetArming()
  resetPromotions()
  resetBacktests()
  resetCalibration()
  resetReconciliation()
  resetHolds()
  resetActivity()
  resetSimulator()
})
afterAll(() => server.close())
