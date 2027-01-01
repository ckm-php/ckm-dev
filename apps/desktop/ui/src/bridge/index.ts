import { isTauri } from '@tauri-apps/api/core';
import type { BridgeFailure } from './errors';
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
  /** How often restart on crash started it again since the user last started or stopped it. */
  restarts?: number;
  /** When the restart on crash that waits is due (RFC 3339), or null when none waits. */
  restart_at?: string | null;
}

/**
 * What changed under the open window (a package upgrade): `app` (its own file was replaced:
 * Reopen CK Dev) or `engine` (the running engine is older: Restart the engine).
 */
export type Upgrade = 'engine' | 'app';

export interface StatusInfo {
  supervisor: SupervisorInfo | null;
  services: ServiceInfo[];
  /** Why the launch's engine boot did not finish; null once it did (or after a Start all). */
  boot_error: BridgeFailure | null;
  /** Null when nothing changed under the window. */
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
  /** The address Open uses: HTTPS once the site's certificate exists, HTTP before. */
  url: string;
  /** The site directory. */
  root: string;
  /** The running directory inside `root`, `/`-separated; empty serves `root` itself. */
  web_dir: string;
  /** The folder that is served: `root` joined with `web_dir`. */
  web_root: string;
  /** The site's folders break a folder rule, so it answers 503. */
  folder_missing: boolean;
  /** Which folder rule, while `folder_missing`; absent or null from an older app core. */
  folder_reason?: FolderReason | null;
  php_line: string;
  php_installed: boolean;
  /** The Node major the terminal commands use in the site's folder; null when none is set. */
  node: string | null;
  rewrite: SiteRewrite;
  /** The site gets a certificate and answers over HTTPS too. */
  https: boolean;
  /** Unix seconds; null with HTTPS off, or before the first engine start issues it. */
  certificate_expires: number | null;
  /** The site's start-up command; null when it has none. */
  startup: SiteStartup | null;
}

/**
 * A site's start-up command. Its state and log are the engine's service `service`
 * (`status`, `logTail('service:<service>')`), started, stopped and restarted like any other.
 */
export interface SiteStartup {
  script: string;
  /** The port the command listens on; null when it declares none. */
  port: number | null;
  service: string;
}

/**
 * What saving a start-up command did. `apply` is the engine restart that serves it, where the
 * command never counts as a failure; `service` is the command after its explicit start, and
 * `start_error` why that start failed (the command stays saved). Both are null once removed.
 */
export interface StartupSaved {
  site: SiteInfo;
  apply: ApplyResult;
  service: ServiceInfo | null;
  start_error: { code: string; message: string } | null;
}

/**
 * A removed site. `startup_error` is why its start-up command could not be stopped (it then runs
 * until Stop all). `apply_error` is why the restart that stops serving the site did not go through.
 * Both are null when all went well.
 */
export interface SiteRemoved {
  status: 'removed';
  startup_error: { code: string; message: string } | null;
  apply_error: { code: string; message: string } | null;
}

/** The URL rewrite presets (the core's `Rewrite` ids). */
export type RewritePresetId = 'clean_urls' | 'front_controller' | 'none';

export type RewriteId = RewritePresetId | 'custom';

/** A site's URL rewrite; `rules` is the text its Nginx server block gets. */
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

/** What saving a rewrite did; `applied` is false when it waits for Nginx's next start. */
export interface RewriteSaved {
  site: SiteInfo;
  applied: boolean;
}

/**
 * Why a site's folder is not served: missing (or not a folder), a running directory that links
 * outside the site directory, a folder at, inside or around CK Dev's data folder, or a path
 * holding a `$` (the core's `FolderProblem`).
 */
export type FolderReason = 'missing' | 'links_outside' | 'inside_data' | 'dollar';

/** What `siteDetect` finds in a picked folder, to prefill the Add site form. */
export interface SiteDetect {
  /** The folder's first-level subfolders, sorted: the running-directory choices. */
  subfolders: string[];
  /** The suggested running directory; null for the folder itself. */
  web_dir: string | null;
  /** The suggested URL rewrite preset. */
  rewrite: RewritePresetId;
}

/** One version the signed catalog offers this computer. */
export interface CatalogRow {
  name: string;
  /**
   * The full version, `8.5.13-ck1` or `8.5.13-20261227-01`: what the bridge's runtime actions
   * take.
   */
  version: string;
  /** The version without our build tag, the one the window shows: `8.5.13`. */
  upstream: string;
  /** The build as the window words it: `2`, `2026-12-27`, `2026-12-27 #2`; null without one. */
  build: string | null;
  license: string;
  /** Plain text from the signed catalog; never rendered as markup. */
  notes: string | null;
  installed: boolean;
  selected: boolean;
}

/** A new upstream version, or the same one in a newer build of ours. */
export type UpdateKind = 'upstream' | 'rebuild';

/** One catalog version an update moves past. */
export interface CatalogChange {
  version: string;
  upstream: string;
  /** As `CatalogRow.build`. */
  build: string | null;
  /** Only our build differs from the version below it (the next older change, or the installed one). */
  rebuild?: boolean;
  /** Plain text; null when the catalog has no notes for this version. */
  notes: string | null;
}

/** A selected installed runtime with a newer catalog version. */
export interface CatalogUpdate {
  name: string;
  installed: string;
  newest: string;
  /** `newest` is already on disk, so the action only selects it. */
  newest_installed: boolean;
  kind: UpdateKind;
  /** Every version the update moves past, newest first, so skipped notes show too. */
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

/** What the site setup did: `current` (already in place) or `synced` for each. */
export interface SetupResult {
  hosts: string;
  trust: string;
  /** Whether the one elevated prompt ran; false when both were already current. */
  elevated: boolean;
  /** The user trust stores that could not be changed. */
  failed: StoreFailure[];
}

/** One sync status: `current`, `needs_sync`, `synced`, `not_installed` or `removed`. */
export interface SyncInfo {
  status: string;
  /** Trust sync and removal only: the user stores that could not be changed. */
  failed?: StoreFailure[];
}

/** The trust check: the summary word plus every store on its own. */
export interface TrustInfo extends SyncInfo {
  stores: TrustStores;
}

/** A level guessed from a line's text. */
export type LogLevel = 'error' | 'warning' | 'info' | 'debug';

export interface LogLine {
  /** Control and bidi characters already replaced. */
  text: string;
  /** Null when the line names no level. */
  level: LogLevel | null;
}

/** One read of a log: at most 256 KiB of whole lines. */
export interface LogChunk {
  id: string;
  lines: LogLine[];
  /** Where the next `logRead` starts. */
  offset: number;
  /** The log was rotated since the last read, so this one started at its beginning. */
  reset: boolean;
  /** Older text was left out to stay within the cap. */
  truncated: boolean;
}

export type Theme = 'system' | 'light' | 'dark';

/** What the Settings page stores (`<data>/state/settings.json`). */
export interface Settings {
  close_to_tray: boolean;
  theme: Theme;
  /** A launch at login brings back the services the user last left running. */
  restore_at_login: boolean;
}

/** The Settings page in one read. */
export interface SettingsInfo {
  settings: Settings;
  /** The autostart entry exists, is CK Dev's and is not turned off. */
  start_at_login: boolean;
  /** Start at login and the port check exist on this OS (Linux only so far). */
  start_at_login_supported: boolean;
  /** The tray was created this run, so close to tray applies. */
  tray: boolean;
}

export interface TerminalChoice {
  /** `system` or a terminal found on this computer. */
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

/** The commands by their own names: `php`, `composer`, `mysql`, `psql` and the other tools. */
export interface TerminalCommandsStatus {
  /** The stored switch, on by default. */
  enabled: boolean;
  /** This app's `PATH` lists `~/.local/bin`. */
  dir_on_path: boolean;
  /** CK Dev's commands that another program on `PATH` comes before. */
  first_on_path: { tool: string; path: string }[];
  tools: { tool: string; state: TerminalToolState }[];
  /** `bin_dir_linked`: `~/.local` or `~/.local/bin` is a link, so no command is written there. */
  problem: 'bin_dir_linked' | null;
}

/** `free`, `ck` (held by CK Dev), `other` (another program) or `unknown`. */
export type PortState = 'free' | 'ck' | 'other' | 'unknown';

/** One port the engine needs and who holds it. */
export interface PortInfo {
  /** `HTTP`, `HTTPS`, `MySQL`, `PostgreSQL`, `Valkey`, `Mailpit SMTP` or `Mailpit inbox`. */
  label: string;
  port: number;
  state: PortState;
  /** The CK Dev service holding it, for `ck`. */
  service: string | null;
  /** The other program or user, for `other`. */
  holder: string | null;
}

/**
 * Where the in-app update is: `available` (nothing started), `downloading` (the package, checked
 * against the signed catalog's pins), `password` (the system prompt is open, then root checks it
 * all again), `installing` (root installs its own copy), `installed` (the window is reopening on
 * the new version; services pause a few seconds while the engine restarts) or `failed`.
 */
export type AppUpdatePhase =
  'available' | 'downloading' | 'password' | 'installing' | 'installed' | 'failed';

/** A newer CK Dev release from the signed catalog, and where its in-app update is. */
export interface AppUpdate {
  /** `X.Y.Z`. */
  version: string;
  /** The release page, built by the app core from the version; the fallback for every failure. */
  url: string;
  /** What changed, as signed; shown before Update. */
  notes: string;
  /** The package's size in bytes. */
  size: number;
  /**
   * The window can install it itself (Linux, the installed package, pkexec present). When false,
   * offer the release page only.
   */
  can_install: boolean;
  phase: AppUpdatePhase;
  /**
   * Why it stopped (`failed`), or, for `installed`, that the window could not reopen; null
   * otherwise.
   */
  error: string | null;
}

/** What "Remove CK Dev from this computer" did. */
export interface UninstallResult {
  engine_stopped: boolean;
  autostart_removed: boolean;
  data_removed: boolean;
  /** Each step that could not finish; the others still ran. */
  problems: string[];
}

/** `error_reporting`: `E_ALL`, `E_ALL & ~E_DEPRECATED`, or the fatal errors only. */
export type PhpErrorReporting = 'all' | 'no_deprecated' | 'errors_only';

/**
 * The php.ini form. Every field is optional: a field left out keeps PHP's built-in value (only
 * what the user set is stored and rendered). Units are in the names; times are seconds.
 */
export interface PhpIniSettings {
  /** -1 (no limit) or 16–65536. */
  memory_limit_mb?: number;
  /** 1–65536, at most the effective `post_max_size_mb`. */
  upload_max_filesize_mb?: number;
  /** 1–65536, at least the effective `upload_max_filesize_mb`. */
  post_max_size_mb?: number;
  /** 0–86400 (0: no limit). */
  max_execution_time?: number;
  /** 0–86400. */
  max_input_time?: number;
  /** 1–1000000. */
  max_input_vars?: number;
  display_errors?: boolean;
  short_open_tag?: boolean;
  /** `opcache.enable`. */
  opcache_enable?: boolean;
  error_reporting?: PhpErrorReporting;
  /** `date.timezone`, such as `Asia/Yangon`. */
  date_timezone?: string;
}

export type FpmMode = 'static' | 'dynamic' | 'ondemand';

/** The FPM pool form; for `dynamic`, min spare ≤ start ≤ max spare ≤ max children. */
export interface FpmSettings {
  pm?: FpmMode;
  /** 1–1024 each. */
  max_children?: number;
  start_servers?: number;
  min_spare_servers?: number;
  max_spare_servers?: number;
  /** 0–86400 s (0: no limit). */
  request_terminate_timeout?: number;
}

/** Extensions turned on or off against the build's defaults: (default ∪ enable) − disable. */
export interface ExtensionChoices {
  enable?: string[];
  disable?: string[];
}

/** One PHP line's settings: only what the user set. */
export interface PhpSettings {
  ini?: PhpIniSettings;
  fpm?: FpmSettings;
  extensions?: ExtensionChoices;
  /** Extra `key = value` lines: at most 8 KiB, no sections, no `extension=` lines. */
  directives?: string;
}

/** `builtin` is always on; `default` is on unless disabled; `optional` only when enabled. */
export type ExtensionClass = 'builtin' | 'default' | 'optional';

export interface PhpExtensionInfo {
  name: string;
  class: ExtensionClass;
  /** The line's ini loads it. */
  enabled: boolean;
}

/** One PHP line's settings form in one read. */
export interface PhpSettingsInfo {
  line: string;
  settings: PhpSettings;
  /** What each unset field means (`max_input_time` has none: PHP's -1 follows the execution time). */
  defaults: { ini: PhpIniSettings; fpm: FpmSettings };
  extensions: PhpExtensionInfo[];
}

/** Nginx's basics; a field left out keeps the generated config's value. */
export interface NginxSettings {
  /** 1–65536. */
  client_max_body_size_mb?: number;
  /** 0–3600 s (0 turns keep-alive off). */
  keepalive_timeout?: number;
}

/** MySQL's basics; a field left out keeps MySQL's own value. Address, port and paths are fixed. */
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

/** Whether 127.0.0.1 asks for a database's password. */
export interface PasswordStatus {
  password: boolean;
  /** Why a password cannot be set or removed on this computer; null when it can. */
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

/**
 * A config the viewer shows: `php-ini:<line>`, `php-fpm:<line>`, `nginx`, `mysql`, `postgresql`,
 * `postgresql-hba` or `valkey`.
 * Never a path, and never phpMyAdmin's config.
 */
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
  /** Null until the engine has started with the runtime installed. */
  text: string | null;
}

/**
 * Everything the UI can ask the app core to do. Every method forwards to
 * the same supervisor and runtime layer the `ck` CLI uses; the mock exists
 * only for tests and browser development without Tauri.
 */
export interface Bridge {
  appInfo(): Promise<AppInfo>;
  paths(): Promise<PathsInfo>;
  status(): Promise<StatusInfo>;
  /**
   * Starts the engine if needed, then what the sites need (MySQL, PostgreSQL, Valkey, Mailpit, their
   * PHP lines, Nginx, each only when installed, and their start-up commands).
   */
  startAll(): Promise<StatusInfo>;
  /** Stops every running service, Nginx first; the engine itself keeps running. */
  stopAll(): Promise<StatusInfo>;
  startService(id: string): Promise<ServiceInfo>;
  stopService(id: string): Promise<ServiceInfo>;
  /** Stop then start, as one engine action. */
  restartService(id: string): Promise<ServiceInfo>;
  installed(): Promise<InstalledInfo[]>;
  /** The catalog's list from the verified cache only; null before the first fetch. */
  catalog(): Promise<CatalogListing | null>;
  /** Refreshes the signed catalog from the network and returns its list. */
  refreshCatalog(): Promise<CatalogListing>;
  /**
   * Installs a version; null installs the newest Nginx, MySQL, PostgreSQL, Valkey, Mailpit,
   * phpMyAdmin, Adminer or Composer. A second version of a service, or a second patch of a PHP
   * line or a Node major, is refused ("update it instead"), and Adminer while no PHP 8.0 or
   * newer is installed. The engine is restored after; Composer's and Node's installs leave it
   * alone.
   */
  installRuntime(name: string, version: string | null): Promise<InstallResult>;
  /**
   * Replaces the slot's version, keeping it only when its service starts; else rolls back. Composer
   * moves to the newest catalog version (the one returned) with the engine left alone, and Node
   * to the newest of the major that `version` names.
   */
  updateRuntime(name: string, version: string): Promise<RuntimeChange>;
  uninstallRuntime(name: string, version: string): Promise<RuntimeChange>;
  /** Restarts the engine and puts back the running services. */
  applyRestart(): Promise<ApplyResult>;
  sites(): Promise<SiteInfo[]>;
  /** `webDir` defaults to `''` (the folder itself) and `https` to true. */
  siteAdd(
    slug: string,
    root: string,
    php: string | null,
    rewrite: RewritePresetId,
    webDir?: string,
    https?: boolean,
  ): Promise<SiteInfo>;
  /** Creates the folder and a starter index.php, then adds the site. */
  siteScaffold(
    slug: string,
    root: string,
    php: string | null,
    rewrite: RewritePresetId,
    webDir?: string,
    https?: boolean,
  ): Promise<SiteInfo>;
  /** Opens the site's URL in the default browser and returns it. */
  siteOpen(slug: string): Promise<string>;
  /** Opens the site's folder (from the store) in the file manager. */
  siteOpenFolder(slug: string): Promise<void>;
  /** Opens the user's terminal in the site's folder (Linux). */
  siteOpenTerminal(slug: string): Promise<void>;
  siteLine(slug: string, line: string): Promise<SiteInfo>;
  /** Changes the site directory and the running directory; served at the next engine start. */
  siteSetDirs(slug: string, root: string, webDir: string): Promise<SiteInfo>;
  /** Turns HTTPS on or off; served at the next engine start. Off never removes the CA. */
  siteSetHttps(slug: string, https: boolean): Promise<SiteInfo>;
  /** Sets or clears a site's Node major; the terminal commands follow at once. */
  siteSetNode(slug: string, major: string | null): Promise<SiteInfo>;
  /** The other Node version managers in the home folder; only their folders' existence is read. */
  nodeManagers(): Promise<NodeManager[]>;
  /**
   * Sets a site's start-up command, or removes it with a null `script`. A refusal rejects with
   * `unchanged` and changes nothing; otherwise the engine restarts and the command is started.
   * Linux and macOS.
   */
  siteSetStartup(slug: string, script: string | null, port: number | null): Promise<StartupSaved>;
  /** The URL rewrite presets and their rules. */
  siteRewritePresets(): Promise<RewritePreset[]>;
  /**
   * Saves a site's URL rewrite; `rules` is sent for `custom` only. The new config is checked
   * first and only Nginx restarts; a refusal changes nothing.
   */
  siteSetRewrite(slug: string, preset: RewriteId, rules: string | null): Promise<RewriteSaved>;
  /** Reads a picked folder: its subfolders and the suggested running directory. Read-only. */
  siteDetect(root: string): Promise<SiteDetect>;
  /** Removes a site and stops its start-up command. */
  siteRemove(slug: string): Promise<SiteRemoved>;
  /** The GTK folder picker; null when the user cancels. */
  pickFolder(): Promise<string | null>;
  hostsStatus(): Promise<SyncInfo>;
  trustStatus(): Promise<TrustInfo>;
  trustRemove(): Promise<SyncInfo>;
  /** The hosts block and the CA together, behind at most one system prompt (Linux). */
  systemSetup(): Promise<SetupResult>;
  /**
   * The end of a log, by id (`engine`, `service:<id>`, `site:<slug>:access` or
   * `site:<slug>:error`, never a path); null asks for the reader's cap (256 KiB).
   */
  logTail(id: string, maxBytes: number | null): Promise<LogChunk>;
  /** The whole lines after `offset` (Follow's poll). */
  logRead(id: string, offset: number): Promise<LogChunk>;
  /** One PHP line's settings form (Linux only so far). */
  phpSettings(line: string): Promise<PhpSettingsInfo>;
  /** Saves one PHP line's settings and restarts the engine; kept only when the check passes, otherwise it rejects with the previous settings back. */
  savePhpSettings(line: string, settings: PhpSettings): Promise<PhpSettingsInfo>;
  serviceSettings(name: ServiceSettingsName): Promise<ServiceSettingsInfo>;
  /** Saves a service's basics and restarts the engine; kept only when the service comes back, otherwise it rejects with the previous settings back. */
  saveServiceSettings(settings: ServiceSettings): Promise<ServiceSettingsInfo>;
  /** One generated config, read-only. */
  configView(id: ConfigId): Promise<ConfigText>;
  settings(): Promise<SettingsInfo>;
  /** Stores the settings and returns them as stored. */
  saveSettings(settings: Settings): Promise<Settings>;
  /** Writes or removes the login entry; returns the new state. */
  setStartAtLogin(enabled: boolean): Promise<boolean>;
  /** The terminals to choose from (Linux only so far). */
  terminalChoices(): Promise<TerminalChoices>;
  /** Stores the terminal that Open terminal uses. */
  setTerminal(id: string): Promise<TerminalChoices>;
  /** The terminal commands and what stands in their way (Linux only so far). */
  terminalCommandsStatus(): Promise<TerminalCommandsStatus>;
  /** Stores the switch and writes or removes CK Dev's commands; other files are left alone. */
  terminalCommandsSet(enabled: boolean): Promise<TerminalCommandsStatus>;
  /** The ports the services need (HTTP, HTTPS, MySQL, PostgreSQL, Valkey, Mailpit) and who holds each. */
  checkPorts(): Promise<PortInfo[]>;
  /**
   * Starts the engine and Mailpit when stopped, then opens Mailpit's inbox (its fixed loopback
   * address) in the default browser.
   */
  openMailInbox(): Promise<void>;
  /**
   * Starts the engine and whichever of MySQL, the newest PHP line and Nginx is stopped, then opens
   * phpMyAdmin (`http://localhost:8900/`) in the default browser. Refused, naming what is missing,
   * when phpMyAdmin or one of those is not installed. The window sends no address.
   */
  openPhpMyAdmin(): Promise<void>;
  /**
   * Starts the engine and whatever Adminer needs for `target` (the database, a PHP 8.0 or newer
   * line and Nginx), then opens Adminer in the default browser, where one Login click signs in.
   * Refused, naming what is missing. The window sends no address.
   */
  openAdminer(target: AdminerTarget): Promise<void>;
  postgresqlPasswordStatus(): Promise<PasswordStatus>;
  /**
   * Sets the password 127.0.0.1 asks for (8 to 128 printable ASCII characters, no spaces), while
   * PostgreSQL runs. It is never stored, and a failed check brings the previous login back.
   */
  postgresqlPasswordSet(password: string): Promise<PasswordStatus>;
  /** Makes 127.0.0.1 ask for no password again. */
  postgresqlPasswordClear(): Promise<PasswordStatus>;
  /** A new random password for either form to show once; nothing changes. */
  postgresqlPasswordGenerate(): Promise<string>;
  mysqlPasswordStatus(): Promise<PasswordStatus>;
  /**
   * Sets the password `root` on 127.0.0.1 asks for, under PostgreSQL's rules, while MySQL runs.
   * The private socket never asks.
   */
  mysqlPasswordSet(password: string): Promise<PasswordStatus>;
  /** Makes `root` on 127.0.0.1 ask for no password again. */
  mysqlPasswordClear(): Promise<PasswordStatus>;
  /** Opens the data folder in the file manager. */
  openDataFolder(): Promise<void>;
  /**
   * Opens the third-party notices the package installed (`/usr/share/doc/ck-dev/copyright` on the
   * Linux deb) in the desktop's viewer. Rejects with the reason in a development build, when the
   * file is missing and on an OS whose package ships none yet.
   */
  openNotices(): Promise<void>;
  /** The update offer from this run's catalog refresh, with its phase; null when there is none. */
  appUpdate(): Promise<AppUpdate | null>;
  /**
   * Installs the offer: download, one password prompt, install, then CK Dev reopens on the new
   * version and restarts the engine once. Each phase also arrives through `onAppUpdate`. Rejects
   * when it stops (the offer then reads `failed` with the same `error`); a canceled prompt changes
   * nothing. Linux only: elsewhere it rejects at once.
   */
  installAppUpdate(): Promise<void>;
  /** Calls `listener` with the offer at each change; returns the unsubscribe. */
  onAppUpdate(listener: (update: AppUpdate | null) => void): () => void;
  /** Opens the offer's release page in the browser. */
  openAppUpdate(): Promise<void>;
  /** After an upgrade: stops the old engine and starts the new one with the services. */
  restartEngine(): Promise<StatusInfo>;
  /** After an upgrade: starts the new app and closes this window. */
  reopenApp(): Promise<void>;
  /** The user-level uninstall; `purge` also deletes the data folder (never a site's folder). */
  removeFromComputer(purge: boolean): Promise<UninstallResult>;
  /** Closes the app after the action in flight; the services keep running. */
  quitApp(): Promise<void>;
}

export interface SelectedBridge {
  bridge: Bridge;
  isMock: boolean;
}

export async function getBridge(): Promise<SelectedBridge> {
  // The literal `import.meta.env.DEV` must stay in this condition: a production build replaces it
  // with `false`, which drops the branch and keeps the mock chunk out of the bundle.
  if (
    import.meta.env.DEV &&
    shouldUseMock({ dev: import.meta.env.DEV, mode: import.meta.env.MODE, hasTauri: isTauri() })
  ) {
    const { mockBridge } = await import('./mock');
    return { bridge: mockBridge, isMock: true };
  }
  return { bridge: tauriBridge, isMock: false };
}
