import type {
  AppUpdate,
  Bridge,
  CatalogChange,
  CatalogListing,
  CatalogUpdate,
  InstalledInfo,
  InstallResult,
  LogChunk,
  LogLine,
  PortInfo,
  ServiceInfo,
  Settings,
  SiteDetect,
  SiteInfo,
  StatusInfo,
  TrustInfo,
  TrustStores,
  Upgrade,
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
 *
 * States that only an upgrade or the network can bring are off by default
 * and turned on by the page's query string, for the visual check and the
 * journeys: `?mock-upgrade=engine` or `?mock-upgrade=app` (the two upgrade
 * banners), `?mock-app-update=1` (the app's update notice),
 * `?mock-port-conflict=1` (another program on MySQL's port),
 * `?mock-slow=<ms>` (each runtime install and the site setup take that long,
 * at most 10 s, so a journey can leave the Add site flow mid-way),
 * `?mock-setup-fails=1` (the first site setup fails, so Retry can resume) and
 * `?mock-folder-missing=<slug>` (that site's folder is gone when it is added).
 */

interface MockService extends ServiceInfo {
  pid: number | null;
}

interface CatalogVersion {
  name: string;
  version: string;
  license: string;
  notes: string | null;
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
  // A rebuild with no notes, so the update dialog's "no notes" text has a case.
  { name: 'nginx', version: '1.30.8-ck2', license: 'BSD-2-Clause', notes: null },
  { name: 'nginx', version: '1.30.8-ck1', license: 'BSD-2-Clause', notes: null },
  {
    name: 'php',
    version: '8.5.14-ck1',
    license: 'PHP-3.01',
    notes:
      'PHP 8.5.14: a security release.\n\n- Fixes a heap overflow in the multipart parser.\n- Fixes a crash in mb_convert_encoding with an invalid charset.',
  },
  { name: 'php', version: '8.5.13-ck1', license: 'PHP-3.01', notes: null },
  { name: 'mysql', version: '8.4.13.1-ck1', license: 'GPL-2.0-only', notes: null },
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

let storedSettings: Settings = { close_to_tray: true, theme: 'system', restore_at_login: true };
let startAtLogin = false;
let engineRestarted = false;
let setupFailed = false;
/** Requests "served" since the start, so Follow on a site's access log has lines to add. */
let followedRequests = 0;

/** One of the query-string switches above; null outside a browser (Vitest). */
function mockSwitch(name: string): string | null {
  if (typeof window === 'undefined') return null;
  return new URLSearchParams(window.location.search).get(name);
}

/** Waits `?mock-slow=<ms>` (capped at 10 s); no wait without the switch. */
function mockSlow(): Promise<void> {
  const ms = Math.min(Number(mockSwitch('mock-slow') ?? 0) || 0, 10_000);
  return ms > 0 ? new Promise((resolve) => setTimeout(resolve, ms)) : Promise.resolve();
}

function mockUpgrade(): Upgrade | null {
  const wanted = mockSwitch('mock-upgrade');
  if (wanted === 'app') return 'app';
  return wanted === 'engine' && !engineRestarted ? 'engine' : null;
}

function mockAppUpdate(): AppUpdate | null {
  return mockSwitch('mock-app-update') === '1'
    ? { version: '0.2.0', url: 'https://github.com/ckm-php/ckm-dev/releases/tag/v0.2.0' }
    : null;
}

const ENGINE_LOG: LogLine[] = [
  { text: '2026-12-09T09:14:02Z info supervisor 0.0.0-mock started, pid 4242', level: 'info' },
  { text: '2026-12-09T09:14:02Z info php-8-5: started, pid 2400', level: 'info' },
  { text: '2026-12-09T09:14:03Z info nginx: started, pid 2401', level: 'info' },
  {
    text: '2026-12-09T09:14:03Z warn nginx: took 1.8 s to answer on 127.0.0.1:8900',
    level: 'warning',
  },
  {
    text: '2026-12-09T09:20:41Z error mysql cannot start: port 13306 is already in use',
    level: 'error',
  },
];

const SERVICE_LOGS: Record<string, LogLine[]> = {
  nginx: [
    {
      text: '2026/12/09 09:14:03 [notice] 2401#0: using the "epoll" event method',
      level: 'info',
    },
    { text: '2026/12/09 09:14:03 [notice] 2401#0: start worker processes', level: 'info' },
    {
      text: '2026/12/09 09:31:12 [warn] 2401#0: conflicting server name "myapp.test" on 127.0.0.1:8900, ignored',
      level: 'warning',
    },
  ],
  'php-8-5': [
    { text: '[09-Dec-2026 09:14:02] NOTICE: fpm is running, pid 2400', level: 'info' },
    {
      text: '[09-Dec-2026 09:14:02] NOTICE: ready to handle connections',
      level: 'info',
    },
    {
      text: '[09-Dec-2026 09:40:17] WARNING: [pool www] server reached pm.max_children setting (5), consider raising it',
      level: 'warning',
    },
  ],
};

function accessLine(domain: string, n: number): LogLine {
  const paths = ['/', '/login', '/assets/app.css', '/api/users?page=2', '/favicon.ico'];
  const status = n % 5 === 4 ? 404 : 200;
  return {
    text: `127.0.0.1 - - [09/Dec/2026:09:${String(15 + (n % 40)).padStart(2, '0')}:10 +0000] "GET ${paths[n % paths.length]} HTTP/2.0" ${status} ${512 + n * 37} "https://${domain}:8443/" "Mozilla/5.0"`,
    level: null,
  };
}

function errorLines(site: SiteInfo): LogLine[] {
  return [
    {
      text: `2026/12/09 09:15:11 [error] 2402#0: *3 FastCGI sent in stderr: "PHP message: PHP Warning:  Undefined variable $user in ${site.root}/index.php on line 12" while reading response header from upstream, server: ${site.domain}`,
      level: 'error',
    },
    {
      text: `2026/12/09 09:19:40 [error] 2402#0: *9 open() "${site.root}/favicon.ico" failed (2: No such file or directory), server: ${site.domain}`,
      level: 'error',
    },
  ];
}

/** Each log's lines now; null for an id the list does not hold. */
function logLines(id: string): LogLine[] | null {
  if (id === 'engine') return ENGINE_LOG;
  if (id.startsWith('service:')) {
    const service = services.find((entry) => `service:${entry.id}` === id);
    return service ? (SERVICE_LOGS[service.id] ?? []) : null;
  }
  const site = sites.find(
    (entry) => id === `site:${entry.slug}:access` || id === `site:${entry.slug}:error`,
  );
  if (!site) return null;
  if (id.endsWith(':error')) return errorLines(site);
  return Array.from({ length: 12 + followedRequests }, (_, n) => accessLine(site.domain, n));
}

function byteLength(lines: LogLine[]): number {
  return lines.reduce((total, line) => total + new TextEncoder().encode(line.text).length + 1, 0);
}

function logChunk(id: string, lines: LogLine[], offset: number): LogChunk {
  return { id, lines, offset, reset: false, truncated: false };
}

function portsView(): PortInfo[] {
  const nginxRunning = services.some((entry) => entry.id === 'nginx' && entry.state === 'running');
  const web = (label: string, port: number): PortInfo =>
    nginxRunning
      ? { label, port, state: 'ck', service: 'nginx', holder: null }
      : { label, port, state: 'free', service: null, holder: null };
  const mysql: PortInfo =
    mockSwitch('mock-port-conflict') === '1'
      ? {
          label: 'MySQL',
          port: 13306,
          state: 'other',
          service: null,
          holder: 'mysqld (user mysql)',
        }
      : { label: 'MySQL', port: 13306, state: 'free', service: null, holder: null };
  return [web('HTTP', 8900), web('HTTPS', 8443), mysql];
}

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

/** `8.5.13-ck2` is upstream `8.5.13`, build 2, as the core splits it. */
function splitVersion(version: string): { upstream: string; build: number | null } {
  const match = /^(.*)-ck(\d+)$/.exec(version);
  return match
    ? { upstream: match[1], build: Number(match[2]) }
    : { upstream: version, build: null };
}

/** The catalog's list, with the installed and selected marks read fresh. */
function catalogView(): CatalogListing {
  const runtimes = catalogVersions.map((version) => {
    const found = installed.find(
      (row) => row.name === version.name && row.version === version.version,
    );
    return {
      ...version,
      ...splitVersion(version.version),
      installed: Boolean(found),
      selected: found?.selected ?? false,
    };
  });
  const updates = installed
    .filter((row) => row.selected)
    .flatMap((row): CatalogUpdate[] => {
      // Newest first; an update stays in its slot (a PHP line, MySQL 8.4.x), like the core's.
      const newer = catalogVersions.filter(
        (version) =>
          version.name === row.name &&
          slotOf(version.name, version.version) === slotOf(row.name, row.version) &&
          compareVersions(version.version, row.version) > 0,
      );
      const newest = newer[0];
      if (!newest) {
        return [];
      }
      const changes: CatalogChange[] = newer.map((version) => ({
        version: version.version,
        ...splitVersion(version.version),
        notes: version.notes,
      }));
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
          kind:
            splitVersion(newest.version).upstream === splitVersion(row.version).upstream
              ? 'rebuild'
              : 'upstream',
          changes,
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
    upgrade: mockUpgrade(),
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

/** The served folder: the site directory joined with the running directory. */
function webRoot(root: string, webDir: string): string {
  return webDir === '' ? root : `${root.replace(/\/+$/, '')}/${webDir}`;
}

/** HTTPS once the site has it on (the mock's certificate always exists), HTTP otherwise. */
function siteUrl(slug: string, https: boolean): string {
  return https ? `https://${slug}.test:8443/` : `http://${slug}.test:8900/`;
}

function findSite(slug: string): SiteInfo {
  const found = sites.find((row) => row.slug === slug);
  if (!found) {
    throw new Error(`site ${slug}: is not in the site list`);
  }
  return found;
}

function addSite(
  slug: string,
  root: string,
  php: string | null,
  frontController: boolean,
  webDir = '',
  https = true,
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
    url: siteUrl(slug, https),
    root,
    web_dir: webDir,
    web_root: webRoot(root, webDir),
    // `?mock-folder-missing=<slug>` shows the "Folder missing" state for that site.
    folder_missing: mockSwitch('mock-folder-missing') === slug,
    php_line: line,
    php_installed: installed.some(
      (row) => row.name === 'php' && row.version.startsWith(`${line}.`),
    ),
    front_controller: frontController,
    https,
    certificate_expires: https ? MOCK_CERTIFICATE_EXPIRES : null,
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
  restartService: (id) => {
    ensureSupervisor();
    const target = service(id);
    setRunning(target, false);
    setRunning(target, true);
    return Promise.resolve({ ...target });
  },
  installed: () => Promise.resolve(installed.map((row) => ({ ...row }))),
  catalog: () => Promise.resolve(catalogView()),
  refreshCatalog: () => Promise.resolve(catalogView()),
  installRuntime: async (name, requested) => {
    await mockSlow();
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
  siteAdd: async (slug, root, php, frontController, webDir, https) =>
    addSite(slug, root, php, frontController, webDir, https),
  siteScaffold: async (slug, root, php, frontController, webDir, https) =>
    addSite(slug, root, php, frontController, webDir, https),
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
  siteSetDirs: async (slug, root, webDir) => {
    const found = findSite(slug);
    // The core's shape rule, in short: relative, with no empty, `.` or `..` part.
    if (webDir !== '' && webDir.split('/').some((part) => ['', '.', '..'].includes(part))) {
      throw new Error(`site ${slug}: the running directory must be a folder inside the site`);
    }
    found.root = root;
    found.web_dir = webDir;
    found.web_root = webRoot(root, webDir);
    return { ...found };
  },
  siteSetHttps: async (slug, https) => {
    const found = findSite(slug);
    found.https = https;
    found.url = siteUrl(slug, https);
    found.certificate_expires = https ? MOCK_CERTIFICATE_EXPIRES : null;
    return { ...found };
  },
  siteDetect: async (root): Promise<SiteDetect> =>
    // A folder named `empty` has nothing to suggest; any other looks like a Laravel project.
    root.replace(/\/+$/, '').endsWith('/empty')
      ? { subfolders: [], web_dir: null, front_controller: false }
      : {
          subfolders: ['app', 'bootstrap', 'config', 'public', 'resources', 'routes', 'vendor'],
          web_dir: 'public',
          front_controller: true,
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
  trustStatus: (): Promise<TrustInfo> =>
    Promise.resolve({
      status: trustInstalled ? 'current' : 'not_installed',
      stores: trustStores(),
    }),
  trustRemove: () => {
    trustInstalled = false;
    return Promise.resolve({ status: 'removed' });
  },
  systemSetup: async () => {
    await mockSlow();
    if (mockSwitch('mock-setup-fails') === '1' && !setupFailed) {
      setupFailed = true;
      throw new Error('the system prompt was dismissed');
    }
    // Like the real command: the engine first (it creates the CA), then
    // nothing to prompt for when both are already in place.
    ensureSupervisor();
    const hostsWere = sites.length === 0 || hostsCurrent;
    const trustWas = trustInstalled;
    hostsCurrent = true;
    trustInstalled = true;
    return {
      hosts: hostsWere ? 'current' : 'synced',
      trust: trustWas ? 'current' : 'synced',
      elevated: !(hostsWere && trustWas),
      failed: [],
    };
  },
  logTail: async (id, maxBytes) => {
    const lines = logLines(id);
    if (lines === null) {
      throw new Error(`unknown log: ${id}`);
    }
    // Whole lines from the end, within the asked size.
    const kept: LogLine[] = [];
    let size = 0;
    for (const line of [...lines].reverse()) {
      size += new TextEncoder().encode(line.text).length + 1;
      if (maxBytes !== null && size > maxBytes) break;
      kept.unshift(line);
    }
    return { ...logChunk(id, kept, byteLength(lines)), truncated: kept.length < lines.length };
  },
  logRead: async (id, offset) => {
    if (logLines(id) === null) {
      throw new Error(`unknown log: ${id}`);
    }
    // A site's access log grows by one request per poll; the others stay as they are.
    if (id.endsWith(':access')) followedRequests += 1;
    const lines = logLines(id) ?? [];
    const size = byteLength(lines);
    if (offset > size) {
      return { ...logChunk(id, lines, size), reset: true };
    }
    let start = 0;
    let index = 0;
    while (index < lines.length && start < offset) {
      start += new TextEncoder().encode(lines[index].text).length + 1;
      index += 1;
    }
    return logChunk(id, lines.slice(index), size);
  },
  settings: () =>
    Promise.resolve({
      settings: { ...storedSettings },
      start_at_login: startAtLogin,
      start_at_login_supported: true,
      tray: true,
    }),
  saveSettings: (next) => {
    storedSettings = { ...next };
    return Promise.resolve({ ...storedSettings });
  },
  setStartAtLogin: (enabled) => {
    startAtLogin = enabled;
    return Promise.resolve(startAtLogin);
  },
  checkPorts: () => Promise.resolve(portsView()),
  openDataFolder: () => Promise.resolve(),
  appUpdate: () => Promise.resolve(mockAppUpdate()),
  openAppUpdate: async () => {
    if (mockAppUpdate() === null) {
      throw new Error('there is no newer CK Dev release to open');
    }
  },
  restartEngine: () => {
    engineRestarted = true;
    ensureSupervisor();
    return Promise.resolve(statusView());
  },
  reopenApp: () => Promise.resolve(),
  removeFromComputer: (purge) => {
    const engineStopped = supervisorRunning;
    const autostartRemoved = startAtLogin;
    supervisorRunning = false;
    for (const entry of services) {
      entry.state = 'stopped';
      entry.pid = null;
    }
    startAtLogin = false;
    return Promise.resolve({
      engine_stopped: engineStopped,
      autostart_removed: autostartRemoved,
      data_removed: purge,
      problems: [],
    });
  },
  quitApp: () => Promise.resolve(),
};

/** The newest installed PHP line, the add form's default. */
function newestInstalledLine(): string | null {
  const lines = installed
    .filter((row) => row.name === 'php')
    .map((row) => phpLine(row.version))
    .sort();
  return lines.length > 0 ? lines[lines.length - 1] : null;
}
