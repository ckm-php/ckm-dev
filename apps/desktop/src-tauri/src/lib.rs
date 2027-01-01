//! The CK Dev desktop app: a Tauri shell around the React UI, and the
//! bridge from the UI to the supervisor and runtimes of `ck-core` (D19,
//! D20), which the development CLI drives too. Every command here forwards
//! to `ck-core`; the app adds no control path of its own. The package ships
//! this program alone (D48).
//!
//! The app binary is also the supervisor's host: `client::ensure` spawns
//! `current_exe()` with the CLI's hidden `supervisor run --detached`
//! arguments, and [`run`] answers that launch by running the supervisor
//! instead of the window. One binary, both halves (D19).
//!
//! The window never names the supervisor (D32): it is "the CK Dev
//! engine". Opening the app starts it and brings back the services the user
//! last left running ([`engine_boot`]); Start all / Stop all replace the
//! supervisor's own start and stop, and quitting the app stops nothing.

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
// The hidden Linux helpers' argument types.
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

/// The engine's one gate: every command that starts, stops or
/// restarts the engine or changes what it runs holds it, so two of them
/// never interleave — the boot, Start all and Stop all, a service's start
/// and stop, Apply & restart, the runtime actions, a site's changes and
/// removal, the site setup and the hosts and trust repairs (each a prompt
/// that must not overlap another).
/// `status` never takes it, so the window keeps polling during a download.
struct Engine {
    gate: Arc<tauri::async_runtime::Mutex<()>>,
    /// Why the launch's boot did not finish, shown until a Start all
    /// succeeds. Its own lock, so `status` never waits for the gate.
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

/// What this launch of the window knows beyond the engine: how it was
/// started and whether the tray exists. Shared by the tray and the
/// Settings page.
struct Shell {
    /// Launched with `--background` (a login start): the window starts
    /// hidden.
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

    /// The tray was created this run, so close to tray can apply.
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
    /// Why the launch's boot did not finish; `None` once it did.
    boot_error: Option<ErrorBody>,
    /// The app or the engine changed under this window (an upgrade): the
    /// window offers Reopen CK Dev or Restart the engine.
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
    /// A lossy string, so an unusual path cannot fail serialization after
    /// the install already succeeded.
    path: String,
}

/// What an update or removal reports: `ck update` and `ck uninstall` in
/// one shape.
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

/// Status never starts the engine and never waits for the gate; no engine
/// is not an error.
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
        // An engine of another protocol version cannot report its status,
        // but it is the case the engine banner exists for.
        Err(error) if error.code() == ErrorCode::VersionMismatch => Ok(StatusInfo {
            supervisor: None,
            services: Vec::new(),
            boot_error,
            upgrade: update::detect_other_protocol(),
        }),
        Err(error) => Err(body(&error)),
    }
}

/// Start all: starts the engine when it is not running, then every service
/// the sites need ([`fleet::needed`]: MySQL, Valkey, Mailpit, each site's
/// PHP line and phpMyAdmin's and Adminer's, Nginx; each only when installed), in the
/// registry's order. A service that fails is reported after the others were
/// started. Nothing elevates.
#[tauri::command]
async fn services_start_all(engine: tauri::State<'_, Engine>) -> Result<StatusInfo, ErrorBody> {
    let _gate = engine.gate.lock().await;
    let paths = current_paths()?;
    start_services(&paths, None).await.map_err(|e| body(&e))?;
    // A Start all that worked supersedes whatever the launch's boot hit.
    engine.set_boot_error(None);
    read_status(&engine).await
}

/// Stop all: stops each running service, Nginx first so no site answers
/// half-served, then the rest in reverse start order. The engine itself
/// keeps running (it is never shut down from the window), and none is
/// started when none runs.
#[tauri::command]
async fn services_stop_all(engine: tauri::State<'_, Engine>) -> Result<StatusInfo, ErrorBody> {
    let _gate = engine.gate.lock().await;
    let paths = current_paths()?;
    stop_services(&paths).await.map_err(|e| body(&e))?;
    read_status(&engine).await
}

/// Starts a service, starting the engine first if needed (`ck start`).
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

/// Stops a service, starting the engine first if needed (`ck stop`).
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

/// Restarts a service: stop, then start, under one hold of the gate so no
/// other engine action runs between them. Starts the engine first if
/// needed; a failed start keeps the service in the ones brought back at
/// the next launch.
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

/// Starts the engine when needed, then each of `listed` it registers, or
/// what the sites need when `listed` is `None`: the engine's services one
/// by one in the registry's order, then the sites' start-up commands
/// together ([`start_site_commands`]). A service already running is left
/// alone. A failed start is recorded and the rest still start; the
/// failures that leave the engine short ([`restart::engine_short_of`])
/// come back as one `start_failed`.
async fn start_services(paths: &Paths, listed: Option<Vec<ServiceId>>) -> Result<(), Error> {
    let mut connection = client::ensure(paths).await?;
    let services = connection.status().await?.services;
    let registered: Vec<ServiceId> = services.iter().map(|status| status.id.clone()).collect();
    let wanted = match listed {
        Some(listed) => registered
            .into_iter()
            .filter(|id| listed.contains(id))
            .collect(),
        None => fleet::needed(
            &ck_core::site::load(paths)?,
            &registered,
            fleet::installed_tools(paths)?,
        ),
    };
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
            // The engine answered: the next start can still go ahead.
            Err(error @ Error::Remote { .. }) => {
                if restart::engine_short_of(id.as_str(), Err(&error)) {
                    failed.push((id, error));
                }
            }
            // The connection is gone; the rest would fail the same way.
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

/// How many start-up commands [`start_site_commands`] starts at once, each
/// on its own connection, well within the engine's connection limit.
const COMMANDS_AT_ONCE: usize = 8;

/// Starts the sites' start-up commands together, so a Start all waits about
/// as long as the slowest one (up to its port's readiness limit), not the
/// sum of them. Returns the failures that leave the engine short: the
/// engine went away, or did not answer.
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
            // An error the engine did not answer with (the connection
            // failed or timed out) is the engine's, as in the loop above.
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

/// Stops each running or starting service: Nginx first, then the others in
/// reverse registry order (the PHP lines before the database). The engine
/// keeps running; with no engine there is nothing to stop.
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
    // Stable: the rest keep their reverse registry order.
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

/// The services a Start all or Stop all could not change, as one error
/// (`start_failed` or `stop_failed`, from `make`) naming each.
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

/// The launch's boot, under the gate the setup hook took for it. Nothing
/// elevates here.
///
/// 1. Resolves an update an interrupted run left (`restart::recover_pending`)
///    before the engine starts: with no engine running, a rollback happens
///    with it stopped, and the engine never starts on a half-done update.
/// 2. Keeps the newest installed Nginx, MySQL, Valkey, Mailpit and
///    phpMyAdmin (`restart::keep_newest`):
///    a slot whose newest allowed version is not selected switches to it
///    through the Update action's check, then versions older than each
///    selection are removed, never a newer one. A slot whose service is
///    still up in an engine left running (quitting the app stops nothing)
///    is left whole; a switch whose check fails keeps both versions and is
///    reported here.
/// 3. Starts the engine (`client::ensure`); a failure ends the boot.
/// 4. Starts the services the user last left running (`desired::load`), or,
///    on a first run with no record, what the sites need. A login launch
///    (`login`, the `--background` start) skips this step when "Bring
///    services back at login" is off ([`restores_services`]).
///
/// A failure in steps 1, 2 or 4 is recorded and the later steps still run.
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
            // An unreadable record starts nothing behind the user's back.
            Err(error) => problems.push(format!("reading the services to bring back: {error}")),
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(Error::Internal(problems.join("; ")))
    }
}

/// Whether the boot brings the services back: always for a normal launch;
/// for a login launch only when the setting says so. Unreadable settings
/// start nothing behind the user's back and are reported.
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

/// Close to tray: the window hides instead of closing when the setting is
/// on and this run has a tray to bring it back from. Read at each close,
/// so the Settings switch applies at once; an unreadable file means the
/// default.
fn hides_on_close(app: &tauri::AppHandle) -> bool {
    app.state::<Shell>().tray()
        && current_paths()
            .ok()
            .and_then(|paths| ck_core::settings::load(&paths).ok())
            .unwrap_or_default()
            .close_to_tray
}

/// The installed runtime versions with their selected badges
/// (`ck installed`). No catalog and no network.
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

/// Installs a version from the signed catalog (`ck install`): the compiled
/// trust and catalog URL only, exactly like the CLI. With no version, Nginx,
/// MySQL, PostgreSQL, Valkey, Mailpit, phpMyAdmin, Adminer and Composer get
/// the newest the catalog offers; PHP and Node need one. Adminer is refused
/// while no PHP 8.0 or newer is installed (`runtime::check_install`). A second version of a service, or a
/// second patch of a PHP line or a Node major, is refused ("update it
/// instead"). An install that fills an empty slot stops the engine, installs
/// and puts the engine back; anything else (Composer and Node included)
/// leaves it alone.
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
        // Before the engine stops: a refused install leaves it running.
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

/// Replaces the installed version of a slot with a newer one (`ck update`):
/// the engine stops, the new version is installed and selected, and it is
/// kept only when its service reaches Running on it — then the old version
/// is removed. Otherwise the old version comes back and the error says why.
///
/// A tool is brought to the newest catalog version instead, with the engine
/// left alone: Composer to the newest there is
/// (`RuntimeService::update_tool`), Node to the newest of the major that
/// `version` names (`update_line`). The version reported is the one in use.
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

/// The line an update of the tool `name` stays within: the major of `version`
/// for Node, none for Composer, which moves to the newest there is.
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

/// Removes an installed version offline (`ck uninstall`), with the engine
/// stopped around it when the version is one the engine can run.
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

/// After a runtime install or uninstall, whatever its result (a failed step
/// may still have changed what is installed): the terminal commands' stubs
/// in `~/.local/bin` follow what is installed now (D47). Logged, never the
/// change's failure.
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

/// Runs a runtime change inside `restart::around` when it changes what the
/// engine runs (`stop`), like the CLI's own; an engine that was not running
/// stays stopped.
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

/// The change's value when the change and the engine after it both
/// worked. A failed change is its error, with the engine's trouble
/// appended; a change that worked while a service did not come back is an
/// error that says the change was made (`done`) and what did not return.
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

/// The catalog URL compiled into this build.
fn catalog_url() -> Result<&'static str, Error> {
    CATALOG_URL
        .ok_or_else(|| Error::Internal("no catalog URL is compiled into this build".to_owned()))
}

/// One catalog version the picker shows (`ck_core::catalog::listing`'s
/// shape, flattened for the window).
#[derive(Debug, Serialize)]
struct ListingRow {
    name: String,
    version: String,
    /// The version without its build part, the one the window shows.
    upstream: String,
    /// The build's label from the core: "2", "2026-12-27" or
    /// "2026-12-27 #2"; `None` without a build part.
    build: Option<String>,
    license: String,
    /// Plain text from the signed catalog; never rendered as markup.
    notes: Option<String>,
    installed: bool,
    selected: bool,
}

/// A selected installed runtime with a newer catalog version.
#[derive(Debug, Serialize)]
struct UpdateInfo {
    name: String,
    installed: String,
    newest: String,
    newest_installed: bool,
    /// "upstream" or "rebuild".
    kind: &'static str,
    /// Every version the update moves past, newest first.
    changes: Vec<ChangeInfo>,
}

/// One catalog version an update moves past (`listing::Change`).
#[derive(Debug, Serialize)]
struct ChangeInfo {
    version: String,
    upstream: String,
    build: Option<String>,
    /// The same upstream version as the step below it.
    rebuild: bool,
    notes: Option<String>,
}

/// The whole Runtimes panel in one read.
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

/// The catalog's versions for this computer from the verified cache only,
/// with no network. `None` when nothing is cached yet, so the panel can
/// say so and offer Refresh.
#[tauri::command]
fn catalog_available() -> Result<Option<ListingInfo>, ErrorBody> {
    let paths = current_paths()?;
    layout::ensure(&paths).map_err(|error| body(&error))?;
    let trust = Trust::release().map_err(|error| body(&error))?;
    let listing =
        listing::cached_listing(&paths, &trust, SystemTime::now()).map_err(|error| body(&error))?;
    Ok(listing.map(ListingInfo::from))
}

/// Refreshes the signed catalog through the compiled trust and URL (the
/// same verified path `ck install` uses) and returns its listing; its app
/// entry becomes the update offer. Runs off the async workers: the fetch
/// and verification are blocking work.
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
        // Here, off the async workers: the tray's menu calls wait for the
        // main thread.
        update::set_offer(&app, listing.app.clone());
        Ok(listing)
    };
    let listing = run_blocking(refresh).await?;
    Ok(ListingInfo::from(listing))
}

/// One service that did not come back after the restart.
#[derive(Debug, Serialize)]
struct FailedInfo {
    service: String,
    reason: String,
}

/// What "Apply changes & restart" did (`ck apply`).
#[derive(Debug, Serialize)]
struct ApplyInfo {
    supervisor_was_running: bool,
    restarted: Vec<String>,
    failed: Vec<FailedInfo>,
    services: Vec<ServiceStatus>,
}

/// Restarts the engine so site and runtime store changes are rendered,
/// then puts back exactly the services that were running (`ck apply`).
#[tauri::command]
async fn apply_restart(engine: tauri::State<'_, Engine>) -> Result<ApplyInfo, ErrorBody> {
    let _gate = engine.gate.lock().await;
    let paths = current_paths()?;
    let mut session = live(&paths);
    let report = ck_core::service::apply(&mut session)
        .await
        .map_err(|error| body(&error))?;
    Ok(apply_info(report))
}

fn apply_info(report: ck_core::service::RestartReport) -> ApplyInfo {
    ApplyInfo {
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

/// One site as the window shows it (`ck site list`'s shape).
#[derive(Serialize)]
struct SiteInfo {
    slug: String,
    domain: String,
    /// The address [`site_open`] opens, from [`site_url`].
    url: String,
    /// The site directory.
    root: String,
    /// The running directory inside `root`; empty serves `root` itself.
    web_dir: String,
    /// The folder that is served: `root` joined with `web_dir`.
    web_root: String,
    /// The site's folders are missing or break a folder rule, so it
    /// answers 503 (D35; `Site::folders_ready`, the rule Nginx is rendered
    /// by).
    folder_missing: bool,
    /// Which folder rule keeps the site from being served, while `folder_missing`.
    folder_reason: Option<ck_core::site::FolderProblem>,
    php_line: String,
    php_installed: bool,
    /// The Node major the terminal commands use in the site's folder.
    node: Option<String>,
    rewrite: RewriteInfo,
    https: bool,
    /// The site certificate's expiry as Unix seconds; `None` with HTTPS
    /// off, and before the first engine start issues one.
    certificate_expires: Option<u64>,
    /// The site's start-up command, when it has one.
    startup: Option<StartupInfo>,
}

/// A site's start-up command as the window shows it. Its state and log are
/// the engine's service `service` (`status`, `logs_tail("service:<id>")`),
/// started, stopped and restarted by `service_start`, `service_stop` and
/// `service_restart`.
#[derive(Serialize)]
struct StartupInfo {
    script: String,
    port: Option<u16>,
    /// The service id: `site-<slug, 18 characters at most>-<8 hex>`.
    service: String,
}

/// A site's URL rewrite: the preset's id and the rules its server block gets.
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

/// The site certificate's expiry, only while the site has HTTPS on: a
/// pair left on disk after HTTPS was turned off is not served.
fn site_certificate(paths: &Paths, site: &ck_core::site::Site) -> Option<u64> {
    if site.https {
        ck_certs::site_certificate_expiry(paths, &site.slug)
    } else {
        None
    }
}

/// A site's address, built from the store's own domain, never from UI
/// text: HTTPS on D15's port once the site has HTTPS on and its certificate
/// exists (the engine issues it at its next start), plain HTTP on the web
/// port otherwise, so a site never opens onto a port with no server block
/// for it.
fn site_url(site: &ck_core::site::Site, has_certificate: bool) -> String {
    if site.https && has_certificate {
        format!("https://{}:{}/", site.domain(), ck_core::ports::HTTPS)
    } else {
        format!("http://{}:{}/", site.domain(), ck_core::ports::WEB)
    }
}

/// The stored site named `slug`: the folder and domain the open actions
/// use always come from the store, never from the window.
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

/// The site's folder, refused when it is gone.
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

/// One sync status as the window shows it: `current`, `needs_sync`,
/// `synced`, `not_installed` or `removed`.
#[derive(Serialize)]
struct SyncInfo {
    status: &'static str,
}

/// The sites this profile serves (`ck site list`), with the installed-line
/// badge the rows show. No engine and no network.
#[tauri::command]
fn sites_list() -> Result<Vec<SiteInfo>, ErrorBody> {
    let paths = current_paths()?;
    layout::ensure(&paths).map_err(|error| body(&error))?;
    let sites = ck_core::site::load(&paths).map_err(|error| body(&error))?;
    Ok(sites.iter().map(|site| site_info(&paths, site)).collect())
}

/// Adds a site (`ck site add`): a store write only, served at the next
/// engine start.
#[tauri::command]
fn site_add(
    slug: String,
    root: String,
    php: Option<String>,
    rewrite: String,
    web_dir: Option<String>,
    https: Option<bool>,
) -> Result<SiteInfo, ErrorBody> {
    let paths = current_paths()?;
    let site = ck_core::site::add(
        &paths,
        ck_core::site::Site {
            slug,
            root: root.into(),
            php_line: site_php_line(&paths, php)?,
            rewrite: new_site_rewrite(&rewrite)?,
            web_dir: web_dir.unwrap_or_default(),
            https: https.unwrap_or(true),
            node: None,
            startup: None,
        },
    )
    .map_err(|error| body(&error))?;
    Ok(site_info(&paths, &site))
}

/// The PHP line a new site is added on: the picker's choice, or the newest
/// installed line, with a message when neither exists.
fn site_php_line(paths: &Paths, php: Option<String>) -> Result<String, ErrorBody> {
    match php {
        Some(line) => Ok(line),
        None => ck_core::site::newest_installed_line(paths).ok_or_else(|| {
            body(&Error::Internal(
                "no PHP line is installed to default to; pick one or install PHP first".to_owned(),
            ))
        }),
    }
}

/// The rewrite a new site is added with: one of the presets. Custom needs
/// rules, so it is refused here and set on the site's page afterwards.
fn new_site_rewrite(preset: &str) -> Result<Rewrite, ErrorBody> {
    Rewrite::from_preset(preset, None).map_err(|error| body(&error))
}

/// Creates a folder with a starter `index.php` and adds the site in one
/// click (the window's "Create starter site"; no CLI command yet). Never
/// overwrites a page the folder already holds; the core writes nothing in
/// that case.
#[tauri::command]
fn site_scaffold(
    slug: String,
    root: String,
    php: Option<String>,
    rewrite: String,
    web_dir: Option<String>,
    https: Option<bool>,
) -> Result<SiteInfo, ErrorBody> {
    let paths = current_paths()?;
    let site = ck_core::site::scaffold(
        &paths,
        ck_core::site::Site {
            slug,
            root: root.into(),
            php_line: site_php_line(&paths, php)?,
            rewrite: new_site_rewrite(&rewrite)?,
            web_dir: web_dir.unwrap_or_default(),
            https: https.unwrap_or(true),
            node: None,
            startup: None,
        },
    )
    .map_err(|error| body(&error))?;
    Ok(site_info(&paths, &site))
}

/// Opens a site in the default browser and returns the URL it used
/// ([`site_url`]).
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

/// Mailpit's inbox: its web UI on the fixed loopback port.
fn mail_inbox_url() -> String {
    format!("http://127.0.0.1:{}/", ck_core::ports::MAIL_UI)
}

/// Open inbox: starts the engine when needed and Mailpit when stopped, then
/// opens [`mail_inbox_url`] in the default browser, only once it runs. The
/// window sends nothing, so no other address can be opened.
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

/// phpMyAdmin: Nginx's localhost server on the fixed web port (HTTP only).
fn phpmyadmin_url() -> String {
    format!("http://localhost:{}/", ck_core::ports::WEB)
}

/// The services phpMyAdmin needs, among `registered`, in the registry's
/// order: MySQL, the newest PHP line (the one Nginx passes phpMyAdmin to,
/// as `fleet::needed` names it) and Nginx.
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

/// What phpMyAdmin needs that `wanted` (from [`phpmyadmin_services`]) lacks
/// because it is not installed, in words for the message.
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

/// Open phpMyAdmin: starts the engine when needed and whichever of MySQL,
/// the newest PHP line and Nginx is stopped (Start all's path), then opens
/// [`phpmyadmin_url`] in the default browser, only once they all run. The
/// window sends nothing, so no other address can be opened. Nothing
/// elevates.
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

/// The starts behind [`open_phpmyadmin`]. Refused before any service
/// starts when phpMyAdmin or one of the services it needs is not installed
/// (the engine itself may have started, to list what it registers).
async fn start_phpmyadmin(paths: &Paths) -> Result<(), Error> {
    if !fleet::installed_tools(paths)?.phpmyadmin {
        return Err(Error::Internal(
            "phpMyAdmin is not installed; install it first".to_owned(),
        ));
    }
    let registered: Vec<ServiceId> = client::ensure(paths)
        .await?
        .status()
        .await?
        .services
        .into_iter()
        .map(|status| status.id)
        .collect();
    let wanted = phpmyadmin_services(&registered);
    let missing = phpmyadmin_missing(&wanted);
    if !missing.is_empty() {
        return Err(Error::Internal(format!(
            "phpMyAdmin needs {} installed",
            missing.join(", ")
        )));
    }
    start_services(paths, Some(wanted)).await
}

/// Open Adminer on `target` (`postgresql` or `redis`): checks what Adminer
/// needs before anything starts (`adminer::open_plan`: Adminer, the
/// target's database, a PHP 8.0 or newer line, Nginx, and for PostgreSQL a
/// line that loads `pgsql`), starts the engine when needed and whichever of
/// those three services is stopped, then opens Adminer's fixed page for the
/// target. The window names only the target, never an address. Nothing
/// elevates.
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

/// Starts the engine when needed, then `wanted` in the registry's order;
/// refused before any service starts when the engine registers one of them
/// not, naming `what` needs it.
async fn start_listed(paths: &Paths, wanted: Vec<ServiceId>, what: &str) -> Result<(), Error> {
    let registered: Vec<ServiceId> = client::ensure(paths)
        .await?
        .status()
        .await?
        .services
        .into_iter()
        .map(|status| status.id)
        .collect();
    if let Some(missing) = wanted.iter().find(|id| !registered.contains(id)) {
        return Err(Error::Internal(format!(
            "{what} needs {missing}, which the engine does not run; \
             Apply changes & restart, then try again"
        )));
    }
    start_services(paths, Some(wanted)).await
}

/// Opens the site's folder in the file manager. The folder comes from the
/// store by slug; the opener plugin is called from Rust, so the window
/// needs no opener permission.
#[tauri::command]
fn site_open_folder(app: tauri::AppHandle, slug: String) -> Result<(), ErrorBody> {
    let paths = current_paths()?;
    let folder = site_folder(&paths, &slug)?;
    open_folder(&app, &folder)
}

/// Opens a folder the app named (never one the window sent) in the file
/// manager, through the opener plugin called from Rust.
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

/// Quits the window (the uninstall action's last step) once the engine
/// action in flight is done, like the tray's Quit. The engine and its
/// services keep running (D32).
#[tauri::command]
async fn app_quit(
    app: tauri::AppHandle,
    engine: tauri::State<'_, Engine>,
) -> Result<(), ErrorBody> {
    let _gate = engine.gate.lock().await;
    app.exit(0);
    Ok(())
}

/// Runs a write of the site list under the engine gate, so no engine action
/// reads the list while it changes.
async fn site_write<T: Send + 'static>(
    engine: &Engine,
    write: impl FnOnce() -> Result<T, Error> + Send + 'static,
) -> Result<T, ErrorBody> {
    let _gate = engine.gate.lock().await;
    run_blocking(write).await
}

/// Changes a site's PHP line (`ck site line`).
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

/// Changes a site's directory and running directory (`ck site dir`).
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

/// Turns a site's HTTPS on or off (`ck site https`); served at the next
/// engine start. Off never removes the CA.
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

/// Sets or clears a site's Node major (`ck site node`). It only steers the
/// terminal commands in the site's folder, so nothing restarts.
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

/// The other Node version managers in the home folder, for the window's note,
/// by their folders' existence only. None where there are no terminal commands.
#[tauri::command]
fn node_managers() -> Result<Vec<ck_core::launchers::NodeManager>, ErrorBody> {
    if !cfg!(target_os = "linux") {
        return Ok(Vec::new());
    }
    Ok(ck_core::launchers::node_managers(&current_paths()?))
}

/// The URL rewrite presets and their rules, which only the core holds.
#[tauri::command]
fn site_rewrite_presets() -> &'static [ck_core::site::rewrite::Preset] {
    &ck_core::site::rewrite::PRESETS
}

/// What saving a rewrite did; `applied` is false when Nginx was not running,
/// so the rules apply at its next start.
#[derive(Serialize)]
struct RewriteSaved {
    site: SiteInfo,
    applied: bool,
}

/// A save's error (a rewrite, a start-up command): [`ErrorBody`]'s fields,
/// and whether it was refused before anything was written.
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

/// Changes a site's URL rewrite (`ck site rewrite`): the new config is
/// checked before anything is written, then only a running Nginx restarts,
/// and a refusal or an Nginx that does not come back keeps the previous
/// rules.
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

/// What saving a start-up command did: the site, the engine restart that
/// serves it (Apply's report, in which the command never counts as a
/// failure), and, for a command that is set, its state after the explicit
/// start, with the reason when that start failed (the command stays saved).
#[derive(Serialize)]
struct StartupSaved {
    site: SiteInfo,
    apply: ApplyInfo,
    service: Option<ServiceStatus>,
    start_error: Option<ErrorBody>,
}

/// Sets a site's start-up command (`script`, and the `port` it listens on,
/// if any), or clears it with no `script` (`ck site startup`). The store is
/// checked and written first, so a refusal stops nothing (`unchanged`);
/// then the engine restarts, as Apply does, and a command that is set is
/// started. Linux and macOS; Windows refuses.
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
        apply: apply_info(report),
        service,
        start_error,
    })
}

/// Starts a start-up command and returns its state, with the reason when
/// the start failed.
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

/// Suggests a picked folder's running directory and URL rewrite preset, and
/// lists its subfolders. Read-only.
#[tauri::command]
async fn site_detect(root: String) -> Result<ck_core::site::Detect, ErrorBody> {
    run_blocking(move || ck_core::site::detect(Path::new(&root))).await
}

/// A removed site: `removed`, with the reason when its start-up command
/// could not be stopped (it then runs until Stop all), and the reason when
/// the restart that stops serving it did not go through.
#[derive(Serialize)]
struct SiteRemoved {
    status: &'static str,
    startup_error: Option<ErrorBody>,
    apply_error: Option<ErrorBody>,
}

/// Removes a site from the list (`ck site remove`), then takes it out of the
/// engine under the same hold of the gate. A failure there never undoes the
/// removal.
#[tauri::command]
async fn site_remove(
    engine: tauri::State<'_, Engine>,
    slug: String,
) -> Result<SiteRemoved, ErrorBody> {
    let _gate = engine.gate.lock().await;
    let paths = current_paths()?;
    let store = paths.clone();
    let site = run_blocking(move || ck_core::site::remove(&store, &slug)).await?;
    // On Unix even when the saved site has none: a command cleared but not
    // yet applied still runs.
    let stop_command = cfg!(unix) || site.startup.is_some();
    Ok(drop_from_engine(&mut live(&paths), &paths, &site.slug, stop_command).await)
}

/// Takes a site that has left the list out of the engine: stops its start-up
/// command, then restarts a running engine so its config drops the domain. A
/// stopped engine stays stopped.
async fn drop_from_engine<S: restart::Session>(
    session: &mut S,
    paths: &Paths,
    slug: &str,
    stop_command: bool,
) -> SiteRemoved {
    let mut startup_error = if stop_command {
        let stopped = match startup::service_id(slug) {
            Ok(id) => restart::stop_removed(session, paths, &id).await,
            Err(error) => Err(error),
        };
        stopped.err().map(|error| body(&error))
    } else {
        None
    };
    // Restart only an engine that is running; a stopped one stays stopped.
    let restarted = restart::around(session, false, || Ok(()))
        .await
        .and_then(|around| around.restart);
    let apply_error = match restarted {
        Ok(Some(report)) => {
            // The restart also stopped the removed site's command.
            startup_error = None;
            report.problem().map(|error| body(&error))
        }
        Ok(None) => None,
        Err(error) => Some(body(&error)),
    };
    SiteRemoved {
        status: "removed",
        startup_error,
        apply_error,
    }
}

/// What the site setup did: each of `current` (already in place) or
/// `synced` (written by the one elevated call), with `trust` also
/// `not_needed` while no site serves HTTPS; whether that call ran; and the
/// user trust stores that could not be changed.
#[cfg(target_os = "linux")]
#[derive(Debug, Serialize)]
struct SetupInfo {
    hosts: &'static str,
    trust: &'static str,
    elevated: bool,
    failed: Vec<ck_core::trust::StoreFailure>,
}

/// The site setup, the Add-site flow's one elevated step (D32):
/// the hosts block and, while a site serves HTTPS, the CA, behind at most
/// one prompt. `ck_core::setup::plan` decides which.
///
/// 1. Starts the engine, so the profile's CA exists.
/// 2. With HTTPS on anywhere, imports the CA into the user's browser stores
///    (no elevation). With every site on HTTP, no trust store is touched.
/// 3. When nothing the sites need is missing, stops there: no prompt.
/// 4. Otherwise elevates once: `setup-apply` (the block and the CA, both
///    validated before either is written) or, without HTTPS, the hosts
///    helper alone (`hosts::sync`).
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
    // Only the system store decides the CA's part of the prompt: the
    // browser stores are synced below without elevation, and one that
    // cannot be read must not force a prompt.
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
        // The user's stores first: a canceled prompt still leaves the
        // browsers trusting the CA.
        trust::sync_user_stores(paths, &ca).failed
    } else {
        // Every site on HTTP: the CA waits for the first HTTPS site.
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
            // The hosts helper alone; it elevates only when a byte would change.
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

/// Whether the system hosts file holds the sites' current block
/// (`ck hosts status`). A read only: no elevation, no prompt.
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

/// Every store that reads this profile's CA, each on its own (`ck trust
/// status`): the panel says *"trusted in your browsers, missing from the
/// system store"* instead of one word for three stores.
#[cfg(target_os = "linux")]
#[derive(Debug, Serialize)]
struct TrustInfo {
    /// The one-word summary, kept for callers that only have room for one.
    status: &'static str,
    stores: ck_core::trust::TrustStores,
}

/// Reads every store. It runs `certutil` once or twice per store, so it
/// runs off the async workers like every other command that spawns. While
/// no site serves HTTPS, an untrusted CA reads `not_needed`, so the window
/// asks for no repair it does not need; each store keeps its own verdict.
#[cfg(target_os = "linux")]
#[tauri::command]
async fn trust_status() -> Result<TrustInfo, ErrorBody> {
    let paths = current_paths()?;
    let (stores, needed) = run_blocking(move || {
        let stores = ck_core::trust::status(&paths)?;
        // A site store that cannot be read hides nothing: the stores'
        // own verdict stands.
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
    })
}

/// What a trust removal did: `removed`, and each user store that could
/// not be changed. Every store is best-effort, so one failed sandbox never
/// blocks the others or the system store.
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

/// Takes the profile's CA back out of every store (`ck trust remove`).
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

// The hosts and trust commands above are Linux only (D26), but they exist on
// every platform: one unconditional `generate_handler` list names them,
// and a window opened on another OS answers "Linux only" instead of
// failing to compile. The deb, the only package so far, is Linux.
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
    trust_remove,
    "Takes the profile's CA back out of the system store."
);

/// The commands that are Linux only (D26): the same "Linux only"
/// answer on another OS, so the one `generate_handler` list compiles
/// everywhere.
#[cfg(not(target_os = "linux"))]
fn not_on_this_os(what: &str) -> ErrorBody {
    body(&Error::Internal(format!(
        "{what} is not supported on this OS yet (D26)"
    )))
}

/// The site setup (hosts block and CA) is Linux only.
#[cfg(not(target_os = "linux"))]
#[tauri::command]
fn system_setup() -> Result<(), ErrorBody> {
    Err(not_on_this_os("the site setup"))
}

/// Runs blocking `work` on the blocking executor, mapping both the join
/// failure and the task's error to the wire error body.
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

/// Runs engine `work` — async IPC steps around changes that block
/// (downloads, file trees, the elevation prompt) — on the blocking
/// executor, driven there by the app's runtime. A blocking-pool thread is
/// not an async context, so `block_on` is allowed on it (tokio's
/// `Handle::block_on` contract; checked with IPC and timers),
/// and the async workers that serve `status` never block.
async fn run_engine<T, F, Fut>(work: F) -> Result<T, ErrorBody>
where
    T: Send + 'static,
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, Error>>,
{
    run_blocking(move || tauri::async_runtime::block_on(work())).await
}

/// The folders of this run; a fresh data folder is created only when an
/// action needs it.
fn current_paths() -> Result<Paths, ErrorBody> {
    Paths::current().map_err(|error| body(&error))
}

fn body(error: &Error) -> ErrorBody {
    ErrorBody::from(error)
}

/// The engine session every restart uses: its preflight checks the CA's
/// profile too, as the supervisor start does, so a CA the start would
/// refuse stops nothing.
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

/// Whether this process was started by `client::ensure` as the detached
/// supervisor, with the CLI's hidden arguments. `args_os`, because a
/// non-Unicode argument must simply not match, never panic.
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

/// The hosts helper's two file paths, parsed from the arguments after
/// `hosts-apply`: the rendered block and the user's site store, which the
/// helper validates against each other. Each flag once, each path absolute
/// (root resolves nothing against its working folder). `args_os` and
/// `into_string`, because a non-Unicode path must simply not match, never
/// panic.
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

/// The elevated half of a hosts sync, before any GTK code. The
/// helper validates the rendered block against the user's site store and
/// merges it into `/etc/hosts`; nothing here elevates, the sync that
/// launched this did.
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

/// The `trust-apply` argument: one `--ca <path>` to the profile's own CA,
/// absolute, and nothing after it — the same exactness the hosts helper's
/// parser has, because this argument names the file root will read.
#[cfg(target_os = "linux")]
fn trust_apply_arg(mut args: impl Iterator<Item = std::ffi::OsString>) -> Option<PathBuf> {
    let arg = args.next()?;
    if arg.to_str() != Some("--ca") {
        return None;
    }
    let path = PathBuf::from(args.next()?.into_string().ok()?);
    (args.next().is_none() && path.is_absolute()).then_some(path)
}

/// The elevated half of a trust sync, before any GTK code. The CA is read
/// once ([`ck_core::hosts::read_helper_input`]), those exact bytes are
/// proved against the `.test`-only profile, and those same bytes are
/// installed — nothing can change under the path between the check and the
/// write, and nothing here elevates.
#[cfg(target_os = "linux")]
fn run_trust_apply(ca: &Path) -> Result<(), Error> {
    let bytes = ck_core::hosts::read_helper_input(ca)?;
    ck_certs::validate_ca_bytes(&bytes, ca)?;
    ck_core::trust::install(&bytes)?;
    eprintln!("trust-apply: the CA is installed");
    Ok(())
}

/// The elevated half of a trust removal: takes CK Dev's one file back out
/// of the system store, then refreshes the bundle.
#[cfg(target_os = "linux")]
fn run_trust_remove() -> Result<(), Error> {
    ck_core::trust::remove()?;
    eprintln!("trust-remove: the CA is removed");
    Ok(())
}

/// The elevated half of the site setup (D32), before any GTK
/// code: `ck_core::setup` reads the rendered block, the site store, the CA
/// and the hosts file once each, validates all of them, and only then
/// writes the hosts file and installs those same CA bytes. Nothing here
/// elevates; `system_setup` launched this.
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

/// The elevated half of the in-app update, before any GTK code:
/// `ck_core::app_update::apply` checks the catalog and the package again
/// under the built-in trust, then installs root's own copy. Returns the
/// exit code: 0 installed, 1 refused or failed, 2 arguments not accepted.
/// Nothing here elevates; `app_update_install` launched this.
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

/// Whether this window launch carries [`BACKGROUND_ARG`] (the autostart
/// entry's login start). `args_os`, so a non-Unicode argument simply does
/// not match.
fn is_background_launch() -> bool {
    std::env::args_os()
        .skip(1)
        .any(|arg| arg.to_str() == Some(BACKGROUND_ARG))
}

/// Restarts this executable with a clean child environment, then exits with
/// the child's status. Called once, from the main thread, before any GTK
/// code runs. The arguments pass through unchanged, so a supervisor launch
/// restarted this way still becomes the supervisor. Only keys whose values
/// hold a snap mount path are dropped; everything else, including a clean
/// `XDG_DATA_DIRS`, survives; `GDK_BACKEND` is pinned to `x11` (D26).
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

/// Runs the detached supervisor this app was spawned as. No window: the
/// caller already pointed this process's output at the supervisor log.
fn run_supervisor() -> Result<(), Error> {
    supervisor::detach()?;
    let paths = Paths::current()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| Error::os("start the async runtime", e))?;
    // The real certificate provider: this binary is the supervisor host,
    // so it supplies `ck-certs` (D30) like it supplies `ck-net`.
    let provider = ck_certs::RcgenProvider;
    runtime.block_on(supervisor::run(paths, &provider))
}

/// Starts the desktop app and blocks until it exits. A supervisor launch
/// never opens a window.
pub fn run() -> tauri::Result<()> {
    // The update's root helper runs no GTK code, so it never needs the
    // restart below: the process pkexec started is the one that installs.
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg.to_str() == Some(ck_core::app_update::APPLY_WORD))
    {
        // Always the helper, like `setup-apply`: unparseable arguments end
        // in a message and exit code 2, never in a root-owned window. Off
        // Linux the apply answers "Linux only".
        std::process::exit(run_app_update_apply());
    }
    // Before any GTK code: on Linux, a terminal may have injected the
    // snap-tainted environment that crashes GTK apps, and the X11 backend
    // must be pinned (D26). Detect, then restart through a Command with a
    // clean child environment — safe Rust, no process-global mutation, and
    // a clean session's own values survive. The supervisor a window later
    // spawns inherits the clean set too.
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
        // Always the helper: even unparseable arguments end here, in a
        // message and an exit code, never in a root-owned window.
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
        // Always the helper, like `hosts-apply`: unparseable arguments end
        // in a message and exit code 2, never in a root-owned window.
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
        // Always the helper: any argument after it ends in exit code 2,
        // never in a root-owned window.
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
            // The window is created hidden (`visible: false`). A login
            // launch leaves it so, unless there is no tray to open it from.
            let background = app.state::<Shell>().background;
            let tray = tray::create(app.handle());
            app.state::<Shell>().set_tray(tray);
            if !background || !tray {
                window.show()?;
            }
            // An in-app update the last window started: finished (this
            // build is its version) or not; acted on once.
            let finished = match current_paths() {
                Ok(paths) => update::take_marker(&paths),
                Err(_) => update::Marker::None,
            };
            if let update::Marker::Unfinished(version) = &finished {
                update::report_unfinished(app.handle(), version.as_deref());
            }
            let finished = finished == update::Marker::Finished;
            // The update offer of this app start (D10, D40) comes from its
            // catalog refresh, off the async workers: it waits on the network.
            let notice_handle = app.handle().clone();
            tauri::async_runtime::spawn_blocking(move || update::check_at_start(&notice_handle));
            // The terminal commands follow what is installed and the switch
            // (D47), off the main thread; a failure is logged and never
            // holds up the window or the engine.
            tauri::async_runtime::spawn_blocking(|| match Paths::current() {
                Ok(paths) => settings::reconcile_terminal_commands(&paths, "at launch"),
                Err(error) => {
                    eprintln!(
                        "ck-desktop: the terminal commands were not updated at launch: {error}"
                    );
                }
            });
            // The boot takes the gate here, before the window can send a
            // command, and holds it until it is done; the window itself is
            // never blocked.
            let gate = Arc::clone(&app.state::<Engine>().gate).try_lock_owned()?;
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let _gate = gate;
                let booted = match current_paths() {
                    Ok(paths) => {
                        run_engine(move || async move {
                            // The update's one engine restart: the old
                            // engine kept the services running through the
                            // package upgrade. It is stopped before the
                            // boot, which then starts this build's engine
                            // and brings back what a launch would.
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

    /// The root helpers' parsers take each path only when it is absolute.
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

    /// A site write holds the engine gate for as long as it runs.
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

    /// An engine that answers, or not, and records the calls that would
    /// change it.
    struct FakeEngine {
        running: bool,
        start_fails: bool,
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
            if self.start_fails {
                return Err(Error::Internal("no start".to_owned()));
            }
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

    /// Removing a site restarts a running engine, so the domain is no longer
    /// served, and never starts a stopped one.
    #[test]
    fn a_removed_site_leaves_a_running_engine_and_starts_none() {
        // Never created: with no list of services to bring back, nothing is written.
        let home = std::env::temp_dir().join(format!("ck-remove-{}", std::process::id()));
        let paths = Paths {
            data: home.join("data"),
            home,
            profile: Profile::Isolated,
        };
        let remove = |running, start_fails| {
            let mut engine = FakeEngine {
                running,
                start_fails,
                calls: Vec::new(),
            };
            let removed =
                tauri::async_runtime::block_on(drop_from_engine(&mut engine, &paths, "shop", true));
            (removed, engine.calls)
        };

        // The restart also stops the command the stop could not.
        let (removed, calls) = remove(true, false);
        assert_eq!(calls, ["stop engine", "start engine"]);
        assert!(removed.startup_error.is_none() && removed.apply_error.is_none());

        let (removed, calls) = remove(false, false);
        assert!(!calls.contains(&"start engine"));
        assert!(removed.apply_error.is_none());

        // A failed restart keeps the warning that the command may still run.
        let (removed, _) = remove(true, true);
        assert!(removed.apply_error.is_some() && removed.startup_error.is_some());
    }

    /// Open inbox goes only to Mailpit's web UI on loopback (D20).
    #[test]
    fn the_inbox_is_mailpits_loopback_ui() {
        assert_eq!(
            mail_inbox_url(),
            format!("http://127.0.0.1:{}/", ck_core::ports::MAIL_UI)
        );
    }

    /// Open phpMyAdmin goes only to Nginx's localhost server, and starts
    /// exactly MySQL, the newest PHP line and Nginx, naming what is missing.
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
