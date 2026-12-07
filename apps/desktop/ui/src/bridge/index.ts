import { isTauri } from '@tauri-apps/api/core';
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
  root: string;
  php_line: string;
  php_installed: boolean;
  front_controller: boolean;
}

/** One sync status: `current`, `needs_sync`, `synced`, `not_installed` or `removed`. */
export interface SyncInfo {
  status: string;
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
  startSupervisor(): Promise<StatusInfo>;
  startService(id: string): Promise<ServiceInfo>;
  stopService(id: string): Promise<ServiceInfo>;
  stopSupervisor(): Promise<boolean>;
  installed(): Promise<InstalledInfo[]>;
  installRuntime(name: string, version: string): Promise<InstallResult>;
  updateRuntime(name: string, version: string): Promise<RuntimeChange>;
  useRuntime(name: string, version: string): Promise<RuntimeChange>;
  uninstallRuntime(name: string, version: string): Promise<RuntimeChange>;
  sites(): Promise<SiteInfo[]>;
  siteAdd(
    slug: string,
    root: string,
    php: string | null,
    frontController: boolean,
  ): Promise<SiteInfo>;
  siteLine(slug: string, line: string): Promise<SiteInfo>;
  siteRemove(slug: string): Promise<SyncInfo>;
  hostsStatus(): Promise<SyncInfo>;
  hostsSync(): Promise<SyncInfo>;
  trustStatus(): Promise<SyncInfo>;
  trustSync(): Promise<SyncInfo>;
  trustRemove(): Promise<SyncInfo>;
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
