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

// A long site directory, to see how rows wrap or truncate.
const LONG_ROOT = '/home/you/code/clients/acme-corporation/projects/customer-portal-v2';
const LONG_SITE = 'customer-portal-v2';

async function dismissToasts(page: Page) {
  const region = page.getByRole('region', { name: 'Notifications' });
  while ((await region.getByRole('button', { name: 'Dismiss' }).count()) > 0) {
    await region.getByRole('button', { name: 'Dismiss' }).first().click();
  }
}

async function startEngine(page: Page) {
  await page.goto('/#/dashboard');
  await page.getByRole('switch', { name: /CK Dev engine/ }).click();
  await expect(page.getByText('Port 8900')).toBeVisible();
}

/** A site whose folder leads outside itself through a link, kept on every page load. */
const LINKS_OUTSIDE = `?mock-folder-missing=${LONG_SITE}&mock-folder-reason=links_outside`;

/**
 * Runs the Add site flow on a long folder path and waits for its Open button. `query` holds the
 * mock's switches; every `goto` keeps it, because a new query string reloads the in-memory mock.
 */
async function runAddSite(page: Page, query = '') {
  await page.goto(`/${query}#/sites?add`);
  const form = page.getByRole('region', { name: 'Add a site' });
  await form.getByRole('textbox', { name: /^Site directory/ }).fill(LONG_ROOT);
  await expect(form.getByLabel('Name')).toHaveValue(LONG_SITE);
  await form.getByRole('button', { name: 'Add site' }).click();
  await expect(
    page
      .getByRole('region', { name: 'Add site progress' })
      .getByRole('button', { name: `Open ${LONG_SITE}.test` }),
  ).toBeVisible();
}

async function addSite(page: Page, query = '') {
  await runAddSite(page, query);
  await page.getByRole('button', { name: 'Done' }).click();
  await expect(page.getByRole('region', { name: 'Your sites' })).toContainText(`${LONG_SITE}.test`);
  await dismissToasts(page);
}

/** A site's details on one tab, after adding it. */
function siteTab(tab: string, ready: (page: Page) => Promise<void>, query = '') {
  return async (page: Page) => {
    await addSite(page, query);
    await page.goto(`/${query}#/sites/${LONG_SITE}?tab=${tab}`);
    await expect(page.getByRole('heading', { level: 1, name: `${LONG_SITE}.test` })).toBeVisible();
    await ready(page);
  };
}

/** The runtime dialog of `slot` on one tab, with the engine running. */
function runtimeTab(
  slot: string,
  title: string,
  tab: string,
  ready: (page: Page) => Promise<void>,
) {
  return async (page: Page) => {
    await startEngine(page);
    await page.goto(`/#/runtimes/${slot}?tab=${tab}`);
    const dialog = page.getByRole('dialog', { name: title });
    await expect(dialog.getByRole('tab', { selected: true })).toBeVisible();
    await ready(page);
  };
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
    name: 'add-site-form',
    scrolled: true,
    setup: async (page) => {
      await page.goto('/#/sites?add');
      const form = page.getByRole('region', { name: 'Add a site' });
      await form.getByRole('textbox', { name: /^Site directory/ }).fill(LONG_ROOT);
      await form.getByRole('textbox', { name: /^Site directory/ }).blur();
      await expect(form.getByLabel('Running directory')).toHaveValue('public');
    },
  },
  {
    name: 'add-site-flow',
    setup: async (page) => {
      await runAddSite(page);
      await dismissToasts(page);
    },
  },
  { name: 'sites-one', scrolled: true, setup: (page) => addSite(page) },
  {
    name: 'sites-folder-links-outside',
    setup: async (page) => {
      await addSite(page, LINKS_OUTSIDE);
      await expect(page.getByRole('region', { name: 'Your sites' })).toContainText(
        'Folder links outside itself',
      );
    },
  },
  {
    name: 'site-folder-links-outside',
    setup: siteTab(
      'overview',
      async (page) => {
        await expect(page.getByText('Folder links outside itself')).toBeVisible();
      },
      LINKS_OUTSIDE,
    ),
  },
  {
    name: 'site-overview',
    scrolled: true,
    setup: siteTab('overview', async (page) => {
      await expect(page.getByRole('region', { name: 'Site' })).toBeVisible();
    }),
  },
  {
    name: 'site-directories',
    setup: siteTab('directories', async (page) => {
      await expect(page.getByRole('region', { name: 'Directories' })).toBeVisible();
    }),
  },
  {
    name: 'site-ssl',
    setup: siteTab('ssl', async (page) => {
      await expect(page.getByRole('region', { name: 'SSL' })).toContainText('Trusted');
    }),
  },
  {
    name: 'site-logs',
    setup: siteTab('logs', async (page) => {
      await expect(page.getByRole('log', { name: `${LONG_SITE}.test requests` })).toContainText(
        'GET',
      );
    }),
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
      await expect(
        page.getByRole('region', { name: 'Runtimes' }).getByRole('listitem').filter({
          hasText: 'MySQL',
        }),
      ).toBeVisible();
    },
  },
  {
    name: 'runtime-service',
    setup: runtimeTab('nginx', 'Nginx', 'service', async (page) => {
      await expect(page.getByRole('dialog', { name: 'Nginx' })).toContainText('Running');
    }),
  },
  {
    name: 'runtime-logs',
    setup: runtimeTab('nginx', 'Nginx', 'logs', async (page) => {
      await expect(page.getByRole('log', { name: 'service:nginx log lines' })).toContainText(
        'start worker processes',
      );
    }),
  },
  {
    name: 'runtime-about',
    setup: runtimeTab('php-8-5', 'PHP 8.5', 'about', async (page) => {
      await expect(
        page.getByRole('dialog', { name: 'PHP 8.5' }).getByRole('button', { name: 'Uninstall' }),
      ).toBeVisible();
    }),
  },
  {
    name: 'runtime-php-settings',
    setup: runtimeTab('php-8-5', 'PHP 8.5', 'settings', async (page) => {
      await expect(page.getByRole('form', { name: 'PHP 8.5 settings' })).toBeVisible();
    }),
  },
  {
    // Two problems typed in, scrolled down to the directives, Save and its note.
    name: 'runtime-php-settings-invalid',
    setup: runtimeTab('php-8-5', 'PHP 8.5', 'settings', async (page) => {
      const form = page.getByRole('form', { name: 'PHP 8.5 settings' });
      await form.getByRole('textbox', { name: /^Max upload size/ }).fill('64');
      await form.getByRole('textbox', { name: /^Additional directives/ }).fill('[PHP]');
      await expect(form).toContainText('Must be at least the upload size (64 MB).');
      await form.getByRole('button', { name: 'Save' }).scrollIntoViewIfNeeded();
      await expect(form.getByRole('button', { name: 'Save' })).toBeDisabled();
    }),
  },
  {
    // A save against the mock: the form read again with the value kept, and Saved.
    name: 'runtime-php-settings-saved',
    setup: runtimeTab('php-8-5', 'PHP 8.5', 'settings', async (page) => {
      const form = page.getByRole('form', { name: 'PHP 8.5 settings' });
      await form.getByRole('textbox', { name: /^Memory limit/ }).fill('256');
      await form.getByRole('switch', { name: 'Display errors' }).click();
      await form.getByRole('button', { name: 'Save' }).click();
      await expect(form.getByRole('status').filter({ hasText: 'Saved.' })).toBeVisible();
      await expect(form.getByRole('textbox', { name: /^Memory limit/ })).toHaveValue('256');
      await expect(form.getByRole('button', { name: 'Save' })).toBeDisabled();
    }),
  },
  {
    // A save whose check failed after the restart: the previous settings are back, and Details
    // holds the service's last log lines.
    name: 'runtime-nginx-settings-rolled-back',
    setup: async (page) => {
      await page.goto('/?mock-settings-rollback=1#/runtimes/nginx?tab=settings');
      const form = page.getByRole('form', { name: 'Nginx settings' });
      await form.getByRole('textbox', { name: /^Keep-alive timeout/ }).fill('120');
      await form.getByRole('button', { name: 'Save' }).click();
      const alert = form.getByRole('alert');
      await expect(alert).toContainText('The settings were not kept');
      await alert.getByText('Details').click();
      await expect(alert).toContainText('Address already in use');
    },
  },
  {
    name: 'runtime-php-fpm',
    setup: runtimeTab('php-8-5', 'PHP 8.5', 'fpm', async (page) => {
      await expect(page.getByRole('form', { name: 'PHP 8.5 FPM' })).toBeVisible();
    }),
  },
  {
    name: 'runtime-php-extensions',
    setup: runtimeTab('php-8-5', 'PHP 8.5', 'extensions', async (page) => {
      await expect(page.getByRole('switch', { name: 'gmp' })).toBeVisible();
    }),
  },
  {
    name: 'runtime-php-config',
    setup: runtimeTab('php-8-5', 'PHP 8.5', 'config', async (page) => {
      await expect(page.getByRole('dialog', { name: 'PHP 8.5' })).toContainText('date.timezone');
    }),
  },
  {
    name: 'runtime-nginx-settings',
    setup: runtimeTab('nginx', 'Nginx', 'settings', async (page) => {
      await expect(page.getByRole('form', { name: 'Nginx settings' })).toBeVisible();
    }),
  },
  {
    // MySQL is not installed in the mock: install it from All first.
    name: 'runtime-mysql-settings',
    setup: async (page) => {
      await startEngine(page);
      await page.goto('/#/runtimes');
      await page.getByRole('radio', { name: /All/ }).click();
      const row = page
        .getByRole('region', { name: 'Runtimes' })
        .getByRole('listitem')
        .filter({ hasText: 'MySQL' });
      await row.getByRole('button', { name: 'Install' }).click();
      await expect(row.getByRole('link', { name: 'Settings' })).toBeVisible();
      await dismissToasts(page);
      await page.goto('/#/runtimes/mysql?tab=settings');
      await expect(
        page.getByRole('form', { name: 'MySQL settings' }).getByRole('textbox', { name: /^Port/ }),
      ).toHaveValue(/^\d+$/);
    },
  },
  {
    name: 'update-notes',
    setup: async (page) => {
      await page.goto('/#/runtimes');
      await page.getByRole('button', { name: 'Update to 8.5.14' }).click();
      await expect(
        page.getByRole('dialog', { name: 'Update to 8.5.14?' }).getByRole('heading', {
          name: '8.5.14',
          exact: true,
        }),
      ).toBeVisible();
    },
  },
  {
    name: 'update-no-notes',
    setup: async (page) => {
      await page.goto('/#/runtimes');
      await page.getByRole('button', { name: 'Update (rebuild 2)' }).click();
      await expect(page.getByRole('dialog', { name: 'Update (rebuild 2)?' })).toContainText(
        'No change notes for this update.',
      );
    },
  },
  {
    name: 'settings',
    scrolled: true,
    setup: async (page) => {
      await page.goto('/#/settings');
      await expect(page.getByRole('heading', { level: 1, name: 'Settings' })).toBeVisible();
      await expect(page.getByRole('region', { name: 'System integration' })).toContainText(
        /Ready|Needs repair/,
      );
    },
  },
  {
    // No site uses HTTPS, so the CA is not needed yet and the card reads Ready.
    name: 'settings-http-only',
    scrolled: true,
    setup: async (page) => {
      await page.goto('/?mock-http-only=1#/settings');
      const system = page.getByRole('region', { name: 'System integration' });
      await expect(system).toContainText('Ready');
      await expect(system).toContainText('no site uses HTTPS yet');
      await system.getByText('Details').click();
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
      await page.goto('/#/runtimes/nginx?tab=about');
      await page
        .getByRole('dialog', { name: 'Nginx' })
        .getByRole('button', { name: 'Uninstall' })
        .click();
      await expect(page.getByRole('dialog', { name: /^Uninstall Nginx/ })).toBeVisible();
    },
  },
  {
    name: 'toast',
    setup: async (page) => {
      await page.goto('/#/runtimes/nginx');
      await page
        .getByRole('dialog', { name: 'Nginx' })
        .getByRole('button', { name: 'Start', exact: true })
        .click();
      await page
        .getByRole('dialog', { name: 'Nginx' })
        .getByRole('button', { name: 'Close' })
        .click();
      await expect(page.getByRole('status').filter({ hasText: 'Nginx started.' })).toBeVisible();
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
