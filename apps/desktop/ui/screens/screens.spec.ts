import { mkdirSync } from 'node:fs';
import { resolve } from 'node:path';
import { expect, test, type Page } from '@playwright/test';

// The visual check: one PNG per state, colour scheme and window size, for a person to read.
// Not a regression test; it only fails on a page error, a console error or a missing control.
// By default it shoots the main pages in light at 1100 wide, and the Dashboard at 800 too;
// CK_SCREENS_ALL=1 shoots every state below in light and dark at both sizes.
const OUT = resolve(process.env.CK_SCREENS_DIR ?? 'test-results/screens');
mkdirSync(OUT, { recursive: true });
const ALL = process.env.CK_SCREENS_ALL === '1';

const SCHEMES = ['light', 'dark'] as const;
const SIZES = [
  { name: '1100', width: 1100, height: 720 },
  { name: '800', width: 800, height: 560 },
] as const;

// A long site directory, to see how rows wrap or truncate.
const LONG_ROOT = '/home/you/code/clients/acme-corporation/projects/customer-portal-v2';
const LONG_SITE = 'customer-portal-v2';

/** Every runtime installed, so the Database, Mail and Dashboard shortcuts have content. */
const ALL_INSTALLED = '?mock-installed=all';

async function dismissToasts(page: Page) {
  const region = page.getByRole('region', { name: 'Notifications' });
  while ((await region.getByRole('button', { name: 'Dismiss' }).count()) > 0) {
    await region.getByRole('button', { name: 'Dismiss' }).first().click();
  }
}

/** Starts every service from the sidebar's engine switch; `query` holds the mock's switches. */
async function startEngine(page: Page, query = '') {
  await page.goto(`/${query}#/dashboard`);
  const engine = page.getByRole('switch', { name: /CK Dev engine/ });
  await engine.click();
  await expect(engine).toBeChecked();
}

/** A site whose folder leads outside itself through a link, kept on every page load. */
const LINKS_OUTSIDE = `?mock-folder-missing=${LONG_SITE}&mock-folder-reason=links_outside`;

/**
 * Runs the Add site flow on a long folder path and waits for its Open button. `query` holds the
 * mock's switches; every `goto` keeps it, because a new query string reloads the in-memory mock.
 * With no site yet, Sites shows the form without opening the picker, so the typed path stays.
 */
async function runAddSite(page: Page, query = '') {
  await page.goto(`/${query}#/sites`);
  const form = page.getByRole('region', { name: 'Add a site' });
  await form.getByRole('textbox', { name: /^Site directory/ }).fill(LONG_ROOT);
  await expect(form.getByLabel('Name')).toHaveValue(LONG_SITE);
  await form.getByRole('button', { name: 'Add site', exact: true }).click();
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

/** The PHP page on line 8.5 and one of its tabs, with the engine running. */
function phpTab(tab: string, ready: (page: Page) => Promise<void>) {
  return async (page: Page) => {
    await startEngine(page);
    await page.goto(`/#/php/8.5?tab=${tab}`);
    const line = page.getByRole('region', { name: 'PHP 8.5', exact: true });
    await expect(line.getByRole('tab', { selected: true })).toBeVisible();
    await ready(page);
  };
}

/** The Runtimes dialog of `slot` on one tab, with the engine running. */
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

interface State {
  name: string;
  /** A second shot scrolled to the bottom. */
  scrolled?: boolean;
  /** Shot by default (light, 1100 wide); `wide` also at 800. Every state runs with CK_SCREENS_ALL. */
  main?: 'wide' | true;
  setup: (page: Page) => Promise<void>;
}

const STATES: State[] = [
  {
    // Attention (two runtime updates), Sites, Services and the shortcuts.
    name: 'dashboard',
    main: 'wide',
    setup: async (page) => {
      await startEngine(page, ALL_INSTALLED);
      await dismissToasts(page);
      await expect(page.getByRole('region', { name: 'Attention' })).toBeVisible();
      await expect(page.getByRole('region', { name: 'Shortcuts' })).toBeVisible();
    },
  },
  {
    name: 'dashboard-first-run',
    setup: async (page) => {
      await page.goto('/#/dashboard');
      await expect(page.getByRole('heading', { level: 1, name: 'Dashboard' })).toBeVisible();
      await expect(page.getByText('Loading…')).toHaveCount(0);
    },
  },
  {
    name: 'dashboard-focus',
    setup: async (page) => {
      await startEngine(page);
      await dismissToasts(page);
      // Keyboard focus on the first Services row, to see the row link's focus ring.
      await page
        .getByRole('region', { name: 'Services', exact: true })
        .getByRole('link')
        .first()
        .focus();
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
    // The picker's folder.
    name: 'add-site-form',
    scrolled: true,
    setup: async (page) => {
      await page.goto('/#/sites?add');
      const form = page.getByRole('region', { name: 'Add a site' });
      await expect(form.getByRole('textbox', { name: /^Site directory/ })).toHaveValue(
        '/mock-home/code/myapp',
      );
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
  { name: 'sites', main: true, scrolled: true, setup: (page) => addSite(page) },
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
    // Overview, Directories and SSL on one page.
    name: 'site-overview',
    scrolled: true,
    setup: siteTab('overview', async (page) => {
      await expect(page.getByRole('region', { name: 'Site', exact: true })).toBeVisible();
      await expect(page.getByRole('region', { name: 'SSL' })).toContainText('Trusted');
    }),
  },
  {
    name: 'site-rewrite',
    scrolled: true,
    setup: siteTab('rewrite', async (page) => {
      await expect(page.getByRole('textbox', { name: 'Rules' })).toHaveValue(/location/);
    }),
  },
  {
    name: 'site-startup',
    main: true,
    scrolled: true,
    setup: siteTab(
      'startup',
      async (page) => {
        await expect(page.getByRole('textbox', { name: /^Script/ })).toHaveValue(/ssh/);
        await expect(page.getByRole('region', { name: 'Command', exact: true })).toBeVisible();
      },
      `?mock-startup=${LONG_SITE}`,
    ),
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
    name: 'php-versions',
    main: true,
    setup: async (page) => {
      await page.goto('/#/php');
      await expect(page.getByRole('region', { name: 'Versions' })).toBeVisible();
    },
  },
  {
    // The majors, one installed row each way, and the note about another manager.
    name: 'node',
    main: true,
    setup: async (page) => {
      await page.goto('/?mock-node-manager=nvm#/node');
      await expect(page.getByRole('region', { name: 'Versions' })).toBeVisible();
    },
  },
  {
    name: 'php-settings',
    main: true,
    setup: phpTab('settings', async (page) => {
      await expect(page.getByRole('form', { name: 'PHP 8.5 settings' })).toBeVisible();
    }),
  },
  {
    // Two problems typed in, scrolled down to the directives, Save and its note.
    name: 'php-settings-invalid',
    setup: phpTab('settings', async (page) => {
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
    name: 'php-settings-saved',
    setup: phpTab('settings', async (page) => {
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
    name: 'php-fpm',
    setup: phpTab('fpm', async (page) => {
      await expect(page.getByRole('form', { name: 'PHP 8.5 FPM' })).toBeVisible();
    }),
  },
  {
    name: 'php-extensions',
    setup: phpTab('extensions', async (page) => {
      await expect(page.getByRole('switch', { name: 'gmp' })).toBeVisible();
    }),
  },
  {
    name: 'php-config',
    setup: phpTab('config', async (page) => {
      await expect(page.getByRole('region', { name: 'PHP 8.5', exact: true })).toContainText(
        'date.timezone',
      );
    }),
  },
  {
    name: 'php-about',
    setup: phpTab('about', async (page) => {
      await expect(
        page
          .getByRole('region', { name: 'PHP 8.5', exact: true })
          .getByRole('button', { name: 'Uninstall' }),
      ).toBeVisible();
    }),
  },
  {
    name: 'database',
    main: true,
    setup: async (page) => {
      await startEngine(page, ALL_INSTALLED);
      await dismissToasts(page);
      await page.goto(`/${ALL_INSTALLED}#/database`);
      await expect(page.getByRole('button', { name: 'Settings for MySQL' })).toBeVisible();
      await expect(
        page
          .getByRole('region', { name: 'Tools', exact: true })
          .getByRole('button', { name: 'Open for PostgreSQL' }),
      ).toBeVisible();
    },
  },
  {
    // The password form and the .env lines, with the tabs below.
    name: 'database-postgresql',
    main: true,
    scrolled: true,
    setup: async (page) => {
      await startEngine(page, ALL_INSTALLED);
      await dismissToasts(page);
      await page.goto(`/${ALL_INSTALLED}#/database/postgresql`);
      const card = page.getByRole('region', { name: 'PostgreSQL', exact: true });
      await expect(card).toContainText('DB_CONNECTION=pgsql');
      await expect(card.getByRole('form', { name: 'PostgreSQL password' })).toBeVisible();
    },
  },
  {
    name: 'database-empty',
    setup: async (page) => {
      await page.goto('/#/database/mysql');
      await expect(page.getByText('MySQL is not installed')).toBeVisible();
    },
  },
  {
    name: 'database-mysql-settings',
    setup: async (page) => {
      await page.goto(`/${ALL_INSTALLED}#/database/mysql?tab=settings`);
      await expect(
        page.getByRole('form', { name: 'MySQL settings' }).getByRole('textbox', { name: /^Port/ }),
      ).toHaveValue(/^\d+$/);
    },
  },
  {
    name: 'database-mysql-password',
    main: true,
    scrolled: true,
    setup: async (page) => {
      await startEngine(page, ALL_INSTALLED);
      await dismissToasts(page);
      await page.goto(`/${ALL_INSTALLED}#/database/mysql?tab=password`);
      await expect(page.getByRole('form', { name: 'MySQL password' })).toBeVisible();
    },
  },
  {
    name: 'mail',
    main: true,
    scrolled: true,
    setup: async (page) => {
      await page.goto(`/${ALL_INSTALLED}#/mail`);
      const mailpit = page.getByRole('region', { name: 'Mailpit', exact: true });
      await mailpit.getByRole('button', { name: 'Start', exact: true }).click();
      await expect(page.getByRole('status').filter({ hasText: 'Mailpit started.' })).toBeVisible();
      await dismissToasts(page);
    },
  },
  {
    name: 'runtimes',
    scrolled: true,
    setup: async (page) => {
      await page.goto('/#/runtimes');
      await expect(page.getByRole('region', { name: 'Installed runtimes' })).toContainText('Nginx');
      await expect(page.getByRole('region', { name: 'Available runtimes' })).toContainText(
        'Composer',
      );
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
    name: 'runtime-nginx-settings',
    setup: runtimeTab('nginx', 'Nginx', 'settings', async (page) => {
      await expect(page.getByRole('form', { name: 'Nginx settings' })).toBeVisible();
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
    name: 'update-notes',
    setup: async (page) => {
      await page.goto('/#/php');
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
      await page.getByRole('button', { name: 'Update (build 2)' }).click();
      await expect(page.getByRole('dialog', { name: 'Update (build 2)?' })).toContainText(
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
    // The commands on by default, with composer left alone and another php first on PATH.
    name: 'settings-commands',
    setup: async (page) => {
      await page.goto(
        '/?mock-installed=all&mock-command-foreign=composer&mock-command-first=php#/settings',
      );
      const card = page.getByRole('region', { name: 'Command line' });
      await expect(card.getByRole('switch', { name: 'Terminal commands' })).toBeChecked();
      await expect(card).toContainText('composer: your own file is there, left alone');
      await expect(card).toContainText('Another php comes first in your terminal: /usr/bin/php');
    },
  },
  {
    // The commands' folder is not on PATH yet.
    name: 'settings-commands-off-path',
    setup: async (page) => {
      await page.goto('/?mock-command-off-path=1#/settings');
      const card = page.getByRole('region', { name: 'Command line' });
      await expect(card).toContainText('Not found in a terminal yet?');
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
    // The update offer with its notes, before Update.
    name: 'about',
    main: true,
    scrolled: true,
    setup: async (page) => {
      await page.goto('/?mock-app-update=available#/about');
      const update = page.getByRole('region', { name: 'App update', exact: true });
      await expect(update).toContainText('CK Dev 0.2.0 is available');
      await expect(update.getByRole('region', { name: 'Release notes' })).toBeVisible();
    },
  },
  {
    name: 'about-up-to-date',
    setup: async (page) => {
      await page.goto('/#/about');
      await expect(page.getByRole('region', { name: 'App update', exact: true })).toContainText(
        /CK Dev 0\.0\.0-mock is the latest version · checked \d\d:\d\d/,
      );
    },
  },
  {
    name: 'about-downloading',
    setup: async (page) => {
      await page.goto('/?mock-app-update=downloading#/about');
      await expect(page.getByRole('region', { name: 'App update', exact: true })).toContainText(
        'Downloading CK Dev 0.2.0',
      );
    },
  },
  {
    name: 'about-failed',
    setup: async (page) => {
      await page.goto('/?mock-app-update=failed#/about');
      const update = page.getByRole('region', { name: 'App update', exact: true });
      await expect(update).toContainText('CK Dev 0.2.0 was not installed');
      await expect(update.getByRole('button', { name: 'Try again' })).toBeVisible();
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
      await page.goto('/#/runtimes/nginx?tab=service');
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

/** The schemes and sizes `state` is shot in. */
function shotsOf(state: State) {
  if (ALL) return SCHEMES.flatMap((scheme) => SIZES.map((size) => ({ scheme, size })));
  if (!state.main) return [];
  const sizes = state.main === 'wide' ? SIZES : SIZES.slice(0, 1);
  return sizes.map((size) => ({ scheme: SCHEMES[0], size }));
}

for (const state of STATES) {
  for (const { scheme, size } of shotsOf(state)) {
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
