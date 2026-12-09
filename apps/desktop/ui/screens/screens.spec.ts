import { mkdirSync } from 'node:fs';
import { resolve } from 'node:path';
import { expect, test, type Page } from '@playwright/test';

// The visual check: one PNG per state, colour scheme and window size, for a person to read.
// Not a regression test; it only fails on a page error, a console error or a missing control.
const OUT = resolve(process.env.CK_SCREENS_DIR ?? 'test-results/screens');
mkdirSync(OUT, { recursive: true });

const SCHEMES = ['light', 'dark'] as const;
const SIZES = [
  { name: '1100', width: 1100, height: 720 },
  { name: '800', width: 800, height: 560 },
] as const;

// A long project path, to see how rows wrap or truncate.
const LONG_ROOT = '/home/you/code/clients/acme-corporation/projects/customer-portal-v2/public';

async function dismissToasts(page: Page) {
  const region = page.getByRole('region', { name: 'Notifications' });
  while ((await region.getByRole('button', { name: 'Dismiss' }).count()) > 0) {
    await region.getByRole('button', { name: 'Dismiss' }).first().click();
  }
}

async function startEngine(page: Page) {
  await page.goto('/#/services');
  await page.getByRole('button', { name: 'Start all services' }).click();
  await expect(page.getByRole('region', { name: 'nginx' })).toContainText('Running');
}

/** Runs the Add site flow on a long folder path and waits for its Open button. */
async function runAddSite(page: Page) {
  await page.goto('/#/sites?add');
  const form = page.getByRole('region', { name: 'Add a site' });
  await form.getByLabel('Project folder').fill(LONG_ROOT);
  await expect(form.getByLabel('Name')).toHaveValue('customer-portal-v2');
  await form.getByRole('button', { name: 'Add site' }).click();
  await expect(
    page
      .getByRole('region', { name: 'Add site progress' })
      .getByRole('button', { name: 'Open customer-portal-v2.test' }),
  ).toBeVisible();
}

async function addSite(page: Page) {
  await runAddSite(page);
  await page.getByRole('button', { name: 'Done' }).click();
  await expect(page.getByRole('region', { name: 'Your sites' })).toContainText(
    'customer-portal-v2.test',
  );
  await dismissToasts(page);
}

/** Each state: how to reach it, and an optional second shot scrolled to the bottom. */
const STATES: { name: string; scrolled?: boolean; setup: (page: Page) => Promise<void> }[] = [
  {
    name: 'dashboard',
    setup: async (page) => {
      await page.goto('/#/dashboard');
      await expect(page.getByRole('heading', { level: 1, name: 'Dashboard' })).toBeVisible();
      await expect(page.getByText('Loading…')).toHaveCount(0);
    },
  },
  {
    name: 'dashboard-running',
    setup: async (page) => {
      await startEngine(page);
      await dismissToasts(page);
      await page
        .getByRole('navigation', { name: 'Main' })
        .getByRole('link', { name: 'Dashboard' })
        .click();
      await expect(page.getByText('Port 8900')).toBeVisible();
      // Keyboard focus on the Sites row, to see its focus ring.
      await page.getByRole('link', { name: /^Sites Projects/ }).focus();
      await page.keyboard.press('Shift+Tab');
      await page.keyboard.press('Tab');
    },
  },
  {
    name: 'sites-empty',
    scrolled: true,
    setup: async (page) => {
      await page.goto('/#/sites');
      await expect(page.getByRole('region', { name: 'Add a site' })).toBeVisible();
    },
  },
  {
    name: 'add-site-flow',
    setup: async (page) => {
      await runAddSite(page);
      await dismissToasts(page);
    },
  },
  { name: 'sites-one', scrolled: true, setup: addSite },
  {
    name: 'site-details',
    scrolled: true,
    setup: async (page) => {
      await addSite(page);
      await page.getByRole('link', { name: 'customer-portal-v2.test' }).click();
      await expect(
        page.getByRole('heading', { level: 1, name: 'customer-portal-v2.test' }),
      ).toBeVisible();
      await expect(page.getByRole('region', { name: 'Repair' })).toContainText('Trusted');
    },
  },
  {
    name: 'services',
    setup: async (page) => {
      await startEngine(page);
      await dismissToasts(page);
    },
  },
  {
    name: 'services-stopped',
    setup: async (page) => {
      await page.goto('/#/services');
      await expect(page.getByRole('button', { name: 'Start all services' })).toBeVisible();
    },
  },
  {
    name: 'runtimes-installed',
    setup: async (page) => {
      await page.goto('/#/runtimes');
      await expect(page.getByRole('radio', { name: /Installed/ })).toBeChecked();
    },
  },
  {
    name: 'runtimes-all',
    scrolled: true,
    setup: async (page) => {
      await page.goto('/#/runtimes');
      await page.getByRole('radio', { name: /All/ }).click();
      await expect(page.getByRole('region', { name: 'mysql' })).toBeVisible();
    },
  },
  {
    name: 'logs',
    setup: async (page) => {
      await page.goto('/#/logs');
      await expect(page.getByRole('heading', { level: 1, name: 'Logs' })).toBeVisible();
    },
  },
  {
    name: 'settings',
    scrolled: true,
    setup: async (page) => {
      await page.goto('/#/settings');
      await expect(page.getByRole('heading', { level: 1, name: 'Settings' })).toBeVisible();
    },
  },
  {
    name: 'banner-engine-updated',
    setup: async (page) => {
      await page.goto('/?mock-upgrade=engine#/dashboard');
      await expect(page.getByRole('button', { name: 'Restart the engine' })).toBeVisible();
    },
  },
  {
    name: 'banner-app-updated',
    setup: async (page) => {
      await page.goto('/?mock-upgrade=app#/dashboard');
      await expect(page.getByRole('button', { name: 'Reopen CK Dev' })).toBeVisible();
    },
  },
  {
    name: 'version-notice',
    setup: async (page) => {
      await page.goto('/?mock-app-update=1#/dashboard');
      await expect(page.getByText('CK Dev 0.2.0 is available')).toBeVisible();
    },
  },
  {
    name: 'dialog',
    setup: async (page) => {
      await page.goto('/#/runtimes');
      await page
        .getByRole('region', { name: 'nginx' })
        .getByRole('button', { name: 'Uninstall' })
        .click();
      await expect(page.getByRole('dialog', { name: /^Uninstall nginx/ })).toBeVisible();
    },
  },
  {
    name: 'toast',
    setup: async (page) => {
      await startEngine(page);
      await expect(page.getByRole('status').filter({ hasText: 'Services started.' })).toBeVisible();
    },
  },
];

for (const state of STATES) {
  for (const scheme of SCHEMES) {
    for (const size of SIZES) {
      const file = `${state.name}-${scheme}-${size.name}`;
      test(file, async ({ page }) => {
        const errors: string[] = [];
        page.on('pageerror', (error) => errors.push(`pageerror: ${error.message}`));
        page.on('console', (message) => {
          if (message.type() === 'error') errors.push(`console: ${message.text()}`);
        });
        // Matches the release build's `freezePrototype`.
        await page.addInitScript(() => Object.freeze(Object.prototype));
        await page.setViewportSize({ width: size.width, height: size.height });
        await page.emulateMedia({ colorScheme: scheme, reducedMotion: 'reduce' });

        await state.setup(page);
        await page.evaluate(() => document.fonts.ready.then(() => undefined));
        await page.locator('.app-content').evaluate((el) => el.scrollTo(0, 0));
        await page.screenshot({ path: resolve(OUT, `${file}.png`), animations: 'disabled' });
        if (state.scrolled) {
          await page.locator('.app-content').evaluate((el) => el.scrollTo(0, el.scrollHeight));
          await page.screenshot({
            path: resolve(OUT, `${file}-bottom.png`),
            animations: 'disabled',
          });
        }

        expect(errors).toEqual([]);
      });
    }
  }
}
