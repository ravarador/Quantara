// The one MSW server of a test file; tests add their own answers with server.use(...).
import { setupServer } from 'msw/node'
import { handlers } from './fixtures'

export const server = setupServer(...handlers)
