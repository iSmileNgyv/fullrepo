import { defineConfig } from '@playwright/test'

const baseline = process.env.FULLREPO_BASELINE_WEB
const built = process.env.FULLREPO_TEST_PRODUCTION === '1'

export default defineConfig({
  testDir: './tests',
  outputDir: 'test-results',
  workers: 2,
  use: { baseURL: 'http://127.0.0.1:5173', browserName: 'chromium' },
  webServer: [
    { command: 'node tests/fixture.mjs', url: 'http://127.0.0.1:4190/healthz' },
    {
      command: built ? 'npm run start' : 'npm run dev -- --hostname 127.0.0.1',
      env: { PORT: '5173', HOSTNAME: '127.0.0.1', FULLREPO_SERVER: 'http://127.0.0.1:4190', NEXT_TELEMETRY_DISABLED: '1' },
      url: 'http://127.0.0.1:5173/login',
      timeout: 120_000,
    },
    ...(baseline ? [{
      command: './node_modules/.bin/vite --host 127.0.0.1 --port 5175 --strictPort',
      cwd: baseline,
      env: { FULLREPO_SERVER: 'http://127.0.0.1:4190' },
      url: 'http://127.0.0.1:5175/login',
    }] : []),
  ],
})
