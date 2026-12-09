import { invoke } from '@tauri-apps/api/core';
import { open } from '@tauri-apps/plugin-dialog';
import type {
  AppInfo,
  ApplyResult,
  Bridge,
  CatalogListing,
  InstallResult,
  PathsInfo,
  RuntimeChange,
  ServiceInfo,
  SetupResult,
  SiteInfo,
  StatusInfo,
  SyncInfo,
  TrustInfo,
  InstalledInfo,
} from './index';

export const tauriBridge: Bridge = {
  appInfo: () => invoke<AppInfo>('app_info'),
  paths: () => invoke<PathsInfo>('paths_info'),
  status: () => invoke<StatusInfo>('status'),
  startAll: () => invoke<StatusInfo>('services_start_all'),
  stopAll: () => invoke<StatusInfo>('services_stop_all'),
  startService: (id) => invoke<ServiceInfo>('service_start', { service: id }),
  stopService: (id) => invoke<ServiceInfo>('service_stop', { service: id }),
  installed: () => invoke<InstalledInfo[]>('runtime_installed'),
  catalog: () => invoke<CatalogListing | null>('catalog_available'),
  refreshCatalog: () => invoke<CatalogListing>('catalog_refresh'),
  installRuntime: (name, version) => invoke<InstallResult>('runtime_install', { name, version }),
  updateRuntime: (name, version) => invoke<RuntimeChange>('runtime_update', { name, version }),
  uninstallRuntime: (name, version) =>
    invoke<RuntimeChange>('runtime_uninstall', { name, version }),
  applyRestart: () => invoke<ApplyResult>('apply_restart'),
  sites: () => invoke<SiteInfo[]>('sites_list'),
  siteAdd: (slug, root, php, frontController) =>
    invoke<SiteInfo>('site_add', { slug, root, php, frontController }),
  siteScaffold: (slug, root, php, frontController) =>
    invoke<SiteInfo>('site_scaffold', { slug, root, php, frontController }),
  siteOpen: (slug) => invoke<string>('site_open', { slug }),
  siteOpenFolder: (slug) => invoke<void>('site_open_folder', { slug }),
  siteOpenTerminal: (slug) => invoke<void>('site_open_terminal', { slug }),
  siteLine: (slug, line) => invoke<SiteInfo>('site_line', { slug, line }),
  siteRemove: (slug) => invoke<SyncInfo>('site_remove', { slug }),
  pickFolder: async () => {
    const picked = await open({
      directory: true,
      multiple: false,
      title: 'Choose the site folder',
    });
    return typeof picked === 'string' ? picked : null;
  },
  hostsStatus: () => invoke<SyncInfo>('hosts_status'),
  hostsSync: () => invoke<SyncInfo>('hosts_sync'),
  trustStatus: () => invoke<TrustInfo>('trust_status'),
  trustSync: () => invoke<SyncInfo>('trust_sync'),
  trustRemove: () => invoke<SyncInfo>('trust_remove'),
  systemSetup: () => invoke<SetupResult>('system_setup'),
};
