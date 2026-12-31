import { expect, test, type Page } from '@playwright/test';

/** A row of the Runtimes page's Installed or Available list. */
function runtimeRow(page: Page, list: 'Installed' | 'Available', title: string) {
  return page
    .getByRole('region', { name: `${list} runtimes`, exact: true })
    .getByRole('listitem')
    .filter({ hasText: title });
}

/** Runs Add site on the folder the picker returns and waits for its Open button. */
async function addMyapp(page: Page) {
  await page.goto('/#/sites?add');
  const form = page.getByRole('region', { name: 'Add a site' });
  // The add request opens the picker by itself; the mock picks this folder.
  await expect(form.getByRole('textbox', { name: /^Site directory/ })).toHaveValue(
    '/mock-home/code/myapp',
  );
  await form.getByRole('button', { name: 'Add site', exact: true }).click();
  await expect(
    page.getByRole('region', { name: 'Add site progress' }).getByRole('button', {
      name: 'Open myapp.test',
    }),
  ).toBeVisible();
}

test('the shell shows the brand, the nav, the mock label, and old links land on the new pages', async ({
  page,
}) => {
  await page.goto('/');

  const nav = page.getByRole('navigation', { name: 'Main' });
  for (const name of [
    'Dashboard',
    'Sites',
    'PHP',
    'Node',
    'Database',
    'Mail',
    'Runtimes',
    'Settings',
    'About',
  ]) {
    await expect(nav.getByRole('link', { name: new RegExp(`^${name}\\b`) })).toBeVisible();
  }
  await expect(nav.getByRole('link')).toHaveCount(9);
  await expect(page.getByText('Mock data')).toBeVisible();

  await nav.getByRole('link', { name: /^Runtimes\b/ }).click();
  await expect(page.getByRole('heading', { level: 1, name: 'Runtimes' })).toBeVisible();
  await expect(nav.getByRole('link', { name: /^Runtimes\b/ })).toHaveAttribute(
    'aria-current',
    'page',
  );

  await nav.getByRole('link', { name: 'About', exact: true }).click();
  await expect(page.getByRole('heading', { level: 1, name: 'About' })).toBeVisible();
  await expect(page.getByText('CK Dev 0.0.0-mock', { exact: true })).toBeVisible();

  // Folded pages and the old runtime dialogs land where their controls are now.
  await page.goto('/#/logs?source=engine');
  await expect(page).toHaveURL(/#\/settings$/);
  await expect(page.getByRole('heading', { level: 1, name: 'Settings' })).toBeVisible();
  await page.goto('/#/services');
  await expect(page).toHaveURL(/#\/runtimes$/);
  await page.goto('/#/runtimes/php-8-5?tab=fpm');
  await expect(page).toHaveURL(/#\/php\/8\.5\?tab=fpm$/);
  await page.goto('/#/runtimes/mysql');
  await expect(page).toHaveURL(/#\/database\/mysql$/);
});

test('the engine switch starts services, and the Nginx dialog stops, starts and restarts it', async ({
  page,
}) => {
  await page.goto('/#/runtimes');
  const engine = page.getByRole('switch', { name: /CK Dev engine/ });
  await engine.click();
  await expect(engine).toBeChecked();

  await runtimeRow(page, 'Installed', 'Nginx').getByRole('link', { name: 'Nginx' }).click();
  await expect(page).toHaveURL(/#\/runtimes\/nginx$/);
  const dialog = page.getByRole('dialog', { name: 'Nginx' });
  // Nginx has a settings form, so its dialog opens there.
  await expect(dialog.getByRole('tab', { name: 'Settings' })).toHaveAttribute(
    'aria-selected',
    'true',
  );
  await dialog.getByRole('tab', { name: 'Service' }).click();
  await expect(page).toHaveURL(/#\/runtimes\/nginx\?tab=service$/);
  await expect(dialog).toContainText('Running');

  await dialog.getByRole('button', { name: 'Stop', exact: true }).click();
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

  await runtimeRow(page, 'Available', 'Composer').getByRole('button', { name: 'Install' }).click();
  const row = runtimeRow(page, 'Installed', 'Composer');
  await expect(row.getByRole('link', { name: 'Composer' })).toBeVisible();
  // The window hides our build tag.
  await expect(row).toContainText('2.11.4');
  await expect(row).not.toContainText('-ck1');

  await row.getByRole('link', { name: 'Composer' }).click();
  const dialog = page.getByRole('dialog', { name: 'Composer' });
  await dialog.getByRole('button', { name: 'Uninstall' }).click();
  const confirm = page.getByRole('dialog', { name: /^Uninstall Composer/ });
  await confirm.getByRole('button', { name: 'Uninstall' }).click();
  await expect(page).toHaveURL(/#\/runtimes$/);
  await expect(
    runtimeRow(page, 'Available', 'Composer').getByRole('button', { name: 'Install' }),
  ).toBeVisible();
});

test('an update shows its notes first, then updates and clears its badge', async ({ page }) => {
  await page.goto('/#/php');
  const nav = page.getByRole('navigation', { name: 'Main' });
  // Each page counts its own runtimes' updates: PHP 8.5 on PHP, the Nginx rebuild on Runtimes.
  await expect(nav.getByRole('link', { name: /^PHP\W*1 update available$/ })).toBeVisible();
  await expect(nav.getByRole('link', { name: /^Runtimes\W*1 update available$/ })).toBeVisible();

  await page
    .getByRole('region', { name: 'Versions', exact: true })
    .getByRole('listitem')
    .filter({ hasText: 'PHP 8.5' })
    .getByRole('button', { name: 'Update to 8.5.14' })
    .click();
  const php = page.getByRole('dialog', { name: 'Update to 8.5.14?' });
  await expect(php.getByRole('heading', { name: '8.5.14', exact: true })).toBeVisible();
  await php.getByRole('button', { name: 'Cancel' }).click();
  await expect(php).toBeHidden();

  await page.goto('/#/runtimes');
  await runtimeRow(page, 'Installed', 'Nginx')
    .getByRole('button', { name: 'Update (build 2)' })
    .click();
  const nginx = page.getByRole('dialog', { name: 'Update (build 2)?' });
  await expect(nginx).toContainText('No change notes for this update.');
  await nginx.getByRole('button', { name: 'Update', exact: true }).click();

  await expect(nav.getByRole('link', { name: 'Runtimes', exact: true })).toBeVisible();
  await expect(
    runtimeRow(page, 'Installed', 'Nginx').getByRole('button', { name: /^Update/ }),
  ).toHaveCount(0);
  await expect(nav.getByRole('link', { name: /^PHP\W*1 update available$/ })).toBeVisible();
});

test('a php.ini value saves on the PHP page in two clicks', async ({ page }) => {
  await page.goto('/#/php');
  await page.getByRole('button', { name: 'Settings for PHP 8.5', exact: true }).click();
  await expect(page).toHaveURL(/#\/php\/8\.5$/);
  await expect(page.getByRole('link', { name: 'All PHP versions' })).toBeVisible();
  const line = page.getByRole('region', { name: 'PHP 8.5', exact: true });
  await expect(line.getByRole('tab', { name: 'Settings' })).toHaveAttribute(
    'aria-selected',
    'true',
  );
  const form = line.getByRole('form', { name: 'PHP 8.5 settings' });
  await form.getByRole('textbox', { name: /^Memory limit/ }).fill('512');
  await form.getByRole('button', { name: 'Save' }).click();
  await expect(form.getByRole('status').filter({ hasText: 'Saved.' })).toBeVisible();
  await expect(form.getByRole('textbox', { name: /^Memory limit/ })).toHaveValue('512');
});

test('the Database page installs MySQL and phpMyAdmin, then opens phpMyAdmin', async ({ page }) => {
  await page.goto('/#/database');
  const pma = page
    .getByRole('region', { name: 'Tools', exact: true })
    .getByRole('listitem')
    .filter({ hasText: 'phpMyAdmin' });
  await pma.getByRole('button', { name: 'Install' }).click();
  await expect(pma.getByRole('button', { name: 'Open', exact: true })).toBeVisible();

  const server = page
    .getByRole('region', { name: 'Databases', exact: true })
    .getByRole('listitem')
    .filter({ hasText: 'MySQL' });
  await server.getByRole('button', { name: 'Install' }).click();
  await server.getByRole('link', { name: /^MySQL/ }).click();
  await expect(page).toHaveURL(/#\/database\/mysql$/);

  const mysql = page.getByRole('region', { name: 'MySQL', exact: true });
  await expect(mysql).toContainText('127.0.0.1:13306');
  await expect(mysql.getByLabel('MySQL connection lines, read-only')).toContainText(
    'DB_CONNECTION=mysql',
  );

  await mysql.getByRole('button', { name: 'Open phpMyAdmin' }).click();
  await expect(
    page.getByRole('status').filter({ hasText: 'phpMyAdmin is open in your browser.' }),
  ).toBeVisible();
  await expect(mysql).toContainText('Running');
});

test('the Mail page starts Mailpit and opens its inbox', async ({ page }) => {
  await page.goto('/?mock-installed=all#/mail');
  const mailpit = page.getByRole('region', { name: 'Mailpit', exact: true });
  const inbox = mailpit.getByRole('button', { name: 'Open inbox' });
  await expect(inbox).toBeDisabled();

  await mailpit.getByRole('button', { name: 'Start', exact: true }).click();
  await expect(page.getByRole('status').filter({ hasText: 'Mailpit started.' })).toBeVisible();
  await expect(inbox).toBeEnabled();
  await inbox.click();
  await expect(page.getByRole('alert')).toHaveCount(0);
  await expect(mailpit).toContainText('mail()');
});

test('About installs the app update, opens the notices and removes CK Dev', async ({ page }) => {
  await page.goto('/?mock-app-update=available#/about');
  const nav = page.getByRole('navigation', { name: 'Main' });
  await expect(nav.getByRole('link', { name: /^About\W*update available$/ })).toBeVisible();

  const update = page.getByRole('region', { name: 'App update', exact: true });
  await expect(update).toContainText('CK Dev 0.2.0 is available');
  await expect(update.getByRole('region', { name: 'Release notes' })).toContainText(
    'Updates install from inside the app',
  );
  await update.getByRole('button', { name: 'Update', exact: true }).click();
  await expect(update).toContainText('CK Dev 0.2.0 is installed');
  await expect(update.getByRole('button', { name: 'Update', exact: true })).toHaveCount(0);

  const licences = page.getByRole('region', { name: 'Licences', exact: true });
  await licences.getByRole('button', { name: 'Open' }).click();
  await expect(page.getByRole('alert')).toHaveCount(0);

  const remove = page.getByRole('region', { name: 'Remove CK Dev from this computer' });
  await remove.getByRole('button', { name: 'Remove CK Dev…' }).click();
  const confirm = page.getByRole('dialog', { name: 'Remove CK Dev from this computer?' });
  await confirm.getByRole('button', { name: 'Remove', exact: true }).click();
  await expect(confirm).toBeHidden();
  await expect(remove).toContainText('One step is left: remove the package');
  await expect(remove.getByRole('button', { name: 'Quit CK Dev' })).toBeVisible();
});

test('Add site opens the picker first and takes the folder to a running site', async ({ page }) => {
  await page.goto('/#/dashboard');
  await page.getByRole('button', { name: 'Add site' }).click();
  await expect(page).toHaveURL(/#\/sites\?add$/);

  const form = page.getByRole('region', { name: 'Add a site' });
  await expect(form.getByRole('textbox', { name: /^Site directory/ })).toHaveValue(
    '/mock-home/code/myapp',
  );
  await expect(form.getByLabel('Name')).toHaveValue('myapp');
  // The folder looks like Laravel, so the front controller preset is already chosen.
  await expect(form.getByLabel('URL rewrite')).toHaveValue('front_controller');
  await form.getByRole('button', { name: 'Add site', exact: true }).click();

  const progress = page.getByRole('region', { name: 'Add site progress' });
  const steps = progress.getByRole('list', { name: 'Steps to add myapp.test' });
  await expect(steps.getByRole('listitem')).toHaveCount(4);
  await expect(steps.getByText(': Done')).toHaveCount(4);
  await expect(progress.getByRole('button', { name: 'Open myapp.test' })).toBeVisible();
  await expect(page.getByRole('switch', { name: /CK Dev engine/ })).toBeChecked();

  // The whole row leads to the site's page, and so does its Settings button.
  const sites = page.getByRole('region', { name: 'Your sites' });
  await sites.getByRole('link', { name: 'myapp.test', exact: true }).click();
  await expect(page.getByRole('heading', { level: 1, name: 'myapp.test' })).toBeVisible();
  await page.goto('/#/sites');
  await sites.getByRole('link', { name: 'Settings for myapp.test' }).click();
  await expect(page.getByRole('heading', { level: 1, name: 'myapp.test' })).toBeVisible();
  await expect(page.getByText('URL rewrite: Front controller')).toBeVisible();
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
    '#/php/8.5?tab=logs',
  );
});

test('Settings saves a switch, sets the theme and asks before removing the CA', async ({
  page,
}) => {
  // Adding a site trusts the local CA, so Settings has one to remove.
  await addMyapp(page);

  await page
    .getByRole('navigation', { name: 'Main' })
    .getByRole('link', { name: 'Settings', exact: true })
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
  await expect(form.getByRole('textbox', { name: /^Site directory/ })).toHaveValue(
    '/mock-home/code/myapp',
  );
  await form.getByRole('button', { name: 'Add site', exact: true }).click();

  const progress = page.getByRole('region', { name: 'Add site progress' });
  await expect(progress).toContainText('Adding myapp.test…');

  const nav = page.getByRole('navigation', { name: 'Main' });
  await nav.getByRole('link', { name: 'Dashboard', exact: true }).click();
  await expect(page.getByRole('heading', { level: 1, name: 'Dashboard' })).toBeVisible();
  await nav.getByRole('link', { name: 'Sites', exact: true }).click();

  const steps = progress.getByRole('list', { name: 'Steps to add myapp.test' });
  await expect(steps.getByRole('listitem')).toHaveCount(4);
  await expect(steps.getByText(': Done')).toHaveCount(4, { timeout: 15_000 });
  await expect(progress.getByRole('button', { name: 'Open myapp.test' })).toBeVisible();
});
