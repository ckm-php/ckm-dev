import { describe, expect, test } from 'vitest';
import type { InstalledInfo, ServiceInfo, SiteInfo } from '../bridge';
import { createFlow, failedStep, isDone, runFlow, type FlowBridge } from './addSiteFlow';
import { createAddSiteFlowStore } from './addSiteFlowStore';

const request = {
  slug: 'myapp',
  root: '/code/myapp',
  phpLine: '8.4',
  rewrite: 'front_controller' as const,
  webDir: 'public',
  https: true,
  starter: false,
};

function site(slug: string, root: string): SiteInfo {
  return {
    slug,
    domain: `${slug}.test`,
    url: `https://${slug}.test:8443/`,
    root,
    web_dir: '',
    web_root: root,
    folder_missing: false,
    php_line: '8.4',
    php_installed: true,
    node: null,
    rewrite: { preset: 'front_controller', rules: '' },
    https: true,
    certificate_expires: null,
    startup: null,
  };
}

function added(...args: Parameters<FlowBridge['siteAdd']>): SiteInfo {
  const [slug, root, phpLine, rewrite, webDir = '', https = true] = args;
  return {
    ...site(slug, root),
    php_line: phpLine ?? '',
    rewrite: { preset: rewrite, rules: '' },
    web_dir: webDir,
    https,
  };
}

function running(id: string): ServiceInfo {
  return { id, state: 'running', pid: 1, port: 1, since: null, protected: false };
}

/** Records calls and can fail one once. */
function fakeBridge(
  options: { installed?: InstalledInfo[]; failOnce?: string; ranBefore?: boolean } = {},
) {
  const calls: string[] = [];
  const installed = [...(options.installed ?? [])];
  const sites: SiteInfo[] = [];
  let failOnce = options.failOnce;
  const call = (name: string) => {
    calls.push(name);
    if (failOnce === name) {
      failOnce = undefined;
      throw new Error(`${name} went wrong`);
    }
  };
  const bridge: FlowBridge = {
    sites: async () => [...sites],
    siteAdd: async (...args) => {
      call(`siteAdd ${args[0]}`);
      sites.push(added(...args));
      return added(...args);
    },
    siteScaffold: async (...args) => {
      call(`siteScaffold ${args[0]}`);
      sites.push(added(...args));
      return added(...args);
    },
    installed: async () => [...installed],
    catalog: async () => null,
    refreshCatalog: async () => ({
      sequence: 1,
      expires: 0,
      expired: false,
      age_seconds: 0,
      updates: [],
      runtimes: ['8.4.9-ck1', '8.4.10-ck1', '8.5.1-ck1'].map((version) => ({
        name: 'php',
        version,
        upstream: version.replace(/-ck\d+$/, ''),
        build: '1',
        license: 'PHP-3.01',
        notes: null,
        installed: false,
        selected: false,
        newest: version !== '8.4.9-ck1',
        own_service: true,
        tool: false,
      })),
    }),
    installRuntime: async (name, version) => {
      call(`install ${name} ${version ?? 'newest'}`);
      const resolved = version ?? '1.30.8-ck2';
      installed.push({ name, version: resolved, selected: true });
      return { name, version: resolved, outcome: 'installed', path: '' };
    },
    systemSetup: async () => {
      call('systemSetup');
      return { hosts: 'synced', trust: 'synced', elevated: true, failed: [] };
    },
    applyRestart: async () => {
      call('applyRestart');
      const stopped = ['mysql', 'php-8-4', 'nginx'].map((id) => ({
        ...running(id),
        state: 'stopped' as const,
      }));
      return {
        supervisor_was_running: true,
        first_run: !options.ranBefore,
        restarted: [],
        failed: [],
        services: options.ranBefore ? stopped : [],
      };
    },
    startService: async (id) => {
      call(`startService ${id}`);
      return running(id);
    },
    status: async () => ({
      supervisor: null,
      services: [running('nginx'), running('php-8-4')],
      boot_error: null,
      upgrade: null,
    }),
    startAll: async () => {
      call('startAll');
      return {
        supervisor: null,
        services: [running('nginx'), running('php-8-4')],
        boot_error: null,
        upgrade: null,
      };
    },
  };
  return { bridge, calls };
}

describe('the Add site flow', () => {
  test('saves, installs only what is missing, sets up once and starts the services', async () => {
    const { bridge, calls } = fakeBridge();
    const state = await runFlow(createFlow(request), bridge);
    expect(isDone(state)).toBe(true);
    expect(state.site?.domain).toBe('myapp.test');
    expect(calls).toEqual([
      'siteAdd myapp',
      'install nginx newest',
      'install php 8.4.10-ck1',
      'systemSetup',
      'applyRestart',
      'startAll',
    ]);
  });

  test('after the first run starts only what serves the site, never a stopped database', async () => {
    const { bridge, calls } = fakeBridge({ ranBefore: true });
    const state = await runFlow(createFlow(request), bridge);
    expect(isDone(state)).toBe(true);
    expect(calls.slice(-3)).toEqual(['applyRestart', 'startService php-8-4', 'startService nginx']);
  });

  test('saves the running directory and the SSL choice with the site', async () => {
    const { bridge } = fakeBridge();
    const seen: unknown[][] = [];
    bridge.siteAdd = async (...args) => {
      seen.push(args);
      return site(args[0], args[1]);
    };
    await runFlow(createFlow({ ...request, webDir: 'web', https: false }), bridge);
    expect(seen).toEqual([['myapp', '/code/myapp', '8.4', 'front_controller', 'web', false]]);
  });

  test('installs nothing when Nginx and the line are already on disk', async () => {
    const { bridge, calls } = fakeBridge({
      installed: [
        { name: 'nginx', version: '1.30.8-ck1', selected: true },
        { name: 'php', version: '8.4.9-ck1', selected: true },
      ],
    });
    const state = await runFlow(createFlow({ ...request, starter: true }), bridge);
    expect(calls).toEqual(['siteScaffold myapp', 'systemSetup', 'applyRestart', 'startAll']);
    expect(state.steps.find((step) => step.id === 'install')?.note).toContain('already');
  });

  test('a failed step stops the flow, and Retry resumes from it', async () => {
    const { bridge, calls } = fakeBridge({ failOnce: 'systemSetup' });
    const failed = await runFlow(createFlow(request), bridge);
    expect(failedStep(failed)?.id).toBe('setup');
    expect(failedStep(failed)?.error?.text).toBe('SystemSetup went wrong.');
    expect(failed.steps.map((step) => step.status)).toEqual(['done', 'done', 'failed', 'pending']);

    calls.length = 0;
    const retried = await runFlow(failed, bridge);
    expect(isDone(retried)).toBe(true);
    expect(calls).toEqual(['systemSetup', 'applyRestart', 'startAll']);
  });

  test('a rerun from the start finds the saved site and the installed runtimes', async () => {
    const { bridge, calls } = fakeBridge();
    await runFlow(createFlow(request), bridge);
    calls.length = 0;
    const again = await runFlow(createFlow(request), bridge);
    expect(isDone(again)).toBe(true);
    expect(calls).toEqual(['systemSetup', 'applyRestart', 'startAll']);
  });

  test('a name already used by another folder fails the save step', async () => {
    const { bridge } = fakeBridge();
    await runFlow(createFlow(request), bridge);
    const other = await runFlow(createFlow({ ...request, root: '/code/other' }), bridge);
    expect(failedStep(other)?.id).toBe('save');
    expect(failedStep(other)?.error?.details).toContain('already uses /code/myapp');
  });

  test.each([
    ['PHP line', { phpLine: '8.5' }],
    ['URL rewrite', { rewrite: 'none' as const }],
    ['running directory', { webDir: '' }],
    ['HTTPS', { https: false }],
  ])('a saved site with another %s fails the save step and installs nothing', async (_, other) => {
    const { bridge, calls } = fakeBridge();
    await bridge.siteAdd('myapp', '/code/myapp', '8.4', 'front_controller', 'public', true);
    calls.length = 0;
    const state = await runFlow(createFlow({ ...request, ...other }), bridge);
    expect(failedStep(state)?.id).toBe('save');
    expect(failedStep(state)?.error?.text).toBe(
      'A site named myapp already exists with other settings, so change them on its page.',
    );
    expect(calls).toEqual([]);
  });

  test('a service that is not running after Start all fails the last step', async () => {
    const { bridge } = fakeBridge();
    bridge.startAll = async () => ({
      supervisor: null,
      services: [running('nginx')],
      boot_error: null,
      upgrade: null,
    });
    const state = await runFlow(createFlow(request), bridge);
    expect(failedStep(state)?.id).toBe('restart');
    expect(failedStep(state)?.error?.details).toContain('php-8-4 did not start');
  });
});

describe('the App-level Add site store', () => {
  test('runs the flow with no page mounted, keeps its steps and runs one flow at a time', async () => {
    const { bridge, calls } = fakeBridge({ failOnce: 'systemSetup' });
    const store = createAddSiteFlowStore();
    const seen: string[][] = [];
    const unsubscribe = store.subscribe(() =>
      seen.push(store.getSnapshot().flow?.steps.map((step) => step.status) ?? []),
    );

    const running = store.run(createFlow(request), bridge);
    expect(store.getSnapshot().busy).toBe(true);
    expect(await store.run(createFlow({ ...request, slug: 'other' }), bridge)).toBeNull();
    const failed = await running;

    // No subscriber: the store alone carried it.
    expect(failedStep(failed!)?.id).toBe('setup');
    const after = store.getSnapshot();
    expect(after).toMatchObject({ busy: false, runs: 1 });
    expect(after.flow).toBe(failed);
    expect(store.getSnapshot()).toBe(after);
    expect(seen).toContainEqual(['done', 'running', 'pending', 'pending']);
    unsubscribe();

    const retried = await store.run(after.flow!, bridge);
    expect(isDone(retried!)).toBe(true);
    expect(calls.filter((call) => call === 'systemSetup')).toHaveLength(2);
    expect(store.getSnapshot()).toMatchObject({ busy: false, runs: 2 });
    store.close();
    expect(store.getSnapshot().flow).toBeNull();
  });
});
