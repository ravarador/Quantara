// The one MSW server of a test file; tests add their own answers with server.use(...).
import { setupServer } from 'msw/node'
import { alertHandlers } from './alerts'
import { armingHandlers } from './arming'
import { backtestHandlers } from './backtests'
import { calibrationHandlers } from './calibration'
import { handlers } from './fixtures'
import { haltHandlers } from './halts'
import { holdHandlers } from './holds'
import { activityHandlers } from './activity'
import { journalHandlers } from './journal'
import { promotionHandlers } from './promotions'
import { reconciliationHandlers } from './reconciliation'
import { simulatorHandlers } from './simulator'
import { stockHandlers } from './stocks'

export const server = setupServer(...handlers, ...journalHandlers, ...stockHandlers, ...alertHandlers, ...haltHandlers, ...armingHandlers, ...promotionHandlers, ...backtestHandlers, ...calibrationHandlers, ...reconciliationHandlers, ...holdHandlers, ...activityHandlers, ...simulatorHandlers)
