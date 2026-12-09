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
  root: string;
  php_line: string;
  php_installed: boolean;
  front_controller: boolean;
  /** Unix seconds, or null before the first engine start issues it. */
  certificate_expires: number | null;
}

/** One version the signed catalog offers this computer. */
export interface CatalogRow {
  name: string;
  version: string;
  license: string;
  installed: boolean;
  selected: boolean;
}

/** A selected installed runtime with a newer catalog version. */
export interface CatalogUpdate {
  name: string;
  installed: string;
  newest: string;
  /** `newest` is already on disk, so the action only selects it. */
  newest_installed: boolean;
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

/** What `ck apply` did. */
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

/** `ck trust status`: the summary word plus every store on its own. */
export interface TrustInfo extends SyncInfo {
  stores: TrustStores;
}

/** What a log belongs to. */
export type LogKind = 'engine' | 'service' | 'site_access' | 'site_error';

/** One log the Logs page can show; the page sends its `id`, never a path. */
export interface LogSource {
  /** `engine`, `service:<id>`, `site:<slug>:access` or `site:<slug>:error`. */
  id: string;
  label: string;
  kind: LogKind;
  /** The service id or the site slug; null for the engine. */
  owner: string | null;
  /** Bytes, when listed. */
  size: number;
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
  /** Start at login and the port check exist on this OS (Linux only this round). */
  start_at_login_supported: boolean;
  /** The tray was created this run, so close to tray applies. */
  tray: boolean;
}

/** `free`, `ck` (held by CK Dev), `other` (another program) or `unknown`. */
export type PortState = 'free' | 'ck' | 'other' | 'unknown';

/** One port the engine needs and who holds it. */
export interface PortInfo {
  /** `HTTP`, `HTTPS` or `MySQL`. */
  label: string;
  port: number;
  state: PortState;
  /** The CK Dev service holding it, for `ck`. */
  service: string | null;
  /** The other program or user, for `other`. */
  holder: string | null;
}

/** A newer CK Dev release (a notice only: nothing is downloaded). */
export interface AppUpdate {
  /** `X.Y.Z`. */
  version: string;
  /** The release page, built by the app core from the version. */
  url: string;
}

/** What "Remove CK Dev from this computer" did. */
export interface UninstallResult {
  engine_stopped: boolean;
  autostart_removed: boolean;
  data_removed: boolean;
  /** Each step that could not finish; the others still ran. */
  problems: string[];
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
  /** Starts the engine if needed, then what the sites need (MySQL, their PHP lines, Nginx). */
  startAll(): Promise<StatusInfo>;
  /** Stops every running service, Nginx first; the engine itself keeps running. */
  stopAll(): Promise<StatusInfo>;
  startService(id: string): Promise<ServiceInfo>;
  stopService(id: string): Promise<ServiceInfo>;
  installed(): Promise<InstalledInfo[]>;
  /** The catalog's list from the verified cache only; null before the first fetch. */
  catalog(): Promise<CatalogListing | null>;
  /** Refreshes the signed catalog from the network and returns its list. */
  refreshCatalog(): Promise<CatalogListing>;
  /**
   * Installs a version; null installs the newest Nginx or MySQL. A second Nginx or MySQL, or a
   * second patch of a PHP line, is refused ("update it instead"). The engine is restored after.
   */
  installRuntime(name: string, version: string | null): Promise<InstallResult>;
  /** Replaces the slot's version, keeping it only when its service starts; else rolls back. */
  updateRuntime(name: string, version: string): Promise<RuntimeChange>;
  uninstallRuntime(name: string, version: string): Promise<RuntimeChange>;
  /** Restarts the engine and puts back the running services (`ck apply`). */
  applyRestart(): Promise<ApplyResult>;
  sites(): Promise<SiteInfo[]>;
  siteAdd(
    slug: string,
    root: string,
    php: string | null,
    frontController: boolean,
  ): Promise<SiteInfo>;
  /** Creates the folder and a starter index.php, then adds the site. */
  siteScaffold(
    slug: string,
    root: string,
    php: string | null,
    frontController: boolean,
  ): Promise<SiteInfo>;
  /** Opens the site's URL in the default browser and returns it. */
  siteOpen(slug: string): Promise<string>;
  /** Opens the site's folder (from the store) in the file manager. */
  siteOpenFolder(slug: string): Promise<void>;
  /** Opens the user's terminal in the site's folder (Linux). */
  siteOpenTerminal(slug: string): Promise<void>;
  siteLine(slug: string, line: string): Promise<SiteInfo>;
  siteRemove(slug: string): Promise<SyncInfo>;
  /** The GTK folder picker; null when the user cancels. */
  pickFolder(): Promise<string | null>;
  hostsStatus(): Promise<SyncInfo>;
  hostsSync(): Promise<SyncInfo>;
  trustStatus(): Promise<TrustInfo>;
  trustSync(): Promise<SyncInfo>;
  trustRemove(): Promise<SyncInfo>;
  /** The hosts block and the CA together, behind at most one system prompt (Linux). */
  systemSetup(): Promise<SetupResult>;
  /** The logs that exist now: the engine, each service, each site's access and error log. */
  logSources(): Promise<LogSource[]>;
  /** The end of a log; null asks for the reader's cap (256 KiB). */
  logTail(id: string, maxBytes: number | null): Promise<LogChunk>;
  /** The whole lines after `offset` (Follow's poll). */
  logRead(id: string, offset: number): Promise<LogChunk>;
  /** Opens the logs folder in the file manager. */
  openLogFolder(): Promise<void>;
  settings(): Promise<SettingsInfo>;
  /** Stores the settings and returns them as stored. */
  saveSettings(settings: Settings): Promise<Settings>;
  /** Writes or removes the login entry; returns the new state. */
  setStartAtLogin(enabled: boolean): Promise<boolean>;
  /** The HTTP, HTTPS and MySQL ports and who holds each. */
  checkPorts(): Promise<PortInfo[]>;
  /** Opens the data folder in the file manager. */
  openDataFolder(): Promise<void>;
  /** The notice of this app start's one version check; null when there is none. */
  appUpdate(): Promise<AppUpdate | null>;
  /** Opens the notice's release page in the browser. */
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
