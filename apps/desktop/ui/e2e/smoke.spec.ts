import { expect, test } from '@playwright/test';

test('the shell shows the brand, the nav, the mock version and the mock label', async ({
  page,
}) => {
  await page.goto('/');

  const nav = page.getByRole('navigation', { name: 'Main' });
  for (const name of ['Dashboard', 'Sites', 'Services', 'Runtimes', 'Logs', 'Settings']) {
    await expect(nav.getByRole('link', { name })).toBeVisible();
  }
  await expect(page.getByText('Version 0.0.0-mock')).toBeVisible();
  await expect(page.getByText('Mock data')).toBeVisible();

  await nav.getByRole('link', { name: 'Runtimes' }).click();
  await expect(page.getByRole('heading', { level: 1, name: 'Runtimes' })).toBeVisible();
  await expect(nav.getByRole('link', { name: 'Runtimes' })).toHaveAttribute('aria-current', 'page');
});

test('Start all starts what the sites need, and a service stops after a confirmation', async ({
  page,
}) => {
  await page.goto('/#/services');

  await page.getByRole('button', { name: 'Start all services' }).click();
  const card = page.getByRole('region', { name: 'nginx' });
  await expect(card).toContainText('Running');

  await card.getByRole('button', { name: 'Stop' }).click();
  const dialog = page.getByRole('dialog', { name: 'Stop nginx?' });
  await dialog.getByRole('button', { name: 'Stop' }).click();
  await expect(dialog).toBeHidden();
  await expect(card).toContainText('Stopped');

  await card.getByRole('button', { name: 'Start' }).click();
  await expect(card).toContainText('Running');
});

test('a runtime installs from its row and uninstalls after a confirmation', async ({ page }) => {
  await page.goto('/#/runtimes');

  await page.getByRole('radio', { name: /All/ }).click();
  const row = page
    .getByRole('region', { name: 'mysql' })
    .getByRole('listitem')
    .filter({ hasText: '8.4.13.1-ck1' });
  await row.getByRole('button', { name: 'Install' }).click();
  await expect(row).toContainText('In use');
  // One version per slot: there is nothing to switch to.
  await expect(row.getByRole('button', { name: 'Use' })).toHaveCount(0);

  await row.getByRole('button', { name: 'Uninstall' }).click();
  const dialog = page.getByRole('dialog', { name: 'Uninstall mysql 8.4.13.1-ck1?' });
  await dialog.getByRole('button', { name: 'Uninstall' }).click();
  await expect(row.getByRole('button', { name: 'Install' })).toBeVisible();
});

test('an update shows as a sidebar badge and on the installed row, and clears', async ({
  page,
}) => {
  await page.goto('/#/runtimes');

  const runtimesLink = page
    .getByRole('navigation', { name: 'Main' })
    .getByRole('link', { name: /^Runtimes\W*1 update available$/ });
  await expect(runtimesLink).toBeVisible();

  // The default Installed filter shows the version in use, with the update on its row.
  await expect(page.getByRole('radio', { name: /Installed/ })).toBeChecked();
  const installed = page
    .getByRole('region', { name: 'nginx' })
    .getByRole('listitem')
    .filter({ hasText: '1.30.8-ck1' });
  await installed.getByRole('button', { name: 'Update to 1.30.8-ck2' }).click();

  await expect(
    page
      .getByRole('region', { name: 'nginx' })
      .getByRole('listitem')
      .filter({ has: page.getByText('1.30.8-ck2', { exact: true }) }),
  ).toContainText('In use');
  await expect(runtimesLink).toHaveCount(0);
  await expect(
    page
      .getByRole('navigation', { name: 'Main' })
      .getByRole('link', { name: 'Runtimes', exact: true }),
  ).toBeVisible();
});

test('an update replaces the version in use, leaving no older version to install', async ({
  page,
}) => {
  await page.goto('/#/runtimes');

  await page.getByRole('radio', { name: /All/ }).click();
  const nginx = page.getByRole('region', { name: 'nginx' });
  // By the exact version title: the older row's own Update button also names the newer version.
  const newer = nginx
    .getByRole('listitem')
    .filter({ has: page.getByText('1.30.8-ck2', { exact: true }) });
  const older = nginx.getByRole('listitem').filter({ hasText: '1.30.8-ck1' });
  await newer.getByRole('button', { name: 'Update' }).click();

  await expect(newer).toContainText('In use');
  await expect(older).not.toContainText('In use');
  // The slot is taken by a newer version, so the old one offers no action at all.
  await expect(older.getByRole('button')).toHaveCount(0);
  await expect(page.getByRole('status').filter({ hasText: 'Updates available' })).toHaveCount(0);
});

test('Add site takes a folder to a running site in one press', async ({ page }) => {
  await page.goto('/#/dashboard');
  await page.getByRole('button', { name: 'Add site' }).click();
  await expect(page).toHaveURL(/#\/sites\?add$/);

  const form = page.getByRole('region', { name: 'Add a site' });
  await form.getByRole('button', { name: 'Choose folder…' }).click();
  await expect(form.getByLabel('Project folder')).toHaveValue('/mock-home/code/myapp');
  await expect(form.getByLabel('Name')).toHaveValue('myapp');
  await form.getByLabel('Route all requests to index.php (Laravel, Symfony)').check();
  await form.getByRole('button', { name: 'Add site' }).click();

  const progress = page.getByRole('region', { name: 'Add site progress' });
  const steps = progress.getByRole('list', { name: 'Steps to add myapp.test' });
  await expect(steps.getByRole('listitem')).toHaveCount(4);
  await expect(steps.getByText(': Done')).toHaveCount(4);
  await expect(progress.getByRole('button', { name: 'Open myapp.test' })).toBeVisible();
  await expect(page.getByRole('switch', { name: /CK Dev engine/ })).toBeChecked();

  // The new site's row leads to its details.
  await page
    .getByRole('region', { name: 'Your sites' })
    .getByRole('link', { name: 'myapp.test' })
    .click();
  await expect(page.getByRole('heading', { level: 1, name: 'myapp.test' })).toBeVisible();
  await expect(page.getByText('All requests go to index.php.')).toBeVisible();
});

test('Logs shows the chosen log, and the search filters its lines', async ({ page }) => {
  await page.goto('/#/logs');
  await expect(page.getByRole('heading', { level: 1, name: 'Logs' })).toBeVisible();

  await page.getByLabel('Log', { exact: true }).selectOption('service:nginx');
  await expect(page).toHaveURL(/#\/logs\?source=service(:|%3A)nginx$/);
  const lines = page.getByRole('log', { name: 'nginx lines' });
  await expect(lines).toContainText('start worker processes');
  await expect(page.getByText('Showing 3 of 3 lines.')).toBeVisible();

  await page.getByLabel('Search this log').fill('conflicting');
  await expect(page.getByText('Showing 1 of 3 lines.')).toBeVisible();
  await expect(lines).toContainText('conflicting server name');
  await expect(lines).not.toContainText('start worker processes');

  await page.getByLabel('Search this log').fill('nothing like this');
  await expect(lines).toContainText('No lines match.');
});

test('Settings saves a switch, sets the theme and asks before removing the CA', async ({
  page,
}) => {
  // Adding a site trusts the local CA, so Settings has one to remove.
  await page.goto('/#/sites?add');
  const form = page.getByRole('region', { name: 'Add a site' });
  await form.getByRole('button', { name: 'Choose folder…' }).click();
  await form.getByRole('button', { name: 'Add site' }).click();
  await expect(
    page.getByRole('region', { name: 'Add site progress' }).getByRole('button', {
      name: 'Open myapp.test',
    }),
  ).toBeVisible();

  await page
    .getByRole('navigation', { name: 'Main' })
    .getByRole('link', { name: 'Settings' })
    .click();
  await expect(page.getByRole('heading', { level: 1, name: 'Settings' })).toBeVisible();

  const login = page.getByRole('switch', { name: 'Start at login' });
  await expect(login).not.toBeChecked();
  await login.click();
  await expect(login).toBeChecked();

  const tray = page.getByRole('switch', { name: 'Close to tray' });
  await expect(tray).toBeChecked();
  await tray.click();
  await expect(tray).not.toBeChecked();

  const html = page.locator('html');
  await page
    .getByRole('radiogroup', { name: 'Theme' })
    .getByRole('radio', { name: 'Dark' })
    .click();
  await expect(html).toHaveAttribute('data-theme', 'dark');
  await page
    .getByRole('radiogroup', { name: 'Theme' })
    .getByRole('radio', { name: 'System' })
    .click();
  await expect(html).not.toHaveAttribute('data-theme');

  const ca = page.getByRole('region', { name: 'Local certificate authority' });
  await expect(ca).toContainText('Trusted');
  await ca.getByRole('button', { name: 'Remove CA from all stores' }).click();
  const dialog = page.getByRole('dialog', { name: 'Remove the local CA from all stores?' });
  await dialog.getByRole('button', { name: 'Remove CA' }).click();
  await expect(dialog).toBeHidden();
  await expect(ca).toContainText('Not installed');
  await expect(ca.getByRole('button', { name: 'Remove CA from all stores' })).toBeDisabled();
});

test('Add site left mid-way keeps running, and its steps are there on return', async ({ page }) => {
  await page.goto('/?mock-slow=1500#/sites?add');
  const form = page.getByRole('region', { name: 'Add a site' });
  await form.getByRole('button', { name: 'Choose folder…' }).click();
  await form.getByRole('button', { name: 'Add site' }).click();

  const progress = page.getByRole('region', { name: 'Add site progress' });
  await expect(progress).toContainText('Adding myapp.test…');

  const nav = page.getByRole('navigation', { name: 'Main' });
  await nav.getByRole('link', { name: 'Dashboard' }).click();
  await expect(page.getByRole('heading', { level: 1, name: 'Dashboard' })).toBeVisible();
  await nav.getByRole('link', { name: 'Sites' }).click();

  const steps = progress.getByRole('list', { name: 'Steps to add myapp.test' });
  await expect(steps.getByRole('listitem')).toHaveCount(4);
  await expect(steps.getByText(': Done')).toHaveCount(4, { timeout: 15_000 });
  await expect(progress.getByRole('button', { name: 'Open myapp.test' })).toBeVisible();
});
