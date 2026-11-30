import { afterAll, describe, expect, test } from 'vitest';
import { mockBridge } from './mock';

// The mock keeps module-level state; the flows below build on each other so
// the whole surface is covered once, then the additions are cleaned up.
afterAll(async () => {
  await mockBridge.stopSupervisor();
  await mockBridge.uninstallRuntime('php', '8.5.14-ck1').catch(() => undefined);
});

describe('the mock bridge', () => {
  test('reports no supervisor and no rows while nothing runs', async () => {
    const status = await mockBridge.status();
    expect(status.supervisor).toBeNull();
    expect(status.services).toEqual([]);
  });

  test('starting the supervisor registers the installed services, stopped', async () => {
    const status = await mockBridge.startSupervisor();
    expect(status.supervisor?.pid).toBeGreaterThan(0);
    expect(status.services.map((service) => service.id).sort()).toEqual(['nginx', 'php-8-5']);
    expect(status.services.every((service) => service.state === 'stopped')).toBe(true);
  });

  test('starts a service, reports it, and stops it again', async () => {
    const started = await mockBridge.startService('nginx');
    expect(started.state).toBe('running');
    expect(started.pid).toBeGreaterThan(0);

    const running = await mockBridge.status();
    expect(running.services.find((service) => service.id === 'nginx')?.state).toBe('running');

    const stopped = await mockBridge.stopService('nginx');
    expect(stopped.state).toBe('stopped');
    expect(stopped.pid).toBeNull();
  });

  test('stopping the supervisor empties the rows until it is started again', async () => {
    expect(await mockBridge.stopSupervisor()).toBe(true);
    const down = await mockBridge.status();
    expect(down.supervisor).toBeNull();
    expect(down.services).toEqual([]);

    await mockBridge.startSupervisor();
    const up = await mockBridge.status();
    expect(up.services.every((service) => service.state === 'stopped')).toBe(true);
  });

  test('starting a service while no supervisor runs starts it first', async () => {
    await mockBridge.stopSupervisor();
    const started = await mockBridge.startService('php-8-5');
    expect(started.state).toBe('running');
    const status = await mockBridge.status();
    expect(status.supervisor).not.toBeNull();
    await mockBridge.stopService('php-8-5');
  });

  test('maintenance refuses while the supervisor runs', async () => {
    // The previous test left the supervisor running.
    await expect(mockBridge.useRuntime('php', '8.5.13-ck1')).rejects.toThrow(/stopped supervisor/);
    await expect(mockBridge.uninstallRuntime('php', '8.5.13-ck1')).rejects.toThrow(
      /stopped supervisor/,
    );
    expect(await mockBridge.stopSupervisor()).toBe(true);
  });

  test('lists the installed runtimes with their selected badges', async () => {
    const installed = await mockBridge.installed();
    expect(installed).toContainEqual({ name: 'php', version: '8.5.13-ck1', selected: true });
    expect(installed).toContainEqual({ name: 'nginx', version: '1.30.8-ck1', selected: true });
  });

  test('installs a version without selecting it', async () => {
    const result = await mockBridge.installRuntime('php', '8.5.14-ck1');
    expect(result.outcome).toBe('installed');

    const staged = await mockBridge.installed();
    expect(staged).toContainEqual({ name: 'php', version: '8.5.14-ck1', selected: false });
    expect(staged).toContainEqual({ name: 'php', version: '8.5.13-ck1', selected: true });
  });

  test('an already installed version is reported as present', async () => {
    const result = await mockBridge.installRuntime('php', '8.5.14-ck1');
    expect(result.outcome).toBe('already-present');
  });

  test('update refuses a component with no installed version', async () => {
    await expect(mockBridge.updateRuntime('mysql', '8.0.40-ck1')).rejects.toThrow(
      /install it first/,
    );
  });
  test('updating an installed component installs and moves the selection', async () => {
    await mockBridge.updateRuntime('php', '8.5.14-ck1');
    const installed = await mockBridge.installed();
    expect(installed).toContainEqual({ name: 'php', version: '8.5.14-ck1', selected: true });
    expect(installed).toContainEqual({ name: 'php', version: '8.5.13-ck1', selected: false });
  });

  test('use rolls the selection back', async () => {
    await mockBridge.useRuntime('php', '8.5.13-ck1');
    const installed = await mockBridge.installed();
    expect(installed).toContainEqual({ name: 'php', version: '8.5.13-ck1', selected: true });
  });

  test('a selected version with siblings refuses to uninstall', async () => {
    await expect(mockBridge.uninstallRuntime('php', '8.5.13-ck1')).rejects.toThrow(/selected/);
  });

  test('a selected version alone uninstalls, like the core permits', async () => {
    const result = await mockBridge.uninstallRuntime('nginx', '1.30.8-ck1');
    expect(result.outcome).toBe('uninstalled');
    const installed = await mockBridge.installed();
    expect(installed.find((entry) => entry.name === 'nginx')).toBeUndefined();
    // The panel's rows refresh from the registry, so put it back.
    await mockBridge.installRuntime('nginx', '1.30.8-ck1');
    await mockBridge.useRuntime('nginx', '1.30.8-ck1');
  });

  test('an unselected version uninstalls', async () => {
    const result = await mockBridge.uninstallRuntime('php', '8.5.14-ck1');
    expect(result.outcome).toBe('uninstalled');
    const installed = await mockBridge.installed();
    expect(
      installed.find((entry) => entry.name === 'php' && entry.version === '8.5.14-ck1'),
    ).toBeUndefined();
  });
});
