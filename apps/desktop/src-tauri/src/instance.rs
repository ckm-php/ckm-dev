//! One window per user and data folder (`ck_core::app_instance`). A second
//! launch asks the first window to show itself and ends; a second launch
//! with `--background` (a login start) asks nothing. Reopen CK Dev
//! [`release`]s the guard before it starts the new executable.

use std::sync::{Mutex, PoisonError};

use ck_core::Paths;
use ck_core::app_instance::{self, Claim, Guard};
use tauri::Manager;
use tauri::async_runtime::JoinHandle;

/// The task that holds the guard and serves `show` ([`serve`]).
struct Served(Mutex<Option<JoinHandle<()>>>);

/// What [`claim`] decided for this launch.
pub enum Claimed {
    /// This launch opens the window; `None` when no guard could be taken
    /// (the error was printed), so the window opens unguarded.
    Window(Option<Guard>),
    /// Another window has it; this launch ends.
    Handed,
}

/// Takes the guard, or hands the launch to the window that holds it. Runs
/// before the app is built, on Tauri's runtime (the socket is tokio's).
pub fn claim(background: bool) -> Claimed {
    tauri::async_runtime::block_on(claim_async(background))
}

async fn claim_async(background: bool) -> Claimed {
    let paths = match Paths::current() {
        Ok(paths) => paths,
        Err(error) => {
            eprintln!("ck-desktop: no single-window guard: {error}");
            return Claimed::Window(None);
        }
    };
    match app_instance::claim(&paths).await {
        Ok(Claim::First(guard)) => Claimed::Window(Some(guard)),
        Ok(Claim::Running) => {
            if !background && let Err(error) = app_instance::send_show(&paths).await {
                eprintln!("ck-desktop: cannot reach the open CK Dev window: {error}");
            }
            Claimed::Handed
        }
        Err(error) => {
            eprintln!("ck-desktop: no single-window guard: {error}");
            Claimed::Window(None)
        }
    }
}

/// Holds `guard` until [`release`] (or the app's end) and shows the window
/// at each `show` a second launch sends.
pub fn serve(app: &tauri::AppHandle, mut guard: Guard) {
    let handle = app.clone();
    let task = tauri::async_runtime::spawn(async move {
        while guard.next_show().await.is_ok() {
            show_main_window(&handle);
        }
        // The lock stays held even when the listener stops.
        std::future::pending::<()>().await;
    });
    app.manage(Served(Mutex::new(Some(task))));
}

/// Drops the guard, so the executable Reopen starts becomes the window:
/// the serving task is aborted and awaited, which drops its future (and
/// the guard in it) before this returns.
pub async fn release(app: &tauri::AppHandle) {
    let task = app.try_state::<Served>().and_then(|served| {
        served
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    });
    if let Some(task) = task {
        task.abort();
        let _ = task.await;
    }
}

/// Shows, restores and focuses the main window.
pub fn show_main_window(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}
