//! The CK Dev desktop app: a Tauri shell around the React UI, and the
//! bridge from the UI to the same supervisor and runtimes the `ck` CLI
//! drives (D19, D20). Every command here forwards to `ck-core`; the app
//! adds no control path of its own.
//!
//! The app binary is also the supervisor's host: `client::ensure` spawns
//! `current_exe()` with the CLI's hidden `supervisor run --detached`
//! arguments, and [`run`] answers that launch by running the supervisor
//! instead of the window. One binary, both halves (D19).

// The hidden Linux helper's argument types (round 23).
#[cfg(target_os = "linux")]
use std::path::{Path, PathBuf};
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

/// One site as the window shows it (`ck site list`'s shape).
#[derive(Serialize)]
struct SiteInfo {
    slug: String,
    domain: String,
    root: String,
    php_line: String,
    php_installed: bool,
    front_controller: bool,
}

fn site_info(paths: &Paths, site: &ck_core::site::Site) -> SiteInfo {
    SiteInfo {
        slug: site.slug.clone(),
        domain: site.domain(),
        root: site.root.display().to_string(),
        php_line: site.php_line.clone(),
        php_installed: ck_core::site::line_installed(paths, &site.php_line),
        front_controller: site.front_controller,
    }
}

/// One sync status as the window shows it: `current`, `needs_sync`,
/// `synced`, `not_installed` or `removed`.
#[derive(Serialize)]
struct SyncInfo {
    status: &'static str,
}

/// The sites this profile serves (`ck site list`), with the installed-line
/// badge the rows show. No supervisor and no network.
#[tauri::command]
fn sites_list() -> Result<Vec<SiteInfo>, ErrorBody> {
    let paths = current_paths()?;
    layout::ensure(&paths).map_err(|error| body(&error))?;
    let sites = ck_core::site::load(&paths).map_err(|error| body(&error))?;
    Ok(sites.iter().map(|site| site_info(&paths, site)).collect())
}

/// Adds a site (`ck site add`): a store write only, served at the next
/// supervisor start.
#[tauri::command]
fn site_add(
    slug: String,
    root: String,
    php: Option<String>,
    front_controller: bool,
) -> Result<SiteInfo, ErrorBody> {
    let paths = current_paths()?;
    let line = match php {
        Some(line) => line,
        None => ck_core::site::newest_installed_line(&paths).ok_or_else(|| {
            body(&Error::Internal(
                "no PHP line is installed to default to; pick one or install PHP first".to_owned(),
            ))
        })?,
    };
    let site = ck_core::site::add(
        &paths,
        ck_core::site::Site {
            slug,
            root: root.into(),
            php_line: line,
            front_controller,
        },
    )
    .map_err(|error| body(&error))?;
    Ok(site_info(&paths, &site))
}

/// Changes a site's PHP line (`ck site line`).
#[tauri::command]
fn site_line(slug: String, line: String) -> Result<SiteInfo, ErrorBody> {
    let paths = current_paths()?;
    let site = ck_core::site::set_line(&paths, &slug, &line).map_err(|error| body(&error))?;
    Ok(site_info(&paths, &site))
}

/// Removes a site from the list (`ck site remove`).
#[tauri::command]
fn site_remove(slug: String) -> Result<SyncInfo, ErrorBody> {
    let paths = current_paths()?;
    ck_core::site::remove(&paths, &slug).map_err(|error| body(&error))?;
    Ok(SyncInfo { status: "removed" })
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

/// Syncs the sites' hosts block (`ck hosts sync`). Elevated, and the
/// system's prompt may wait for the user, so it runs off the async
/// workers like every maintenance action.
#[cfg(target_os = "linux")]
#[tauri::command]
async fn hosts_sync() -> Result<SyncInfo, ErrorBody> {
    let paths = current_paths()?;
    let sync =
        move || ck_core::hosts::sync(&paths, std::path::Path::new(ck_core::hosts::HOSTS_FILE));
    let status = match run_blocking(sync).await? {
        ck_core::hosts::SyncSummary::AlreadyCurrent => "current",
        ck_core::hosts::SyncSummary::Elevated => "synced",
    };
    Ok(SyncInfo { status })
}

/// Whether the system store holds this profile's CA (`ck trust status`).
#[cfg(target_os = "linux")]
#[tauri::command]
fn trust_status() -> Result<SyncInfo, ErrorBody> {
    let paths = current_paths()?;
    let status = match ck_core::trust::status(&paths) {
        ck_core::trust::TrustStatus::Current => "current",
        ck_core::trust::TrustStatus::NeedsSync => "needs_sync",
        ck_core::trust::TrustStatus::NotInstalled => "not_installed",
    };
    Ok(SyncInfo { status })
}

/// Installs the profile's local CA into every store (`ck trust sync`):
/// the user's own NSS database and Firefox profiles first (no elevation),
/// then the system store through the elevated helper. Runs off the async
/// workers because the system's prompt may wait for the user, and it
/// needs the CA to exist: the first supervisor start creates it.
#[cfg(target_os = "linux")]
#[tauri::command]
async fn trust_sync() -> Result<SyncInfo, ErrorBody> {
    let paths = current_paths()?;
    let ca = paths.ca_cert_file();
    if !ca.exists() {
        return Err(body(&Error::Internal(format!(
            "{} does not exist yet; the local CA is created at the first \
             supervisor start, so start a service first",
            ca.display()
        ))));
    }
    let home = paths.home.clone();
    let sync = move || {
        // The user's stores first: a canceled polkit prompt still leaves
        // the browsers trusting the CA.
        ck_core::trust::sync_user_stores(&home, &ca)?;
        let exe = ck_core::hosts::program_path()?;
        let ca_text = ca.display().to_string();
        ck_core::hosts::launch_as(&exe, &["trust-apply", "--ca", &ca_text], "the trust sync")
    };
    run_blocking(sync).await?;
    Ok(SyncInfo { status: "synced" })
}

/// Takes the profile's CA back out of every store (`ck trust remove`).
#[cfg(target_os = "linux")]
#[tauri::command]
async fn trust_remove() -> Result<SyncInfo, ErrorBody> {
    let paths = current_paths()?;
    let home = paths.home.clone();
    let remove = move || {
        let exe = ck_core::hosts::program_path()?;
        ck_core::hosts::launch_as(&exe, &["trust-remove"], "the trust removal")?;
        ck_core::trust::remove_user_stores(&home)
    };
    run_blocking(remove).await?;
    Ok(SyncInfo { status: "removed" })
}

// The five sync commands above are Linux only (D26), but they exist on
// every platform: one unconditional `generate_handler` list names them,
// and a window opened on another OS answers "Linux only" instead of
// failing to compile. The deb — the only package this round ships — is
// Linux.
#[cfg(not(target_os = "linux"))]
macro_rules! linux_only {
    ($name:ident, $doc:expr) => {
        #[doc = $doc]
        #[tauri::command]
        fn $name() -> Result<SyncInfo, ErrorBody> {
            Err(body(&Error::Internal(
                "the sync paths are Linux only this round (D26)".to_owned(),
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
linux_only!(hosts_sync, "Syncs the sites' hosts block.");
#[cfg(not(target_os = "linux"))]
linux_only!(
    trust_status,
    "Whether the system store holds this profile's CA."
);
#[cfg(not(target_os = "linux"))]
linux_only!(trust_sync, "Installs the profile's local CA.");
#[cfg(not(target_os = "linux"))]
linux_only!(
    trust_remove,
    "Takes the profile's CA back out of the system store."
);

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

/// The hosts helper's two file paths, parsed from the arguments after
/// `hosts-apply`: the rendered block and the user's site store, which the
/// helper validates against each other. `args_os` and `into_string`,
/// because a non-Unicode path must simply not match, never panic
/// (round 23).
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
        let value = args.next()?;
        *slot = Some(PathBuf::from(value.into_string().ok()?));
    }
    match (rendered, sites) {
        (Some(rendered), Some(sites)) => Some((rendered, sites)),
        _ => None,
    }
}

/// The elevated half of a hosts sync, before any GTK code (round 23). The
/// helper validates the rendered block against the user's site store and
/// merges it into `/etc/hosts`; nothing here elevates, the sync that
/// launched this did.
#[cfg(target_os = "linux")]
fn run_hosts_apply(rendered: &Path, sites: &Path) -> Result<(), Error> {
    let hosts = Path::new(ck_core::hosts::HOSTS_FILE);
    match ck_core::hosts::apply(rendered, sites, hosts)? {
        ck_core::hosts::ApplySummary::Applied => {
            eprintln!("ck hosts: the block is in place");
            Ok(())
        }
        ck_core::hosts::ApplySummary::AlreadyCurrent => {
            eprintln!("ck hosts: the file already holds the block");
            Ok(())
        }
    }
}

/// The `trust-apply` argument: one `--ca <path>` to the profile's own CA,
/// and nothing after it — the same exactness the hosts helper's parser
/// has, because this argument names the file root will read.
#[cfg(target_os = "linux")]
fn trust_apply_arg(mut args: impl Iterator<Item = std::ffi::OsString>) -> Option<PathBuf> {
    let arg = args.next()?;
    if arg.to_str() != Some("--ca") {
        return None;
    }
    let value = args.next()?.into_string().ok()?;
    args.next().is_none().then(|| PathBuf::from(value))
}

/// The elevated half of a trust sync, before any GTK code (round 23). The
/// CA is read once, those exact bytes are proved against the `.test`-only
/// profile, and those same bytes are installed — nothing can change under
/// the path between the check and the write, and nothing here elevates.
#[cfg(target_os = "linux")]
fn run_trust_apply(ca: &Path) -> Result<(), Error> {
    let bytes = std::fs::read(ca).map_err(|e| Error::io("read", ca, e))?;
    ck_certs::validate_ca_bytes(&bytes, ca)?;
    ck_core::trust::install(&bytes)?;
    eprintln!("ck trust: the CA is installed");
    Ok(())
}

/// The elevated half of a trust removal: takes CK Dev's one file back out
/// of the system store, then refreshes the bundle.
#[cfg(target_os = "linux")]
fn run_trust_remove() -> Result<(), Error> {
    ck_core::trust::remove()?;
    eprintln!("ck trust: the CA is removed");
    Ok(())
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
                    eprintln!("ck hosts-apply: {error}");
                    std::process::exit(1);
                }
            }
            None => {
                eprintln!("ck hosts-apply: the arguments must be --rendered <path> --sites <path>");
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
            eprintln!("ck trust-apply: the argument must be --ca <path>");
            std::process::exit(2);
        };
        if let Err(error) = run_trust_apply(&ca) {
            eprintln!("ck trust-apply: {error}");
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
            eprintln!("ck trust-remove: {error}");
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
            runtime_uninstall,
            sites_list,
            site_add,
            site_line,
            site_remove,
            hosts_status,
            hosts_sync,
            trust_status,
            trust_sync,
            trust_remove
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
