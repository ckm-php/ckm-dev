import { isTauri } from '@tauri-apps/api/core';
import { phpSlot } from '../nav';
import { type BridgeFailure, canStart, errorMessage } from './errors';
import { shouldUseMock } from './select';
import { tauriBridge } from './tauri';

export interface AppInfo {
  name: string;
  version: string;
}

export interface PathsInfo {
  build: string;
  profile: string;
  home: string;
  data: string;
  endpoint: string | null;
}

export interface SupervisorInfo {
  pid: number;
  version: string;
}

export interface ServiceInfo {
  id: string;
  state: string;
  pid: number | null;
  port: number;
  since: string | null;
  protected: boolean;
  /** The most recent failure, cleared by the next successful start. */
  last_error?: string | null;
  /** Automatic crash restarts since the user last started or stopped it. */
  restarts?: number;
  /** RFC 3339 time of the pending restart. */
  restart_at?: string | null;
}

/** `app`: its file was replaced (reopen). `engine`: the running engine is older. */
export type Upgrade = 'engine' | 'app';

export interface StatusInfo {
  supervisor: SupervisorInfo | null;
  services: ServiceInfo[];
  boot_error: BridgeFailure | null;
  upgrade: Upgrade | null;
}

export interface InstalledInfo {
  name: string;
  version: string;
  selected: boolean;
}

export interface InstallResult {
  name: string;
  version: string;
  outcome: string;
  path: string;
}

export interface RuntimeChange {
  name: string;
  version: string;
  outcome: string;
}

export interface SiteInfo {
  slug: string;
  domain: string;
  /** HTTPS once the certificate exists, else HTTP. */
  url: string;
  root: string;
  /** Relative to `root`; empty serves `root`. */
  web_dir: string;
  web_root: string;
  /** A folder rule is broken, so the site answers 503. */
  folder_missing: boolean;
  /** Absent or null from an older app core. */
  folder_reason?: FolderReason | null;
  php_line: string;
  php_installed: boolean;
  node: string | null;
  rewrite: SiteRewrite;
  https: boolean;
  /** Unix seconds. */
  certificate_expires: number | null;
  startup: SiteStartup | null;
}

/** Its state and log are the engine service `service`. */
export interface SiteStartup {
  script: string;
  port: number | null;
  service: string;
}

/** `service` and `start_error` describe the explicit start; both null once removed. */
export interface StartupSaved {
  site: SiteInfo;
  apply: ApplyResult;
  service: ServiceInfo | null;
  start_error: { code: string; message: string } | null;
}

/** `startup_error`: the command could not be stopped. `apply_error`: the serving restart failed. */
export interface SiteRemoved {
  status: 'removed';
  startup_error: { code: string; message: string } | null;
  apply_error: { code: string; message: string } | null;
}

/** The URL rewrite presets (the core's `Rewrite` ids). */
export type RewritePresetId = 'clean_urls' | 'front_controller' | 'none';

export type RewriteId = RewritePresetId | 'custom';

/** `rules` is the text the Nginx server block gets. */
export interface SiteRewrite {
  preset: RewriteId;
  rules: string;
}

export interface RewritePreset {
  id: RewritePresetId;
  label: string;
  rules: string;
}

/** Another Node version manager found in the home folder (the core's `NodeManager`). */
export type NodeManager = 'nvm' | 'fnm' | 'volta' | 'asdf';

/** `applied` is false when it waits for Nginx's next start. */
export interface RewriteSaved {
  site: SiteInfo;
  applied: boolean;
}

/** Why a site's folder is not served (the core's `FolderProblem`). */
export type FolderReason = 'missing' | 'links_outside' | 'inside_data' | 'dollar';

/** What `siteDetect` finds in a picked folder, to prefill the Add site form. */
export interface SiteDetect {
  /** First level only, sorted. */
  subfolders: string[];
  /** Null means the folder itself. */
  web_dir: string | null;
  rewrite: RewritePresetId;
}

/** One version the signed catalog offers this computer. */
export interface CatalogRow {
  name: string;
  /** Full version, as runtime actions take it. */
  version: string;
  /** Without our build tag, as shown. */
  upstream: string;
  /** Such as `2`, `2026-12-27` or `2026-12-27 #2`. */
  build: string | null;
  license: string;
  /** Plain text; never render as markup. */
  notes: string | null;
  installed: boolean;
  selected: boolean;
  /** Newest offered for its slot. */
  newest: boolean;
  /** False for phpMyAdmin, Adminer, Composer and Node. */
  own_service: boolean;
  tool: boolean;
}

/** A new upstream version, or the same one in a newer build of ours. */
export type UpdateKind = 'upstream' | 'rebuild';

/** One catalog version an update moves past. */
export interface CatalogChange {
  version: string;
  upstream: string;
  build: string | null;
  /** Only our build differs from the version below it. */
  rebuild?: boolean;
  notes: string | null;
}

/** A selected installed runtime with a newer catalog version. */
export interface CatalogUpdate {
  name: string;
  installed: string;
  newest: string;
  /** Already on disk, so updating only selects it. */
  newest_installed: boolean;
  kind: UpdateKind;
  /** Newest first, so skipped notes show too. */
  changes: CatalogChange[];
}

/** The Runtimes panel in one read. */
export interface CatalogListing {
  sequence: number;
  expires: number;
  expired: boolean;
  age_seconds: number | null;
  runtimes: CatalogRow[];
  updates: CatalogUpdate[];
}

/** One service that did not come back after Apply changes & restart. */
export interface ApplyFailure {
  service: string;
  reason: string;
}

/** What Apply changes & restart did. */
export interface ApplyResult {
  supervisor_was_running: boolean;
  /** Nothing was ever left running (D32). */
  first_run: boolean;
  restarted: string[];
  failed: ApplyFailure[];
  services: ServiceInfo[];
}

/** One browser NSS database and its verdict. */
export interface TrustStore {
  label: string;
  status: string;
}

/** The Firefox profiles that hold a certificate database. */
export interface FirefoxStores {
  profiles: number;
  trusted: number;
  unreadable: number;
}

/** Each store that reads the local CA, on its own. */
export interface TrustStores {
  system: string;
  nss: TrustStore[];
  firefox_profiles: FirefoxStores;
}

/** A user trust store a sync or removal could not change, and why. */
export interface StoreFailure {
  store: string;
  reason: string;
}

/** `current` or `synced` for each. */
export interface SetupResult {
  hosts: string;
  trust: string;
  /** Whether the one system prompt ran. */
  elevated: boolean;
  failed: StoreFailure[];
}

/** `current`, `needs_sync`, `synced`, `not_installed` or `removed`. */
export interface SyncInfo {
  status: string;
  /** Trust sync and removal only. */
  failed?: StoreFailure[];
}

/** The trust check: the summary word plus every store on its own. */
export interface TrustInfo extends SyncInfo {
  stores: TrustStores;
  /** The CA key is gone: the engine cannot start until `repairHttps`. */
  ca_key_missing: boolean;
}

/** Guessed from the line's text. */
export type LogLevel = 'error' | 'warning' | 'info' | 'debug';

export interface LogLine {
  /** Control and bidi characters are already replaced. */
  text: string;
  level: LogLevel | null;
}

/** At most 256 KiB of whole lines. */
export interface LogChunk {
  id: string;
  lines: LogLine[];
  offset: number;
  /** The log was rotated. */
  reset: boolean;
  truncated: boolean;
}

export type Theme = 'system' | 'light' | 'dark';

/** What the Settings page stores (`<data>/state/settings.json`). */
export interface Settings {
  close_to_tray: boolean;
  theme: Theme;
  restore_at_login: boolean;
}

/** The Settings page in one read. */
export interface SettingsInfo {
  settings: Settings;
  /** The autostart entry is ours and enabled. */
  start_at_login: boolean;
  /** Linux only so far (also the port check). */
  start_at_login_supported: boolean;
  tray: boolean;
}

export interface TerminalChoice {
  id: string;
  label: string;
}

/** The terminal Open terminal uses, and what can be chosen. */
export interface TerminalChoices {
  selected: string;
  choices: TerminalChoice[];
}

/** A command's file in `~/.local/bin`; `not_installed` when its runtime is not on this computer. */
export type TerminalToolState = 'missing' | 'ours' | 'foreign' | 'not_installed';

/** Commands by their own names (`php`, `composer`, `mysql`, ...). */
export interface TerminalCommandsStatus {
  enabled: boolean;
  dir_on_path: boolean;
  /** Commands that another program on `PATH` shadows. */
  first_on_path: { tool: string; path: string }[];
  tools: { tool: string; state: TerminalToolState }[];
  /** `~/.local` or `~/.local/bin` is a link, so nothing is written. */
  problem: 'bin_dir_linked' | null;
}

/** `free`, `ck` (held by CK Dev), `other` (another program) or `unknown`. */
export type PortState = 'free' | 'ck' | 'other' | 'unknown';

/** One port the engine needs and who holds it. */
export interface PortInfo {
  label: string;
  port: number;
  state: PortState;
  service: string | null;
  holder: string | null;
}

/** `password`: the system prompt is open; `installing`: root installs its own verified copy. */
export type AppUpdatePhase =
  'available' | 'downloading' | 'password' | 'installing' | 'installed' | 'unconfirmed' | 'failed';

/** A newer CK Dev release from the signed catalog, and where its in-app update is. */
export interface AppUpdate {
  version: string;
  /** Built by the core from the version; the fallback for any failure. */
  url: string;
  /** Shown before Update. */
  notes: string;
  /** Bytes. */
  size: number;
  /** False off Linux or without the package or pkexec; then offer the release page. */
  can_install: boolean;
  phase: AppUpdatePhase;
  /** Why it stopped, or why the window could not reopen. */
  error: string | null;
}

/** What "Remove CK Dev from this computer" did. */
export interface UninstallResult {
  engine_stopped: boolean;
  autostart_removed: boolean;
  data_removed: boolean;
  /** Steps that failed; the others still ran. */
  problems: string[];
}

/** `error_reporting`: `E_ALL`, `E_ALL & ~E_DEPRECATED`, or the fatal errors only. */
export type PhpErrorReporting = 'all' | 'no_deprecated' | 'errors_only';

/** A field left out keeps PHP's default. Times are seconds. */
export interface PhpIniSettings {
  /** -1 (no limit) or 16-65536. */
  memory_limit_mb?: number;
  /** At most `post_max_size_mb`. */
  upload_max_filesize_mb?: number;
  /** At least `upload_max_filesize_mb`. */
  post_max_size_mb?: number;
  /** 0 means no limit. */
  max_execution_time?: number;
  /** 0–86400. */
  max_input_time?: number;
  /** 1–1000000. */
  max_input_vars?: number;
  display_errors?: boolean;
  short_open_tag?: boolean;
  opcache_enable?: boolean;
  error_reporting?: PhpErrorReporting;
  date_timezone?: string;
}

export type FpmMode = 'static' | 'dynamic' | 'ondemand';

/** For `dynamic`: min spare ≤ start ≤ max spare ≤ max children. */
export interface FpmSettings {
  pm?: FpmMode;
  max_children?: number;
  start_servers?: number;
  min_spare_servers?: number;
  max_spare_servers?: number;
  /** 0 means no limit. */
  request_terminate_timeout?: number;
}

/** (defaults ∪ enable) − disable. */
export interface ExtensionChoices {
  enable?: string[];
  disable?: string[];
}

/** Only what the user set. */
export interface PhpSettings {
  ini?: PhpIniSettings;
  fpm?: FpmSettings;
  extensions?: ExtensionChoices;
  /** Max 8 KiB; no sections or `extension=` lines. */
  directives?: string;
}

/** `default` is on unless disabled; `optional` only when enabled. */
export type ExtensionClass = 'builtin' | 'default' | 'optional';

export interface PhpExtensionInfo {
  name: string;
  class: ExtensionClass;
  enabled: boolean;
}

/** One PHP line's settings form in one read. */
export interface PhpSettingsInfo {
  line: string;
  settings: PhpSettings;
  /** What unset fields mean. PHP's -1 for `max_input_time` follows execution time. */
  defaults: { ini: PhpIniSettings; fpm: FpmSettings };
  extensions: PhpExtensionInfo[];
}

/** A field left out keeps the generated value. */
export interface NginxSettings {
  /** 1–65536. */
  client_max_body_size_mb?: number;
  /** Seconds; 0 turns keep-alive off. */
  keepalive_timeout?: number;
}

/** A field left out keeps MySQL's value. */
export interface MysqlSettings {
  /** 1–100000. */
  max_connections?: number;
  /** 16–65536. */
  innodb_buffer_pool_size_mb?: number;
  /** 1–1024. */
  max_allowed_packet_mb?: number;
}

/** A service with a basics form. */
export type ServiceSettingsName = 'nginx' | 'mysql';

/** Whether 127.0.0.1 asks for a password. */
export interface PasswordStatus {
  password: boolean;
  /** Why a password cannot be changed here; null when it can. */
  unavailable: string | null;
}

/** What Adminer opens on. */
export type AdminerTarget = 'postgresql' | 'redis';

/** One service's settings, as saved. */
export type ServiceSettings =
  { name: 'nginx'; settings: NginxSettings } | { name: 'mysql'; settings: MysqlSettings };

/** One service's settings form in one read: what the user set and the defaults. */
export type ServiceSettingsInfo =
  | { name: 'nginx'; settings: NginxSettings; defaults: NginxSettings }
  | { name: 'mysql'; settings: MysqlSettings; defaults: MysqlSettings };

/** Never a path, and never phpMyAdmin's config. */
export type ConfigId =
  | `php-ini:${string}`
  | `php-fpm:${string}`
  | 'nginx'
  | 'mysql'
  | 'postgresql'
  | 'postgresql-hba'
  | 'valkey';

export interface ConfigText {
  id: string;
  /** Null until the engine started with the runtime installed. */
  text: string | null;
}

/** Everything the UI asks the app core. The mock is for tests and browser development. */
export interface Bridge {
  appInfo(): Promise<AppInfo>;
  paths(): Promise<PathsInfo>;
  status(): Promise<StatusInfo>;
  /** Starts what the sites need, each only if installed. */
  startAll(): Promise<StatusInfo>;
  /** Nginx first; the engine keeps running. */
  stopAll(): Promise<StatusInfo>;
  startService(id: string): Promise<ServiceInfo>;
  stopService(id: string): Promise<ServiceInfo>;
  /** As one engine action. */
  restartService(id: string): Promise<ServiceInfo>;
  installed(): Promise<InstalledInfo[]>;
  /** Verified cache only; null before the first fetch. */
  catalog(): Promise<CatalogListing | null>;
  refreshCatalog(): Promise<CatalogListing>;
  /**
   * Null installs the newest. A second version of a service or patch is refused; so is Adminer
   * without PHP 8.0+. Composer and Node leave the engine running.
   */
  installRuntime(name: string, version: string | null): Promise<InstallResult>;
  /** Rolls back if the service does not start. Composer and Node take the newest of their line. */
  updateRuntime(name: string, version: string): Promise<RuntimeChange>;
  uninstallRuntime(name: string, version: string): Promise<RuntimeChange>;
  applyRestart(): Promise<ApplyResult>;
  sites(): Promise<SiteInfo[]>;
  /** `webDir` defaults to `''`, `https` to true. */
  siteAdd(
    slug: string,
    root: string,
    php: string | null,
    rewrite: RewritePresetId,
    webDir?: string,
    https?: boolean,
  ): Promise<SiteInfo>;
  siteScaffold(
    slug: string,
    root: string,
    php: string | null,
    rewrite: RewritePresetId,
    webDir?: string,
    https?: boolean,
  ): Promise<SiteInfo>;
  siteOpen(slug: string): Promise<string>;
  siteOpenFolder(slug: string): Promise<void>;
  /** Linux. */
  siteOpenTerminal(slug: string): Promise<void>;
  siteLine(slug: string, line: string): Promise<SiteInfo>;
  /** Served at the next engine start. */
  siteSetDirs(slug: string, root: string, webDir: string): Promise<SiteInfo>;
  /** Served at the next engine start. Off never removes the CA. */
  siteSetHttps(slug: string, https: boolean): Promise<SiteInfo>;
  siteSetNode(slug: string, major: string | null): Promise<SiteInfo>;
  /** Reads only folder existence. */
  nodeManagers(): Promise<NodeManager[]>;
  /** A null `script` removes it. A refusal rejects with `unchanged`. Linux and macOS. */
  siteSetStartup(slug: string, script: string | null, port: number | null): Promise<StartupSaved>;
  siteRewritePresets(): Promise<RewritePreset[]>;
  /** `rules` is sent for `custom` only. Checked first; only Nginx restarts. */
  siteSetRewrite(slug: string, preset: RewriteId, rules: string | null): Promise<RewriteSaved>;
  /** Read-only. */
  siteDetect(root: string): Promise<SiteDetect>;
  siteRemove(slug: string): Promise<SiteRemoved>;
  /** Null when canceled. */
  pickFolder(): Promise<string | null>;
  hostsStatus(): Promise<SyncInfo>;
  trustStatus(): Promise<TrustInfo>;
  trustRemove(): Promise<SyncInfo>;
  /** Hosts block and CA behind at most one prompt (Linux). */
  systemSetup(): Promise<SetupResult>;
  /** Only while `ca_key_missing`. */
  repairHttps(): Promise<SetupResult>;
  /** Takes an id, never a path; null means the reader's cap (256 KiB). */
  logTail(id: string, maxBytes: number | null): Promise<LogChunk>;
  logRead(id: string, offset: number): Promise<LogChunk>;
  /** Linux only so far. */
  phpSettings(line: string): Promise<PhpSettingsInfo>;
  /** Rejects with the old settings restored if the check fails. */
  savePhpSettings(line: string, settings: PhpSettings): Promise<PhpSettingsInfo>;
  serviceSettings(name: ServiceSettingsName): Promise<ServiceSettingsInfo>;
  /** Rejects with the old settings restored if the service does not come back. */
  saveServiceSettings(settings: ServiceSettings): Promise<ServiceSettingsInfo>;
  configView(id: ConfigId): Promise<ConfigText>;
  settings(): Promise<SettingsInfo>;
  saveSettings(settings: Settings): Promise<Settings>;
  setStartAtLogin(enabled: boolean): Promise<boolean>;
  /** Linux only so far. */
  terminalChoices(): Promise<TerminalChoices>;
  setTerminal(id: string): Promise<TerminalChoices>;
  /** Linux only so far. */
  terminalCommandsStatus(): Promise<TerminalCommandsStatus>;
  /** Other files are left alone. */
  terminalCommandsSet(enabled: boolean): Promise<TerminalCommandsStatus>;
  checkPorts(): Promise<PortInfo[]>;
  openMailInbox(): Promise<void>;
  /** Refused, naming what is missing. The window sends no address. */
  openPhpMyAdmin(): Promise<void>;
  /** Refused, naming what is missing. The window sends no address. */
  openAdminer(target: AdminerTarget): Promise<void>;
  postgresqlPasswordStatus(): Promise<PasswordStatus>;
  /** 8-128 printable ASCII, no spaces; PostgreSQL must be running. Never stored. */
  postgresqlPasswordSet(password: string): Promise<PasswordStatus>;
  postgresqlPasswordClear(): Promise<PasswordStatus>;
  /** Shown once; nothing changes. */
  postgresqlPasswordGenerate(): Promise<string>;
  mysqlPasswordStatus(): Promise<PasswordStatus>;
  /** Same rules as PostgreSQL. The private socket never asks. */
  mysqlPasswordSet(password: string): Promise<PasswordStatus>;
  mysqlPasswordClear(): Promise<PasswordStatus>;
  openDataFolder(): Promise<void>;
  /** Rejects in a development build, if the file is missing or on other OSes. */
  openNotices(): Promise<void>;
  appUpdate(): Promise<AppUpdate | null>;
  /** One password prompt, then reopens. Linux only; a canceled prompt changes nothing. */
  installAppUpdate(): Promise<void>;
  /** Returns the unsubscribe. */
  onAppUpdate(listener: (update: AppUpdate | null) => void): () => void;
  openAppUpdate(): Promise<void>;
  /** Replaces the old engine after an upgrade. */
  restartEngine(): Promise<StatusInfo>;
  reopenApp(): Promise<void>;
  /** `purge` also deletes the data folder, never a site's folder. */
  removeFromComputer(purge: boolean): Promise<UninstallResult>;
  /** Services keep running. */
  quitApp(): Promise<void>;
}

/** Starts only what serves this site, so stopped databases stay stopped. Returns failures. */
export async function startSiteServices(
  bridge: Pick<Bridge, 'sites' | 'startService'>,
  slug: string,
  services: ServiceInfo[],
): Promise<ApplyFailure[]> {
  const site = (await bridge.sites()).find((entry) => entry.slug === slug);
  if (!site) return [];
  const wanted = ['nginx', phpSlot(site.php_line)];
  const failed: ApplyFailure[] = [];
  for (const { id, state } of services) {
    if (!wanted.includes(id) || !canStart(state)) continue;
    try {
      await bridge.startService(id);
    } catch (reason: unknown) {
      failed.push({ service: id, reason: errorMessage(reason) });
    }
  }
  return failed;
}

export interface SelectedBridge {
  bridge: Bridge;
  isMock: boolean;
}

export async function getBridge(): Promise<SelectedBridge> {
  // Keep the literal `import.meta.env.DEV` here so production builds drop the mock.
  if (
    import.meta.env.DEV &&
    shouldUseMock({ dev: import.meta.env.DEV, mode: import.meta.env.MODE, hasTauri: isTauri() })
  ) {
    const { mockBridge } = await import('./mock');
    return { bridge: mockBridge, isMock: true };
  }
  return { bridge: tauriBridge, isMock: false };
}
