import { defineConfig } from 'vitest/config'
import react from '@vitejs/plugin-react'

// The build goes to dist/, which the release script copies to C:\Program Files\Trading\ui\ (Doc 14).
export default defineConfig({
  plugins: [react()],
  build: { outDir: 'dist', emptyOutDir: true },
  test: { environment: 'node', include: ['src/**/*.test.ts'] },
})
