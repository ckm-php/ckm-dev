import { expect, test, type Page } from '@playwright/test';

function runtimeRow(page: Page, title: string) {
  return page
    .getByRole('region', { name: 'Runtimes' })
    .getByRole('listitem')
    .filter({ hasText: title });
}

/** Runs Add site on the mock's picked folder and waits for its Open button. */
async function addMyapp(page: Page) {
  await page.goto('/#/sites?add');
  const form = page.getByRole('region', { name: 'Add a site' });
  await form.getByRole('button', { name: 'Browse…' }).click();
  await expect(form.getByRole('textbox', { name: /^Site directory/ })).toHaveValue(
    '/mock-home/code/myapp',
  );
  await form.getByRole('button', { name: 'Add site' }).click();
  await expect(
    page.getByRole('region', { name: 'Add site progress' }).getByRole('button', {
      name: 'Open myapp.test',
    }),
  ).toBeVisible();
}

test('the shell shows the brand, the nav, the mock version and the mock label', async ({
  page,
}) => {
  await page.goto('/');

  const nav = page.getByRole('navigation', { name: 'Main' });
  for (const name of ['Dashboard', 'Sites', 'Runtimes', 'Settings']) {
    await expect(nav.getByRole('link', { name })).toBeVisible();
  }
  await expect(nav.getByRole('link')).toHaveCount(4);
  await expect(page.getByText('Version 0.0.0-mock')).toBeVisible();
  await expect(page.getByText('Mock data')).toBeVisible();

  await nav.getByRole('link', { name: /^Runtimes/ }).click();
  await expect(page.getByRole('heading', { level: 1, name: 'Runtimes' })).toBeVisible();
  await expect(nav.getByRole('link', { name: /^Runtimes/ })).toHaveAttribute(
    'aria-current',
    'page',
  );

  // The folded pages' old links land where their controls are now.
  await page.goto('/#/logs?source=engine');
  await expect(page).toHaveURL(/#\/settings$/);
  await expect(page.getByRole('heading', { level: 1, name: 'Settings' })).toBeVisible();
  await page.goto('/#/services');
  await expect(page).toHaveURL(/#\/runtimes$/);
});

test('the engine switch starts services, and the runtime dialog stops, starts and restarts one', async ({
  page,
}) => {
  await page.goto('/#/runtimes');
  const engine = page.getByRole('switch', { name: /CK Dev engine/ });
  await engine.click();
  await expect(engine).toBeChecked();

  await runtimeRow(page, 'Nginx').getByRole('link', { name: 'Settings' }).click();
  await expect(page).toHaveURL(/#\/runtimes\/nginx$/);
  const dialog = page.getByRole('dialog', { name: 'Nginx' });
  await expect(dialog.getByRole('tab', { name: 'Service' })).toHaveAttribute(
    'aria-selected',
    'true',
  );
  await expect(dialog).toContainText('Running');

  await dialog.getByRole('button', { name: 'Stop' }).click();
  const confirm = page.getByRole('dialog', { name: 'Stop Nginx?' });
  await confirm.getByRole('button', { name: 'Stop' }).click();
  await expect(confirm).toBeHidden();
  await expect(dialog).toContainText('Stopped');

  await dialog.getByRole('button', { name: 'Start', exact: true }).click();
  await expect(dialog).toContainText('Running');
  await dialog.getByRole('button', { name: 'Restart' }).click();
  await expect(page.getByRole('status').filter({ hasText: 'Nginx restarted.' })).toBeVisible();

  await dialog.getByRole('tab', { name: 'Logs' }).click();
  await expect(page).toHaveURL(/#\/runtimes\/nginx\?tab=logs$/);
  await expect(dialog.getByRole('log', { name: 'service:nginx log lines' })).toContainText(
    'start worker processes',
  );
});

test('a runtime installs from its row and uninstalls from its dialog', async ({ page }) => {
  await page.goto('/#/runtimes');

  await page.getByRole('radio', { name: /All/ }).click();
  const row = runtimeRow(page, 'MySQL');
  await row.getByRole('button', { name: 'Install' }).click();
  await expect(row.getByRole('link', { name: 'Settings' })).toBeVisible();
  // The window hides our build tag.
  await expect(row).toContainText('8.4.13.1');
  await expect(row).not.toContainText('-ck1');

  await row.getByRole('link', { name: 'Settings' }).click();
  const dialog = page.getByRole('dialog', { name: 'MySQL' });
  await dialog.getByRole('tab', { name: 'About' }).click();
  await dialog.getByRole('button', { name: 'Uninstall' }).click();
  const confirm = page.getByRole('dialog', { name: 'Uninstall MySQL 8.4.13.1?' });
  await confirm.getByRole('button', { name: 'Uninstall' }).click();
  await expect(page).toHaveURL(/#\/runtimes$/);
  await expect(row.getByRole('button', { name: 'Install' })).toBeVisible();
});

test('an update shows its notes first, then updates and clears its badge', async ({ page }) => {
  await page.goto('/#/runtimes');
  const nav = page.getByRole('navigation', { name: 'Main' });
  await expect(nav.getByRole('link', { name: /^Runtimes\W*2 updates available$/ })).toBeVisible();

  await runtimeRow(page, 'PHP 8.5').getByRole('button', { name: 'Update to 8.5.14' }).click();
  const php = page.getByRole('dialog', { name: 'Update to 8.5.14?' });
  await expect(php.getByRole('heading', { name: '8.5.14', exact: true })).toBeVisible();
  await php.getByRole('button', { name: 'Cancel' }).click();
  await expect(php).toBeHidden();

  await runtimeRow(page, 'Nginx').getByRole('button', { name: 'Update (rebuild 2)' }).click();
  const nginx = page.getByRole('dialog', { name: 'Update (rebuild 2)?' });
  await expect(nginx).toContainText('No change notes for this update.');
  await nginx.getByRole('button', { name: 'Update', exact: true }).click();

  await expect(nav.getByRole('link', { name: /^Runtimes\W*1 update available$/ })).toBeVisible();
  await expect(runtimeRow(page, 'Nginx').getByRole('button', { name: /^Update/ })).toHaveCount(0);
});

test('Add site takes a folder to a running site in one press', async ({ page }) => {
  await page.goto('/#/dashboard');
  await page.getByRole('button', { name: 'Add site' }).click();
  await expect(page).toHaveURL(/#\/sites\?add$/);

  const form = page.getByRole('region', { name: 'Add a site' });
  await form.getByRole('button', { name: 'Browse…' }).click();
  await expect(form.getByRole('textbox', { name: /^Site directory/ })).toHaveValue(
    '/mock-home/code/myapp',
  );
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

test('a site shows its requests and errors on its Logs tab', async ({ page }) => {
  await addMyapp(page);
  await page.goto('/#/sites/myapp?tab=logs');

  const tabs = page.getByRole('tablist', { name: 'myapp.test' });
  await expect(tabs.getByRole('tab', { name: 'Logs' })).toHaveAttribute('aria-selected', 'true');
  await expect(page.getByRole('log', { name: 'myapp.test requests' })).toContainText('GET /login');

  await page.getByRole('radio', { name: 'Errors' }).click();
  await expect(page.getByRole('log', { name: 'myapp.test errors' })).toBeVisible();
  await expect(page.getByRole('link', { name: 'PHP 8.5 log' })).toHaveAttribute(
    'href',
    '#/runtimes/php-8-5?tab=logs',
  );
});

test('Settings saves a switch, sets the theme and asks before removing the CA', async ({
  page,
}) => {
  // Adding a site trusts the local CA, so Settings has one to remove.
  await addMyapp(page);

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

  const system = page.getByRole('region', { name: 'System integration' });
  await expect(system).toContainText('Ready');
  await system.getByRole('button', { name: 'Remove CA' }).click();
  const dialog = page.getByRole('dialog', { name: 'Remove the local CA?' });
  await dialog.getByRole('button', { name: 'Remove CA' }).click();
  await expect(dialog).toBeHidden();
  await expect(system).toContainText('Needs repair');
  await expect(system.getByRole('button', { name: 'Remove CA' })).toHaveCount(0);
});

test('Add site left mid-way keeps running, and its steps are there on return', async ({ page }) => {
  await page.goto('/?mock-slow=1500#/sites?add');
  const form = page.getByRole('region', { name: 'Add a site' });
  await form.getByRole('button', { name: 'Browse…' }).click();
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
