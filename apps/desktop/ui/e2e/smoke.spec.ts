import { expect, test } from '@playwright/test';

test('the shell shows the app name, mock version and mock label', async ({ page }) => {
  await page.goto('/');

  await expect(page.getByRole('heading', { name: 'CK Dev' })).toBeVisible();
  await expect(page.getByText('0.0.0-mock')).toBeVisible();
  await expect(page.getByText('Mock data')).toBeVisible();
});

test('services appear when the supervisor starts, then start and stop', async ({ page }) => {
  await page.goto('/');
  const panel = page.getByRole('region', { name: 'Services' });

  await expect(panel).toContainText('Supervisor: not running');
  await panel.getByRole('button', { name: 'Start supervisor' }).click();
  await expect(panel).toContainText('Supervisor: running');

  const row = panel.getByRole('row').filter({ hasText: 'nginx' });
  await row.getByRole('button', { name: 'Start' }).click();
  await expect(row).toContainText('running');

  await row.getByRole('button', { name: 'Stop' }).click();
  await expect(row).toContainText('stopped');

  await panel.getByRole('button', { name: 'Stop supervisor' }).click();
  await expect(panel).toContainText('Supervisor: not running');
});

test('a runtime installs from the form and uninstalls when unselected', async ({ page }) => {
  await page.goto('/');
  const panel = page.getByRole('region', { name: 'Runtimes' });

  await panel.getByLabel('Name').fill('nginx');
  await panel.getByLabel('Version').fill('1.31.0-ck1');
  await panel.getByRole('button', { name: 'Install', exact: true }).click();

  const staged = panel.getByRole('row').filter({ hasText: '1.31.0-ck1' });
  await expect(staged).toBeVisible();
  await expect(staged).not.toContainText('selected');

  await staged.getByRole('button', { name: 'Uninstall' }).click();
  await expect(staged).toHaveCount(0);
});

test('the selected version refuses to uninstall while a sibling exists', async ({ page }) => {
  await page.goto('/');
  const panel = page.getByRole('region', { name: 'Runtimes' });

  await panel.getByLabel('Name').fill('nginx');
  await panel.getByLabel('Version').fill('1.31.0-ck1');
  await panel.getByRole('button', { name: 'Install', exact: true }).click();
  await panel
    .getByRole('row')
    .filter({ hasText: 'nginx' })
    .filter({ hasText: '1.30.8-ck1' })
    .getByRole('button', { name: 'Uninstall' })
    .click();

  await expect(panel.getByRole('alert')).toContainText(/is selected/);
});
