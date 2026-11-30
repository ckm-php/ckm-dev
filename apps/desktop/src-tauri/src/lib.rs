//! The CK Dev desktop app: a Tauri shell around the React UI, and the
//! bridge from the UI to the same supervisor and runtimes the `ck` CLI
//! drives (D19, D20). Every command here forwards to `ck-core`; the app
//! adds no control path of its own.
//!
//! The app binary is also the supervisor's host: `client::ensure` spawns
//! `current_exe()` with the CLI's hidden `supervisor run --detached`
//! arguments, and [`run`] answers that launch by running the supervisor
//! instead of the window. One binary, both halves (D19).

use std::time::SystemTime;

use ck_core::branding::DISPLAY_NAME;
use ck_core::catalog::trust::{CATALOG_URL, Trust};
use ck_core::download::policy::TransportPolicy;
use ck_core::ipc::endpoint::Endpoint;
use ck_core::ipc::protocol::{ServiceStatus, StatusReply};
use ck_core::paths::{BuildKind, Paths, Profile};
use ck_core::runtime::{self, RuntimeService};
use ck_core::{Error, ErrorBody, ErrorCode, client, install::InstallOutcome, layout, supervisor};
use ck_net::HttpTransport;
use serde::Serialize;
use tauri::Manager;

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

/// The supervisor line of the services panel, `null` when none is running.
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

/// What a selection or removal reports: `ck use`, `ck update` and
/// `ck uninstall` in one shape.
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

/// Status never starts a supervisor; no supervisor is not an error.
#[tauri::command]
async fn status() -> Result<StatusInfo, ErrorBody> {
    let paths = current_paths()?;
    match client::connect(&paths).await {
        Ok(mut connection) => {
            let hello = connection.hello().clone();
            let reply: StatusReply = connection.status().await.map_err(|e| body(&e))?;
            Ok(StatusInfo {
                supervisor: Some(SupervisorInfo {
                    pid: hello.pid,
                    version: hello.version,
                }),
                services: reply.services,
            })
        }
        Err(error) if error.code() == ErrorCode::SupervisorUnavailable => Ok(StatusInfo {
            supervisor: None,
            services: Vec::new(),
        }),
        Err(error) => Err(body(&error)),
    }
}

/// Starts the supervisor without starting any service, then reports its
/// status: the dashboard's way through "not running" to the rows that the
/// registry derives from the installed runtimes. With no runtime installed
/// the supervisor still starts, with no services registered.
#[tauri::command]
async fn supervisor_start() -> Result<StatusInfo, ErrorBody> {
    let paths = current_paths()?;
    let mut connection = client::ensure(&paths).await.map_err(|e| body(&e))?;
    let hello = connection.hello().clone();
    let reply: StatusReply = connection.status().await.map_err(|e| body(&e))?;
    Ok(StatusInfo {
        supervisor: Some(SupervisorInfo {
            pid: hello.pid,
            version: hello.version,
        }),
        services: reply.services,
    })
}

/// Starts a service, starting the supervisor first if needed (`ck start`).
#[tauri::command]
async fn service_start(service: String) -> Result<ServiceStatus, ErrorBody> {
    let paths = current_paths()?;
    let mut connection = client::ensure(&paths).await.map_err(|e| body(&e))?;
    connection.start(&service).await.map_err(|e| body(&e))
}

/// Stops a service, starting the supervisor first if needed (`ck stop`).
#[tauri::command]
async fn service_stop(service: String) -> Result<ServiceStatus, ErrorBody> {
    let paths = current_paths()?;
    let mut connection = client::ensure(&paths).await.map_err(|e| body(&e))?;
    connection.stop(&service).await.map_err(|e| body(&e))
}

/// Stops every service and the supervisor; never starts one (`ck
/// supervisor stop`). False when none was running.
#[tauri::command]
async fn supervisor_stop() -> Result<bool, ErrorBody> {
    let paths = current_paths()?;
    client::shutdown(&paths).await.map_err(|e| body(&e))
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
/// trust and catalog URL only, exactly like the CLI. The whole install is
/// blocking work, so it runs off the async workers that serve status and
/// service commands.
#[tauri::command]
async fn runtime_install(name: String, version: String) -> Result<InstallResult, ErrorBody> {
    let paths = current_paths()?;
    let (task_name, task_version) = (name.clone(), version.clone());
    let install = move || -> Result<InstallOutcome, Error> {
        let trust = Trust::release()?;
        let url = CATALOG_URL.ok_or_else(|| {
            Error::Internal("no catalog URL is compiled into this build".to_owned())
        })?;
        let transport = HttpTransport::new(&TransportPolicy::current(paths.profile));
        let service = RuntimeService::new(&paths, &trust, &transport, url)?;
        service.install(&task_name, &task_version, SystemTime::now)
    };
    let outcome = run_blocking(install).await?;
    Ok(install_result(&name, &version, &outcome))
}

/// Installs and selects a newer version of an installed component
/// (`ck update`), off the async workers like the install.
#[tauri::command]
async fn runtime_update(name: String, version: String) -> Result<RuntimeChange, ErrorBody> {
    let paths = current_paths()?;
    let (task_name, task_version) = (name.clone(), version.clone());
    let update = move || -> Result<(), Error> {
        let trust = Trust::release()?;
        let url = CATALOG_URL.ok_or_else(|| {
            Error::Internal("no catalog URL is compiled into this build".to_owned())
        })?;
        let transport = HttpTransport::new(&TransportPolicy::current(paths.profile));
        let service = RuntimeService::new(&paths, &trust, &transport, url)?;
        service.update(&task_name, &task_version, SystemTime::now)
    };
    run_blocking(update).await?;
    Ok(RuntimeChange {
        name,
        version,
        outcome: "selected",
    })
}

/// Selects an installed version offline, including a rollback (`ck use`).
/// A file-system walk and writes, so it runs off the UI thread.
#[tauri::command]
async fn runtime_use(name: String, version: String) -> Result<RuntimeChange, ErrorBody> {
    let paths = current_paths()?;
    let (task_name, task_version) = (name.clone(), version.clone());
    let select = move || runtime::select(&paths, &task_name, &task_version);
    run_blocking(select).await?;
    Ok(RuntimeChange {
        name,
        version,
        outcome: "selected",
    })
}

/// Removes an installed version offline (`ck uninstall`). Deleting an
/// install tree can take seconds, so it runs off the UI thread.
#[tauri::command]
async fn runtime_uninstall(name: String, version: String) -> Result<RuntimeChange, ErrorBody> {
    let paths = current_paths()?;
    let (task_name, task_version) = (name.clone(), version.clone());
    let remove = move || runtime::uninstall(&paths, &task_name, &task_version);
    run_blocking(remove).await?;
    Ok(RuntimeChange {
        name,
        version,
        outcome: "uninstalled",
    })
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

/// The folders of this run; a fresh data folder is created only when an
/// action needs it.
fn current_paths() -> Result<Paths, ErrorBody> {
    Paths::current().map_err(|error| body(&error))
}

fn body(error: &Error) -> ErrorBody {
    ErrorBody::from(error)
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
    runtime.block_on(supervisor::run(paths))
}

/// Starts the desktop app and blocks until it exits. A supervisor launch
/// never opens a window.
pub fn run() -> tauri::Result<()> {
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
            eprintln!("ck supervisor: {error}");
            std::process::exit(1);
        }
        return Ok(());
    }
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            app_info,
            paths_info,
            status,
            supervisor_start,
            service_start,
            service_stop,
            supervisor_stop,
            runtime_installed,
            runtime_install,
            runtime_update,
            runtime_use,
            runtime_uninstall
        ])
        .setup(|app| {
            let window = app
                .get_webview_window("main")
                .ok_or("window `main` is missing from tauri.conf.json")?;
            window.set_title(DISPLAY_NAME)?;
            Ok(())
        })
        .run(tauri::generate_context!())
}
