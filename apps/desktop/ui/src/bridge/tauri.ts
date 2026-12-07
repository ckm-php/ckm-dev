import { invoke } from '@tauri-apps/api/core';
import type {
  AppInfo,
  Bridge,
  InstallResult,
  PathsInfo,
  RuntimeChange,
  ServiceInfo,
  SiteInfo,
  StatusInfo,
  SyncInfo,
  InstalledInfo,
} from './index';

export const tauriBridge: Bridge = {
  appInfo: () => invoke<AppInfo>('app_info'),
  paths: () => invoke<PathsInfo>('paths_info'),
  status: () => invoke<StatusInfo>('status'),
  startSupervisor: () => invoke<StatusInfo>('supervisor_start'),
  startService: (id) => invoke<ServiceInfo>('service_start', { service: id }),
  stopService: (id) => invoke<ServiceInfo>('service_stop', { service: id }),
  stopSupervisor: () => invoke<boolean>('supervisor_stop'),
  installed: () => invoke<InstalledInfo[]>('runtime_installed'),
  installRuntime: (name, version) => invoke<InstallResult>('runtime_install', { name, version }),
  updateRuntime: (name, version) => invoke<RuntimeChange>('runtime_update', { name, version }),
  useRuntime: (name, version) => invoke<RuntimeChange>('runtime_use', { name, version }),
  uninstallRuntime: (name, version) =>
    invoke<RuntimeChange>('runtime_uninstall', { name, version }),
  sites: () => invoke<SiteInfo[]>('sites_list'),
  siteAdd: (slug, root, php, frontController) =>
    invoke<SiteInfo>('site_add', { slug, root, php, frontController }),
  siteLine: (slug, line) => invoke<SiteInfo>('site_line', { slug, line }),
  siteRemove: (slug) => invoke<SyncInfo>('site_remove', { slug }),
  hostsStatus: () => invoke<SyncInfo>('hosts_status'),
  hostsSync: () => invoke<SyncInfo>('hosts_sync'),
  trustStatus: () => invoke<SyncInfo>('trust_status'),
  trustSync: () => invoke<SyncInfo>('trust_sync'),
  trustRemove: () => invoke<SyncInfo>('trust_remove'),
};
