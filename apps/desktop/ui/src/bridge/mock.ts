import type { Bridge, InstalledInfo, ServiceInfo, SiteInfo, StatusInfo } from './index';

/**
 * The mock bridge behind the "Mock data" label: a tiny in-memory app core
 * for tests and for browser development without Tauri. It mirrors the real
 * commands' shape and rules: no supervisor means no service rows until it
 * is started, a maintenance action needs the supervisor stopped, update
 * needs an installed version of the component, and only a selected version
 * with siblings refuses to uninstall. It never touches a supervisor, a data
 * folder or the network, and it is kept out of production builds by the
 * bridge selection.
 */

interface MockService extends ServiceInfo {
  pid: number | null;
}

const services: MockService[] = [
  {
    id: 'php-8-5',
    state: 'stopped',
    pid: null,
    port: 19085,
    since: null,
    protected: false,
  },
  {
    id: 'nginx',
    state: 'stopped',
    pid: null,
    port: 8900,
    since: null,
    protected: false,
  },
];

const installed: InstalledInfo[] = [
  { name: 'php', version: '8.5.13-ck1', selected: true },
  { name: 'nginx', version: '1.30.8-ck1', selected: true },
];

const supervisor = { pid: 4242, version: '0.0.0-mock' };

// The mock's sites, mirroring the real store's rules: a slug exists once,
// `php_installed` follows the installed runtimes, and the hosts and trust
// syncs answer like the real reads.
const sites: SiteInfo[] = [];
let hostsCurrent = true;
let trustInstalled = false;
let supervisorRunning = false;

function service(id: string): MockService {
  const found = services.find((entry) => entry.id === id);
  if (!found) {
    throw new Error(`unknown service: ${id}`);
  }
  return found;
}

function entry(name: string, version: string): InstalledInfo {
  const found = installed.find((row) => row.name === name && row.version === version);
  if (!found) {
    throw new Error(`${name} ${version} is not installed`);
  }
  return found;
}

/** The maintenance commands need the supervisor stopped, like the core. */
function requireStoppedSupervisor(): void {
  if (supervisorRunning) {
    throw new Error('runtime maintenance requires a stopped supervisor; stop it first');
  }
}

function statusView(): StatusInfo {
  return {
    supervisor: supervisorRunning ? supervisor : null,
    services: supervisorRunning ? [...services] : [],
  };
}

function ensureSupervisor(): void {
  if (!supervisorRunning) {
    supervisorRunning = true;
    for (const entry of services) {
      entry.state = 'stopped';
      entry.pid = null;
    }
  }
}

export const mockBridge: Bridge = {
  appInfo: () => Promise.resolve({ name: 'CK Dev', version: '0.0.0-mock' }),
  paths: () =>
    Promise.resolve({
      build: 'debug',
      profile: 'isolated',
      home: '/mock-home',
      data: '/mock-home/ck-dev',
      endpoint: null,
    }),
  status: () => Promise.resolve(statusView()),
  startSupervisor: () => {
    ensureSupervisor();
    return Promise.resolve(statusView());
  },
  startService: (id) => {
    ensureSupervisor();
    const target = service(id);
    target.state = 'running';
    target.pid = 2400 + services.indexOf(target);
    return Promise.resolve({ ...target });
  },
  stopService: (id) => {
    const target = service(id);
    target.state = 'stopped';
    target.pid = null;
    return Promise.resolve({ ...target });
  },
  stopSupervisor: () => {
    supervisorRunning = false;
    for (const entry of services) {
      entry.state = 'stopped';
      entry.pid = null;
    }
    return Promise.resolve(true);
  },
  installed: () => Promise.resolve([...installed]),
  installRuntime: (name, version) => {
    const found = installed.find((row) => row.name === name && row.version === version);
    if (found) {
      return Promise.resolve({
        name,
        version,
        outcome: 'already-present',
        path: `/mock/runtimes/${name}/${version}`,
      });
    }
    installed.push({ name, version, selected: false });
    return Promise.resolve({
      name,
      version,
      outcome: 'installed',
      path: `/mock/runtimes/${name}/${version}`,
    });
  },
  updateRuntime: async (name, version) => {
    requireStoppedSupervisor();
    if (!installed.some((row) => row.name === name)) {
      throw new Error(`${name} is not installed; install it first`);
    }
    await mockBridge.installRuntime(name, version);
    for (const row of installed) {
      if (row.name === name) {
        row.selected = row.version === version;
      }
    }
    return { name, version, outcome: 'selected' };
  },
  useRuntime: async (name, version) => {
    requireStoppedSupervisor();
    entry(name, version);
    for (const row of installed) {
      if (row.name === name) {
        row.selected = row.version === version;
      }
    }
    return { name, version, outcome: 'selected' };
  },
  uninstallRuntime: async (name, version) => {
    requireStoppedSupervisor();
    const found = entry(name, version);
    const siblings = installed.filter((row) => row.name === name);
    if (found.selected && siblings.length > 1) {
      throw new Error(`${name} ${version} is selected; use another version first`);
    }
    installed.splice(installed.indexOf(found), 1);
    return { name, version, outcome: 'uninstalled' };
  },
  sites: () => Promise.resolve([...sites]),
  siteAdd: async (slug, root, php, frontController) => {
    if (sites.some((row) => row.slug === slug)) {
      throw new Error(`site ${slug}: already exists; remove it first`);
    }
    const line = php ?? newestInstalledLine();
    if (line === null) {
      throw new Error('no PHP line is installed to default to; pick one or install PHP first');
    }
    const site: SiteInfo = {
      slug,
      domain: `${slug}.test`,
      root,
      php_line: line,
      php_installed: installed.some(
        (row) => row.name === 'php' && row.version.startsWith(`${line}.`),
      ),
      front_controller: frontController,
    };
    sites.push(site);
    hostsCurrent = false;
    return Promise.resolve({ ...site });
  },
  siteLine: async (slug, line) => {
    const found = sites.find((row) => row.slug === slug);
    if (!found) {
      throw new Error(`site ${slug}: is not in the site list`);
    }
    found.php_line = line;
    found.php_installed = installed.some(
      (row) => row.name === 'php' && row.version.startsWith(`${line}.`),
    );
    return Promise.resolve({ ...found });
  },
  siteRemove: async (slug) => {
    const index = sites.findIndex((row) => row.slug === slug);
    if (index === -1) {
      throw new Error(`site ${slug}: is not in the site list`);
    }
    sites.splice(index, 1);
    hostsCurrent = false;
    return Promise.resolve({ status: 'removed' });
  },
  hostsStatus: () =>
    Promise.resolve({ status: sites.length === 0 || hostsCurrent ? 'current' : 'needs_sync' }),
  hostsSync: () => {
    hostsCurrent = true;
    return Promise.resolve({ status: sites.length === 0 ? 'current' : 'synced' });
  },
  trustStatus: () => Promise.resolve({ status: trustInstalled ? 'current' : 'not_installed' }),
  trustSync: () => {
    trustInstalled = true;
    return Promise.resolve({ status: 'synced' });
  },
  trustRemove: () => {
    trustInstalled = false;
    return Promise.resolve({ status: 'removed' });
  },
};

/** The newest installed PHP line, the add form's default. */
function newestInstalledLine(): string | null {
  const lines = installed
    .filter((row) => row.name === 'php')
    .map((row) => row.version.split('.').slice(0, 2).join('.'))
    .sort();
  return lines.length > 0 ? lines[lines.length - 1] : null;
}
