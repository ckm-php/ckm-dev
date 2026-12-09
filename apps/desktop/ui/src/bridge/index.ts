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

export interface StatusInfo {
  supervisor: SupervisorInfo | null;
  services: ServiceInfo[];
  /** Why the launch's engine boot did not finish; null once it did (or after a Start all). */
  boot_error: BridgeFailure | null;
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
