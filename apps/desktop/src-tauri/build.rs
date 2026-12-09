use tauri_build::{AppManifest, Attributes};

fn main() {
    // Declaring the app's commands makes Tauri generate an `allow-…` permission
    // for each, so a capability must grant them explicitly.
    let manifest = AppManifest::new().commands(&[
        "app_info",
        "paths_info",
        "status",
        "services_start_all",
        "services_stop_all",
        "service_start",
        "service_stop",
        "apply_restart",
        "runtime_installed",
        "runtime_install",
        "runtime_update",
        "runtime_uninstall",
        "catalog_available",
        "catalog_refresh",
        "sites_list",
        "site_add",
        "site_scaffold",
        "site_open",
        "site_open_folder",
        "site_open_terminal",
        "site_line",
        "site_remove",
        "hosts_status",
        "hosts_sync",
        "trust_status",
        "trust_sync",
        "trust_remove",
        "system_setup",
    ]);
    tauri_build::try_build(Attributes::new().app_manifest(manifest)).expect("tauri-build failed");
}
