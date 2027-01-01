import type {
  AppUpdate,
  AppUpdatePhase,
  Bridge,
  CatalogChange,
  CatalogListing,
  CatalogUpdate,
  ConfigText,
  FolderReason,
  InstalledInfo,
  InstallResult,
  LogChunk,
  LogLine,
  MysqlSettings,
  NginxSettings,
  NodeManager,
  PhpExtensionInfo,
  PhpSettings,
  PhpSettingsInfo,
  PortInfo,
  PasswordStatus,
  RewritePreset,
  RewritePresetId,
  RewriteId,
  ServiceInfo,
  ServiceSettingsInfo,
  Settings,
  SiteDetect,
  SiteInfo,
  SiteRewrite,
  StatusInfo,
  TerminalChoice,
  TerminalChoices,
  TerminalCommandsStatus,
  TerminalToolState,
  TrustInfo,
  TrustStores,
  Upgrade,
} from './index';
import type { PasswordDatabase } from '../state/databasePassword';
import { compareVersions, parseVersion } from '../operation';
import { isSiteService } from '../state/runtimeGroups';

/**
 * The mock bridge behind the "Mock data" label: a tiny in-memory app core
 * for tests and for browser development without Tauri. It mirrors the real
 * commands' shape and rules: no engine means no service rows
 * until something starts it; Start all starts what the sites need and Stop
 * all leaves the engine running; runtime actions work while it runs; one
 * version per slot (Nginx, MySQL, PostgreSQL, Valkey, Mailpit, phpMyAdmin, Adminer, each PHP
 * line, each Node major),
 * so a second install is refused and an update replaces the old version; and the site setup
 * simulates success. Runtime settings saves are kept in memory after a
 * light check (post ≥ upload); the real saves also restart the engine and
 * roll back when the check fails. A URL rewrite save checks custom rules'
 * braces only and counts as applied while Nginx runs. It never touches a supervisor, a data folder or the
 * network, and it is kept out of production builds by the bridge selection.
 *
 * States that only an upgrade or the network can bring are off by default
 * and turned on by the page's query string, for the visual check and the
 * journeys: `?mock-upgrade=engine` or `?mock-upgrade=app` (the two upgrade
 * banners), `?mock-app-update=available` (or `=1`: the app's update offer; `downloading`,
 * `password`, `installing`, `installed` or `failed` pin that phase, see `mockAppUpdatePhase`),
 * `?mock-installed=all` (every catalog runtime already installed: MySQL, PostgreSQL, phpMyAdmin,
 * Adminer, Mailpit, Valkey and Composer beside PHP and Nginx, with their services),
 * `?mock-postgresql-password=1` (PostgreSQL already asks for a password),
 * `?mock-startup=<slug>` (that site has a start-up command when it is added),
 * `?mock-port-conflict=1` (another program on MySQL's port),
 * `?mock-slow=<ms>` (each runtime install and the site setup take that long,
 * at most 10 s, so a journey can leave the Add site flow mid-way),
 * `?mock-setup-fails=1` (the first site setup fails, so Retry can resume),
 * `?mock-folder-missing=<slug>` (that site's folder is gone when it is added;
 * `&mock-folder-reason=links_outside`, `inside_data` or `dollar` names another folder rule),
 * `?mock-settings-rollback=1` (a valid settings save fails its check after the restart and the
 * previous settings come back, with the service's last log lines),
 * `?mock-command-foreign=composer` (`~/.local/bin/composer` is the user's own file),
 * `?mock-command-first=php` (another `php` comes before CK Dev's on PATH),
 * `?mock-command-off-path=1` (`~/.local/bin` is not on PATH),
 * `?mock-command-linked=1` (`~/.local/bin` is a link, so no command is written there),
 * `?mock-node-manager=nvm` (another Node manager's folder is in the home folder; `fnm`, `volta`
 * or `asdf`) and
 * `?mock-http-only=1` (the trust word follows the real rule: `not_needed` while no site uses
 * HTTPS and the CA is not trusted, and the site setup leaves the CA out).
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
    restarts: 0,
    restart_at: null,
  },
  {
    id: 'nginx',
    state: 'stopped',
    pid: null,
    port: 8900,
    since: null,
    protected: false,
    restarts: 0,
    restart_at: null,
  },
];

const installed: InstalledInfo[] = [
  { name: 'php', version: '8.5.13-ck1', selected: true },
  { name: 'nginx', version: '1.30.8-ck1', selected: true },
  { name: 'node', version: '22.24.0-20261230-01', selected: true },
  { name: 'node', version: '16.20.2-20261230-01', selected: true },
];

/**
 * The runtimes whose install registers a service of their own, as the real engine does at its
 * restart; PHP 8.5 and Nginx are registered from the start.
 */
const SERVICE_TEMPLATES: Record<string, Pick<MockService, 'port' | 'protected'>> = {
  mysql: { port: 13306, protected: true },
  postgresql: { port: 15432, protected: true },
  valkey: { port: 16379, protected: true },
  mailpit: { port: 11025, protected: false },
};

/** Registers `name`'s service, stopped, when it has one and it is missing. */
function registerService(name: string): void {
  const template = Object.hasOwn(SERVICE_TEMPLATES, name) ? SERVICE_TEMPLATES[name] : undefined;
  if (!template || services.some((entry) => entry.id === name)) return;
  services.push({
    id: name,
    state: 'stopped',
    pid: null,
    since: null,
    restarts: 0,
    restart_at: null,
    ...template,
  });
}

/** Drops `name`'s service once its last version is gone. */
function unregisterService(name: string): void {
  if (!Object.hasOwn(SERVICE_TEMPLATES, name)) return;
  if (installed.some((row) => row.name === name)) return;
  const index = services.findIndex((entry) => entry.id === name);
  if (index !== -1) services.splice(index, 1);
}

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
  // Older lines that are not installed, so the PHP page lists them with Install.
  { name: 'php', version: '8.4.29-20261228-01', license: 'PHP-3.01', notes: null },
  { name: 'php', version: '8.0.30-20261228-01', license: 'PHP-3.01', notes: null },
  { name: 'mysql', version: '8.4.13.1-ck1', license: 'GPL-2.0-only', notes: null },
  { name: 'postgresql', version: '18.7-20261230-01', license: 'PostgreSQL', notes: null },
  { name: 'valkey', version: '9.2.2-ck1', license: 'BSD-3-Clause', notes: null },
  { name: 'mailpit', version: '1.35.1-ck1', license: 'MIT', notes: null },
  { name: 'phpmyadmin', version: '5.2.3-ck1', license: 'GPL-2.0-only', notes: null },
  {
    name: 'adminer',
    version: '6.3.4-20261231-01',
    license: 'Apache-2.0 OR GPL-2.0-only',
    notes: null,
  },
  { name: 'composer', version: '2.11.4-ck1', license: 'MIT', notes: null },
  { name: 'node', version: '26.15.1-20261230-01', license: 'MIT', notes: null },
  { name: 'node', version: '24.24.0-20261230-01', license: 'MIT', notes: null },
  { name: 'node', version: '22.24.0-20261230-01', license: 'MIT', notes: null },
  { name: 'node', version: '20.20.2-20261230-01', license: 'MIT', notes: null },
  { name: 'node', version: '18.20.8-20261230-01', license: 'MIT', notes: null },
  { name: 'node', version: '16.20.2-20261230-01', license: 'MIT', notes: null },
];

/**
 * The runtimes `installRuntime(name, null)` fills with the catalog's newest, as `SINGLE_SLOTS`
 * and `TOOLS`.
 */
const NEWEST_BY_DEFAULT = [
  'nginx',
  'mysql',
  'postgresql',
  'valkey',
  'mailpit',
  'phpmyadmin',
  'adminer',
  'composer',
];

/** `?mock-installed=all`: the newest of every other runtime is on disk from the start. */
if (mockSwitch('mock-installed') === 'all') {
  for (const name of NEWEST_BY_DEFAULT.filter((entry) => entry !== 'nginx')) {
    const version = newestInCatalog(name);
    if (version === null) continue;
    installed.push({ name, version, selected: true });
    registerService(name);
  }
}

const supervisor = { pid: 4242, version: '0.0.0-mock' };

// The mock's sites, mirroring the real store's rules: a slug exists once,
// `php_installed` follows the installed runtimes, and the hosts and trust
// syncs answer like the real reads.
const sites: SiteInfo[] = [];
let hostsCurrent = true;
let trustInstalled = false;
let supervisorRunning = false;
/** Each password choice; null until changed, then its query switch no longer counts. */
const passwords: Record<PasswordDatabase, boolean | null> = { postgresql: null, mysql: null };

const ADMINER_NEEDS_PHP = 'Adminer needs PHP 8.0 or newer. Install one from the PHP page first.';

/** Stand-ins for the core's rewrite presets. */
const REWRITE_PRESETS: RewritePreset[] = [
  {
    id: 'clean_urls',
    label: 'Clean URLs (.php)',
    rules: [
      'location / {',
      '    error_page 404 = @php_extensionless;',
      '}',
      'location @php_extensionless {',
      '    rewrite ^(.*[^/])$ $1.php last;',
      '    return 404;',
      '}',
    ].join('\n'),
  },
  {
    id: 'front_controller',
    label: 'Front controller (index.php; Laravel, Symfony, WordPress)',
    rules: ['location / {', '    try_files $uri $uri/ /index.php?$query_string;', '}'].join('\n'),
  },
  { id: 'none', label: 'None', rules: '' },
];

/** The rewrite a save keeps, refused like the core: rules for `custom` only, braces balanced. */
function mockRewrite(slug: string, preset: RewriteId, rules: string | null): SiteRewrite {
  if (preset === 'custom') {
    if (rules === null) throw new Error(`site ${slug}: custom rules are missing`);
    let depth = 0;
    for (const char of rules) {
      depth += char === '{' ? 1 : char === '}' ? -1 : 0;
      if (depth < 0) break;
    }
    if (depth !== 0) throw new Error(`site ${slug}: the braces in the rules do not match`);
    return { preset, rules };
  }
  const found = REWRITE_PRESETS.find((entry) => entry.id === preset);
  if (!found || rules !== null) {
    throw new Error(`site ${slug}: that URL rewrite preset takes no rules of its own`);
  }
  return { preset, rules: found.rules };
}

/** A fixed expiry, so the mock's certificate badge never drifts. */
const MOCK_CERTIFICATE_EXPIRES = 1_924_905_600;

let storedSettings: Settings = { close_to_tray: true, theme: 'system', restore_at_login: true };
let startAtLogin = false;
const MOCK_TERMINALS: TerminalChoice[] = [
  { id: 'system', label: 'System default' },
  { id: 'gnome-terminal', label: 'GNOME Terminal' },
  { id: 'ptyxis', label: 'Ptyxis' },
];
let terminal = 'system';
/** Each terminal command and the runtime it runs, as the core lists them. */
const MOCK_COMMANDS: readonly (readonly [tool: string, runtime: string])[] = [
  ['php', 'php'],
  ['composer', 'composer'],
  ['mysql', 'mysql'],
  ['mysqldump', 'mysql'],
  ['mysqladmin', 'mysql'],
  ['mysqlcheck', 'mysql'],
  ['mysqlimport', 'mysql'],
  ['mysqlshow', 'mysql'],
  ['mysqlslap', 'mysql'],
  ['mysqlbinlog', 'mysql'],
  ['mysql_config_editor', 'mysql'],
  ['valkey-cli', 'valkey'],
  ['redis-cli', 'valkey'],
  ['node', 'node'],
  ['npm', 'node'],
  ['npx', 'node'],
  ['corepack', 'node'],
  ['psql', 'postgresql'],
  ['pg_dump', 'postgresql'],
  ['pg_dumpall', 'postgresql'],
  ['pg_restore', 'postgresql'],
  ['createdb', 'postgresql'],
  ['dropdb', 'postgresql'],
  ['createuser', 'postgresql'],
  ['dropuser', 'postgresql'],
  ['pg_isready', 'postgresql'],
];
let commandsOn = true;
let engineRestarted = false;
let setupFailed = false;
/** Requests "served" since the start, so Follow on a site's access log has lines to add. */
let followedRequests = 0;

/** Each PHP line's stored settings, and the Nginx and MySQL basics: only what was set. */
const phpSettingsStore = new Map<string, PhpSettings>();
let nginxSettings: NginxSettings = {};
let mysqlSettings: MysqlSettings = {};

/** One of the query-string switches above; null outside a browser (Vitest). */
function mockSwitch(name: string): string | null {
  if (typeof window === 'undefined') return null;
  return new URLSearchParams(window.location.search).get(name);
}

/** `?mock-folder-reason=<reason>` for a refused site's folder; `missing` by default. */
function mockFolderReason(): FolderReason {
  const wanted = mockSwitch('mock-folder-reason');
  const reasons: FolderReason[] = ['missing', 'links_outside', 'inside_data', 'dollar'];
  return reasons.find((reason) => reason === wanted) ?? 'missing';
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

/** The phases `?mock-app-update=<phase>` can show; `1` is the older spelling of `available`. */
const APP_UPDATE_PHASES: readonly AppUpdatePhase[] = [
  'available',
  'downloading',
  'password',
  'installing',
  'installed',
  'failed',
];

/** Why the mock's update stops, for `?mock-app-update=failed` and its retry. */
const MOCK_APP_UPDATE_FAILURE =
  'apt-get could not install CK Dev 0.2.0 (exit 100): E: Sub-process /usr/bin/dpkg returned an error code (1); CK Dev 0.1.0 is still installed';

/** The phases an install moves through before it ends, in order. */
const APP_UPDATE_STEPS: readonly AppUpdatePhase[] = ['downloading', 'password', 'installing'];

/**
 * The app update's phase the page asked for; null without the switch (no offer). A pinned phase
 * stays as it is for the visual check; only `available` and `failed` can install, and `failed`'s
 * retry fails again at the install.
 */
function mockAppUpdatePhase(): AppUpdatePhase | null {
  const wanted = mockSwitch('mock-app-update');
  if (wanted === '1') return 'available';
  return APP_UPDATE_PHASES.find((phase) => phase === wanted) ?? null;
}

/** An install the mock ran, for the switch it ran under (a new switch value starts over). */
let appUpdateRun: { pinned: AppUpdatePhase; phase: AppUpdatePhase; error: string | null } | null =
  null;
const appUpdateListeners = new Set<(update: AppUpdate | null) => void>();

function mockAppUpdate(): AppUpdate | null {
  const pinned = mockAppUpdatePhase();
  if (pinned === null) return null;
  const run = appUpdateRun?.pinned === pinned ? appUpdateRun : null;
  return {
    version: '0.2.0',
    url: 'https://github.com/ckm-php/ckm-dev/releases/tag/v0.2.0',
    notes:
      'CK Dev 0.2.0\n\n- Updates install from inside the app, with one password prompt.\n- New PHP, Database and Mail pages.',
    size: 11_450_168,
    can_install: true,
    phase: run?.phase ?? pinned,
    error: run ? run.error : pinned === 'failed' ? MOCK_APP_UPDATE_FAILURE : null,
  };
}

/** Moves the mock's install to `phase` and tells every listener, as the app core's event does. */
function setAppUpdatePhase(
  pinned: AppUpdatePhase,
  phase: AppUpdatePhase,
  error: string | null,
): void {
  appUpdateRun = { pinned, phase, error };
  const update = mockAppUpdate();
  for (const listener of appUpdateListeners) listener(update);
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
  mysql: [
    {
      text: '2026-12-09T09:14:02.481Z 0 [System] [MY-010116] [Server] mysqld (mysqld 8.4.13) starting as process 2402',
      level: 'info',
    },
    {
      text: "2026-12-09T09:14:03.112Z 0 [System] [MY-010931] [Server] mysqld: ready for connections. Version: '8.4.13'  socket: 'mysql.sock'  port: 13306",
      level: 'info',
    },
  ],
  postgresql: [
    {
      text: '2026-12-09 09:14:02.481 UTC [2404] LOG:  starting PostgreSQL 18.7',
      level: 'info',
    },
    {
      text: '2026-12-09 09:14:02.730 UTC [2404] LOG:  database system is ready to accept connections',
      level: 'info',
    },
  ],
  valkey: [
    { text: '2403:M 09 Dec 2026 09:14:02.517 * Server initialized', level: 'info' },
    { text: '2403:M 09 Dec 2026 09:14:02.518 * Ready to accept connections tcp', level: 'info' },
  ],
  mailpit: [
    {
      text: 'time="2026/12/09 09:14:02" level=info msg="[smtpd] starting on 127.0.0.1:11025"',
      level: 'info',
    },
    {
      text: 'time="2026/12/09 09:14:02" level=info msg="[http] accessible via http://127.0.0.1:18025/"',
      level: 'info',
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

const STARTUP_LOG: LogLine[] = [
  { text: 'Forwarding 127.0.0.1:15433 to the database server', level: null },
];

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
    if (!service) return null;
    return SERVICE_LOGS[service.id] ?? (isSiteService(service.id) ? STARTUP_LOG : []);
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
  const free = (label: string, port: number): PortInfo => ({
    label,
    port,
    state: 'free',
    service: null,
    holder: null,
  });
  return [
    web('HTTP', 8900),
    web('HTTPS', 8443),
    mysql,
    free('PostgreSQL', 15432),
    free('Valkey', 16379),
    free('Mailpit SMTP', 11025),
    free('Mailpit inbox', 18025),
  ];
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

/** A version's upstream part and build label (`2`, `2026-12-27`, `2026-12-27 #2`), as the core's. */
function splitVersion(version: string): { upstream: string; build: string | null } {
  const { upstream, build } = parseVersion(version);
  if (build === null) {
    return { upstream, build: null };
  }
  if (build.kind === 'ck') {
    return { upstream, build: String(build.number) };
  }
  const date = `${build.date.slice(0, 4)}-${build.date.slice(4, 6)}-${build.date.slice(6)}`;
  return { upstream, build: build.number === 1 ? date : `${date} #${build.number}` };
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
      const changes: CatalogChange[] = newer.map((version, index) => {
        const split = splitVersion(version.version);
        const below = newer[index + 1]?.version ?? row.version;
        return {
          version: version.version,
          ...split,
          rebuild: split.upstream === splitVersion(below).upstream,
          notes: version.notes,
        };
      });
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

/**
 * The slot a version fills: Nginx, MySQL, PostgreSQL, Valkey and Mailpit have one each, PHP one
 * per line and Node one per major.
 */
function slotOf(name: string, version: string): string {
  if (name === 'php') return `php-${phpLine(version)}`;
  return name === 'node' ? `node-${version.split('.')[0]}` : name;
}

/**
 * What the sites need, in registry order: MySQL, PostgreSQL, each site's PHP line, Nginx and
 * each site's start-up command.
 */
function neededServices(): MockService[] {
  const lines = new Set(sites.map((site) => `php-${site.php_line.replace('.', '-')}`));
  return services.filter(
    (entry) =>
      ['mysql', 'postgresql', 'nginx'].includes(entry.id) ||
      lines.has(entry.id) ||
      isSiteService(entry.id),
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
  rewrite: RewritePresetId,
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
  const refused = mockSwitch('mock-folder-missing') === slug;
  const site: SiteInfo = {
    slug,
    domain: `${slug}.test`,
    url: siteUrl(slug, https),
    root,
    web_dir: webDir,
    web_root: webRoot(root, webDir),
    // `?mock-folder-missing=<slug>` shows the refused-folder state for that site.
    folder_missing: refused,
    folder_reason: refused ? mockFolderReason() : null,
    php_line: line,
    php_installed: installed.some(
      (row) => row.name === 'php' && row.version.startsWith(`${line}.`),
    ),
    node: null,
    rewrite: mockRewrite(slug, rewrite, null),
    https,
    certificate_expires: https ? MOCK_CERTIFICATE_EXPIRES : null,
    startup: null,
  };
  if (mockSwitch('mock-startup') === slug) {
    setStartup(site, 'exec ssh -N -L 15433:db.internal:5432 tunnel', 15433);
  }
  sites.push(site);
  hostsCurrent = false;
  return { ...site };
}

/** Sets or clears a site's start-up command and registers its service, stopped. */
function setStartup(site: SiteInfo, script: string | null, port: number | null): void {
  dropStartupService(site);
  if (script === null) {
    site.startup = null;
    return;
  }
  const id = `site-${site.slug.slice(0, 18)}-00000000`;
  site.startup = { script, port, service: id };
  services.push({
    id,
    state: 'stopped',
    pid: null,
    port: port ?? 0,
    since: null,
    protected: false,
    last_error: null,
    restarts: 0,
    restart_at: null,
  });
}

function dropStartupService(site: SiteInfo): void {
  const index = services.findIndex((entry) => entry.id === site.startup?.service);
  if (index !== -1) services.splice(index, 1);
}

/** The core's rules for a start-up command, in short. */
function startupProblem(script: string, port: number | null): string | null {
  if (script.trim() === '') return 'the start-up script is empty';
  if (new TextEncoder().encode(script).length > 4096) return 'the start-up script is too long';
  if (port !== null && (port < 1024 || port > 65535)) {
    return `the start-up port ${port} is not from 1024 to 65535`;
  }
  return null;
}

function passwordStatus(database: PasswordDatabase): PasswordStatus {
  const password = passwords[database] ?? mockSwitch(`mock-${database}-password`) === '1';
  return { password, unavailable: null };
}

/** A password change goes to the running server, as in the core. */
function changeMockPassword(
  database: PasswordDatabase,
  password: boolean,
): Promise<PasswordStatus> {
  const running = services.some((entry) => entry.id === database && entry.state === 'running');
  if (!supervisorRunning || !running) {
    return Promise.reject(
      new Error(
        database === 'mysql'
          ? 'MySQL is not running: start it, then change the password again'
          : 'PostgreSQL is not running; start it, then try again',
      ),
    );
  }
  passwords[database] = password;
  return Promise.resolve(passwordStatus(database));
}

/** A set under the core's rule. */
function setMockPassword(database: PasswordDatabase, password: string): Promise<PasswordStatus> {
  return /^[!-~]{8,128}$/.test(password)
    ? changeMockPassword(database, true)
    : Promise.reject(new Error('password: it must be 8 to 128 characters with no spaces'));
}

function terminalChoices(): TerminalChoices {
  return { selected: terminal, choices: MOCK_TERMINALS.map((choice) => ({ ...choice })) };
}

function terminalCommandsStatus(): TerminalCommandsStatus {
  const onPath = mockSwitch('mock-command-off-path') !== '1';
  const tools = MOCK_COMMANDS.map(([tool, runtime]) => {
    let state: TerminalToolState = 'not_installed';
    if (installed.some((row) => row.name === runtime)) {
      if (mockSwitch('mock-command-foreign') === tool) state = 'foreign';
      else state = commandsOn ? 'ours' : 'missing';
    }
    return { tool, state };
  });
  const shadowed = mockSwitch('mock-command-first');
  return {
    enabled: commandsOn,
    dir_on_path: onPath,
    first_on_path: tools
      .filter(({ tool, state }) => onPath && state === 'ours' && tool === shadowed)
      .map(({ tool }) => ({ tool, path: `/usr/bin/${tool}` })),
    tools,
    problem: mockSwitch('mock-command-linked') === '1' ? 'bin_dir_linked' : null,
  };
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
      if (!NEWEST_BY_DEFAULT.includes(name)) {
        throw new Error(`${name} needs a version; choose one of the catalog's ${name} versions`);
      }
      version = newestInCatalog(name);
      if (version === null) {
        throw new Error(`the catalog offers no ${name} for this computer`);
      }
    }
    if (name === 'adminer' && !hasPhp8()) {
      throw new Error(ADMINER_NEEDS_PHP);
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
    registerService(name);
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
    unregisterService(name);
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
  siteAdd: async (slug, root, php, rewrite, webDir, https) =>
    addSite(slug, root, php, rewrite, webDir, https),
  siteScaffold: async (slug, root, php, rewrite, webDir, https) =>
    addSite(slug, root, php, rewrite, webDir, https),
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
  siteSetNode: async (slug, major) => {
    const found = findSite(slug);
    found.node = major;
    return { ...found };
  },
  nodeManagers: () => {
    const wanted = mockSwitch('mock-node-manager');
    const managers: NodeManager[] = ['nvm', 'fnm', 'volta', 'asdf'];
    return Promise.resolve(managers.filter((manager) => manager === wanted));
  },
  siteRewritePresets: () => Promise.resolve(REWRITE_PRESETS.map((preset) => ({ ...preset }))),
  siteSetRewrite: async (slug, preset, rules) => {
    const found = findSite(slug);
    try {
      found.rewrite = mockRewrite(slug, preset, rules);
    } catch (error) {
      // As the core marks a refusal that wrote nothing.
      throw Object.assign(error as Error, { code: 'internal', unchanged: true });
    }
    const applied =
      supervisorRunning &&
      services.some((entry) => entry.id === 'nginx' && entry.state === 'running');
    return { site: { ...found }, applied };
  },
  siteSetStartup: async (slug, script, port) => {
    const found = findSite(slug);
    const problem = script === null ? null : startupProblem(script, port);
    if (problem !== null) {
      throw Object.assign(new Error(`site ${slug}: ${problem}`), {
        code: 'internal',
        unchanged: true,
      });
    }
    setStartup(found, script, port);
    const apply = await mockBridge.applyRestart();
    const started = found.startup ? await mockBridge.startService(found.startup.service) : null;
    return { site: { ...found }, apply, service: started, start_error: null };
  },
  siteDetect: async (root): Promise<SiteDetect> =>
    // A folder named `empty` has nothing to suggest; any other looks like a Laravel project.
    root.replace(/\/+$/, '').endsWith('/empty')
      ? { subfolders: [], web_dir: null, rewrite: 'clean_urls' }
      : {
          subfolders: ['app', 'bootstrap', 'config', 'public', 'resources', 'routes', 'vendor'],
          web_dir: 'public',
          rewrite: 'front_controller',
        },
  siteRemove: async (slug) => {
    const index = sites.findIndex((row) => row.slug === slug);
    if (index === -1) {
      throw new Error(`site ${slug}: is not in the site list`);
    }
    dropStartupService(sites[index]);
    sites.splice(index, 1);
    hostsCurrent = false;
    return { status: 'removed', startup_error: null, apply_error: null };
  },
  pickFolder: () => Promise.resolve('/mock-home/code/myapp'),
  hostsStatus: () =>
    Promise.resolve({ status: sites.length === 0 || hostsCurrent ? 'current' : 'needs_sync' }),
  trustStatus: (): Promise<TrustInfo> =>
    Promise.resolve({
      status: trustWord(),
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
    // Under `?mock-http-only=1` the CA comes with the first HTTPS site, as in the real setup.
    const trustNeeded = mockSwitch('mock-http-only') !== '1' || sites.some((site) => site.https);
    trustInstalled = trustInstalled || trustNeeded;
    const trustSkipped = !trustWas && !trustNeeded;
    return {
      hosts: hostsWere ? 'current' : 'synced',
      trust: trustWas ? 'current' : trustSkipped ? 'not_needed' : 'synced',
      elevated: !(hostsWere && (trustWas || trustSkipped)),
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
  phpSettings: async (line) => phpSettingsInfo(line),
  savePhpSettings: async (line, settings) => {
    phpSettingsInfo(line);
    const upload = settings.ini?.upload_max_filesize_mb ?? 2;
    const post = settings.ini?.post_max_size_mb ?? 8;
    if (post < upload) {
      throw new Error(
        `post_max_size_mb: ${post} MB is below upload_max_filesize_mb (${upload} MB)`,
      );
    }
    failRollback(`php-${line.replace('.', '-')}`);
    phpSettingsStore.set(line, structuredClone(settings));
    return phpSettingsInfo(line);
  },
  serviceSettings: async (name) => serviceSettingsInfo(name),
  saveServiceSettings: async (saved) => {
    failRollback(saved.name);
    if (saved.name === 'nginx') {
      nginxSettings = { ...saved.settings };
    } else {
      mysqlSettings = { ...saved.settings };
    }
    return serviceSettingsInfo(saved.name);
  },
  configView: async (id): Promise<ConfigText> => {
    const text = MOCK_CONFIGS[id] ?? phpConfig(id);
    if (text === null) {
      throw new Error(`unknown config: ${id}`);
    }
    return { id, text };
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
  terminalChoices: () => Promise.resolve(terminalChoices()),
  setTerminal: async (id) => {
    if (!MOCK_TERMINALS.some((choice) => choice.id === id)) {
      throw new Error(`unknown terminal: ${id}`);
    }
    terminal = id;
    return terminalChoices();
  },
  terminalCommandsStatus: () => Promise.resolve(terminalCommandsStatus()),
  terminalCommandsSet: (enabled) => {
    commandsOn = enabled;
    return Promise.resolve(terminalCommandsStatus());
  },
  checkPorts: () => Promise.resolve(portsView()),
  openMailInbox: () => {
    if (!installed.some((row) => row.name === 'mailpit')) {
      return Promise.reject(new Error('Mailpit is not installed; install it first'));
    }
    ensureSupervisor();
    for (const entry of services) {
      if (entry.id === 'mailpit') {
        setRunning(entry, true);
      }
    }
    return Promise.resolve();
  },
  openPhpMyAdmin: () => {
    if (!installed.some((row) => row.name === 'phpmyadmin')) {
      return Promise.reject(new Error('phpMyAdmin is not installed; install it first'));
    }
    const lines = installed
      .filter((row) => row.name === 'php')
      .map((row) => phpLine(row.version))
      .sort(compareVersions);
    const newest = lines.length > 0 ? `php-${lines[lines.length - 1].replace('.', '-')}` : null;
    ensureSupervisor();
    for (const target of services) {
      if (target.id === 'mysql' || target.id === 'nginx' || target.id === newest) {
        setRunning(target, true);
      }
    }
    return Promise.resolve();
  },
  openAdminer: (target) => {
    const database = target === 'redis' ? 'valkey' : 'postgresql';
    const refusal = !installed.some((row) => row.name === 'adminer')
      ? 'Adminer is not installed; install it first'
      : !hasPhp8()
        ? ADMINER_NEEDS_PHP
        : !installed.some((row) => row.name === database)
          ? `${database === 'valkey' ? 'Redis (Valkey)' : 'PostgreSQL'} is not installed; install it from the Database page first`
          : null;
    if (refusal !== null) {
      return Promise.reject(new Error(refusal));
    }
    const php = `php-${newestInstalledLine()?.replace('.', '-')}`;
    ensureSupervisor();
    for (const entry of services) {
      if (entry.id === database || entry.id === 'nginx' || entry.id === php) {
        setRunning(entry, true);
      }
    }
    return Promise.resolve();
  },
  postgresqlPasswordStatus: () => Promise.resolve(passwordStatus('postgresql')),
  postgresqlPasswordSet: (password) => setMockPassword('postgresql', password),
  postgresqlPasswordClear: () => changeMockPassword('postgresql', false),
  postgresqlPasswordGenerate: () => Promise.resolve('Mk7rQ2xVb9TnLp4sWd8hFj3c'),
  mysqlPasswordStatus: () => Promise.resolve(passwordStatus('mysql')),
  mysqlPasswordSet: (password) => setMockPassword('mysql', password),
  mysqlPasswordClear: () => changeMockPassword('mysql', false),
  openDataFolder: () => Promise.resolve(),
  openNotices: () => Promise.resolve(),
  appUpdate: () => Promise.resolve(mockAppUpdate()),
  installAppUpdate: async () => {
    const pinned = mockAppUpdatePhase();
    const current = mockAppUpdate();
    if (pinned === null || current === null) {
      throw new Error('the catalog offers no newer CK Dev for this computer');
    }
    if (current.phase !== 'available' && current.phase !== 'failed') {
      throw new Error(
        current.phase === 'installed'
          ? 'CK Dev 0.2.0 is installed; open CK Dev again from the menu'
          : 'the CK Dev update is already running',
      );
    }
    for (const phase of APP_UPDATE_STEPS) {
      setAppUpdatePhase(pinned, phase, null);
      await mockSlow();
    }
    if (pinned === 'failed') {
      setAppUpdatePhase(pinned, 'failed', MOCK_APP_UPDATE_FAILURE);
      throw new Error(MOCK_APP_UPDATE_FAILURE);
    }
    // The real window closes here and the new version opens.
    setAppUpdatePhase(pinned, 'installed', null);
  },
  onAppUpdate: (listener) => {
    appUpdateListeners.add(listener);
    return () => {
      appUpdateListeners.delete(listener);
    };
  },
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

/** Whether a PHP line Adminer runs on is installed. */
function hasPhp8(): boolean {
  return Number(newestInstalledLine() ?? 0) >= 8;
}

/** The newest installed PHP line, the add form's default. */
function newestInstalledLine(): string | null {
  const lines = installed
    .filter((row) => row.name === 'php')
    .map((row) => phpLine(row.version))
    .sort();
  return lines.length > 0 ? lines[lines.length - 1] : null;
}

/** The last lines of a service's log after a failed start, as the rollback error quotes them. */
const ROLLBACK_LOG: Record<string, { failure: string; lines: string[] }> = {
  nginx: {
    failure: 'nginx failed to start: it exited with status 1.',
    lines: [
      '2026/12/10 09:41:07 [emerg] 48213#0: bind() to 127.0.0.1:8900 failed (98: Address already in use)',
      '2026/12/10 09:41:07 [emerg] 48213#0: still could not bind()',
    ],
  },
  mysql: {
    failure: 'mysql failed to start: it exited with status 1.',
    lines: [
      '2026-12-10T09:41:07.512Z 0 [ERROR] [MY-010119] [Server] Aborting',
      '2026-12-10T09:41:07.913Z 0 [System] [MY-010910] [Server] Shutdown complete.',
    ],
  },
};

/**
 * `?mock-settings-rollback=1`: the app core's answer when the saved settings fail their check
 * after the restart. The first sentence is the failure; the log lines follow, as `apply_settings`
 * reports them.
 */
function failRollback(service: string) {
  if (mockSwitch('mock-settings-rollback') !== '1') return;
  if (service.startsWith('php-')) {
    throw {
      code: 'internal',
      message:
        'The settings were not kept, so the previous ones are back: PHP refused the settings: ' +
        'Warning: Invalid "memory_limit" setting. Invalid quantity "abc": no valid leading ' +
        'digits, interpreting as "0" for backwards compatibility in Unknown on line 0',
    };
  }
  const log = ROLLBACK_LOG[service];
  throw {
    code: 'internal',
    message: [
      `The settings were not kept, so the previous ones are back: ${log.failure}`,
      `The last lines of the ${service} log:`,
      ...log.lines,
    ].join('\n'),
  };
}

/** `?mock-http-only=1`: the real trust word, `not_needed` while no site needs the CA. */
function trustWord(): string {
  if (trustInstalled) return 'current';
  const needed = sites.some((site) => site.https);
  return mockSwitch('mock-http-only') === '1' && !needed ? 'not_needed' : 'not_installed';
}

/** The build's extensions of the mock's PHP, by class. */
const MOCK_EXTENSIONS: Record<PhpExtensionInfo['class'], string[]> = {
  builtin: ['core', 'ctype', 'date', 'dom', 'fileinfo', 'filter', 'hash', 'json', 'pcre'],
  default: [
    'bcmath',
    'curl',
    'gd',
    'intl',
    'mbstring',
    'opcache',
    'openssl',
    'pdo_mysql',
    'pdo_pgsql',
    'pgsql',
    'zip',
  ],
  optional: ['gmp', 'soap', 'xsl'],
};

/** One PHP line's form; an unknown or uninstalled line is refused, as the real store does. */
function phpSettingsInfo(line: string): PhpSettingsInfo {
  if (!installed.some((row) => row.name === 'php' && phpLine(row.version) === line)) {
    throw new Error(`'${line}' is not a PHP line CK Dev runs`);
  }
  const settings = structuredClone(phpSettingsStore.get(line) ?? {});
  const enable = settings.extensions?.enable ?? [];
  const disable = settings.extensions?.disable ?? [];
  const extensions = (Object.keys(MOCK_EXTENSIONS) as PhpExtensionInfo['class'][]).flatMap((kind) =>
    MOCK_EXTENSIONS[kind].map((name) => ({
      name,
      class: kind,
      enabled:
        kind === 'builtin' ||
        (!disable.includes(name) && (kind === 'default' || enable.includes(name))),
    })),
  );
  extensions.sort((a, b) => a.name.localeCompare(b.name));
  return {
    line,
    settings,
    defaults: {
      ini: {
        memory_limit_mb: 128,
        upload_max_filesize_mb: 2,
        post_max_size_mb: 8,
        max_execution_time: 30,
        max_input_vars: 1000,
        display_errors: true,
        short_open_tag: true,
        opcache_enable: true,
        error_reporting: 'all',
        date_timezone: 'UTC',
      },
      fpm: {
        pm: 'dynamic',
        max_children: 5,
        start_servers: 2,
        min_spare_servers: 1,
        max_spare_servers: 3,
        request_terminate_timeout: 0,
      },
    },
    extensions,
  };
}

function serviceSettingsInfo(name: string): ServiceSettingsInfo {
  if (name === 'nginx') {
    return {
      name,
      settings: { ...nginxSettings },
      defaults: { client_max_body_size_mb: 64, keepalive_timeout: 75 },
    };
  }
  if (name === 'mysql') {
    return {
      name,
      settings: { ...mysqlSettings },
      defaults: {
        max_connections: 151,
        innodb_buffer_pool_size_mb: 128,
        max_allowed_packet_mb: 64,
      },
    };
  }
  throw new Error(`'${name}' has no settings: only nginx and mysql do`);
}

const MOCK_CONFIGS: Record<string, string> = {
  nginx:
    '# Generated by CK Dev (mock).\nworker_processes 1;\n\nhttp {\n    client_max_body_size 64m;\n}\n',
  mysql: '# Generated by CK Dev (mock).\n[mysqld]\nbind-address = 127.0.0.1\nport = 13306\n',
  postgresql: "# Generated by CK Dev (mock).\nlisten_addresses = '127.0.0.1'\nport = 15432\n",
  'postgresql-hba':
    '# Generated by CK Dev (mock).\nlocal all all trust\nhost all all 127.0.0.1/32 trust\n',
  valkey: '# Generated by CK Dev (mock).\nbind 127.0.0.1\nprotected-mode yes\nport 16379\n',
};

/** The mock ini or pool of an installed line; null for any other id. */
function phpConfig(id: string): string | null {
  const match = /^php-(ini|fpm):(\d+\.\d+)$/.exec(id);
  if (!match || !installed.some((row) => row.name === 'php' && phpLine(row.version) === match[2])) {
    return null;
  }
  return match[1] === 'ini'
    ? `; Generated by CK Dev for PHP ${match[2]} (mock).\ndate.timezone = UTC\n`
    : `; Generated by CK Dev for PHP ${match[2]} (mock).\n[www]\npm = dynamic\npm.max_children = 5\n`;
}
