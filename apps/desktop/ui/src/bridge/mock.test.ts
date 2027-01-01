import { afterAll, afterEach, describe, expect, test, vi } from 'vitest';
import { startSiteServices } from './index';
import { mockBridge } from './mock';

// The mock's state is module-level; the flows build on each other.
afterAll(async () => {
  await mockBridge.stopAll();
  await mockBridge.uninstallRuntime('mysql', '8.4.13.1-ck1').catch(() => undefined);
});

describe('the mock bridge', () => {
  test('reports no engine and no rows while nothing runs', async () => {
    const status = await mockBridge.status();
    expect(status.supervisor).toBeNull();
    expect(status.services).toEqual([]);
    expect(status.boot_error).toBeNull();
  });

  test('Stop all with no engine starts nothing', async () => {
    const status = await mockBridge.stopAll();
    expect(status.supervisor).toBeNull();
  });

  test('Start all starts the engine and what the sites need', async () => {
    // No sites yet: database and Nginx only.
    const status = await mockBridge.startAll();
    expect(status.supervisor?.pid).toBeGreaterThan(0);
    const state = (id: string) => status.services.find((service) => service.id === id)?.state;
    expect(state('nginx')).toBe('running');
    expect(state('php-8-5')).toBe('stopped');
  });

  test('Stop all stops every service and leaves the engine running', async () => {
    await mockBridge.startService('php-8-5');
    const status = await mockBridge.stopAll();
    expect(status.supervisor).not.toBeNull();
    expect(status.services.every((service) => service.state === 'stopped')).toBe(true);
  });

  test('starts a service, reports it, and stops it again', async () => {
    const started = await mockBridge.startService('nginx');
    expect(started.state).toBe('running');
    expect(started.pid).toBeGreaterThan(0);

    const stopped = await mockBridge.stopService('nginx');
    expect(stopped.state).toBe('stopped');
    expect(stopped.pid).toBeNull();
  });

  test('lists the installed runtimes with their selected badges', async () => {
    const installed = await mockBridge.installed();
    expect(installed).toContainEqual({ name: 'php', version: '8.5.13-ck1', selected: true });
    expect(installed).toContainEqual({ name: 'nginx', version: '1.30.8-ck1', selected: true });
  });

  test('a second version of a slot is refused while the engine runs', async () => {
    await expect(mockBridge.installRuntime('nginx', '1.30.8-ck2')).rejects.toThrow(
      'nginx 1.30.8-ck1 is already installed; update it instead',
    );
    await expect(mockBridge.installRuntime('php', '8.5.14-ck1')).rejects.toThrow(
      'update it instead',
    );
    expect((await mockBridge.installRuntime('php', '8.4.2-ck1')).outcome).toBe('installed');
    expect((await mockBridge.installRuntime('php', '8.4.2-ck1')).outcome).toBe('already-present');
    await mockBridge.uninstallRuntime('php', '8.4.2-ck1');
  });

  test('no version installs the newest Nginx or MySQL, never PHP', async () => {
    const result = await mockBridge.installRuntime('mysql', null);
    expect(result).toMatchObject({ version: '8.4.13.1-ck1', outcome: 'installed' });
    expect(await mockBridge.installed()).toContainEqual({
      name: 'mysql',
      version: '8.4.13.1-ck1',
      selected: true,
    });
    await expect(mockBridge.installRuntime('php', null)).rejects.toThrow('needs a version');
    // Registered stopped, so the Database page can start it.
    const mysql = (await mockBridge.status()).services.find((service) => service.id === 'mysql');
    expect(mysql).toMatchObject({ state: 'stopped', port: 13306, protected: true });
    expect((await mockBridge.startService('mysql')).state).toBe('running');
    await mockBridge.stopService('mysql');
  });

  test('update refuses a component with no installed version', async () => {
    await expect(mockBridge.updateRuntime('php', '8.3.9-ck1')).rejects.toThrow(/install it first/);
  });

  test('an update replaces the old version and never moves backwards', async () => {
    expect((await mockBridge.updateRuntime('nginx', '1.30.8-ck2')).outcome).toBe('selected');
    const nginx = (await mockBridge.installed()).filter((row) => row.name === 'nginx');
    expect(nginx).toEqual([{ name: 'nginx', version: '1.30.8-ck2', selected: true }]);
    await expect(mockBridge.updateRuntime('nginx', '1.30.8-ck1')).rejects.toThrow('older');
    expect((await mockBridge.updateRuntime('nginx', '1.30.8-ck2')).outcome).toBe('current');
    // Restore the start state.
    await mockBridge.uninstallRuntime('nginx', '1.30.8-ck2');
    await mockBridge.installRuntime('nginx', '1.30.8-ck1');
  });

  test('the only version of a slot uninstalls', async () => {
    const result = await mockBridge.uninstallRuntime('mysql', '8.4.13.1-ck1');
    expect(result.outcome).toBe('uninstalled');
    const installed = await mockBridge.installed();
    expect(installed.find((entry) => entry.name === 'mysql')).toBeUndefined();
    const services = (await mockBridge.status()).services;
    expect(services.find((service) => service.id === 'mysql')).toBeUndefined();
  });
});

describe('the mock bridge sites and syncs', () => {
  test('adds a site with the newest installed line, then refuses the duplicate', async () => {
    await mockBridge.siteAdd('alpha', '/mock/alpha', null, 'clean_urls');
    const sites = await mockBridge.sites();
    expect(sites).toHaveLength(1);
    expect(sites[0].domain).toBe('alpha.test');
    // 8.5.13 is installed, so it is the default.
    expect(sites[0].php_line).toBe('8.5');
    expect(sites[0].php_installed).toBe(true);
    await expect(mockBridge.siteAdd('alpha', '/mock/alpha', null, 'clean_urls')).rejects.toThrow(
      'already exists',
    );
  });

  test('the hosts status follows the site list, not the lines', async () => {
    await mockBridge.systemSetup();
    // A line change keeps domains, so the block stays current.
    await mockBridge.siteLine('alpha', '8.5');
    expect((await mockBridge.hostsStatus()).status).toBe('current');
    // A new domain makes the block stale.
    await mockBridge.siteAdd('beta', '/mock/beta', '8.5', 'clean_urls');
    expect((await mockBridge.hostsStatus()).status).toBe('needs_sync');
    expect((await mockBridge.systemSetup()).hosts).toBe('synced');
    await mockBridge.siteRemove('beta');
    expect((await mockBridge.hostsStatus()).status).toBe('needs_sync');
    await mockBridge.systemSetup();
    await mockBridge.trustRemove();
  });

  test('a line without an installed runtime shows it', async () => {
    const site = await mockBridge.siteLine('alpha', '8.4');
    expect(site.php_installed).toBe(false);
  });

  test('the site setup puts hosts and trust in place, then has nothing to prompt for', async () => {
    await mockBridge.siteAdd('gamma', '/mock/gamma', '8.5', 'clean_urls');
    expect(await mockBridge.systemSetup()).toEqual({
      hosts: 'synced',
      trust: 'synced',
      elevated: true,
      failed: [],
    });
    expect((await mockBridge.hostsStatus()).status).toBe('current');
    expect((await mockBridge.trustStatus()).status).toBe('current');
    expect((await mockBridge.systemSetup()).elevated).toBe(false);
    await mockBridge.siteRemove('gamma');
    await mockBridge.systemSetup();
    await mockBridge.trustRemove();
  });

  test('Start all starts the PHP line a site needs', async () => {
    await mockBridge.siteLine('alpha', '8.5');
    const status = await mockBridge.startAll();
    expect(status.services.find((service) => service.id === 'php-8-5')?.state).toBe('running');
    await mockBridge.stopAll();
  });

  test('removal takes the site out and the trust setup round-trips', async () => {
    expect((await mockBridge.trustStatus()).status).toBe('not_installed');
    expect((await mockBridge.systemSetup()).trust).toBe('synced');
    expect((await mockBridge.trustStatus()).status).toBe('current');
    expect((await mockBridge.trustRemove()).status).toBe('removed');
    expect((await mockBridge.trustStatus()).status).toBe('not_installed');
    expect((await mockBridge.siteRemove('alpha')).status).toBe('removed');
    await expect(mockBridge.siteRemove('alpha')).rejects.toThrow('not in the site list');
    expect(await mockBridge.sites()).toHaveLength(0);
  });
});

describe('the mock catalog and one-click actions', () => {
  test('the catalog marks what is installed and selected, and names each update', async () => {
    const listing = await mockBridge.catalog();
    expect(listing).not.toBeNull();
    const rows = listing!.runtimes;
    expect(rows.find((row) => row.name === 'nginx' && row.version === '1.30.8-ck2')).toMatchObject({
      installed: false,
      selected: false,
    });
    expect(rows.find((row) => row.name === 'nginx' && row.version === '1.30.8-ck1')).toMatchObject({
      installed: true,
      selected: true,
    });
    expect(rows.find((row) => row.version === '1.30.8-ck2')).toMatchObject({
      upstream: '1.30.8',
      build: '2',
    });
    expect(listing!.updates).toMatchObject([
      {
        name: 'php',
        installed: '8.5.13-ck1',
        newest: '8.5.14-ck1',
        newest_installed: false,
        kind: 'upstream',
        changes: [{ version: '8.5.14-ck1', upstream: '8.5.14', build: '1' }],
      },
      {
        name: 'nginx',
        installed: '1.30.8-ck1',
        newest: '1.30.8-ck2',
        newest_installed: false,
        kind: 'rebuild',
        changes: [{ version: '1.30.8-ck2', notes: null }],
      },
    ]);
    expect(listing!.updates[0].changes[0].notes).toContain('security release');
  });

  test('apply restart brings back exactly the running services', async () => {
    await mockBridge.startService('nginx');
    const result = await mockBridge.applyRestart();
    expect(result.supervisor_was_running).toBe(true);
    expect(result.restarted).toEqual(['nginx']);
    expect(result.failed).toEqual([]);
    expect(result.services.find((service) => service.id === 'nginx')?.state).toBe('running');
    expect(result.services.find((service) => service.id === 'php-8-5')?.state).toBe('stopped');
    await mockBridge.stopAll();
  });

  test("a site save starts the site's services and leaves a stopped database stopped", async () => {
    await mockBridge.installRuntime('mysql', null);
    await mockBridge.siteAdd('saved', '/mock/saved', '8.5', 'clean_urls');
    await mockBridge.startService('nginx');
    const applied = await mockBridge.applyRestart();

    expect(await startSiteServices(mockBridge, 'saved', applied.services)).toEqual([]);

    const { services } = await mockBridge.status();
    const state = (id: string) => services.find((service) => service.id === id)?.state;
    expect(state('php-8-5')).toBe('running');
    expect(state('mysql')).toBe('stopped');
    await mockBridge.stopAll();
    await mockBridge.siteRemove('saved');
    await mockBridge.uninstallRuntime('mysql', '8.4.13.1-ck1');
  });

  test('a scaffolded site carries a certificate date and opens over HTTPS', async () => {
    const site = await mockBridge.siteScaffold('starter', '/mock/starter', null, 'clean_urls');
    expect(site.certificate_expires).toBe(1_924_905_600);
    expect(site.url).toBe('https://starter.test:8443/');
    expect(await mockBridge.siteOpen('starter')).toBe('https://starter.test:8443/');
    await expect(mockBridge.siteOpen('absent')).rejects.toThrow('not in the site list');
    await expect(mockBridge.siteOpenFolder('starter')).resolves.toBeUndefined();
    await expect(mockBridge.siteOpenTerminal('absent')).rejects.toThrow('not in the site list');
    await mockBridge.siteRemove('starter');
  });

  test('the trust status names each store', async () => {
    const info = await mockBridge.trustStatus();
    expect(info.status).toBe('not_installed');
    expect(info.stores.nss).toEqual([{ label: 'browsers', status: 'not_installed' }]);
    expect(info.stores.firefox_profiles.profiles).toBe(1);
  });
});

describe('the mock app update', () => {
  // The mock reads the switch per call.
  const pin = (phase: string) =>
    vi.stubGlobal('window', { location: { search: `?mock-app-update=${phase}` } });
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  test('an install moves through each phase and tells the listener', async () => {
    pin('available');
    const seen: (string | undefined)[] = [];
    const stop = mockBridge.onAppUpdate((update) => seen.push(update?.phase));
    await mockBridge.installAppUpdate();
    stop();
    expect(seen).toEqual(['downloading', 'password', 'installing', 'installed']);
    expect((await mockBridge.appUpdate())?.phase).toBe('installed');
    await expect(mockBridge.installAppUpdate()).rejects.toThrow('is installed');
  });

  test('a failed install keeps its reason, and its retry fails again', async () => {
    pin('failed');
    expect(await mockBridge.appUpdate()).toMatchObject({ phase: 'failed' });
    await expect(mockBridge.installAppUpdate()).rejects.toThrow('still installed');
    const after = await mockBridge.appUpdate();
    expect(after?.phase).toBe('failed');
    expect(after?.error).toContain('still installed');
  });

  test('a pinned phase stays as it is, and no switch offers nothing', async () => {
    pin('downloading');
    await expect(mockBridge.installAppUpdate()).rejects.toThrow('already running');
    expect((await mockBridge.appUpdate())?.phase).toBe('downloading');
    vi.unstubAllGlobals();
    expect(await mockBridge.appUpdate()).toBeNull();
  });
});
