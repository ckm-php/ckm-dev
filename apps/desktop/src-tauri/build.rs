use tauri_build::{AppManifest, Attributes};

fn main() {
    // Declaring the app's commands makes Tauri generate an `allow-…` permission
    // for each, so a capability must grant them explicitly.
    let manifest = AppManifest::new().commands(&[
        "app_info",
        "paths_info",
        "status",
        "supervisor_start",
        "service_start",
        "service_stop",
        "supervisor_stop",
        "runtime_installed",
        "runtime_install",
        "runtime_update",
        "runtime_use",
        "runtime_uninstall",
        "sites_list",
        "site_add",
        "site_line",
        "site_remove",
        "hosts_status",
        "hosts_sync",
        "trust_status",
        "trust_sync",
        "trust_remove",
    ]);
    tauri_build::try_build(Attributes::new().app_manifest(manifest)).expect("tauri-build failed");
}
