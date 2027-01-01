//! The tray (D33): status, Start all / Stop all, Sites, update notice, Open and Quit.
//! Actions take the engine gate, nothing elevates and Quit stops nothing (D32).
//!
//! Linux needs `libayatana-appindicator3`, which tray-icon loads at run time and panics
//! without ([`create`] catches that). The menu cannot be replaced, so items change in place.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::Duration;

use ck_core::ErrorBody;
use ck_core::app_update::AppUpdate;
use ck_core::branding::DISPLAY_NAME;
use ck_core::service::ServiceState;
use ck_core::site::startup;
use tauri::Manager;
use tauri::async_runtime::Mutex;
use tauri::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::TrayIconBuilder;

use crate::{Engine, instance};

const REFRESH: Duration = Duration::from_secs(5);

const TRAY_ID: &str = "main";
const STATUS_ID: &str = "status";
const START_ALL_ID: &str = "start-all";
const STOP_ALL_ID: &str = "stop-all";
const SITES_ID: &str = "sites";
const NO_SITES_ID: &str = "no-sites";
const OPEN_ID: &str = "open";
const UPDATE_ID: &str = "app-update";
const QUIT_ID: &str = "quit";
const SITE_PREFIX: &str = "site:";

struct TrayMenu {
    menu: Menu<tauri::Wry>,
    update: std::sync::Mutex<Option<MenuItem<tauri::Wry>>>,
    status: MenuItem<tauri::Wry>,
    stop_all: MenuItem<tauri::Wry>,
    sites: Submenu<tauri::Wry>,
    /// Held across a whole refresh.
    shown: Mutex<Option<Snapshot>>,
}

#[derive(Clone, PartialEq, Eq)]
struct Snapshot {
    /// Site commands excluded; `None` when the engine is down.
    running: Option<usize>,
    /// Includes start-up commands, which Stop all also stops.
    any_running: bool,
    sites: Vec<(String, String)>,
}

/// `false` if it could not be created. Call on the main thread.
pub fn create(app: &tauri::AppHandle) -> bool {
    match catch_unwind(AssertUnwindSafe(|| build(app))) {
        Ok(Ok(menu)) => {
            app.manage(menu);
            spawn_refresh(app);
            true
        }
        Ok(Err(error)) => {
            eprintln!("ck-desktop: no tray icon: {error}");
            false
        }
        Err(_) => {
            eprintln!("ck-desktop: no tray icon: the system tray library could not be loaded");
            false
        }
    }
}

/// Click only opens the window; the tray never elevates. Call off the main thread.
pub fn set_app_update(app: &tauri::AppHandle, update: Option<&AppUpdate>) {
    let Some(tray) = app.try_state::<TrayMenu>() else {
        return;
    };
    if let Err(error) = show_update(app, &tray, update) {
        eprintln!("ck-desktop: cannot show the update in the tray: {error}");
    }
}

fn show_update(
    app: &tauri::AppHandle,
    tray: &TrayMenu,
    update: Option<&AppUpdate>,
) -> tauri::Result<()> {
    let mut shown = tray
        .update
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(item) = shown.take() {
        tray.menu.remove(&item)?;
    }
    let Some(update) = update else {
        return Ok(());
    };
    let text = format!("{DISPLAY_NAME} {} is available", update.version);
    let item: MenuItem<tauri::Wry> = MenuItem::with_id(app, UPDATE_ID, text, true, None::<&str>)?;
    // Found by id.
    let position = tray
        .menu
        .items()?
        .iter()
        .position(|entry| entry.id().as_ref() == OPEN_ID)
        .unwrap_or(0);
    tray.menu.insert(&item, position)?;
    *shown = Some(item);
    Ok(())
}

fn build(app: &tauri::AppHandle) -> tauri::Result<TrayMenu> {
    let none = None::<&str>;
    let status = MenuItem::with_id(app, STATUS_ID, DISPLAY_NAME, false, none)?;
    let start_all = MenuItem::with_id(app, START_ALL_ID, "Start all", true, none)?;
    let stop_all = MenuItem::with_id(app, STOP_ALL_ID, "Stop all", false, none)?;
    let no_sites = MenuItem::with_id(app, NO_SITES_ID, "No sites yet", false, none)?;
    let sites = Submenu::with_id_and_items(app, SITES_ID, "Sites", true, &[&no_sites])?;
    let open = MenuItem::with_id(app, OPEN_ID, format!("Open {DISPLAY_NAME}"), true, none)?;
    let quit = MenuItem::with_id(app, QUIT_ID, "Quit", true, none)?;
    let menu = Menu::with_items(
        app,
        &[
            &status,
            &PredefinedMenuItem::separator(app)?,
            &start_all,
            &stop_all,
            &sites,
            &PredefinedMenuItem::separator(app)?,
            &open,
            &PredefinedMenuItem::separator(app)?,
            &quit,
        ],
    )?;
    let mut tray = TrayIconBuilder::with_id(TRAY_ID)
        .menu(&menu)
        .tooltip(DISPLAY_NAME)
        .show_menu_on_left_click(true)
        .on_menu_event(on_menu_event);
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    Ok(TrayMenu {
        menu,
        update: std::sync::Mutex::new(None),
        status,
        stop_all,
        sites,
        shown: Mutex::new(None),
    })
}

/// Anything that waits moves off the main thread.
fn on_menu_event(app: &tauri::AppHandle, event: MenuEvent) {
    let id = event.id().as_ref();
    let app = app.clone();
    match id {
        OPEN_ID => instance::show_main_window(&app),
        // The tray never elevates; updates install from the window.
        UPDATE_ID => {
            instance::show_main_window(&app);
            if let Some(window) = app.get_webview_window("main")
                && let Err(error) = window.eval("window.location.hash = '#/about'")
            {
                eprintln!("ck-desktop: cannot open About: {error}");
            }
        }
        START_ALL_ID => {
            tauri::async_runtime::spawn(async move {
                let result = crate::services_start_all(app.state::<Engine>()).await;
                report(&app, "Start all", result.map(drop)).await;
            });
        }
        STOP_ALL_ID => {
            tauri::async_runtime::spawn(async move {
                let result = crate::services_stop_all(app.state::<Engine>()).await;
                report(&app, "Stop all", result.map(drop)).await;
            });
        }
        // Waits for the gate; services keep running.
        QUIT_ID => {
            tauri::async_runtime::spawn(async move {
                let engine = app.state::<Engine>();
                if let Err(error) = crate::app_quit(app.clone(), engine).await {
                    eprintln!("ck-desktop: Quit: {}", error.message);
                }
            });
        }
        _ => {
            if let Some(slug) = id.strip_prefix(SITE_PREFIX) {
                let slug = slug.to_owned();
                tauri::async_runtime::spawn_blocking(move || {
                    if let Err(error) = crate::site_open(app, slug) {
                        eprintln!("ck-desktop: open the site: {}", error.message);
                    }
                });
            }
        }
    }
}

fn spawn_refresh(app: &tauri::AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            refresh(&app).await;
            tokio::time::sleep(REFRESH).await;
        }
    });
}

const REASON_CHARS: usize = 80;

/// The menu is the only place to report while the window is hidden.
async fn report(app: &tauri::AppHandle, action: &str, result: Result<(), ErrorBody>) {
    // So the earlier failure line is overwritten.
    if let Some(menu) = app.try_state::<TrayMenu>() {
        *menu.shown.lock().await = None;
    }
    refresh(app).await;
    let Err(error) = result else {
        return;
    };
    eprintln!("ck-desktop: {action}: {}", error.message);
    let text = failure_line(action, &error.message);
    let handle = app.clone();
    // The menu call waits for the main thread.
    let shown = tauri::async_runtime::spawn_blocking(move || {
        handle
            .try_state::<TrayMenu>()
            .map_or(Ok(()), |menu| menu.status.set_text(text))
    })
    .await;
    if !matches!(shown, Ok(Ok(()))) {
        eprintln!("ck-desktop: cannot show the failure in the tray");
    }
}

fn failure_line(action: &str, reason: &str) -> String {
    let mut short: String = reason.chars().take(REASON_CHARS).collect();
    if short.len() < reason.len() {
        short.push('…');
    }
    format!("{action} failed: {short}")
}

async fn refresh(app: &tauri::AppHandle) {
    let Some(menu) = app.try_state::<TrayMenu>() else {
        return;
    };
    let mut shown = menu.shown.lock().await;
    let now = snapshot(app).await;
    if shown.as_ref() == Some(&now) {
        return;
    }
    // Menu calls wait for the main thread.
    let handle = app.clone();
    let before = shown.clone();
    let after = now.clone();
    let applied =
        tauri::async_runtime::spawn_blocking(move || apply(&handle, before.as_ref(), &after)).await;
    match applied {
        Ok(Ok(())) => *shown = Some(now),
        Ok(Err(error)) => eprintln!("ck-desktop: cannot update the tray menu: {error}"),
        Err(error) => eprintln!("ck-desktop: cannot update the tray menu: {error}"),
    }
}

async fn snapshot(app: &tauri::AppHandle) -> Snapshot {
    let (running, any_running) = match crate::read_status(&app.state::<Engine>()).await {
        Ok(status) if status.supervisor.is_some() => {
            let up: Vec<_> = status
                .services
                .iter()
                .filter(|service| service.state == ServiceState::Running)
                .collect();
            let engine = up
                .iter()
                .filter(|service| !startup::is_service(&service.id))
                .count();
            (Some(engine), !up.is_empty())
        }
        _ => (None, false),
    };
    let sites = crate::current_paths()
        .ok()
        .and_then(|paths| ck_core::site::load(&paths).ok())
        .unwrap_or_default()
        .into_iter()
        .map(|site| {
            let domain = site.domain();
            (site.slug, domain)
        })
        .collect();
    Snapshot {
        running,
        any_running,
        sites,
    }
}

/// Changes only what differs from `before`.
fn apply(app: &tauri::AppHandle, before: Option<&Snapshot>, after: &Snapshot) -> tauri::Result<()> {
    let Some(menu) = app.try_state::<TrayMenu>() else {
        return Ok(());
    };
    if before.map(|shown| shown.running) != Some(after.running) {
        menu.status.set_text(status_line(after.running))?;
    }
    if before.map(|shown| shown.any_running) != Some(after.any_running) {
        menu.stop_all.set_enabled(after.any_running)?;
    }
    if before.map(|shown| &shown.sites) != Some(&after.sites) {
        while menu.sites.remove_at(0)?.is_some() {}
        if after.sites.is_empty() {
            let none = MenuItem::with_id(app, NO_SITES_ID, "No sites yet", false, None::<&str>)?;
            menu.sites.append(&none)?;
        }
        for (slug, domain) in &after.sites {
            let item = MenuItem::with_id(
                app,
                format!("{SITE_PREFIX}{slug}"),
                domain,
                true,
                None::<&str>,
            )?;
            menu.sites.append(&item)?;
        }
    }
    Ok(())
}

fn status_line(running: Option<usize>) -> String {
    match running {
        None => "Engine stopped".to_owned(),
        Some(1) => "1 service running".to_owned(),
        Some(count) => format!("{count} services running"),
    }
}
