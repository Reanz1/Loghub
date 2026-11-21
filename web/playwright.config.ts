// Visual and accessibility checks against a running dev stack
// (`scripts/dev-stack.sh up`). Uses the cached Chromium 131 build that matches
// @playwright/test 1.49.1; no browser is downloaded.
import { homedir } from 'node:os';
import { join } from 'node:path';
import { defineConfig } from '@playwright/test';

export default defineConfig({
  testDir: 'tests',
  testMatch: '*.spec.ts',
  outputDir: 'test-results',
  fullyParallel: false,
  workers: 1,
  timeout: 60_000,
  reporter: [['list']],
  use: {
    baseURL: process.env.LOGHUB_URL ?? 'https://127.0.0.1:8443',
    ignoreHTTPSErrors: true,
    viewport: { width: 1440, height: 900 },
    deviceScaleFactor: 1,
    launchOptions: {
      executablePath: join(homedir(), '.cache/ms-playwright/chromium-1148/chrome-linux/chrome'),
    },
  },
});
