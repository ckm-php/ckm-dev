import type {
  Bridge,
  CatalogListing,
  InstalledInfo,
  InstallResult,
  ServiceInfo,
  SiteInfo,
  StatusInfo,
  TrustInfo,
  TrustStores,
} from './index';

/**
 * The mock bridge behind the "Mock data" label: a tiny in-memory app core
 * for tests and for browser development without Tauri. It mirrors the real
 * commands' shape and rules (round 25): no engine means no service rows
 * until something starts it; Start all starts what the sites need and Stop
 * all leaves the engine running; runtime actions work while it runs; one
 * version per slot (Nginx, MySQL, each PHP line), so a second install is
 * refused and an update replaces the old version; and the site setup
 * simulates success. It never touches a supervisor, a data folder or the
 * network, and it is kept out of production builds by the bridge selection.
 */

interface MockService extends ServiceInfo {
  pid: number | null;
}

interface CatalogVersion {
  name: string;
  version: string;
  license: string;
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

/** The signed catalog's versions, newest first per name. */
const catalogVersions: CatalogVersion[] = [
  { name: 'nginx', version: '1.30.8-ck2', license: 'BSD-2-Clause' },
  { name: 'nginx', version: '1.30.8-ck1', license: 'BSD-2-Clause' },
  { name: 'php', version: '8.5.13-ck1', license: 'PHP-3.01' },
  { name: 'mysql', version: '8.4.13.1-ck1', license: 'GPL-2.0-only' },
];

const supervisor = { pid: 4242, version: '0.0.0-mock' };

// The mock's sites, mirroring the real store's rules: a slug exists once,
// `php_installed` follows the installed runtimes, and the hosts and trust
// syncs answer like the real reads.
const sites: SiteInfo[] = [];
let hostsCurrent = true;
let trustInstalled = false;
let supervisorRunning = false;

/** A fixed expiry, so the mock's certificate badge never drifts. */
const MOCK_CERTIFICATE_EXPIRES = 1_924_905_600;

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

/** Dotted numbers first, then the `-ck<N>` revision, as the core reads them. */
function compareVersions(a: string, b: string): number {
  const [coreA, revisionA = '0'] = a.split('-ck');
  const [coreB, revisionB = '0'] = b.split('-ck');
  const numbersA = coreA.split('.').map(Number);
  const numbersB = coreB.split('.').map(Number);
  for (let index = 0; index < Math.max(numbersA.length, numbersB.length); index += 1) {
    const difference = (numbersA[index] ?? 0) - (numbersB[index] ?? 0);
    if (difference !== 0) {
      return difference;
    }
  }
  return Number(revisionA) - Number(revisionB);
}

/** The catalog's list, with the installed and selected marks read fresh. */
function catalogView(): CatalogListing {
  const runtimes = catalogVersions.map((version) => {
    const found = installed.find(
      (row) => row.name === version.name && row.version === version.version,
    );
    return { ...version, installed: Boolean(found), selected: found?.selected ?? false };
  });
  const updates = installed
    .filter((row) => row.selected)
    .flatMap((row) => {
      const newest = catalogVersions.find(
        (version) => version.name === row.name && compareVersions(version.version, row.version) > 0,
      );
      if (!newest) {
        return [];
      }
      return [
        {
          name: row.name,
          installed: row.version,
          newest: newest.version,
          newest_installed: runtimes.some(
            (runtime) =>
              runtime.name === newest.name &&
              runtime.version === newest.version &&
              runtime.installed,
          ),
        },
      ];
    });
  return {
    sequence: 4,
    expires: 4_102_444_800,
    expired: false,
    age_seconds: 90,
    runtimes,
    updates,
  };
}

function trustStores(): TrustStores {
  const status = trustInstalled ? 'current' : 'not_installed';
  return {
    system: status,
    nss: [{ label: 'browsers', status }],
    firefox_profiles: { profiles: 1, trusted: trustInstalled ? 1 : 0, unreadable: 0 },
  };
}

function statusView(): StatusInfo {
  return {
    supervisor: supervisorRunning ? supervisor : null,
    services: supervisorRunning ? services.map((entry) => ({ ...entry })) : [],
    boot_error: null,
  };
}

function setRunning(target: MockService, running: boolean): void {
  target.state = running ? 'running' : 'stopped';
  target.pid = running ? 2400 + services.indexOf(target) : null;
}

/** The PHP line of a version: `8.5.13-ck1` is `8.5`. */
function phpLine(version: string): string {
  return version.split('.').slice(0, 2).join('.');
}

/** The slot a version fills: Nginx and MySQL have one each, PHP one per line. */
function slotOf(name: string, version: string): string {
  return name === 'php' ? `php-${phpLine(version)}` : name;
}

/** What the sites need, in registry order: MySQL, each site's PHP line, Nginx. */
function neededServices(): MockService[] {
  const lines = new Set(sites.map((site) => `php-${site.php_line.replace('.', '-')}`));
  return services.filter(
    (entry) => entry.id === 'mysql' || entry.id === 'nginx' || lines.has(entry.id),
  );
}

function newestInCatalog(name: string): string | null {
  const versions = catalogVersions
    .filter((version) => version.name === name)
    .map((version) => version.version)
    .sort(compareVersions);
  return versions.length > 0 ? versions[versions.length - 1] : null;
}

function installResult(name: string, version: string, outcome: string): InstallResult {
  return { name, version, outcome, path: `/mock/runtimes/${name}/${version}` };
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

function addSite(
  slug: string,
  root: string,
  php: string | null,
  frontController: boolean,
): SiteInfo {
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
    url: `https://${slug}.test:8443/`,
    root,
    php_line: line,
    php_installed: installed.some(
      (row) => row.name === 'php' && row.version.startsWith(`${line}.`),
    ),
    front_controller: frontController,
    certificate_expires: MOCK_CERTIFICATE_EXPIRES,
  };
  sites.push(site);
  hostsCurrent = false;
  return { ...site };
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
  startAll: () => {
    ensureSupervisor();
    for (const target of neededServices()) {
      setRunning(target, true);
    }
    return Promise.resolve(statusView());
  },
  stopAll: () => {
    if (supervisorRunning) {
      // Nginx first, then the rest; the engine itself keeps running.
      const order = [...services]
        .reverse()
        .sort((a, b) => (a.id === 'nginx' ? -1 : b.id === 'nginx' ? 1 : 0));
      for (const target of order) {
        setRunning(target, false);
      }
    }
    return Promise.resolve(statusView());
  },
  startService: (id) => {
    ensureSupervisor();
    const target = service(id);
    setRunning(target, true);
    return Promise.resolve({ ...target });
  },
  stopService: (id) => {
    const target = service(id);
    setRunning(target, false);
    return Promise.resolve({ ...target });
  },
  installed: () => Promise.resolve(installed.map((row) => ({ ...row }))),
  catalog: () => Promise.resolve(catalogView()),
  refreshCatalog: () => Promise.resolve(catalogView()),
  installRuntime: async (name, requested) => {
    let version = requested;
    if (version === null) {
      if (name !== 'nginx' && name !== 'mysql') {
        throw new Error(
          `${name} needs a version; name one, as in \`ck install ${name} <version>\``,
        );
      }
      version = newestInCatalog(name);
      if (version === null) {
        throw new Error(`the catalog offers no ${name} for this computer`);
      }
    }
    if (installed.some((row) => row.name === name && row.version === version)) {
      return installResult(name, version, 'already-present');
    }
    const slot = slotOf(name, version);
    const occupant = installed.find((row) => slotOf(row.name, row.version) === slot);
    if (occupant) {
      throw new Error(`${name} ${occupant.version} is already installed; update it instead`);
    }
    installed.push({ name, version, selected: true });
    return installResult(name, version, 'installed');
  },
  updateRuntime: async (name, version) => {
    const slot = slotOf(name, version);
    const current = installed.find((row) => slotOf(row.name, row.version) === slot);
    if (!current) {
      throw new Error(`${name} is not installed; install it first`);
    }
    const order = compareVersions(version, current.version);
    if (order === 0) {
      return { name, version, outcome: 'current' };
    }
    if (order < 0) {
      throw new Error(
        `${name} ${version} is older than ${current.version}; updates only move forward`,
      );
    }
    // The new version replaces the old one once it runs.
    current.version = version;
    current.selected = true;
    return { name, version, outcome: 'selected' };
  },
  uninstallRuntime: async (name, version) => {
    const found = entry(name, version);
    const siblings = installed.filter(
      (row) => slotOf(row.name, row.version) === slotOf(name, version),
    );
    if (found.selected && siblings.length > 1) {
      throw new Error(`${name} ${version} is selected; use another version first`);
    }
    installed.splice(installed.indexOf(found), 1);
    return { name, version, outcome: 'uninstalled' };
  },
  applyRestart: () => {
    const wasRunning = supervisorRunning;
    const running = services.filter((entry) => entry.state === 'running').map(({ id }) => id);
    supervisorRunning = false;
    for (const entry of services) {
      entry.state = 'stopped';
      entry.pid = null;
    }
    ensureSupervisor();
    for (const id of running) {
      const target = service(id);
      target.state = 'running';
      target.pid = 2400 + services.indexOf(target);
    }
    return Promise.resolve({
      supervisor_was_running: wasRunning,
      restarted: running,
      failed: [],
      services: services.map((entry) => ({ ...entry })),
    });
  },
  sites: () => Promise.resolve(sites.map((site) => ({ ...site }))),
  siteAdd: async (slug, root, php, frontController) => addSite(slug, root, php, frontController),
  siteScaffold: async (slug, root, php, frontController) =>
    addSite(slug, root, php, frontController),
  siteOpen: async (slug) => {
    const found = sites.find((row) => row.slug === slug);
    if (!found) {
      throw new Error(`site ${slug}: is not in the site list`);
    }
    return found.url;
  },
  siteOpenFolder: async (slug) => {
    if (!sites.some((row) => row.slug === slug)) {
      throw new Error(`site ${slug}: is not in the site list`);
    }
  },
  siteOpenTerminal: async (slug) => {
    if (!sites.some((row) => row.slug === slug)) {
      throw new Error(`site ${slug}: is not in the site list`);
    }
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
    return { ...found };
  },
  siteRemove: async (slug) => {
    const index = sites.findIndex((row) => row.slug === slug);
    if (index === -1) {
      throw new Error(`site ${slug}: is not in the site list`);
    }
    sites.splice(index, 1);
    hostsCurrent = false;
    return { status: 'removed' };
  },
  pickFolder: () => Promise.resolve('/mock-home/code/myapp'),
  hostsStatus: () =>
    Promise.resolve({ status: sites.length === 0 || hostsCurrent ? 'current' : 'needs_sync' }),
  hostsSync: () => {
    hostsCurrent = true;
    return Promise.resolve({ status: sites.length === 0 ? 'current' : 'synced' });
  },
  trustStatus: (): Promise<TrustInfo> =>
    Promise.resolve({
      status: trustInstalled ? 'current' : 'not_installed',
      stores: trustStores(),
    }),
  trustSync: () => {
    trustInstalled = true;
    return Promise.resolve({ status: 'synced' });
  },
  trustRemove: () => {
    trustInstalled = false;
    return Promise.resolve({ status: 'removed' });
  },
  systemSetup: () => {
    // Like the real command: the engine first (it creates the CA), then
    // nothing to prompt for when both are already in place.
    ensureSupervisor();
    const hostsWere = sites.length === 0 || hostsCurrent;
    const trustWas = trustInstalled;
    hostsCurrent = true;
    trustInstalled = true;
    return Promise.resolve({
      hosts: hostsWere ? 'current' : 'synced',
      trust: trustWas ? 'current' : 'synced',
      elevated: !(hostsWere && trustWas),
      failed: [],
    });
  },
};

/** The newest installed PHP line, the add form's default. */
function newestInstalledLine(): string | null {
  const lines = installed
    .filter((row) => row.name === 'php')
    .map((row) => phpLine(row.version))
    .sort();
  return lines.length > 0 ? lines[lines.length - 1] : null;
}
