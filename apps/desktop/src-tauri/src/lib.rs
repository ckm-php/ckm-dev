//! The CK Dev desktop app: a Tauri shell bridging the React UI to `ck-core` (D19, D20).
//!
//! The same binary also hosts the supervisor, and the window calls it "the CK Dev engine" (D19, D32).

mod instance;
mod logs;
mod pkg;
mod runtime_settings;
mod settings;
mod terminal;
mod tray;
mod update;

use std::future::Future;
use std::path::Path;
#[cfg(target_os = "linux")]
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError};
use std::time::SystemTime;

use ck_core::adminer;
use ck_core::autostart::BACKGROUND_ARG;
use ck_core::branding::DISPLAY_NAME;
use ck_core::catalog::listing::{self, Listing};
use ck_core::catalog::trust::{CATALOG_URL, Trust};
use ck_core::download::policy::TransportPolicy;
use ck_core::ipc::endpoint::Endpoint;
use ck_core::ipc::protocol::{ServiceStatus, StatusReply};
use ck_core::paths::{BuildKind, Paths, Profile};
use ck_core::runtime::{self, RuntimeService};
use ck_core::runtime_kinds::{self, RuntimeKind};
use ck_core::service::restart::{self, Around, Live, NginxCheck};
use ck_core::service::{ServiceId, ServiceState, desired, fleet};
use ck_core::site::{Rewrite, Startup, startup};
use ck_core::upgrade::Upgrade;
use ck_core::version::{self, PatchVersion};
use ck_core::{Error, ErrorBody, ErrorCode, client, install::InstallOutcome, layout, supervisor};
use ck_net::HttpTransport;
use serde::Serialize;
use tauri::Manager;
use tauri_plugin_opener::OpenerExt;

/// Held by every command that changes the engine, so two never interleave.
/// `status` never takes it, so polling continues during a download.
struct Engine {
    gate: Arc<tauri::async_runtime::Mutex<()>>,
    /// Why the launch's boot did not finish; has its own lock so `status` never waits.
    boot_error: std::sync::Mutex<Option<ErrorBody>>,
}

impl Engine {
    fn new() -> Self {
        Self {
            gate: Arc::new(tauri::async_runtime::Mutex::new(())),
            boot_error: std::sync::Mutex::new(None),
        }
    }

    fn boot_error(&self) -> Option<ErrorBody> {
        self.boot_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn set_boot_error(&self, error: Option<ErrorBody>) {
        *self
            .boot_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = error;
    }
}

/// How this launch was started and whether the tray exists.
struct Shell {
    /// Launched with `--background` (a login start): the window starts hidden.
    background: bool,
    tray: AtomicBool,
}

impl Shell {
    fn new(background: bool) -> Self {
        Self {
            background,
            tray: AtomicBool::new(false),
        }
    }

    fn tray(&self) -> bool {
        self.tray.load(Ordering::Relaxed)
    }

    fn set_tray(&self, created: bool) {
        self.tray.store(created, Ordering::Relaxed);
    }
}

/// What the UI shows about the running app.
#[derive(Debug, Serialize)]
pub struct AppInfo {
    name: &'static str,
    version: &'static str,
}

#[tauri::command]
fn app_info() -> AppInfo {
    AppInfo {
        name: DISPLAY_NAME,
        version: env!("CARGO_PKG_VERSION"),
    }
}

/// The engine line of the services page, `null` when none is running.
#[derive(Debug, Serialize)]
pub struct SupervisorInfo {
    pid: u32,
    version: String,
}

/// The whole services view, `ck status` as the app shows it.
#[derive(Debug, Serialize)]
pub struct StatusInfo {
    supervisor: Option<SupervisorInfo>,
    services: Vec<ServiceStatus>,
    boot_error: Option<ErrorBody>,
    /// The app or engine was upgraded under this window.
    upgrade: Option<Upgrade>,
}

/// One installed runtime version with its selected badge.
#[derive(Debug, Serialize)]
pub struct InstalledInfo {
    name: String,
    version: String,
    selected: bool,
}

/// What `ck install` reports to the UI.
#[derive(Debug, Serialize)]
pub struct InstallResult {
    name: String,
    version: String,
    outcome: &'static str,
    /// Lossy, so an unusual path cannot fail serialization after a successful install.
    path: String,
}

/// What an update or removal reports: `ck update` and `ck uninstall` in one shape.
#[derive(Debug, Serialize)]
pub struct RuntimeChange {
    name: String,
    version: String,
    outcome: &'static str,
}

/// The folders line under the title, `ck paths` without the endpoint hunt.
#[derive(Debug, Serialize)]
pub struct PathsInfo {
    build: BuildKind,
    profile: Profile,
    home: std::path::PathBuf,
    data: std::path::PathBuf,
    endpoint: Option<String>,
}

#[tauri::command]
fn paths_info() -> Result<PathsInfo, ErrorBody> {
    let paths = current_paths()?;
    let endpoint = Endpoint::locate(&paths.data)
        .map_err(|error| body(&error))?
        .map(|endpoint| endpoint.to_string());
    Ok(PathsInfo {
        build: BuildKind::current(),
        profile: paths.profile,
        home: paths.home,
        data: paths.data,
        endpoint,
    })
}

/// Never starts the engine or waits for the gate.
#[tauri::command]
async fn status(engine: tauri::State<'_, Engine>) -> Result<StatusInfo, ErrorBody> {
    read_status(&engine).await
}

async fn read_status(engine: &Engine) -> Result<StatusInfo, ErrorBody> {
    let paths = current_paths()?;
    let boot_error = engine.boot_error();
    match client::connect(&paths).await {
        Ok(mut connection) => {
            let hello = connection.hello().clone();
            let reply: StatusReply = connection.status().await.map_err(|e| body(&e))?;
            Ok(StatusInfo {
                upgrade: update::detect(Some((&hello.version, hello.pid))),
                supervisor: Some(SupervisorInfo {
                    pid: hello.pid,
                    version: hello.version,
                }),
                services: reply.services,
                boot_error,
            })
        }
        Err(error) if error.code() == ErrorCode::SupervisorUnavailable => Ok(StatusInfo {
            supervisor: None,
            services: Vec::new(),
            boot_error,
            upgrade: update::detect(None),
        }),
        // An older engine cannot report status; the engine banner needs this case.
        Err(error) if error.code() == ErrorCode::VersionMismatch => Ok(StatusInfo {
            supervisor: None,
            services: Vec::new(),
            boot_error,
            upgrade: update::detect_other_protocol(),
        }),
        Err(error) => Err(body(&error)),
    }
}

/// Starts what the sites need, in registry order; failures are reported after the rest. Nothing elevates.
#[tauri::command]
async fn services_start_all(engine: tauri::State<'_, Engine>) -> Result<StatusInfo, ErrorBody> {
    let _gate = engine.gate.lock().await;
    let paths = current_paths()?;
    start_services(&paths, None).await.map_err(|e| body(&e))?;
    engine.set_boot_error(None);
    read_status(&engine).await
}

/// Stops services, Nginx first so no site answers half-served. The engine keeps running.
#[tauri::command]
async fn services_stop_all(engine: tauri::State<'_, Engine>) -> Result<StatusInfo, ErrorBody> {
    let _gate = engine.gate.lock().await;
    let paths = current_paths()?;
    stop_services(&paths).await.map_err(|e| body(&e))?;
    read_status(&engine).await
}

#[tauri::command]
async fn service_start(
    engine: tauri::State<'_, Engine>,
    service: String,
) -> Result<ServiceStatus, ErrorBody> {
    let _gate = engine.gate.lock().await;
    let paths = current_paths()?;
    let mut connection = client::ensure(&paths).await.map_err(|e| body(&e))?;
    connection.start(&service).await.map_err(|e| body(&e))
}

#[tauri::command]
async fn service_stop(
    engine: tauri::State<'_, Engine>,
    service: String,
) -> Result<ServiceStatus, ErrorBody> {
    let _gate = engine.gate.lock().await;
    let paths = current_paths()?;
    let mut connection = client::ensure(&paths).await.map_err(|e| body(&e))?;
    connection.stop(&service).await.map_err(|e| body(&e))
}

/// Stop then start under one hold of the gate.
#[tauri::command]
async fn service_restart(
    engine: tauri::State<'_, Engine>,
    service: String,
) -> Result<ServiceStatus, ErrorBody> {
    let _gate = engine.gate.lock().await;
    let paths = current_paths()?;
    restart::restart_service(&mut live(&paths), &paths, &service)
        .await
        .map_err(|e| body(&e))
}

/// Starts the engine if needed, then `listed`, or what the sites need when `None`.
async fn start_services(paths: &Paths, listed: Option<Vec<ServiceId>>) -> Result<(), Error> {
    start_picked(paths, |registered| {
        Ok(match listed {
            Some(listed) => registered
                .iter()
                .filter(|id| listed.contains(id))
                .cloned()
                .collect(),
            None => fleet::needed(
                &ck_core::site::load(paths)?,
                registered,
                fleet::installed_tools(paths)?,
            ),
        })
    })
    .await
}

/// Starts the picked services, then the sites' start-up commands. One failure does not stop the rest.
async fn start_picked(
    paths: &Paths,
    pick: impl FnOnce(&[ServiceId]) -> Result<Vec<ServiceId>, Error>,
) -> Result<(), Error> {
    let mut connection = client::ensure(paths).await?;
    let services = connection.status().await?.services;
    let registered: Vec<ServiceId> = services.iter().map(|status| status.id.clone()).collect();
    let wanted = pick(&registered)?;
    let (commands, engine): (Vec<ServiceId>, Vec<ServiceId>) = wanted
        .into_iter()
        .filter(|id| {
            !services
                .iter()
                .any(|status| status.id == *id && status.state == ServiceState::Running)
        })
        .partition(startup::is_service);
    let mut failed = Vec::new();
    let mut connected = true;
    for id in engine {
        match connection.start(id.as_str()).await {
            Ok(_) => {}
            // The engine answered, so later starts can still work.
            Err(error @ Error::Remote { .. }) => {
                if restart::engine_short_of(id.as_str(), Err(&error)) {
                    failed.push((id, error));
                }
            }
            // Connection lost: the rest would fail too.
            Err(error) => {
                failed.push((id, error));
                connected = false;
                break;
            }
        }
    }
    drop(connection);
    if connected {
        failed.extend(start_site_commands(paths, commands).await);
    }
    failures(failed, |service, reason| Error::StartFailed {
        service,
        reason,
    })
}

/// Kept well within the engine's connection limit.
const COMMANDS_AT_ONCE: usize = 8;

/// Starts start-up commands together; returns failures that leave the engine short.
async fn start_site_commands(paths: &Paths, commands: Vec<ServiceId>) -> Vec<(ServiceId, Error)> {
    let mut failed = Vec::new();
    for batch in commands.chunks(COMMANDS_AT_ONCE) {
        let starts: Vec<_> = batch
            .iter()
            .map(|id| {
                let (paths, service) = (paths.clone(), id.clone());
                let start = tauri::async_runtime::spawn(async move {
                    client::connect(&paths)
                        .await?
                        .start(service.as_str())
                        .await
                        .map(drop)
                });
                (id.clone(), start)
            })
            .collect();
        for (id, start) in starts {
            let started = start.await.unwrap_or_else(|error| {
                Err(Error::Internal(format!(
                    "the start did not finish: {error}"
                )))
            });
            // No answer from the engine counts as the engine's failure.
            if let Err(error) = started
                && (!matches!(error, Error::Remote { .. })
                    || restart::engine_short_of(id.as_str(), Err(&error)))
            {
                failed.push((id, error));
            }
        }
    }
    failed
}

/// Stops Nginx first, then the rest in reverse registry order.
async fn stop_services(paths: &Paths) -> Result<(), Error> {
    let mut connection = match client::connect(paths).await {
        Ok(connection) => connection,
        Err(error) if error.code() == ErrorCode::SupervisorUnavailable => return Ok(()),
        Err(error) => return Err(error),
    };
    let mut order: Vec<ServiceId> = connection
        .status()
        .await?
        .services
        .into_iter()
        .rev()
        .filter(|status| matches!(status.state, ServiceState::Running | ServiceState::Starting))
        .map(|status| status.id)
        .collect();
    // Stable sort keeps the reverse registry order.
    order.sort_by_key(|id| id.as_str() != "nginx");
    let mut failed = Vec::new();
    for id in order {
        match connection.stop(id.as_str()).await {
            Ok(_) => {}
            Err(error @ Error::Remote { .. }) => failed.push((id, error)),
            Err(error) => {
                failed.push((id, error));
                break;
            }
        }
    }
    failures(failed, |service, reason| Error::StopFailed {
        service,
        reason,
    })
}

fn failures(
    failed: Vec<(ServiceId, Error)>,
    make: impl FnOnce(String, String) -> Error,
) -> Result<(), Error> {
    if failed.is_empty() {
        return Ok(());
    }
    let service = failed
        .iter()
        .map(|(id, _)| id.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let reason = failed
        .iter()
        .map(|(id, error)| format!("{id}: {error}"))
        .collect::<Vec<_>>()
        .join("; ");
    Err(make(service, reason))
}

/// The launch's boot, under the gate. Nothing elevates.
///
/// Recover an interrupted update first, so the engine never starts on a half-done one.
/// Then keep the newest slots, start the engine, and restore the last running services.
async fn engine_boot(paths: &Paths, login: bool) -> Result<(), Error> {
    let mut problems = Vec::new();
    match restart::recover_pending(&mut live(paths), paths).await {
        Ok(outcome) => {
            if let Err(error) = settle(outcome, |_| {
                "the interrupted update was resolved".to_owned()
            }) {
                problems.push(error.to_string());
            }
        }
        Err(error) => problems.push(format!("resolving an interrupted update: {error}")),
    }
    let newest = restart::keep_newest(&mut live(paths), paths).await;
    problems.extend(
        newest
            .problems
            .iter()
            .map(|error| format!("keeping the newest runtime versions: {error}")),
    );
    if let Err(error) = client::ensure(paths).await {
        problems.push(error.to_string());
        return Err(Error::Internal(problems.join("; ")));
    }
    if restores_services(paths, login, &mut problems) {
        match desired::load(paths) {
            Ok(listed) => {
                if let Err(error) = start_services(paths, listed).await {
                    problems.push(error.to_string());
                }
            }
            // An unreadable record starts nothing.
            Err(error) => problems.push(format!("reading the services to bring back: {error}")),
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(Error::Internal(problems.join("; ")))
    }
}

/// A login launch restores services only if the setting says so.
fn restores_services(paths: &Paths, login: bool, problems: &mut Vec<String>) -> bool {
    if !login {
        return true;
    }
    match ck_core::settings::load(paths) {
        Ok(settings) => settings.restore_at_login,
        Err(error) => {
            problems.push(format!("reading the settings: {error}"));
            false
        }
    }
}

/// Close to tray needs the setting and a tray; read at each close.
fn hides_on_close(app: &tauri::AppHandle) -> bool {
    app.state::<Shell>().tray()
        && current_paths()
            .ok()
            .and_then(|paths| ck_core::settings::load(&paths).ok())
            .unwrap_or_default()
            .close_to_tray
}

/// Offline: no catalog, no network.
#[tauri::command]
fn runtime_installed() -> Result<Vec<InstalledInfo>, ErrorBody> {
    let paths = current_paths()?;
    layout::ensure(&paths).map_err(|error| body(&error))?;
    let installed = runtime::installed_with_selection(&paths).map_err(|error| body(&error))?;
    Ok(installed
        .into_iter()
        .map(|(entry, selected)| InstalledInfo {
            name: entry.name.to_string(),
            version: entry.version.to_string(),
            selected,
        })
        .collect())
}

/// Installs from the signed catalog, using the compiled trust and URL only.
/// A second version of a service is refused (update it instead).
#[tauri::command]
async fn runtime_install(
    engine: tauri::State<'_, Engine>,
    name: String,
    version: Option<String>,
) -> Result<InstallResult, ErrorBody> {
    let _gate = engine.gate.lock().await;
    let paths = current_paths()?;
    let task_name = name.clone();
    let installed = run_engine(move || async move {
        let trust = Trust::release()?;
        let transport = HttpTransport::new(&TransportPolicy::current(paths.profile));
        let service = RuntimeService::new(&paths, &trust, &transport, catalog_url()?)?;
        let work = || match version.as_deref() {
            Some(version) => Ok((
                version.to_owned(),
                service.install(&task_name, version, SystemTime::now)?,
            )),
            None => {
                let (version, outcome) = service.install_newest(&task_name, SystemTime::now)?;
                Ok((version.to_string(), outcome))
            }
        };
        // Before the engine stops, so a refused install leaves it running.
        runtime::check_install(&paths, &task_name)?;
        let stop = runtime::install_changes_slot(&paths, &task_name, version.as_deref())?;
        let outcome = maintain(&paths, stop, work).await?;
        settle(outcome, |(version, _)| {
            format!("{task_name} {version} is installed")
        })
    })
    .await;
    terminal_commands_follow("after the install").await;
    let (version, outcome) = installed?;
    Ok(install_result(&name, &version, &outcome))
}

/// Updates a slot; the old version returns if the new one does not reach Running.
/// Composer and Node update without stopping the engine.
#[tauri::command]
async fn runtime_update(
    engine: tauri::State<'_, Engine>,
    name: String,
    version: String,
) -> Result<RuntimeChange, ErrorBody> {
    let _gate = engine.gate.lock().await;
    let paths = current_paths()?;
    if ck_core::runtime::is_tool(&name) {
        let task_name = name.clone();
        let line = tool_line(&name, &version).map_err(|error| body(&error))?;
        let newest = run_engine(move || async move {
            let trust = Trust::release()?;
            let transport = HttpTransport::new(&TransportPolicy::current(paths.profile));
            let service = RuntimeService::new(&paths, &trust, &transport, catalog_url()?)?;
            let (newest, _removed) = match line {
                Some(line) => service.update_line(&task_name, &line, SystemTime::now)?,
                None => service.update_tool(&task_name, SystemTime::now)?,
            };
            Ok(newest.to_string())
        })
        .await?;
        return Ok(RuntimeChange {
            name,
            version: newest,
            outcome: "selected",
        });
    }
    let (task_name, task_version) = (name.clone(), version.clone());
    let kept = run_engine(move || async move {
        if !runtime::has_version_slots(&task_name) {
            return Err(Error::Internal(
                "updates are available only for PHP, Node, Nginx, MySQL, PostgreSQL, Valkey, \
                 Mailpit, phpMyAdmin, Adminer and Composer on Linux and macOS"
                    .to_owned(),
            ));
        }
        let trust = Trust::release()?;
        let transport = HttpTransport::new(&TransportPolicy::current(paths.profile));
        let service = RuntimeService::new(&paths, &trust, &transport, catalog_url()?)?;
        let outcome = restart::update_in_place(
            &mut live(&paths),
            &paths,
            &service,
            &task_name,
            &task_version,
            SystemTime::now,
        )
        .await?;
        settle(outcome, |_| format!("{task_name} {task_version} is in use"))
    })
    .await?;
    Ok(RuntimeChange {
        name,
        version,
        outcome: if kept.is_some() {
            "selected"
        } else {
            "current"
        },
    })
}

/// Node updates within its major; Composer takes the newest.
fn tool_line(name: &str, version: &str) -> Result<Option<String>, Error> {
    if !version::major_lined(name) {
        return Ok(None);
    }
    let parsed = PatchVersion::parse_runtime(name, version).ok_or_else(|| {
        Error::Internal(format!(
            "{} is not a {name} version",
            ck_core::error::escape_untrusted(version)
        ))
    })?;
    Ok(Some(version::line_of(name, &parsed)))
}

/// Offline; stops the engine if the version is one it runs.
#[tauri::command]
async fn runtime_uninstall(
    engine: tauri::State<'_, Engine>,
    name: String,
    version: String,
) -> Result<RuntimeChange, ErrorBody> {
    let _gate = engine.gate.lock().await;
    let paths = current_paths()?;
    let (task_name, task_version) = (name.clone(), version.clone());
    let removed = run_engine(move || async move {
        let stop = runtime::has_version_slots(&task_name);
        let work = || runtime::uninstall(&paths, &task_name, &task_version);
        let outcome = maintain(&paths, stop, work).await?;
        settle(outcome, |()| {
            format!("{task_name} {task_version} is removed")
        })
    })
    .await;
    terminal_commands_follow("after the uninstall").await;
    removed?;
    Ok(RuntimeChange {
        name,
        version,
        outcome: "uninstalled",
    })
}

/// Terminal command stubs follow what is installed (D47); failures are only logged.
async fn terminal_commands_follow(when: &'static str) {
    let followed = run_blocking(move || {
        settings::reconcile_terminal_commands(&Paths::current()?, when);
        Ok(())
    })
    .await;
    if let Err(error) = followed {
        eprintln!(
            "ck-desktop: the terminal commands were not updated {when}: {}",
            error.message
        );
    }
}

/// A stopped engine stays stopped.
async fn maintain<T>(
    paths: &Paths,
    stop: bool,
    work: impl FnOnce() -> Result<T, Error>,
) -> Result<Around<T>, Error> {
    if stop {
        restart::around(&mut live(paths), false, work).await
    } else {
        Ok(Around {
            work: work(),
            restart: Ok(None),
        })
    }
}

/// Reports engine trouble even when the change itself worked.
fn settle<T>(outcome: Around<T>, done: impl FnOnce(&T) -> String) -> Result<T, Error> {
    let Around { work, restart } = outcome;
    let value = match work {
        Ok(value) => value,
        Err(error) => return Err(restart::with_restart_problem(error, &restart)),
    };
    let problem = match restart {
        Ok(Some(report)) => report.problem(),
        Ok(None) => None,
        Err(error) => Some(error),
    };
    match problem {
        None => Ok(value),
        Some(problem) => Err(Error::Internal(format!(
            "{}, but the engine did not fully come back: {problem}",
            done(&value)
        ))),
    }
}

fn catalog_url() -> Result<&'static str, Error> {
    CATALOG_URL
        .ok_or_else(|| Error::Internal("no catalog URL is compiled into this build".to_owned()))
}

#[derive(Debug, Serialize)]
struct ListingRow {
    name: String,
    version: String,
    /// The version without its build part.
    upstream: String,
    /// The build label, such as "2" or "2026-12-27 #2".
    build: Option<String>,
    license: String,
    /// Plain text; never render as markup.
    notes: Option<String>,
    installed: bool,
    selected: bool,
    newest: bool,
    /// False for phpMyAdmin, Adminer (Nginx's), Composer and Node (commands).
    own_service: bool,
    /// Installing or updating it never stops the engine.
    tool: bool,
}

#[derive(Debug, Serialize)]
struct UpdateInfo {
    name: String,
    installed: String,
    newest: String,
    newest_installed: bool,
    kind: &'static str,
    /// Newest first.
    changes: Vec<ChangeInfo>,
}

#[derive(Debug, Serialize)]
struct ChangeInfo {
    version: String,
    upstream: String,
    build: Option<String>,
    rebuild: bool,
    notes: Option<String>,
}

#[derive(Debug, Serialize)]
struct ListingInfo {
    sequence: u64,
    expires: u64,
    expired: bool,
    age_seconds: Option<u64>,
    runtimes: Vec<ListingRow>,
    updates: Vec<UpdateInfo>,
}

impl From<Listing> for ListingInfo {
    fn from(listing: Listing) -> Self {
        Self {
            sequence: listing.sequence,
            expires: listing.expires,
            expired: listing.expired,
            age_seconds: listing.age_seconds,
            runtimes: listing
                .runtimes
                .into_iter()
                .map(|row| ListingRow {
                    name: row.name.as_str().to_owned(),
                    version: row.version.as_str().to_owned(),
                    upstream: row.upstream,
                    build: row.build,
                    license: row.license,
                    notes: row.notes,
                    installed: row.installed,
                    selected: row.selected,
                    newest: row.newest,
                    own_service: runtime_kinds::find(row.name.as_str())
                        .is_none_or(RuntimeKind::has_own_service),
                    tool: runtime::is_tool(row.name.as_str()),
                })
                .collect(),
            updates: listing
                .updates
                .into_iter()
                .map(|update| UpdateInfo {
                    name: update.name.as_str().to_owned(),
                    installed: update.installed.as_str().to_owned(),
                    newest: update.newest.as_str().to_owned(),
                    newest_installed: update.newest_installed,
                    kind: update.kind.as_str(),
                    changes: update
                        .changes
                        .into_iter()
                        .map(|change| ChangeInfo {
                            version: change.version.as_str().to_owned(),
                            upstream: change.upstream,
                            build: change.build,
                            rebuild: change.rebuild,
                            notes: change.notes,
                        })
                        .collect(),
                })
                .collect(),
        }
    }
}

/// Verified cache only, no network; `None` when nothing is cached.
#[tauri::command]
fn catalog_available() -> Result<Option<ListingInfo>, ErrorBody> {
    let paths = current_paths()?;
    layout::ensure(&paths).map_err(|error| body(&error))?;
    let trust = Trust::release().map_err(|error| body(&error))?;
    let listing =
        listing::cached_listing(&paths, &trust, SystemTime::now()).map_err(|error| body(&error))?;
    Ok(listing.map(ListingInfo::from))
}

/// Fetches and verifies the signed catalog; blocking, so off the async workers.
#[tauri::command]
async fn catalog_refresh(app: tauri::AppHandle) -> Result<ListingInfo, ErrorBody> {
    let paths = current_paths()?;
    let refresh = move || -> Result<Listing, Error> {
        let trust = Trust::release()?;
        let transport = HttpTransport::new(&TransportPolicy::current(paths.profile));
        let listing = listing::available(
            &paths,
            &trust,
            &transport,
            catalog_url()?,
            SystemTime::now(),
        )?;
        // Off the async workers: tray menu calls wait for the main thread.
        update::set_offer(&app, listing.app.clone());
        Ok(listing)
    };
    let listing = run_blocking(refresh).await?;
    Ok(ListingInfo::from(listing))
}

#[derive(Debug, Serialize)]
struct FailedInfo {
    service: String,
    reason: String,
}

#[derive(Debug, Serialize)]
struct ApplyInfo {
    supervisor_was_running: bool,
    /// No service was ever left running (D32).
    first_run: bool,
    restarted: Vec<String>,
    failed: Vec<FailedInfo>,
    services: Vec<ServiceStatus>,
}

/// Restarts the engine, then restores exactly what was running.
#[tauri::command]
async fn apply_restart(engine: tauri::State<'_, Engine>) -> Result<ApplyInfo, ErrorBody> {
    let _gate = engine.gate.lock().await;
    let paths = current_paths()?;
    let first_run = first_run(&paths);
    let mut session = live(&paths);
    let report = ck_core::service::apply(&mut session)
        .await
        .map_err(|error| body(&error))?;
    Ok(apply_info(report, first_run))
}

/// An unreadable list is not a first run, so nothing is started.
fn first_run(paths: &Paths) -> bool {
    matches!(desired::load(paths), Ok(None))
}

fn apply_info(report: ck_core::service::RestartReport, first_run: bool) -> ApplyInfo {
    ApplyInfo {
        first_run,
        supervisor_was_running: report.supervisor_was_running,
        restarted: report.restarted,
        failed: report
            .failed
            .into_iter()
            .map(|failure| FailedInfo {
                service: failure.service,
                reason: failure.reason,
            })
            .collect(),
        services: report.services,
    }
}

#[derive(Serialize)]
struct SiteInfo {
    slug: String,
    domain: String,
    url: String,
    root: String,
    /// Empty serves `root` itself.
    web_dir: String,
    web_root: String,
    /// Missing or rule-breaking folders make the site answer 503 (D35).
    folder_missing: bool,
    folder_reason: Option<ck_core::site::FolderProblem>,
    php_line: String,
    php_installed: bool,
    /// The Node major terminal commands use in the site's folder.
    node: Option<String>,
    rewrite: RewriteInfo,
    https: bool,
    /// Unix seconds; `None` with HTTPS off or before issue.
    certificate_expires: Option<u64>,
    startup: Option<StartupInfo>,
}

/// A site's start-up command; its state and log are the engine service `service`.
#[derive(Serialize)]
struct StartupInfo {
    script: String,
    port: Option<u16>,
    /// `site-<slug, max 18 chars>-<8 hex>`.
    service: String,
}

#[derive(Serialize)]
struct RewriteInfo {
    preset: &'static str,
    rules: String,
}

fn site_info(paths: &Paths, site: &ck_core::site::Site) -> SiteInfo {
    let certificate_expires = site_certificate(paths, site);
    let folder_reason = site.folder_problem_kind(paths);
    SiteInfo {
        slug: site.slug.clone(),
        domain: site.domain(),
        url: site_url(site, certificate_expires.is_some()),
        root: site.root.display().to_string(),
        web_dir: site.web_dir.clone(),
        web_root: site.web_root().display().to_string(),
        folder_missing: folder_reason.is_some(),
        folder_reason,
        php_line: site.php_line.clone(),
        php_installed: ck_core::site::line_installed(paths, &site.php_line),
        node: site.node.clone(),
        rewrite: RewriteInfo {
            preset: site.rewrite.preset_id(),
            rules: site.rewrite.rules().to_owned(),
        },
        https: site.https,
        certificate_expires,
        startup: site.startup.as_ref().and_then(|command| {
            Some(StartupInfo {
                script: command.script.clone(),
                port: command.port,
                service: startup::service_id(&site.slug).ok()?.to_string(),
            })
        }),
    }
}

/// Only while HTTPS is on: a leftover pair is not served.
fn site_certificate(paths: &Paths, site: &ck_core::site::Site) -> Option<u64> {
    if site.https {
        ck_certs::site_certificate_expiry(paths, &site.slug)
    } else {
        None
    }
}

/// Built from the store's domain, never UI text. Plain HTTP until the certificate exists.
fn site_url(site: &ck_core::site::Site, has_certificate: bool) -> String {
    if site.https && has_certificate {
        format!("https://{}:{}/", site.domain(), ck_core::ports::HTTPS)
    } else {
        format!("http://{}:{}/", site.domain(), ck_core::ports::WEB)
    }
}

/// Folder and domain come from the store, never the window.
fn find_site(paths: &Paths, slug: &str) -> Result<ck_core::site::Site, ErrorBody> {
    let sites = ck_core::site::load(paths).map_err(|error| body(&error))?;
    sites
        .into_iter()
        .find(|site| site.slug == slug)
        .ok_or_else(|| {
            body(&Error::Internal(format!(
                "site {slug} is not in the site list"
            )))
        })
}

fn site_folder(paths: &Paths, slug: &str) -> Result<std::path::PathBuf, ErrorBody> {
    let site = find_site(paths, slug)?;
    if !site.root.is_dir() {
        return Err(body(&Error::Internal(format!(
            "the folder {} no longer exists",
            site.root.display()
        ))));
    }
    Ok(site.root)
}

/// `current`, `needs_sync`, `synced`, `not_installed` or `removed`.
#[derive(Serialize)]
struct SyncInfo {
    status: &'static str,
}

/// No engine and no network.
#[tauri::command]
fn sites_list() -> Result<Vec<SiteInfo>, ErrorBody> {
    let paths = current_paths()?;
    layout::ensure(&paths).map_err(|error| body(&error))?;
    let sites = ck_core::site::load(&paths).map_err(|error| body(&error))?;
    Ok(sites.iter().map(|site| site_info(&paths, site)).collect())
}

/// Only rewrite presets here; custom rules are set on the site's page.
fn new_site(
    paths: &Paths,
    slug: String,
    root: String,
    php: Option<String>,
    rewrite: &str,
    web_dir: Option<String>,
    https: Option<bool>,
) -> Result<ck_core::site::Site, Error> {
    let php_line = match php {
        Some(line) => line,
        None => ck_core::site::newest_installed_line(paths).ok_or_else(|| {
            Error::Internal(
                "no PHP line is installed to default to; pick one or install PHP first".to_owned(),
            )
        })?,
    };
    Ok(ck_core::site::Site {
        slug,
        root: root.into(),
        php_line,
        rewrite: Rewrite::from_preset(rewrite, None)?,
        web_dir: web_dir.unwrap_or_default(),
        https: https.unwrap_or(true),
        node: None,
        startup: None,
    })
}

/// Store write only; served at the next engine start.
#[tauri::command]
async fn site_add(
    engine: tauri::State<'_, Engine>,
    slug: String,
    root: String,
    php: Option<String>,
    rewrite: String,
    web_dir: Option<String>,
    https: Option<bool>,
) -> Result<SiteInfo, ErrorBody> {
    site_write(&engine, move || {
        let paths = Paths::current()?;
        let site = new_site(&paths, slug, root, php, &rewrite, web_dir, https)?;
        let site = ck_core::site::add(&paths, site)?;
        Ok(site_info(&paths, &site))
    })
    .await
}

/// Never overwrites an existing page.
#[tauri::command]
async fn site_scaffold(
    engine: tauri::State<'_, Engine>,
    slug: String,
    root: String,
    php: Option<String>,
    rewrite: String,
    web_dir: Option<String>,
    https: Option<bool>,
) -> Result<SiteInfo, ErrorBody> {
    site_write(&engine, move || {
        let paths = Paths::current()?;
        let site = new_site(&paths, slug, root, php, &rewrite, web_dir, https)?;
        let site = ck_core::site::scaffold(&paths, site)?;
        Ok(site_info(&paths, &site))
    })
    .await
}

#[tauri::command]
fn site_open(app: tauri::AppHandle, slug: String) -> Result<String, ErrorBody> {
    let paths = current_paths()?;
    let site = find_site(&paths, &slug)?;
    let url = site_url(&site, site_certificate(&paths, &site).is_some());
    app.opener()
        .open_url(&url, None::<&str>)
        .map_err(|error| body(&Error::Internal(format!("cannot open {url}: {error}"))))?;
    Ok(url)
}

fn mail_inbox_url() -> String {
    format!("http://127.0.0.1:{}/", ck_core::ports::MAIL_UI)
}

/// Opens Mailpit's inbox once it runs; the window cannot choose the address.
#[tauri::command]
async fn open_mail_inbox(
    app: tauri::AppHandle,
    engine: tauri::State<'_, Engine>,
) -> Result<(), ErrorBody> {
    let _gate = engine.gate.lock().await;
    let paths = current_paths()?;
    let mailpit = ServiceId::new("mailpit").map_err(|e| body(&e))?;
    start_listed(&paths, vec![mailpit], "The inbox")
        .await
        .map_err(|e| body(&e))?;
    let url = mail_inbox_url();
    app.opener()
        .open_url(&url, None::<&str>)
        .map_err(|error| body(&Error::Internal(format!("cannot open {url}: {error}"))))
}

fn phpmyadmin_url() -> String {
    format!("http://localhost:{}/", ck_core::ports::WEB)
}

/// MySQL, the newest PHP line and Nginx.
fn phpmyadmin_services(registered: &[ServiceId]) -> Vec<ServiceId> {
    let tools = fleet::InstalledTools {
        phpmyadmin: true,
        adminer: false,
    };
    fleet::needed(&[], registered, tools)
        .into_iter()
        .filter(|id| matches!(id.as_str(), "mysql" | "nginx") || id.as_str().starts_with("php-"))
        .collect()
}

fn phpmyadmin_missing(wanted: &[ServiceId]) -> Vec<&'static str> {
    let has = |found: fn(&str) -> bool| wanted.iter().any(|id| found(id.as_str()));
    [
        (has(|id| id == "mysql"), "MySQL"),
        (has(|id| id.starts_with("php-")), "a PHP line"),
        (has(|id| id == "nginx"), "Nginx"),
    ]
    .into_iter()
    .filter_map(|(present, what)| (!present).then_some(what))
    .collect()
}

/// Starts what is missing, then opens phpMyAdmin; nothing elevates.
#[tauri::command]
async fn open_phpmyadmin(
    app: tauri::AppHandle,
    engine: tauri::State<'_, Engine>,
) -> Result<(), ErrorBody> {
    let _gate = engine.gate.lock().await;
    let paths = current_paths()?;
    start_phpmyadmin(&paths).await.map_err(|e| body(&e))?;
    let url = phpmyadmin_url();
    app.opener()
        .open_url(&url, None::<&str>)
        .map_err(|error| body(&Error::Internal(format!("cannot open {url}: {error}"))))
}

/// Refused before any start when something needed is not installed.
async fn start_phpmyadmin(paths: &Paths) -> Result<(), Error> {
    if !fleet::installed_tools(paths)?.phpmyadmin {
        return Err(Error::Internal(
            "phpMyAdmin is not installed; install it first".to_owned(),
        ));
    }
    start_picked(paths, |registered| {
        let wanted = phpmyadmin_services(registered);
        let missing = phpmyadmin_missing(&wanted);
        if missing.is_empty() {
            Ok(wanted)
        } else {
            Err(Error::Internal(format!(
                "phpMyAdmin needs {} installed",
                missing.join(", ")
            )))
        }
    })
    .await
}

/// Checks Adminer's needs before starting anything. The window names only the target, never an address.
#[tauri::command]
async fn open_adminer(
    app: tauri::AppHandle,
    engine: tauri::State<'_, Engine>,
    target: String,
) -> Result<(), ErrorBody> {
    let target: adminer::Target = target.parse().map_err(|e| body(&e))?;
    let _gate = engine.gate.lock().await;
    let paths = current_paths()?;
    let plan_paths = paths.clone();
    let plan = run_blocking(move || adminer::open_plan(&plan_paths, target)).await?;
    start_listed(&paths, plan.services, "Adminer")
        .await
        .map_err(|e| body(&e))?;
    app.opener()
        .open_url(&plan.url, None::<&str>)
        .map_err(|error| {
            body(&Error::Internal(format!(
                "cannot open {}: {error}",
                plan.url
            )))
        })
}

/// Refuses before any start if the engine does not register one of `wanted`.
async fn start_listed(paths: &Paths, wanted: Vec<ServiceId>, what: &str) -> Result<(), Error> {
    start_picked(paths, |registered| {
        match wanted.iter().find(|id| !registered.contains(id)) {
            Some(missing) => Err(Error::Internal(format!(
                "{what} needs {missing}, which the engine does not run; \
                 Apply changes & restart, then try again"
            ))),
            None => Ok(registered
                .iter()
                .filter(|id| wanted.contains(id))
                .cloned()
                .collect()),
        }
    })
    .await
}

/// The folder comes from the store by slug; the window needs no opener permission.
#[tauri::command]
fn site_open_folder(app: tauri::AppHandle, slug: String) -> Result<(), ErrorBody> {
    let paths = current_paths()?;
    let folder = site_folder(&paths, &slug)?;
    open_folder(&app, &folder)
}

/// Only folders the app names, never the window.
fn open_folder(app: &tauri::AppHandle, folder: &Path) -> Result<(), ErrorBody> {
    let text = folder.to_str().ok_or_else(|| {
        body(&Error::Internal(format!(
            "the folder {} has a name the file manager cannot be given",
            folder.display()
        )))
    })?;
    app.opener().open_path(text, None::<&str>).map_err(|error| {
        body(&Error::Internal(format!(
            "cannot open {}: {error}",
            folder.display()
        )))
    })
}

/// Quits after the gate is free; services keep running (D32).
#[tauri::command]
async fn app_quit(
    app: tauri::AppHandle,
    engine: tauri::State<'_, Engine>,
) -> Result<(), ErrorBody> {
    let _gate = engine.gate.lock().await;
    app.exit(0);
    Ok(())
}

async fn site_write<T: Send + 'static>(
    engine: &Engine,
    write: impl FnOnce() -> Result<T, Error> + Send + 'static,
) -> Result<T, ErrorBody> {
    let _gate = engine.gate.lock().await;
    run_blocking(write).await
}

#[tauri::command]
async fn site_line(
    engine: tauri::State<'_, Engine>,
    slug: String,
    line: String,
) -> Result<SiteInfo, ErrorBody> {
    site_write(&engine, move || {
        let paths = Paths::current()?;
        let site = ck_core::site::set_line(&paths, &slug, &line)?;
        Ok(site_info(&paths, &site))
    })
    .await
}

#[tauri::command]
async fn site_set_dirs(
    engine: tauri::State<'_, Engine>,
    slug: String,
    root: String,
    web_dir: String,
) -> Result<SiteInfo, ErrorBody> {
    site_write(&engine, move || {
        let paths = Paths::current()?;
        let site = ck_core::site::set_dirs(&paths, &slug, root.into(), Some(web_dir))?;
        Ok(site_info(&paths, &site))
    })
    .await
}

/// Served at the next engine start. Off never removes the CA.
#[tauri::command]
async fn site_set_https(
    engine: tauri::State<'_, Engine>,
    slug: String,
    https: bool,
) -> Result<SiteInfo, ErrorBody> {
    site_write(&engine, move || {
        let paths = Paths::current()?;
        let site = ck_core::site::set_https(&paths, &slug, https)?;
        Ok(site_info(&paths, &site))
    })
    .await
}

/// Only steers terminal commands, so nothing restarts.
#[tauri::command]
async fn site_set_node(
    engine: tauri::State<'_, Engine>,
    slug: String,
    node: Option<String>,
) -> Result<SiteInfo, ErrorBody> {
    site_write(&engine, move || {
        let paths = Paths::current()?;
        let site = ck_core::site::set_node(&paths, &slug, node.as_deref())?;
        Ok(site_info(&paths, &site))
    })
    .await
}

/// Detected by folder existence only.
#[tauri::command]
fn node_managers() -> Result<Vec<ck_core::launchers::NodeManager>, ErrorBody> {
    if !cfg!(target_os = "linux") {
        return Ok(Vec::new());
    }
    Ok(ck_core::launchers::node_managers(&current_paths()?))
}

#[tauri::command]
fn site_rewrite_presets() -> &'static [ck_core::site::rewrite::Preset] {
    &ck_core::site::rewrite::PRESETS
}

/// `applied` is false when Nginx was not running.
#[derive(Serialize)]
struct RewriteSaved {
    site: SiteInfo,
    applied: bool,
}

/// A save error, plus whether it was refused before anything was written.
#[derive(Debug, Serialize)]
struct SaveFailure {
    code: ErrorCode,
    message: String,
    unchanged: bool,
}

impl SaveFailure {
    fn new(body: ErrorBody, unchanged: bool) -> Self {
        Self {
            code: body.code,
            message: body.message,
            unchanged,
        }
    }
}

/// Checks the config first; a refusal or a failed Nginx restart keeps the old rules.
#[tauri::command]
async fn site_set_rewrite(
    engine: tauri::State<'_, Engine>,
    slug: String,
    preset: String,
    rules: Option<String>,
) -> Result<RewriteSaved, SaveFailure> {
    let _gate = engine.gate.lock().await;
    let refused = |body| SaveFailure::new(body, true);
    let paths = current_paths().map_err(refused)?;
    let rewrite = Rewrite::from_preset(&preset, rules).map_err(|error| refused(body(&error)))?;
    run_engine(move || async move {
        let saved =
            restart::apply_site_rewrite(&mut live(&paths), &paths, &slug, rewrite, NginxCheck::run)
                .await;
        Ok(saved
            .map(|saved| RewriteSaved {
                site: site_info(&paths, &saved.site),
                applied: saved.applied,
            })
            .map_err(|failed| SaveFailure::new(body(&failed.error), failed.unchanged)))
    })
    .await
    .map_err(|body| SaveFailure::new(body, false))?
}

#[derive(Serialize)]
struct StartupSaved {
    site: SiteInfo,
    apply: ApplyInfo,
    service: Option<ServiceStatus>,
    start_error: Option<ErrorBody>,
}

/// The store is checked and written first, so a refusal stops nothing. Unix only.
#[tauri::command]
async fn site_set_startup(
    engine: tauri::State<'_, Engine>,
    slug: String,
    script: Option<String>,
    port: Option<u16>,
) -> Result<StartupSaved, SaveFailure> {
    let _gate = engine.gate.lock().await;
    let refused = |body| SaveFailure::new(body, true);
    let paths = current_paths().map_err(refused)?;
    let command = script.map(|script| Startup { script, port });
    let store = paths.clone();
    let site = run_blocking(move || ck_core::site::set_startup(&store, &slug, command))
        .await
        .map_err(refused)?;
    let saved = |error: &Error| SaveFailure::new(body(error), false);
    let first_run = first_run(&paths);
    let report = ck_core::service::apply(&mut live(&paths))
        .await
        .map_err(|error| saved(&error))?;
    let (service, start_error) = match &site.startup {
        None => (None, None),
        Some(_) => {
            let id = startup::service_id(&site.slug).map_err(|error| saved(&error))?;
            start_startup(&paths, &id).await
        }
    };
    Ok(StartupSaved {
        site: site_info(&paths, &site),
        apply: apply_info(report, first_run),
        service,
        start_error,
    })
}

async fn start_startup(
    paths: &Paths,
    id: &ServiceId,
) -> (Option<ServiceStatus>, Option<ErrorBody>) {
    let mut connection = match client::ensure(paths).await {
        Ok(connection) => connection,
        Err(error) => return (None, Some(body(&error))),
    };
    match connection.start(id.as_str()).await {
        Ok(status) => (Some(status), None),
        Err(error) => {
            let status = connection
                .status()
                .await
                .ok()
                .and_then(|reply| reply.services.into_iter().find(|status| &status.id == id));
            (status, Some(body(&error)))
        }
    }
}

/// Read-only.
#[tauri::command]
async fn site_detect(root: String) -> Result<ck_core::site::Detect, ErrorBody> {
    run_blocking(move || ck_core::site::detect(Path::new(&root))).await
}

#[derive(Serialize)]
struct SiteRemoved {
    status: &'static str,
    startup_error: Option<ErrorBody>,
    apply_error: Option<ErrorBody>,
}

/// A failure to update the engine never undoes the removal.
#[tauri::command]
async fn site_remove(
    engine: tauri::State<'_, Engine>,
    slug: String,
) -> Result<SiteRemoved, ErrorBody> {
    let _gate = engine.gate.lock().await;
    let paths = current_paths()?;
    let store = paths.clone();
    let site = run_blocking(move || ck_core::site::remove(&store, &slug)).await?;
    // On Unix a cleared but unapplied command may still run.
    let stop_command = cfg!(unix) || site.startup.is_some();
    // The Nginx check blocks, so stay off the async workers.
    run_engine(move || async move {
        Ok(drop_from_engine(&mut live(&paths), &paths, &site.slug, stop_command).await)
    })
    .await
}

/// A stopped engine stays stopped.
async fn drop_from_engine<S: restart::Session>(
    session: &mut S,
    paths: &Paths,
    slug: &str,
    stop_command: bool,
) -> SiteRemoved {
    let startup_error = if stop_command {
        let stopped = match startup::service_id(slug) {
            Ok(id) => restart::stop_removed(session, paths, &id).await,
            Err(error) => Err(error),
        };
        stopped.err().map(|error| body(&error))
    } else {
        None
    };
    let dropped = restart::drop_site_from_nginx(session, paths, slug, NginxCheck::run).await;
    SiteRemoved {
        status: "removed",
        startup_error,
        apply_error: dropped.err().map(|error| body(&error)),
    }
}

#[cfg(target_os = "linux")]
#[derive(Debug, Serialize)]
struct SetupInfo {
    hosts: &'static str,
    trust: &'static str,
    elevated: bool,
    failed: Vec<ck_core::trust::StoreFailure>,
}

/// The one elevated setup step (D32): hosts block and, with HTTPS, the CA, behind at most one prompt.
#[cfg(target_os = "linux")]
#[tauri::command]
async fn system_setup(engine: tauri::State<'_, Engine>) -> Result<SetupInfo, ErrorBody> {
    let _gate = engine.gate.lock().await;
    let paths = current_paths()?;
    run_engine(move || async move { setup_steps(&paths).await }).await
}

#[cfg(target_os = "linux")]
async fn setup_steps(paths: &Paths) -> Result<SetupInfo, Error> {
    use ck_core::setup::{self, Elevate};
    use ck_core::{hosts, trust};

    client::ensure(paths).await?;
    let sites = ck_core::site::load(paths)?;
    let hosts_path = Path::new(hosts::HOSTS_FILE);
    let current = std::fs::read_to_string(hosts_path)
        .map_err(|error| Error::io("read", hosts_path, error))?;
    let hosts_current = matches!(hosts::status(&sites, &current), hosts::HostsStatus::Current);
    // Only the system store decides the prompt; user stores are synced without elevation.
    let trust_current = trust::system_status(paths) == trust::StoreStatus::Current;
    let plan = setup::plan(&sites, hosts_current, trust_current);
    let word = |current: bool| if current { "current" } else { "synced" };

    let ca = paths.ca_cert_file();
    let failed = if plan.trust {
        if !ca.exists() {
            return Err(Error::Internal(format!(
                "{} does not exist after the engine started; see the engine log",
                ca.display()
            )));
        }
        // User stores first, so a canceled prompt still leaves browsers trusting the CA.
        trust::sync_user_stores(paths, &ca).failed
    } else {
        // All sites on HTTP: no CA yet.
        Vec::new()
    };
    let trust_word = if plan.trust {
        word(trust_current)
    } else {
        "not_needed"
    };

    match plan.elevate {
        Elevate::Nothing => {
            return Ok(SetupInfo {
                hosts: "current",
                trust: trust_word,
                elevated: false,
                failed,
            });
        }
        Elevate::Hosts => {
            // Elevates only if a byte would change.
            let summary = hosts::sync(paths, hosts_path)?;
            let elevated = summary == hosts::SyncSummary::Elevated;
            return Ok(SetupInfo {
                hosts: word(!elevated),
                trust: trust_word,
                elevated,
                failed,
            });
        }
        Elevate::HostsAndCa => {}
    }

    layout::ensure_private_dir(&paths.data)?;
    layout::ensure_private_dir(&paths.config_dir())?;
    let block_path = hosts::block_file(paths);
    layout::write_atomic(&block_path, hosts::render_block(&sites).as_bytes())?;
    let exe = hosts::program_path()?;
    let rendered = block_path.display().to_string();
    let store = ck_core::site::store_path(paths).display().to_string();
    let ca_text = ca.display().to_string();
    hosts::launch_as(
        &exe,
        &[
            "setup-apply",
            "--rendered",
            &rendered,
            "--sites",
            &store,
            "--ca",
            &ca_text,
        ],
        "the site setup",
    )?;
    Ok(SetupInfo {
        hosts: word(hosts_current),
        trust: trust_word,
        elevated: true,
        failed,
    })
}

/// Only while the CA key is gone: new CA, restart the engine, then site setup.
#[cfg(target_os = "linux")]
#[tauri::command]
async fn repair_https(engine: tauri::State<'_, Engine>) -> Result<SetupInfo, ErrorBody> {
    let _gate = engine.gate.lock().await;
    let paths = current_paths()?;
    if !ck_certs::ca_key_missing(&paths) {
        return Err(body(&Error::Internal(
            "the local CA's key is there, so there is nothing to repair".to_owned(),
        )));
    }
    let work = paths.clone();
    let restarted = run_engine(move || async move {
        let outcome =
            restart::around(&mut live(&work), false, || ck_certs::repair_ca(&work)).await?;
        let restarted = matches!(outcome.restart, Ok(Some(_)));
        settle(outcome, |_| "a new local CA was made".to_owned())?;
        Ok(restarted)
    })
    .await?;
    if !restarted {
        let boot = paths.clone();
        let booted = run_engine(move || async move { engine_boot(&boot, false).await }).await;
        engine.set_boot_error(booted.err());
    }
    run_engine(move || async move { setup_steps(&paths).await }).await
}

/// Read only: no prompt.
#[cfg(target_os = "linux")]
#[tauri::command]
fn hosts_status() -> Result<SyncInfo, ErrorBody> {
    let paths = current_paths()?;
    let sites = ck_core::site::load(&paths).map_err(|error| body(&error))?;
    let hosts = std::fs::read_to_string(std::path::Path::new(ck_core::hosts::HOSTS_FILE))
        .map_err(|error| body(&Error::io("read", ck_core::hosts::HOSTS_FILE, error)))?;
    let status = match ck_core::hosts::status(&sites, &hosts) {
        ck_core::hosts::HostsStatus::Current => "current",
        ck_core::hosts::HostsStatus::NeedsSync => "needs_sync",
    };
    Ok(SyncInfo { status })
}

/// Each store's status is reported separately.
#[cfg(target_os = "linux")]
#[derive(Debug, Serialize)]
struct TrustInfo {
    status: &'static str,
    stores: ck_core::trust::TrustStores,
    /// The engine cannot start until `repair_https`.
    ca_key_missing: bool,
}

/// Reads every store off the async workers (`certutil` spawns).
/// Untrusted reads `not_needed` while no site uses HTTPS.
#[cfg(target_os = "linux")]
#[tauri::command]
async fn trust_status() -> Result<TrustInfo, ErrorBody> {
    let paths = current_paths()?;
    let ca_key_missing = ck_certs::ca_key_missing(&paths);
    let (stores, needed) = run_blocking(move || {
        let stores = ck_core::trust::status(&paths)?;
        // An unreadable site store hides nothing.
        let needed = match ck_core::site::load(&paths) {
            Ok(sites) => ck_core::setup::trust_needed(&sites),
            Err(_) => true,
        };
        Ok((stores, needed))
    })
    .await?;
    Ok(TrustInfo {
        status: ck_core::setup::trust_word(stores.overall(), needed),
        stores,
        ca_key_missing,
    })
}

/// Best effort: one failed store never blocks the others.
#[cfg(target_os = "linux")]
#[derive(Debug, Serialize)]
struct TrustSyncInfo {
    status: &'static str,
    failed: Vec<ck_core::trust::StoreFailure>,
}

#[cfg(not(target_os = "linux"))]
#[tauri::command]
fn trust_status() -> Result<SyncInfo, ErrorBody> {
    Err(body(&Error::Internal(
        "the trust stores are not supported on this OS yet (D26)".to_owned(),
    )))
}

#[cfg(target_os = "linux")]
#[tauri::command]
async fn trust_remove(engine: tauri::State<'_, Engine>) -> Result<TrustSyncInfo, ErrorBody> {
    let _gate = engine.gate.lock().await;
    let paths = current_paths()?;
    let remove = move || {
        let exe = ck_core::hosts::program_path()?;
        ck_core::hosts::launch_as(&exe, &["trust-remove"], "the trust removal")?;
        Ok(ck_core::trust::remove_user_stores(&paths).failed)
    };
    let failed = run_blocking(remove).await?;
    Ok(TrustSyncInfo {
        status: "removed",
        failed,
    })
}

// Linux-only commands exist on every platform so one `generate_handler` list compiles (D26).
#[cfg(not(target_os = "linux"))]
macro_rules! linux_only {
    ($name:ident, $doc:expr) => {
        #[doc = $doc]
        #[tauri::command]
        fn $name() -> Result<SyncInfo, ErrorBody> {
            Err(body(&Error::Internal(
                "the sync paths are not supported on this OS yet (D26)".to_owned(),
            )))
        }
    };
}

#[cfg(not(target_os = "linux"))]
linux_only!(
    hosts_status,
    "Whether the system hosts file holds the sites' current block."
);
#[cfg(not(target_os = "linux"))]
linux_only!(
    repair_https,
    "Replaces a local CA whose key is gone, then trusts the new one."
);
#[cfg(not(target_os = "linux"))]
linux_only!(
    trust_remove,
    "Takes the profile's CA back out of the system store."
);

/// Answers "Linux only" on other systems (D26).
#[cfg(not(target_os = "linux"))]
fn not_on_this_os(what: &str) -> ErrorBody {
    body(&Error::Internal(format!(
        "{what} is not supported on this OS yet (D26)"
    )))
}

#[cfg(not(target_os = "linux"))]
#[tauri::command]
fn system_setup() -> Result<(), ErrorBody> {
    Err(not_on_this_os("the site setup"))
}

async fn run_blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, Error> + Send + 'static,
) -> Result<T, ErrorBody> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|e| {
            body(&Error::Internal(format!(
                "the task ended without a result: {e}"
            )))
        })
        .and_then(|result| result.map_err(|e| body(&e)))
}

/// `block_on` is safe here: a blocking-pool thread is not an async context.
async fn run_engine<T, F, Fut>(work: F) -> Result<T, ErrorBody>
where
    T: Send + 'static,
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, Error>>,
{
    run_blocking(move || tauri::async_runtime::block_on(work())).await
}

/// Creates a data folder only when an action needs it.
fn current_paths() -> Result<Paths, ErrorBody> {
    Paths::current().map_err(|error| body(&error))
}

fn body(error: &Error) -> ErrorBody {
    ErrorBody::from(error)
}

/// Preflight checks the CA profile, so a CA the start would refuse stops nothing.
fn live(paths: &Paths) -> Live<'_> {
    Live::new(paths).with_ca_check(ck_certs::validate_ca_profile)
}

fn install_result(name: &str, version: &str, outcome: &InstallOutcome) -> InstallResult {
    let (outcome, path) = match outcome {
        InstallOutcome::Installed(path) => ("installed", path),
        InstallOutcome::AlreadyPresent(path) => ("already-present", path),
    };
    InstallResult {
        name: name.to_owned(),
        version: version.to_owned(),
        outcome,
        path: path.to_string_lossy().into_owned(),
    }
}

/// `args_os`, so a non-Unicode argument just does not match.
fn is_supervisor_launch() -> bool {
    let mut args = std::env::args_os().skip(1);
    let mut matched = true;
    for wanted in client::SUPERVISOR_RUN_ARGS {
        if args.next().is_none_or(|arg| arg.to_str() != Some(wanted)) {
            matched = false;
            break;
        }
    }
    matched && args.next().is_none()
}

/// Each flag once with an absolute path: root resolves nothing relative.
#[cfg(target_os = "linux")]
fn hosts_apply_args(
    mut args: impl Iterator<Item = std::ffi::OsString>,
) -> Option<(PathBuf, PathBuf)> {
    let mut rendered = None;
    let mut sites = None;
    while let Some(arg) = args.next() {
        let slot = match arg.to_str() {
            Some("--rendered") if rendered.is_none() => &mut rendered,
            Some("--sites") if sites.is_none() => &mut sites,
            _ => return None,
        };
        let path = PathBuf::from(args.next()?.into_string().ok()?);
        if !path.is_absolute() {
            return None;
        }
        *slot = Some(path);
    }
    match (rendered, sites) {
        (Some(rendered), Some(sites)) => Some((rendered, sites)),
        _ => None,
    }
}

/// Elevated half of a hosts sync; runs before any GTK code.
#[cfg(target_os = "linux")]
fn run_hosts_apply(rendered: &Path, sites: &Path) -> Result<(), Error> {
    let hosts = Path::new(ck_core::hosts::HOSTS_FILE);
    match ck_core::hosts::apply(rendered, sites, hosts)? {
        ck_core::hosts::ApplySummary::Applied => {
            eprintln!("hosts-apply: the block is in place");
            Ok(())
        }
        ck_core::hosts::ApplySummary::AlreadyCurrent => {
            eprintln!("hosts-apply: the file already holds the block");
            Ok(())
        }
    }
}

/// Root reads this file, so exactly one absolute `--ca <path>`.
#[cfg(target_os = "linux")]
fn trust_apply_arg(mut args: impl Iterator<Item = std::ffi::OsString>) -> Option<PathBuf> {
    let arg = args.next()?;
    if arg.to_str() != Some("--ca") {
        return None;
    }
    let path = PathBuf::from(args.next()?.into_string().ok()?);
    (args.next().is_none() && path.is_absolute()).then_some(path)
}

/// The CA is read once and those exact bytes are checked and installed.
#[cfg(target_os = "linux")]
fn run_trust_apply(ca: &Path) -> Result<(), Error> {
    let bytes = ck_core::hosts::read_helper_input(ca)?;
    ck_certs::validate_ca_bytes(&bytes, ca)?;
    ck_core::trust::install(&bytes)?;
    eprintln!("trust-apply: the CA is installed");
    Ok(())
}

#[cfg(target_os = "linux")]
fn run_trust_remove() -> Result<(), Error> {
    ck_core::trust::remove()?;
    eprintln!("trust-remove: the CA is removed");
    Ok(())
}

/// Reads and validates every input once before writing anything (D32).
#[cfg(target_os = "linux")]
fn run_setup_apply(args: &ck_core::setup::SetupArgs) -> Result<(), Error> {
    let hosts = Path::new(ck_core::hosts::HOSTS_FILE);
    let prepared = ck_core::setup::prepare(args, hosts, &ck_certs::validate_ca_bytes)?;
    match ck_core::setup::commit(prepared, hosts)? {
        ck_core::hosts::ApplySummary::Applied => {
            eprintln!("setup-apply: the hosts block is in place and the CA is installed");
        }
        ck_core::hosts::ApplySummary::AlreadyCurrent => {
            eprintln!("setup-apply: the hosts file already holds the block; the CA is installed");
        }
    }
    Ok(())
}

/// Root re-checks catalog and package. Exit: 0 ok, 1 failed, 2 bad arguments.
fn run_app_update_apply() -> i32 {
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(2).collect();
    let parsed = match ck_core::app_update::parse_apply_args(&args) {
        Ok(parsed) => parsed,
        Err(error) => {
            eprintln!("app-update-apply: {error}");
            return 2;
        }
    };
    match ck_core::app_update::apply(&parsed) {
        Ok(installed) => {
            eprintln!(
                "app-update-apply: CK Dev {} replaced {}",
                installed.version, installed.from
            );
            0
        }
        Err(error) => {
            eprintln!("app-update-apply: {error}");
            1
        }
    }
}

fn is_background_launch() -> bool {
    std::env::args_os()
        .skip(1)
        .any(|arg| arg.to_str() == Some(BACKGROUND_ARG))
}

/// Restarts with a clean environment and `GDK_BACKEND=x11` (D26), once, before any GTK code.
#[cfg(target_os = "linux")]
fn restart_sanitized() -> ! {
    let program = match std::env::current_exe() {
        Ok(program) => program,
        Err(error) => {
            eprintln!("ck-desktop: cannot find this executable to restart: {error}");
            std::process::exit(1);
        }
    };
    let mut command = std::process::Command::new(program);
    command.args(std::env::args_os().skip(1));
    for key in ck_sys::linux_env::TAINTED_ENV_KEYS {
        if ck_sys::linux_env::key_needs_removal(key) {
            command.env_remove(key);
        }
    }
    command.env("GDK_BACKEND", "x11");
    match command.status() {
        Ok(status) => std::process::exit(status.code().unwrap_or(1)),
        Err(error) => {
            eprintln!("ck-desktop: cannot restart with a clean environment: {error}");
            std::process::exit(1);
        }
    }
}

/// No window: the caller already redirected output to the log.
fn run_supervisor() -> Result<(), Error> {
    supervisor::detach()?;
    let paths = Paths::current()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| Error::os("start the async runtime", e))?;
    // This binary hosts the supervisor, so it supplies `ck-certs` (D30).
    let provider = ck_certs::RcgenProvider;
    runtime.block_on(supervisor::run(paths, &provider))
}

/// Blocks until exit; a supervisor launch opens no window.
pub fn run() -> tauri::Result<()> {
    // The update's root helper runs no GTK code, so it skips the restart below.
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg.to_str() == Some(ck_core::app_update::APPLY_WORD))
    {
        // Never open a root-owned window; bad arguments exit 2.
        std::process::exit(run_app_update_apply());
    }
    // Snap-tainted environments crash GTK and X11 must be pinned (D26), so restart with a clean one.
    #[cfg(target_os = "linux")]
    if ck_sys::linux_env::needs_sanitized_restart() {
        restart_sanitized();
    }
    if is_supervisor_launch() {
        if let Err(error) = run_supervisor() {
            eprintln!("supervisor: {error}");
            std::process::exit(1);
        }
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg.to_str() == Some("hosts-apply"))
    {
        // Never a root-owned window.
        match hosts_apply_args(std::env::args_os().skip(2)) {
            Some((rendered, sites)) => {
                if let Err(error) = run_hosts_apply(&rendered, &sites) {
                    eprintln!("hosts-apply: {error}");
                    std::process::exit(1);
                }
            }
            None => {
                eprintln!(
                    "hosts-apply: the arguments must be --rendered <absolute path> --sites <absolute path>"
                );
                std::process::exit(2);
            }
        }
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg.to_str() == Some("trust-apply"))
    {
        let Some(ca) = trust_apply_arg(std::env::args_os().skip(2)) else {
            eprintln!("trust-apply: the argument must be --ca <absolute path>");
            std::process::exit(2);
        };
        if let Err(error) = run_trust_apply(&ca) {
            eprintln!("trust-apply: {error}");
            std::process::exit(1);
        }
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg.to_str() == Some("trust-remove"))
    {
        if let Err(error) = run_trust_remove() {
            eprintln!("trust-remove: {error}");
            std::process::exit(1);
        }
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg.to_str() == Some("setup-apply"))
    {
        // Never a root-owned window.
        let args: Vec<std::ffi::OsString> = std::env::args_os().skip(2).collect();
        let parsed = match ck_core::setup::parse_args(&args) {
            Ok(parsed) => parsed,
            Err(error) => {
                eprintln!("setup-apply: {error}");
                std::process::exit(2);
            }
        };
        if let Err(error) = run_setup_apply(&parsed) {
            eprintln!("setup-apply: {error}");
            std::process::exit(1);
        }
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg.to_str() == Some("pkg-prerm"))
    {
        // Never a root-owned window.
        std::process::exit(pkg::run_prerm(std::env::args_os().skip(2)));
    }
    let background = is_background_launch();
    let guard = match instance::claim(background) {
        instance::Claimed::Window(guard) => guard,
        instance::Claimed::Handed => return Ok(()),
    };
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![
            app_info,
            paths_info,
            status,
            services_start_all,
            services_stop_all,
            service_start,
            service_stop,
            service_restart,
            apply_restart,
            runtime_installed,
            runtime_install,
            runtime_update,
            runtime_uninstall,
            catalog_available,
            catalog_refresh,
            sites_list,
            site_add,
            site_scaffold,
            site_open,
            site_open_folder,
            terminal::site_open_terminal,
            terminal::terminal_choices,
            terminal::set_terminal,
            open_mail_inbox,
            open_phpmyadmin,
            open_adminer,
            site_line,
            site_set_dirs,
            site_set_https,
            site_set_node,
            node_managers,
            site_rewrite_presets,
            site_set_rewrite,
            site_set_startup,
            site_detect,
            site_remove,
            hosts_status,
            trust_status,
            trust_remove,
            system_setup,
            repair_https,
            app_quit,
            logs::logs_tail,
            logs::logs_read,
            runtime_settings::php_settings_get,
            runtime_settings::php_settings_save,
            runtime_settings::service_settings_get,
            runtime_settings::service_settings_save,
            runtime_settings::postgresql_password_status,
            runtime_settings::postgresql_password_set,
            runtime_settings::postgresql_password_clear,
            runtime_settings::postgresql_password_generate,
            runtime_settings::mysql_password_status,
            runtime_settings::mysql_password_set,
            runtime_settings::mysql_password_clear,
            runtime_settings::config_view,
            settings::settings_get,
            settings::settings_set,
            settings::terminal_commands_status,
            settings::terminal_commands_set,
            settings::autostart_set,
            settings::ports_check,
            settings::data_open_folder,
            settings::notices_open,
            update::app_update_notice,
            update::app_update_open,
            update::app_update_install,
            update::engine_restart,
            update::app_reopen,
            pkg::uninstall_user
        ])
        .manage(Engine::new())
        .manage(Shell::new(background))
        .manage(update::Updater::default())
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event
                && window.label() == "main"
                && hides_on_close(window.app_handle())
            {
                api.prevent_close();
                if let Err(error) = window.hide() {
                    eprintln!("ck-desktop: cannot hide the window: {error}");
                }
            }
        })
        .setup(move |app| {
            let window = app
                .get_webview_window("main")
                .ok_or("window `main` is missing from tauri.conf.json")?;
            window.set_title(DISPLAY_NAME)?;
            if let Some(guard) = guard {
                instance::serve(app.handle(), guard);
            }
            // A login launch stays hidden unless there is no tray.
            let background = app.state::<Shell>().background;
            let tray = tray::create(app.handle());
            app.state::<Shell>().set_tray(tray);
            if !background || !tray {
                window.show()?;
            }
            let finished = match current_paths() {
                Ok(paths) => update::take_marker(&paths),
                Err(_) => update::Marker::None,
            };
            if let update::Marker::Unfinished(version) = &finished {
                update::report_unfinished(app.handle(), version.as_deref());
            }
            let finished = finished == update::Marker::Finished;
            // Off the async workers: it waits on the network (D10, D40).
            let notice_handle = app.handle().clone();
            tauri::async_runtime::spawn_blocking(move || update::check_at_start(&notice_handle));
            // Off the main thread so it never holds up the window (D47).
            tauri::async_runtime::spawn_blocking(|| match Paths::current() {
                Ok(paths) => settings::reconcile_terminal_commands(&paths, "at launch"),
                Err(error) => {
                    eprintln!(
                        "ck-desktop: the terminal commands were not updated at launch: {error}"
                    );
                }
            });
            // Takes the gate before the window can send a command.
            let gate = Arc::clone(&app.state::<Engine>().gate).try_lock_owned()?;
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let _gate = gate;
                let booted = match current_paths() {
                    Ok(paths) => {
                        run_engine(move || async move {
                            // The old engine outlived the package upgrade; stop it once so the boot starts this build's.
                            let stopped = if finished {
                                update::stop_engine_after_update(&paths).await
                            } else {
                                Ok(())
                            };
                            let booted = engine_boot(&paths, background).await;
                            match (stopped, booted) {
                                (Err(stop), Err(boot)) => {
                                    Err(Error::Internal(format!("{stop}; {boot}")))
                                }
                                (stopped, booted) => stopped.and(booted),
                            }
                        })
                        .await
                    }
                    Err(error) => Err(error),
                };
                if let Err(error) = booted {
                    handle.state::<Engine>().set_boot_error(Some(error));
                }
            });
            Ok(())
        })
        .run(tauri::generate_context!())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn the_root_helpers_take_only_absolute_paths() {
        let args = |list: &[&str]| {
            list.iter()
                .map(std::ffi::OsString::from)
                .collect::<Vec<_>>()
                .into_iter()
        };
        assert_eq!(
            hosts_apply_args(args(&["--rendered", "/r", "--sites", "/s"])),
            Some((PathBuf::from("/r"), PathBuf::from("/s")))
        );
        assert_eq!(
            hosts_apply_args(args(&["--rendered", "r", "--sites", "/s"])),
            None
        );
        assert_eq!(
            hosts_apply_args(args(&["--rendered", "/r", "--sites", "./s"])),
            None
        );
        assert_eq!(
            trust_apply_arg(args(&["--ca", "/c"])),
            Some(PathBuf::from("/c"))
        );
        assert_eq!(trust_apply_arg(args(&["--ca", "c"])), None);
    }

    #[test]
    fn a_site_write_holds_the_engine_gate() {
        let engine = Engine::new();
        let gate = Arc::clone(&engine.gate);
        tauri::async_runtime::block_on(site_write(&engine, move || {
            assert!(gate.try_lock().is_err());
            Ok(())
        }))
        .unwrap();
        assert!(engine.gate.try_lock().is_ok());
    }

    /// An engine that fails to stop services and records restart calls.
    struct FakeEngine {
        running: bool,
        calls: Vec<&'static str>,
    }

    impl restart::Session for FakeEngine {
        async fn status(&mut self) -> Result<Option<Vec<ServiceStatus>>, Error> {
            Ok(self.running.then(Vec::new))
        }

        async fn preflight(&mut self) -> Result<(), Error> {
            Ok(())
        }

        async fn stop_supervisor(&mut self) -> Result<bool, Error> {
            self.calls.push("stop engine");
            Ok(std::mem::replace(&mut self.running, false))
        }

        async fn wait_until_stopped(&mut self) -> bool {
            !self.running
        }

        async fn start_supervisor(&mut self) -> Result<(), Error> {
            self.calls.push("start engine");
            self.running = true;
            Ok(())
        }

        async fn start_service(&mut self, _: &str) -> Result<ServiceStatus, Error> {
            Err(Error::Internal("nothing was running".to_owned()))
        }

        async fn stop_service(&mut self, _: &str) -> Result<ServiceStatus, Error> {
            Err(Error::Internal("stuck".to_owned()))
        }
    }

    #[test]
    fn a_removed_site_restarts_no_engine() {
        // Never created: nothing is written with no services to restore.
        let home = std::env::temp_dir().join(format!("ck-remove-{}", std::process::id()));
        let paths = Paths {
            data: home.join("data"),
            home,
            profile: Profile::Isolated,
        };
        let remove = |running| {
            let mut engine = FakeEngine {
                running,
                calls: Vec::new(),
            };
            let removed =
                tauri::async_runtime::block_on(drop_from_engine(&mut engine, &paths, "shop", true));
            (removed, engine.calls)
        };

        let (removed, calls) = remove(true);
        assert!(calls.is_empty(), "{calls:?}");
        assert!(removed.startup_error.is_some() && removed.apply_error.is_none());

        let (removed, calls) = remove(false);
        assert!(calls.is_empty(), "{calls:?}");
        assert!(removed.startup_error.is_none() && removed.apply_error.is_none());
    }

    #[test]
    fn the_inbox_is_mailpits_loopback_ui() {
        assert_eq!(
            mail_inbox_url(),
            format!("http://127.0.0.1:{}/", ck_core::ports::MAIL_UI)
        );
    }

    #[test]
    fn phpmyadmin_opens_localhost_after_its_three_services() {
        assert_eq!(
            phpmyadmin_url(),
            format!("http://localhost:{}/", ck_core::ports::WEB)
        );
        let ids = |list: &[&str]| -> Vec<ServiceId> {
            list.iter().map(|id| ServiceId::new(*id).unwrap()).collect()
        };
        let registered = ids(&[
            "mysql", "valkey", "mailpit", "php-8-4", "php-8-10", "php-8-5", "nginx",
        ]);
        let wanted = phpmyadmin_services(&registered);
        assert_eq!(wanted, ids(&["mysql", "php-8-10", "nginx"]));
        assert!(phpmyadmin_missing(&wanted).is_empty());
        let wanted = phpmyadmin_services(&ids(&["valkey", "nginx"]));
        assert_eq!(phpmyadmin_missing(&wanted), ["MySQL", "a PHP line"]);
    }
}
