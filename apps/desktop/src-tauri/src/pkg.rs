//! Removing CK Dev (D33): `pkg-prerm` does the root cleanup on `apt remove` and never fails it;
//! [`uninstall_user`] does the user half without a prompt.

#[cfg(target_os = "linux")]
use std::ffi::OsString;

use ck_core::ErrorBody;
use serde::Serialize;

use crate::{Engine, current_paths, run_engine};

/// What "Remove CK Dev from this computer" did.
#[derive(Debug, Serialize)]
pub struct UninstallInfo {
    engine_stopped: bool,
    autostart_removed: bool,
    data_removed: bool,
    /// Failed steps; the others still ran.
    problems: Vec<String>,
}

/// `purge` also deletes the data folder, never a site's folder.
#[tauri::command]
pub async fn uninstall_user(
    engine: tauri::State<'_, Engine>,
    purge: bool,
) -> Result<UninstallInfo, ErrorBody> {
    let _gate = engine.gate.lock().await;
    let paths = current_paths()?;
    let done =
        run_engine(move || async move { ck_core::uninstall::user_cleanup(&paths, purge).await })
            .await?;
    Ok(UninstallInfo {
        engine_stopped: done.engine_stopped,
        autostart_removed: done.autostart_removed,
        data_removed: done.data_removed,
        problems: done.problems,
    })
}

/// Answers `pkg-prerm` with the arguments after it; returns the exit code.
#[cfg(target_os = "linux")]
pub fn run_prerm(mut args: impl Iterator<Item = OsString>) -> i32 {
    if args.next().is_some() {
        eprintln!("pkg-prerm: takes no arguments");
        return 2;
    }
    if ck_sys::unix::effective_uid() != 0 {
        eprintln!("pkg-prerm: must run as root, from the package's prerm");
        return 1;
    }
    let done = ck_core::uninstall::root_cleanup();
    let yes_no = |flag: bool| if flag { "yes" } else { "no" };
    eprintln!(
        "pkg-prerm: supervisors stopped: {}; hosts block removed: {}; system CA removed: {}",
        done.supervisors_stopped,
        yes_no(done.hosts_block_removed),
        yes_no(done.ca_removed),
    );
    for problem in &done.problems {
        eprintln!("pkg-prerm: {problem}");
    }
    0
}
