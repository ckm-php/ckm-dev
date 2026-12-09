import { defineConfig, devices } from '@playwright/test';

// The visual check (`pnpm screens`): shoots every main state in light and dark at two window
// sizes, for a person to read. Separate from `pnpm e2e`, which never runs ui/screens.
const baseURL = 'http://127.0.0.1:14201';

export default defineConfig({
  testDir: 'ui/screens',
  reporter: 'list',
  workers: 1,
  use: {
    baseURL,
    trace: 'retain-on-failure',
  },
  projects: [{ name: 'chromium', use: { ...devices['Desktop Chrome'] } }],
  webServer: {
    command: 'pnpm dev:ui-test',
    url: baseURL,
    reuseExistingServer: false,
  },
});
