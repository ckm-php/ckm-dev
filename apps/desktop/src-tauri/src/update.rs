//! Upgrades and the app's own update notice (D33): the two banners'
//! detection and actions (Restart the engine, Reopen CK Dev) and the one
//! version check per app start, whose result the Dashboard and the tray
//! show.

use std::process::Command;

use ck_core::app_update::{self, AppUpdate};
use ck_core::download::policy::TransportPolicy;
use ck_core::service::desired;
use ck_core::service::restart::Session;
use ck_core::upgrade::{self, Upgrade};
use ck_core::{Error, ErrorBody, ErrorCode, Paths};
use ck_net::HttpTransport;
use tauri::Manager;
use tauri_plugin_opener::OpenerExt;
use url::Url;

use crate::{Engine, Shell, StatusInfo, body, current_paths, instance};

/// What changed under this window, for `StatusInfo.upgrade`; `engine` is
/// the running engine's `hello` version and pid.
pub fn detect(engine: Option<(&str, u32)>) -> Option<Upgrade> {
    upgrade::detect(env!("CARGO_PKG_VERSION"), engine)
}

/// The engine answers in another protocol version: older (or newer) code,
/// so it is an engine upgrade unless this window's own file was replaced.
pub fn detect_other_protocol() -> Option<Upgrade> {
    detect(None).or(Some(Upgrade::Engine))
}

/// The one version check of this app start (blocking). Any error shows
/// nothing and prints one line.
pub fn check_at_start(paths: &Paths) -> Option<AppUpdate> {
    let checked = Url::parse(app_update::LATEST_URL)
        .map_err(|error| Error::Internal(format!("the release address is not valid: {error}")))
        .and_then(|url| {
            let policy = TransportPolicy::current(paths.profile);
            let transport = HttpTransport::new(&policy);
            app_update::check(&transport, &policy, &url, env!("CARGO_PKG_VERSION"))
        });
    match checked {
        Ok(notice) => notice,
        Err(error) => {
            eprintln!("ck-desktop: the update check did not finish: {error}");
            None
        }
    }
}

/// The notice the start's check found, if any.
#[tauri::command]
pub fn app_update_notice(shell: tauri::State<'_, Shell>) -> Option<AppUpdate> {
    shell.app_update()
}

/// Opens the notice's release page, rebuilt in Rust from its version.
#[tauri::command]
pub fn app_update_open(app: tauri::AppHandle) -> Result<(), ErrorBody> {
    open_release(&app)
}

/// Opens the release page of the start's notice in the browser; the
/// window's button and the tray item both come here. The address is
/// rebuilt from the notice's version, which was parsed from the answer,
/// never taken from the answer or the window.
pub fn open_release(app: &tauri::AppHandle) -> Result<(), ErrorBody> {
    let url = app
        .state::<Shell>()
        .app_update()
        .and_then(|notice| app_update::release_url(&notice.version))
        .ok_or_else(|| {
            body(&Error::Internal(
                "there is no newer CK Dev release to open".to_owned(),
            ))
        })?;
    app.opener()
        .open_url(&url, None::<&str>)
        .map_err(|error| body(&Error::Internal(format!("cannot open {url}: {error}"))))
}

/// Where the engine replacement failed: before the old engine stopped
/// (everything still runs), or after (services may be down).
enum Failed {
    Before(Error),
    After(Error),
}

/// "CK Dev was updated": stops the old engine and starts this build's with
/// the services the user last left running. It never asks the old engine
/// for its status (it may speak another protocol): its stop works across
/// protocols, and what comes back is the saved list, as at launch. A
/// failure after the stop is kept as the boot error, whose banner offers
/// Retry.
#[tauri::command]
pub async fn engine_restart(engine: tauri::State<'_, Engine>) -> Result<StatusInfo, ErrorBody> {
    let _gate = engine.gate.lock().await;
    let paths = current_paths()?;
    let replaced =
        crate::run_engine(move || async move { Ok(replace_engine(&paths).await) }).await?;
    match replaced {
        Ok(()) => engine.set_boot_error(None),
        Err(Failed::Before(error)) => return Err(body(&error)),
        Err(Failed::After(error)) => {
            let error = body(&error);
            engine.set_boot_error(Some(error.clone()));
            return Err(error);
        }
    }
    crate::read_status(&engine).await
}

/// The checks that can fail without the engine come first: this build's
/// own file (a replaced app is reopened, not restarted), the saved list,
/// and every store the new engine reads, its CA included.
async fn replace_engine(paths: &Paths) -> Result<(), Failed> {
    ck_core::hosts::program_path().map_err(Failed::Before)?;
    let listed = desired::load(paths).map_err(Failed::Before)?;
    let mut session = crate::live(paths);
    session.preflight().await.map_err(Failed::Before)?;
    // A refused stop (a protected service would not stop) leaves the old
    // engine running, so only a stop that outlived its wait is waited for.
    if let Err(error) = session.stop_supervisor().await
        && (error.code() == ErrorCode::StopFailed || !session.wait_until_stopped().await)
    {
        return Err(Failed::After(Error::Internal(format!(
            "the old engine did not stop ({error}), so the new one could not start"
        ))));
    }
    drop(session);
    crate::start_services(paths, listed)
        .await
        .map_err(Failed::After)
}

/// Reopen CK Dev: only when this window's executable was replaced. Waits
/// for the engine action in flight, checks the new file at the same path,
/// releases the window guard, starts the new file and exits; the engine
/// and its services keep running (D32).
#[tauri::command]
pub async fn app_reopen(
    app: tauri::AppHandle,
    engine: tauri::State<'_, Engine>,
) -> Result<(), ErrorBody> {
    let _gate = engine.gate.lock().await;
    if detect(None) != Some(Upgrade::App) {
        return Err(body(&Error::Internal(
            "CK Dev was not replaced; there is nothing to reopen".to_owned(),
        )));
    }
    let program = new_program().map_err(|error| body(&error))?;
    instance::release(&app).await;
    // No arguments: the new window opens shown, never as a login start.
    Command::new(&program).spawn().map_err(|error| {
        body(&Error::Internal(format!(
            "cannot start {}: {error}; open CK Dev again from the menu",
            program.display()
        )))
    })?;
    app.exit(0);
    Ok(())
}

/// The file the package put at this program's path: the executable link
/// without the kernel's ` (deleted)` suffix, which must now be a regular
/// file. Checked before the guard is released, so a failure leaves this
/// window as it is.
fn new_program() -> Result<std::path::PathBuf, Error> {
    let link = std::env::current_exe().map_err(|e| Error::os("find this program's path", e))?;
    let program = upgrade::replaced_program(&link.to_string_lossy()).ok_or_else(|| {
        Error::Internal(format!(
            "{} was not replaced; there is nothing to reopen",
            link.display()
        ))
    })?;
    let is_file = std::fs::metadata(&program).is_ok_and(|meta| meta.is_file());
    if !is_file {
        return Err(Error::Internal(format!(
            "{} is gone (CK Dev was removed, not updated); there is nothing to reopen",
            program.display()
        )));
    }
    Ok(program)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// Sets its flag when dropped.
    struct Dropped(Arc<AtomicBool>);

    impl Drop for Dropped {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    /// `instance::release` relies on this: aborting a task and awaiting its
    /// handle returns only after the runtime dropped the task's future, and
    /// so the guard it holds (tokio's `cancel_task` drops the future before
    /// it stores the result the handle waits for).
    #[test]
    fn an_aborted_task_drops_its_future_before_its_handle_resolves() {
        let dropped = Arc::new(AtomicBool::new(false));
        let held = Dropped(Arc::clone(&dropped));
        let task = tauri::async_runtime::spawn(async move {
            let _held = held;
            std::future::pending::<()>().await;
        });
        tauri::async_runtime::block_on(async move {
            task.abort();
            assert!(task.await.is_err(), "the task was cancelled");
            // Checked at once, with nothing awaited in between.
            assert!(dropped.load(Ordering::SeqCst));
        });
    }
}
