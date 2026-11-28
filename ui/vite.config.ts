import { defineConfig } from 'vitest/config'
import react from '@vitejs/plugin-react'

// The build goes to dist/, which the release script copies to C:\Program Files\Trading\ui\ (Doc 14).
// The component tests run in jsdom at the service's own address, so the client's same-origin requests go where MSW
// listens. The browser tests in e2e/ are Playwright's, not Vitest's.
export default defineConfig({
  plugins: [react()],
  build: { outDir: 'dist', emptyOutDir: true },
  test: {
    environment: 'jsdom',
    environmentOptions: { jsdom: { url: 'http://127.0.0.1:8740/' } },
    include: ['src/**/*.test.{ts,tsx}'],
    setupFiles: ['src/test/setup.ts'],
    // The same clock on every PC, so times on the pages read the same in the tests.
    env: { TZ: 'UTC' },
  },
})
