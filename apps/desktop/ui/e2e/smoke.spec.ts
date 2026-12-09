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

test('an update replaces the version in use, leaving no older version to install', async ({
  page,
}) => {
  await page.goto('/#/runtimes');

  await page.getByRole('radio', { name: /All/ }).click();
  const nginx = page.getByRole('region', { name: 'nginx' });
  const newer = nginx.getByRole('listitem').filter({ hasText: '1.30.8-ck2' });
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
