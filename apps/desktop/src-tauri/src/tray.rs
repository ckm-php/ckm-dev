//! The tray (D33): a status line, Start all / Stop all, the Sites submenu,
//! the app's update notice, Open CK Dev and Quit. It refreshes every few
//! seconds from the engine's status and the site list, and changes the
//! menu only when what it shows changed. Its actions are the window's own
//! commands, so they take the `Engine` gate; nothing here elevates, and
//! Quit stops nothing (D32).
//!
//! On Linux the tray is a StatusNotifier item through
//! `libayatana-appindicator3`, which tray-icon loads at run time and
//! panics without; [`create`] catches that, and the run goes on with no
//! tray (close to tray then stays off). A Linux tray menu cannot be
//! replaced once set, only its content changed, so the refresh edits the
//! items in place.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::Duration;

use ck_core::app_update::AppUpdate;
use ck_core::branding::DISPLAY_NAME;
use ck_core::service::ServiceState;
use ck_core::site::startup;
use tauri::Manager;
use tauri::async_runtime::Mutex;
use tauri::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::TrayIconBuilder;

use crate::{Engine, instance};

/// How often the menu is compared with the engine's status.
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
/// A site item's id is this prefix and the site's slug; the slug is looked
/// up in the store when it is clicked.
const SITE_PREFIX: &str = "site:";

/// The menu's parts a refresh changes, and what they show now.
struct TrayMenu {
    menu: Menu<tauri::Wry>,
    /// The "CK Dev <version> is available" item, while it is shown.
    update: std::sync::Mutex<Option<MenuItem<tauri::Wry>>>,
    status: MenuItem<tauri::Wry>,
    stop_all: MenuItem<tauri::Wry>,
    sites: Submenu<tauri::Wry>,
    /// Held across a whole refresh, so two refreshes never interleave.
    shown: Mutex<Option<Snapshot>>,
}

/// What the menu shows.
#[derive(Clone, PartialEq, Eq)]
struct Snapshot {
    /// Running engine services, sites' start-up commands left out, or
    /// `None` when the engine is not running.
    running: Option<usize>,
    /// Whether anything runs, start-up commands included: Stop all stops
    /// those too.
    any_running: bool,
    /// Each site's slug and domain, in the store's order.
    sites: Vec<(String, String)>,
}

/// Builds the tray and starts its refresh. `false` when it could not be
/// created (an error, or no tray host library), so close to tray stays off
/// for this run. Call on the main thread (`.setup()`).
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

/// Shows the tray's "CK Dev <version> is available" item just above Open
/// CK Dev, or removes it for `None`. Its click only opens the window, where
/// the update is installed: the tray never elevates. Call off the main
/// thread: the menu calls wait for it.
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
    // Found by id, so the position follows the menu as it is built.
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

/// Runs on the main thread: everything that waits (the gate, the engine,
/// the browser) is moved off it.
fn on_menu_event(app: &tauri::AppHandle, event: MenuEvent) {
    let id = event.id().as_ref();
    let app = app.clone();
    match id {
        OPEN_ID => instance::show_main_window(&app),
        // The update installs from the window only (About): the tray never
        // elevates. The window follows its hash route.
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
                if let Err(error) = crate::services_start_all(app.state::<Engine>()).await {
                    eprintln!("ck-desktop: Start all: {}", error.message);
                }
                refresh(&app).await;
            });
        }
        STOP_ALL_ID => {
            tauri::async_runtime::spawn(async move {
                if let Err(error) = crate::services_stop_all(app.state::<Engine>()).await {
                    eprintln!("ck-desktop: Stop all: {}", error.message);
                }
                refresh(&app).await;
            });
        }
        // Waits for the engine action in flight (the gate), then exits;
        // the engine and its services keep running.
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

/// Reads the engine's status and the sites, and changes the menu when they
/// differ from what it shows.
async fn refresh(app: &tauri::AppHandle) {
    let Some(menu) = app.try_state::<TrayMenu>() else {
        return;
    };
    let mut shown = menu.shown.lock().await;
    let now = snapshot(app).await;
    if shown.as_ref() == Some(&now) {
        return;
    }
    // The menu calls wait for the main thread, so they run off the async
    // workers.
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

/// Changes only the parts that differ from `before` (everything when the
/// menu has not been filled yet).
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

/// The disabled first line: "3 services running", or that the engine is
/// stopped.
fn status_line(running: Option<usize>) -> String {
    match running {
        None => "Engine stopped".to_owned(),
        Some(1) => "1 service running".to_owned(),
        Some(count) => format!("{count} services running"),
    }
}
