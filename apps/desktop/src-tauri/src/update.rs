//! Upgrades and the in-app update from the signed catalog (D33, D40).
//!
//! The offer comes only from the catalog refresh. Installing downloads and checks the
//! package, writes `state/app-update.json`, elevates once (root checks again) and reopens.
//! The new window reads the marker to see whether it finished.

use std::process::Command;
use std::sync::{Mutex, PoisonError};

use ck_core::app_update::{self, AppUpdate};
use ck_core::catalog::listing;
use ck_core::catalog::schema::parse_app_version;
use ck_core::catalog::trust::Trust;
use ck_core::download::policy::TransportPolicy;
use ck_core::service::desired;
use ck_core::service::restart::Session;
use ck_core::upgrade::{self, Upgrade};
use ck_core::{Error, ErrorBody, ErrorCode, Paths, layout};
use ck_net::HttpTransport;
use serde::Serialize;
use tauri::{Emitter, Manager};
use tauri_plugin_opener::OpenerExt;

use crate::{Engine, StatusInfo, body, current_paths, instance, tray};

/// The event that carries each change of [`AppUpdateInfo`] (or `null`) to the window.
pub const EVENT: &str = "app-update";

const OWN_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Name shown in the password prompt.
#[cfg(target_os = "linux")]
const WHAT: &str = "the CK Dev update";

/// Where the in-app update is.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Available,
    Downloading,
    /// Prompt open, or root checking before its copy exists.
    Password,
    /// Root has its copy and is installing.
    Installing,
    Installed,
    /// Root stopped waiting for apt/dpkg, which may still finish.
    Unconfirmed,
    /// Nothing changed unless `error` says so.
    Failed,
}

impl Phase {
    fn busy(self) -> bool {
        matches!(self, Self::Downloading | Self::Password | Self::Installing)
    }
}

/// The offer and where its install is, for the window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AppUpdateInfo {
    version: String,
    /// Rebuilt from the version.
    url: String,
    notes: String,
    size: u64,
    /// Linux, the packaged path and pkexec present.
    can_install: bool,
    phase: Phase,
    error: Option<String>,
}

/// This run's update offer and install phase, shared by window and tray.
#[derive(Default)]
pub struct Updater(Mutex<State>);

#[derive(Default)]
struct State {
    offer: Option<AppUpdate>,
    phase: Phase,
    error: Option<String>,
}

impl Updater {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn offer(&self) -> Option<AppUpdate> {
        self.lock().offer.clone()
    }

    fn info(&self) -> Option<AppUpdateInfo> {
        let state = self.lock();
        let offer = state.offer.as_ref()?;
        Some(AppUpdateInfo {
            version: offer.version.clone(),
            url: offer.url.clone(),
            notes: offer.notes.clone(),
            size: offer.size,
            can_install: can_install(),
            phase: state.phase,
            error: state.error.clone(),
        })
    }
}

/// Ignored while installing. The same version keeps its phase and message.
pub fn set_offer(app: &tauri::AppHandle, offer: Option<AppUpdate>) {
    let Some(updater) = app.try_state::<Updater>() else {
        return;
    };
    {
        let mut state = updater.lock();
        if state.phase.busy() || state.offer == offer {
            return;
        }
        let other_version = match (&state.offer, &offer) {
            (Some(before), Some(after)) => before.version != after.version,
            (None, Some(_)) => false,
            (_, None) => true,
        };
        if other_version {
            state.phase = Phase::Available;
            state.error = None;
        }
        state.offer = offer.clone();
    }
    tray::set_app_update(app, offer.as_ref());
    announce(app, &updater);
}

fn set_phase(app: &tauri::AppHandle, phase: Phase, error: Option<String>) {
    let Some(updater) = app.try_state::<Updater>() else {
        return;
    };
    {
        let mut state = updater.lock();
        state.phase = phase;
        state.error = error;
    }
    announce(app, &updater);
}

fn announce(app: &tauri::AppHandle, updater: &Updater) {
    if let Err(error) = app.emit(EVENT, updater.info()) {
        eprintln!("ck-desktop: cannot tell the window about the update: {error}");
    }
}

/// What changed under this window, for `StatusInfo.upgrade`.
pub fn detect(engine: Option<(&str, u32)>) -> Option<Upgrade> {
    upgrade::detect(OWN_VERSION, engine)
}

/// Another protocol version means an engine upgrade unless our own file was replaced.
pub fn detect_other_protocol() -> Option<Upgrade> {
    detect(None).or(Some(Upgrade::Engine))
}

/// Blocking. Falls back to the verified cache; errors offer nothing.
pub fn check_at_start(app: &tauri::AppHandle) {
    let offer = match current_paths() {
        Ok(paths) => start_offer(&paths),
        Err(error) => {
            eprintln!(
                "ck-desktop: the update check did not run: {}",
                error.message
            );
            None
        }
    };
    set_offer(app, offer);
}

fn start_offer(paths: &Paths) -> Option<AppUpdate> {
    let now = std::time::SystemTime::now();
    let refreshed = layout::ensure(paths)
        .and_then(|()| Trust::release())
        .and_then(|trust| {
            let transport = HttpTransport::new(&TransportPolicy::current(paths.profile));
            listing::available(paths, &trust, &transport, crate::catalog_url()?, now)
        });
    match refreshed {
        Ok(listing) => listing.app,
        Err(error) => {
            eprintln!("ck-desktop: the update check did not finish: {error}");
            Trust::release()
                .and_then(|trust| listing::cached_listing(paths, &trust, now))
                .ok()
                .flatten()
                .and_then(|listing| listing.app)
        }
    }
}

/// The offer and its install's phase; `None` when there is no offer.
#[tauri::command]
pub fn app_update_notice(updater: tauri::State<'_, Updater>) -> Option<AppUpdateInfo> {
    updater.info()
}

/// Uses the address the core built, never the window's.
#[tauri::command]
pub fn app_update_open(app: tauri::AppHandle) -> Result<(), ErrorBody> {
    let url = app
        .state::<Updater>()
        .offer()
        .and_then(|offer| app_update::release_url(&offer.version))
        .ok_or_else(|| {
            body(&Error::Internal(
                "there is no newer CK Dev release to open".to_owned(),
            ))
        })?;
    app.opener()
        .open_url(&url, None::<&str>)
        .map_err(|error| body(&Error::Internal(format!("cannot open {url}: {error}"))))
}

/// Only from the packaged path (never a dev build) with pkexec, so sudo is never reached.
#[cfg(target_os = "linux")]
fn can_install() -> bool {
    packaged() && pkexec_found()
}

#[cfg(not(target_os = "linux"))]
fn can_install() -> bool {
    false
}

#[cfg(target_os = "linux")]
pub(crate) fn packaged() -> bool {
    std::env::current_exe().is_ok_and(|exe| {
        ck_core::uninstall::PACKAGED_PROGRAMS
            .iter()
            .any(|program| exe == std::path::Path::new(program))
    })
}

#[cfg(target_os = "linux")]
fn pkexec_found() -> bool {
    use std::os::unix::fs::PermissionsExt;

    std::fs::metadata(ck_core::hosts::PKEXEC)
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

/// Holds the engine gate so no other prompt overlaps. A failure is both the answer and the phase.
#[cfg(target_os = "linux")]
#[tauri::command]
pub async fn app_update_install(
    app: tauri::AppHandle,
    engine: tauri::State<'_, Engine>,
) -> Result<(), ErrorBody> {
    let _gate = engine.gate.lock().await;
    let updater = app.state::<Updater>();
    let offer = updater.offer().ok_or_else(|| {
        body(&Error::Internal(
            "the catalog offers no newer CK Dev for this computer".to_owned(),
        ))
    })?;
    let phase = updater.lock().phase;
    if phase.busy() {
        return Err(body(&Error::Internal(
            "the CK Dev update is already running".to_owned(),
        )));
    }
    if phase == Phase::Installed {
        return Err(body(&Error::Internal(format!(
            "CK Dev {} is installed; open CK Dev again from the menu",
            offer.version
        ))));
    }
    let refused = |reason: String| -> Result<(), ErrorBody> {
        set_phase(&app, Phase::Failed, Some(reason.clone()));
        Err(body(&Error::Internal(reason)))
    };
    // First, so an upgrade underneath reads as "reopen", not as a foreign program.
    if let Err(error) = ck_core::hosts::program_path() {
        return refused(error.to_string());
    }
    if !packaged() {
        return refused(format!(
            "this CK Dev was not started from its package, so it cannot update itself; \
             download CK Dev {} from the release page",
            offer.version
        ));
    }
    if !pkexec_found() {
        return refused(format!(
            "pkexec is not installed, so CK Dev cannot ask for your password; download \
             CK Dev {} from the release page",
            offer.version
        ));
    }
    let paths = current_paths()?;
    set_phase(&app, Phase::Downloading, None);
    let handle = app.clone();
    if let Err(error) = crate::run_blocking(move || install_steps(&handle, &paths)).await {
        if let Some(wording) = unconfirmed_wording(&error.message) {
            set_phase(&app, Phase::Unconfirmed, Some(wording.to_owned()));
            return Err(body(&Error::Internal(wording.to_owned())));
        }
        return refused(error.message);
    }
    set_phase(&app, Phase::Installed, None);
    if let Err(error) = reopen(&app).await {
        // The marker stays, so the next start still restarts the engine.
        let reason = format!(
            "CK Dev {} is installed, but it could not reopen ({}); open CK Dev again from \
             the menu",
            offer.version, error
        );
        set_phase(&app, Phase::Installed, Some(reason.clone()));
        return Err(body(&Error::Internal(reason)));
    }
    Ok(())
}

/// Linux only: no other installer yet (D26).
#[cfg(not(target_os = "linux"))]
#[tauri::command]
pub fn app_update_install() -> Result<(), ErrorBody> {
    Err(body(&Error::Internal(
        "updating CK Dev from inside the app works on Linux only".to_owned(),
    )))
}

/// One closure, so the downloaded package lives until root has read it.
#[cfg(target_os = "linux")]
fn install_steps(app: &tauri::AppHandle, paths: &Paths) -> Result<(), Error> {
    layout::ensure(paths)?;
    let program = ck_core::hosts::program_path()?;
    let catalog_file = paths.catalog_file();
    let catalog_arg = utf8(&catalog_file)?;
    let trust = Trust::release()?;
    let catalog = ck_core::catalog::cached(paths, &trust)?.ok_or_else(|| {
        Error::Internal("no catalog is stored yet; refresh the catalog first".to_owned())
    })?;
    let transport = HttpTransport::new(&TransportPolicy::current(paths.profile));
    let package = app_update::download(
        paths,
        &transport,
        &catalog,
        OWN_VERSION,
        std::time::SystemTime::now(),
    )?;
    let deb_arg = utf8(package.path())?;
    let marker = paths.app_update_marker_file();
    layout::write_atomic(
        &marker,
        render_marker(OWN_VERSION, package.version()).as_bytes(),
    )?;

    set_phase(app, Phase::Password, None);
    let launched = linux::watching_the_copy(
        || set_phase(app, Phase::Installing, None),
        || {
            ck_core::hosts::launch_as(
                &program,
                &[
                    app_update::APPLY_WORD,
                    "--catalog",
                    catalog_arg,
                    "--deb",
                    deb_arg,
                ],
                WHAT,
            )
        },
    );
    drop(package);
    // An install left running may still finish, so keep its marker.
    if let Err(error) = &launched
        && unconfirmed_wording(&error.to_string()).is_none()
    {
        // This failure is shown now, so nothing to report later.
        if let Err(error) = std::fs::remove_file(&marker) {
            eprintln!("ck-desktop: cannot remove {}: {error}", marker.display());
        }
    }
    launched
}

/// Stopped waiting is not failed.
#[cfg(target_os = "linux")]
fn unconfirmed_wording(error: &str) -> Option<&'static str> {
    if error.contains(app_update::STILL_INSTALLING) {
        Some("The update is still being installed. Check again in a few minutes.")
    } else if error.contains(app_update::NOT_YET_CHECKED) {
        Some("The update could not be checked yet. Check again in a few minutes.")
    } else {
        None
    }
}

/// Root must read the same file, so non-Unicode paths are refused, never rewritten.
#[cfg(target_os = "linux")]
fn utf8(path: &std::path::Path) -> Result<&str, Error> {
    path.to_str().ok_or_else(|| {
        Error::Internal(format!(
            "{} is not a Unicode path, so the update cannot name it",
            path.display()
        ))
    })
}

/// pkexec gives no signal, so watch for root's new staging folder under `/run`.
/// A folder that existed before the prompt does not count.
#[cfg(target_os = "linux")]
mod linux {
    use std::collections::HashSet;
    use std::ffi::OsString;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    const LOOK_EVERY: Duration = Duration::from_millis(250);

    /// Runs `elevated`; calls `copied` once when root's staging folder appears.
    pub fn watching_the_copy<T>(copied: impl Fn() + Sync, elevated: impl FnOnce() -> T) -> T {
        let before = staging_folders();
        let done = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    if staging_folders().difference(&before).next().is_some() {
                        copied();
                        return;
                    }
                    std::thread::sleep(LOOK_EVERY);
                }
            });
            let result = elevated();
            done.store(true, Ordering::Relaxed);
            result
        })
    }

    fn staging_folders() -> HashSet<OsString> {
        let prefix = ck_core::app_update::staging_prefix();
        std::fs::read_dir(Path::new("/run"))
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .map(|entry| entry.file_name())
                    .filter(|name| name.to_str().is_some_and(|name| name.starts_with(&prefix)))
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// Written just before the prompt; both versions are strict `X.Y.Z`, so no escaping.
#[cfg(any(target_os = "linux", test))]
fn render_marker(from: &str, to: &str) -> String {
    format!("{{\"from\":\"{from}\",\"to\":\"{to}\"}}\n")
}

fn parse_marker(text: &str) -> Option<(String, String)> {
    let inner = text.strip_prefix("{\"from\":\"")?.strip_suffix("\"}\n")?;
    let (from, to) = inner.split_once("\",\"to\":\"")?;
    (parse_app_version(from).is_some() && parse_app_version(to).is_some())
        .then(|| (from.to_owned(), to.to_owned()))
}

/// What the marker an earlier window left says about this start.
#[derive(Debug, PartialEq, Eq)]
pub enum Marker {
    None,
    /// Restart the engine once.
    Finished,
    Unfinished(Option<String>),
}

/// Removes it, so each outcome is acted on once.
pub fn take_marker(paths: &Paths) -> Marker {
    let path = paths.app_update_marker_file();
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Marker::None,
        Err(error) => {
            eprintln!("ck-desktop: cannot read {}: {error}", path.display());
            String::new()
        }
    };
    if let Err(error) = std::fs::remove_file(&path) {
        eprintln!("ck-desktop: cannot remove {}: {error}", path.display());
    }
    classify_marker(&text, OWN_VERSION)
}

/// A newer build than the marker's version also means the update installed.
fn classify_marker(text: &str, own: &str) -> Marker {
    match parse_marker(text) {
        Some((_, to)) if to == own => Marker::Finished,
        Some((_, to)) if app_update::is_newer(own, &to) => Marker::None,
        Some((_, to)) => Marker::Unfinished(Some(to)),
        None => Marker::Unfinished(None),
    }
}

/// Shows, once, that the last update did not install.
pub fn report_unfinished(app: &tauri::AppHandle, version: Option<&str>) {
    let meant = version.map_or_else(|| "a newer version".to_owned(), |v| format!("CK Dev {v}"));
    let reason =
        format!("the update to {meant} did not finish; CK Dev {OWN_VERSION} is still installed");
    eprintln!("ck-desktop: {reason}");
    set_phase(app, Phase::Failed, Some(reason));
}

/// Stops the old engine once before boot. Failures before the stop leave it running;
/// only later ones are returned for the boot error banner.
pub async fn stop_engine_after_update(paths: &Paths) -> Result<(), Error> {
    match stop_old_engine(paths).await {
        Ok(_) => Ok(()),
        Err(Failed::Before(error)) => {
            eprintln!("ck-desktop: the engine was not restarted after the update: {error}");
            Ok(())
        }
        Err(Failed::After(error)) => Err(error),
    }
}

/// Before or after the old engine stopped.
enum Failed {
    Before(Error),
    After(Error),
}

/// Never asks the old engine for status (protocol may differ). A failure after the stop
/// becomes the boot error.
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

async fn replace_engine(paths: &Paths) -> Result<(), Failed> {
    let listed = stop_old_engine(paths).await?;
    crate::start_services(paths, listed)
        .await
        .map_err(Failed::After)
}

/// Checks that can fail without the engine come first.
async fn stop_old_engine(
    paths: &Paths,
) -> Result<Option<Vec<ck_core::service::ServiceId>>, Failed> {
    ck_core::hosts::program_path().map_err(Failed::Before)?;
    let listed = desired::load(paths).map_err(Failed::Before)?;
    let mut session = crate::live(paths);
    session.preflight().await.map_err(Failed::Before)?;
    // A refused stop leaves the old engine running, so only a timed-out stop is waited for.
    if let Err(error) = session.stop_supervisor().await
        && (error.code() == ErrorCode::StopFailed || !session.wait_until_stopped().await)
    {
        return Err(Failed::After(Error::Internal(format!(
            "the old engine did not stop ({error}), so the new one could not start"
        ))));
    }
    Ok(listed)
}

/// Only when our executable was replaced; services keep running (D32).
#[tauri::command]
pub async fn app_reopen(
    app: tauri::AppHandle,
    engine: tauri::State<'_, Engine>,
) -> Result<(), ErrorBody> {
    let _gate = engine.gate.lock().await;
    reopen(&app).await.map_err(|error| body(&error))
}

/// The caller holds the engine gate.
async fn reopen(app: &tauri::AppHandle) -> Result<(), Error> {
    if detect(None) != Some(Upgrade::App) {
        return Err(Error::Internal(
            "CK Dev was not replaced; there is nothing to reopen".to_owned(),
        ));
    }
    let program = new_program()?;
    instance::release(app).await;
    // No arguments, so the new window opens shown.
    Command::new(&program).spawn().map_err(|error| {
        Error::Internal(format!(
            "cannot start {}: {error}; open CK Dev again from the menu",
            program.display()
        ))
    })?;
    app.exit(0);
    Ok(())
}

/// The executable without the kernel's ` (deleted)` suffix, checked before releasing the guard.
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

    use super::{Marker, classify_marker, parse_marker, render_marker};

    #[test]
    fn the_marker_reads_back_only_its_own_form() {
        let written = render_marker("0.3.0", "0.3.1");
        assert_eq!(written, "{\"from\":\"0.3.0\",\"to\":\"0.3.1\"}\n");
        assert_eq!(
            parse_marker(&written),
            Some(("0.3.0".to_owned(), "0.3.1".to_owned()))
        );
        for other in [
            "",
            "{\"from\":\"0.3.0\",\"to\":\"0.3.1\"}",
            "{\"to\":\"0.3.1\",\"from\":\"0.3.0\"}\n",
            "{\"from\":\"0.3.0\",\"to\":\"0.3.1-ck1\"}\n",
            "{\"from\":\"0.3\",\"to\":\"0.3.1\"}\n",
            "{\"from\":\"0.3.0\",\"to\":\"0.3.1\",\"to\":\"9.9.9\"}\n",
        ] {
            assert_eq!(parse_marker(other), None, "{other:?}");
        }
    }

    #[test]
    fn a_marker_is_finished_at_its_version_and_nothing_above_it() {
        let written = render_marker("0.3.0", "0.3.1");
        assert_eq!(classify_marker(&written, "0.3.1"), Marker::Finished);
        assert_eq!(classify_marker(&written, "0.3.2"), Marker::None);
        assert_eq!(classify_marker(&written, "0.10.0"), Marker::None);
        assert_eq!(
            classify_marker(&written, "0.3.0"),
            Marker::Unfinished(Some("0.3.1".to_owned()))
        );
        assert_eq!(classify_marker("", "0.3.1"), Marker::Unfinished(None));
    }

    struct Dropped(Arc<AtomicBool>);

    impl Drop for Dropped {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    /// `instance::release` relies on this: awaiting an aborted task returns only after its future
    /// (and the guard it holds) is dropped.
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
            // Nothing awaited in between.
            assert!(dropped.load(Ordering::SeqCst));
        });
    }
}
