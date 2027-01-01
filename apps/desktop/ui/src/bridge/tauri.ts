import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { open } from '@tauri-apps/plugin-dialog';
import type {
  AppInfo,
  AppUpdate,
  ApplyResult,
  Bridge,
  CatalogListing,
  ConfigId,
  ConfigText,
  InstallResult,
  LogChunk,
  NodeManager,
  PathsInfo,
  PhpSettingsInfo,
  PortInfo,
  PasswordStatus,
  RewritePreset,
  RewriteSaved,
  RuntimeChange,
  ServiceInfo,
  ServiceSettingsInfo,
  SettingsInfo,
  Settings,
  SetupResult,
  SiteDetect,
  SiteInfo,
  SiteRemoved,
  StartupSaved,
  StatusInfo,
  SyncInfo,
  TerminalChoices,
  TerminalCommandsStatus,
  TrustInfo,
  InstalledInfo,
  UninstallResult,
} from './index';

export const tauriBridge: Bridge = {
  appInfo: () => invoke<AppInfo>('app_info'),
  paths: () => invoke<PathsInfo>('paths_info'),
  status: () => invoke<StatusInfo>('status'),
  startAll: () => invoke<StatusInfo>('services_start_all'),
  stopAll: () => invoke<StatusInfo>('services_stop_all'),
  startService: (id) => invoke<ServiceInfo>('service_start', { service: id }),
  stopService: (id) => invoke<ServiceInfo>('service_stop', { service: id }),
  restartService: (id) => invoke<ServiceInfo>('service_restart', { service: id }),
  installed: () => invoke<InstalledInfo[]>('runtime_installed'),
  catalog: () => invoke<CatalogListing | null>('catalog_available'),
  refreshCatalog: () => invoke<CatalogListing>('catalog_refresh'),
  installRuntime: (name, version) => invoke<InstallResult>('runtime_install', { name, version }),
  updateRuntime: (name, version) => invoke<RuntimeChange>('runtime_update', { name, version }),
  uninstallRuntime: (name, version) =>
    invoke<RuntimeChange>('runtime_uninstall', { name, version }),
  applyRestart: () => invoke<ApplyResult>('apply_restart'),
  sites: () => invoke<SiteInfo[]>('sites_list'),
  siteAdd: (slug, root, php, rewrite, webDir = '', https = true) =>
    invoke<SiteInfo>('site_add', { slug, root, php, rewrite, webDir, https }),
  siteScaffold: (slug, root, php, rewrite, webDir = '', https = true) =>
    invoke<SiteInfo>('site_scaffold', { slug, root, php, rewrite, webDir, https }),
  siteOpen: (slug) => invoke<string>('site_open', { slug }),
  siteOpenFolder: (slug) => invoke<void>('site_open_folder', { slug }),
  siteOpenTerminal: (slug) => invoke<void>('site_open_terminal', { slug }),
  siteLine: (slug, line) => invoke<SiteInfo>('site_line', { slug, line }),
  siteSetDirs: (slug, root, webDir) => invoke<SiteInfo>('site_set_dirs', { slug, root, webDir }),
  siteSetHttps: (slug, https) => invoke<SiteInfo>('site_set_https', { slug, https }),
  siteSetNode: (slug, major) => invoke<SiteInfo>('site_set_node', { slug, node: major }),
  nodeManagers: () => invoke<NodeManager[]>('node_managers'),
  siteRewritePresets: () => invoke<RewritePreset[]>('site_rewrite_presets'),
  siteSetRewrite: (slug, preset, rules) =>
    invoke<RewriteSaved>('site_set_rewrite', { slug, preset, rules }),
  siteSetStartup: (slug, script, port) =>
    invoke<StartupSaved>('site_set_startup', { slug, script, port }),
  siteDetect: (root) => invoke<SiteDetect>('site_detect', { root }),
  siteRemove: (slug) => invoke<SiteRemoved>('site_remove', { slug }),
  pickFolder: async () => {
    const picked = await open({
      directory: true,
      multiple: false,
      title: 'Choose the site folder',
    });
    return typeof picked === 'string' ? picked : null;
  },
  hostsStatus: () => invoke<SyncInfo>('hosts_status'),
  trustStatus: () => invoke<TrustInfo>('trust_status'),
  trustRemove: () => invoke<SyncInfo>('trust_remove'),
  systemSetup: () => invoke<SetupResult>('system_setup'),
  repairHttps: () => invoke<SetupResult>('repair_https'),
  logTail: (id, maxBytes) => invoke<LogChunk>('logs_tail', { id, maxBytes }),
  logRead: (id, offset) => invoke<LogChunk>('logs_read', { id, offset }),
  phpSettings: (line) => invoke<PhpSettingsInfo>('php_settings_get', { line }),
  savePhpSettings: (line, settings) =>
    invoke<PhpSettingsInfo>('php_settings_save', { line, settings }),
  serviceSettings: (name) => invoke<ServiceSettingsInfo>('service_settings_get', { name }),
  saveServiceSettings: (settings) =>
    invoke<ServiceSettingsInfo>('service_settings_save', { settings }),
  configView: (id: ConfigId) => invoke<ConfigText>('config_view', { id }),
  settings: () => invoke<SettingsInfo>('settings_get'),
  saveSettings: (settings) => invoke<Settings>('settings_set', { settings }),
  setStartAtLogin: (enabled) => invoke<boolean>('autostart_set', { enabled }),
  terminalChoices: () => invoke<TerminalChoices>('terminal_choices'),
  setTerminal: (id) => invoke<TerminalChoices>('set_terminal', { id }),
  terminalCommandsStatus: () => invoke<TerminalCommandsStatus>('terminal_commands_status'),
  terminalCommandsSet: (enabled) =>
    invoke<TerminalCommandsStatus>('terminal_commands_set', { enabled }),
  checkPorts: () => invoke<PortInfo[]>('ports_check'),
  openMailInbox: () => invoke<void>('open_mail_inbox'),
  openPhpMyAdmin: () => invoke<void>('open_phpmyadmin'),
  openAdminer: (target) => invoke<void>('open_adminer', { target }),
  postgresqlPasswordStatus: () => invoke<PasswordStatus>('postgresql_password_status'),
  postgresqlPasswordSet: (password) =>
    invoke<PasswordStatus>('postgresql_password_set', { password }),
  postgresqlPasswordClear: () => invoke<PasswordStatus>('postgresql_password_clear'),
  postgresqlPasswordGenerate: () => invoke<string>('postgresql_password_generate'),
  mysqlPasswordStatus: () => invoke<PasswordStatus>('mysql_password_status'),
  mysqlPasswordSet: (password) => invoke<PasswordStatus>('mysql_password_set', { password }),
  mysqlPasswordClear: () => invoke<PasswordStatus>('mysql_password_clear'),
  openDataFolder: () => invoke<void>('data_open_folder'),
  openNotices: () => invoke<void>('notices_open'),
  appUpdate: () => invoke<AppUpdate | null>('app_update_notice'),
  installAppUpdate: () => invoke<void>('app_update_install'),
  onAppUpdate: (listener) => {
    // `update::EVENT`.
    const stop = listen<AppUpdate | null>('app-update', (event) => listener(event.payload)).catch(
      () => null,
    );
    return () => {
      void stop.then((unlisten) => unlisten?.());
    };
  },
  openAppUpdate: () => invoke<void>('app_update_open'),
  restartEngine: () => invoke<StatusInfo>('engine_restart'),
  reopenApp: () => invoke<void>('app_reopen'),
  removeFromComputer: (purge) => invoke<UninstallResult>('uninstall_user', { purge }),
  quitApp: () => invoke<void>('app_quit'),
};
