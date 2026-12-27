//! Upgrades and the app's own update: the two banners' detection and
//! actions (Restart the engine, Reopen CK Dev), and the in-app update from
//! the signed catalog's `app` entry (D33 as amended by D40).
//!
//! The offer comes from the catalog refresh of each app start (and of each
//! Refresh in the window), never from another source. Installing it is one
//! command, Linux only: download the package against the catalog's pins,
//! write `state/app-update.json`, elevate once with
//! `ck-desktop app-update-apply --catalog <file> --deb <file>` (root checks
//! both again, see `ck_core::app_update`), then reopen on the new version.
//! The new window reads the marker: its own version means the update
//! finished, and the old engine is stopped before the boot starts this
//! build's; an older own version means it did not, which is said once; a
//! newer one means there is nothing to say. Each step is a phase the window reads
//! ([`app_update_notice`]) and is told about (the [`EVENT`] event).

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

/// The event that carries each change of [`AppUpdateInfo`] (or `null`) to
/// the window.
pub const EVENT: &str = "app-update";

/// What this build is, for the offer and the marker.
const OWN_VERSION: &str = env!("CARGO_PKG_VERSION");

/// What the root helper is called in the password prompt and its messages.
#[cfg(target_os = "linux")]
const WHAT: &str = "the CK Dev update";

/// Where the in-app update is.
// Off Linux nothing installs, so only `Available` and `Failed` are made there.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// Offered; nothing has started.
    #[default]
    Available,
    /// The package is downloading and being checked against its pins.
    Downloading,
    /// The system password prompt is open (or root is checking the catalog
    /// and the package, before its copy exists).
    Password,
    /// Root has made its copy of the package and is installing it.
    Installing,
    /// The new version is installed; the window is reopening on it.
    Installed,
    /// The update stopped; `error` says why, and nothing was changed unless
    /// it says otherwise.
    Failed,
}

impl Phase {
    /// An install is running, so another one, or a new offer, must wait.
    fn busy(self) -> bool {
        matches!(self, Self::Downloading | Self::Password | Self::Installing)
    }
}

/// The offer and where its install is, for the window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AppUpdateInfo {
    /// `X.Y.Z`.
    version: String,
    /// The release page, rebuilt from the version.
    url: String,
    /// What changed, as signed; shown before the update.
    notes: String,
    /// The package's size in bytes.
    size: u64,
    /// Whether this window can install it itself: Linux, run from the
    /// package's own path, with pkexec present. Otherwise the window
    /// offers the release page only.
    can_install: bool,
    phase: Phase,
    error: Option<String>,
}

/// The offer of this app run and its install's phase; the one place the
/// window, the tray and the install command read and change.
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

/// Stores the offer a catalog refresh found, unless an install is running.
/// A new version starts over at `Available`; the same one keeps its phase,
/// so a message set at start (an update that did not finish) stays shown.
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

/// Moves the install to `phase` and tells the window.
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

/// What changed under this window, for `StatusInfo.upgrade`; `engine` is
/// the running engine's `hello` version and pid.
pub fn detect(engine: Option<(&str, u32)>) -> Option<Upgrade> {
    upgrade::detect(OWN_VERSION, engine)
}

/// The engine answers in another protocol version: older (or newer) code,
/// so it is an engine upgrade unless this window's own file was replaced.
pub fn detect_other_protocol() -> Option<Upgrade> {
    detect(None).or(Some(Upgrade::Engine))
}

/// The offer of this app start (blocking: it waits on the network). The
/// catalog is refreshed through the compiled trust and URL; when that
/// fails, the verified cache answers instead. Any error offers nothing and
/// prints one line.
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

/// Opens the offer's release page in the browser. The address is the one
/// the core rebuilt from the signed version, never taken from the window.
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

/// Whether this window can install an update itself: it runs from the
/// package's own path (never a development build, which would replace the
/// installed package) and pkexec exists, so the sudo fallback, which needs
/// a terminal, is never reached.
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

/// Whether pkexec is at the one path the elevation runs it from
/// (`ck_core::hosts::PKEXEC`), as an executable file.
#[cfg(target_os = "linux")]
fn pkexec_found() -> bool {
    use std::os::unix::fs::PermissionsExt;

    std::fs::metadata(ck_core::hosts::PKEXEC)
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

/// Installs the offer: downloads and checks the package, asks for the
/// password once, and reopens CK Dev on the new version. It holds the
/// engine gate, so no other prompt or engine action overlaps it. A failure
/// is both the answer and the `Failed` phase; on success the window closes
/// and the new one opens, so the answer is seldom read.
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
    // First: a package upgraded under this window reads as "reopen CK
    // Dev", not as a program outside the package.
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

/// The in-app update is Linux only: no other installer exists yet (D26).
#[cfg(not(target_os = "linux"))]
#[tauri::command]
pub fn app_update_install() -> Result<(), ErrorBody> {
    Err(body(&Error::Internal(
        "updating CK Dev from inside the app works on Linux only".to_owned(),
    )))
}

/// The blocking half of the install, in one closure so the downloaded
/// package lives until root has read it. The download and root's check
/// read the same cached catalog file.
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
    if launched.is_err() {
        // Nothing to report at the next start: this failure is shown now.
        if let Err(error) = std::fs::remove_file(&marker) {
            eprintln!("ck-desktop: cannot remove {}: {error}", marker.display());
        }
    }
    launched
}

/// A path for the helper's argument list, exactly: root must read the
/// same file, so a path that is not Unicode is refused, never rewritten.
#[cfg(target_os = "linux")]
fn utf8(path: &std::path::Path) -> Result<&str, Error> {
    path.to_str().ok_or_else(|| {
        Error::Internal(format!(
            "{} is not a Unicode path, so the update cannot name it",
            path.display()
        ))
    })
}

/// How the password step turns into the install step: pkexec gives no
/// signal once the password is accepted, but root's first change is its
/// own fresh folder under `/run` (`ck_core::app_update`'s staging folder,
/// `ck-dev-update.<random>`), which any user can see listed. A folder
/// already there before the prompt never counts.
#[cfg(target_os = "linux")]
mod linux {
    use std::collections::HashSet;
    use std::ffi::OsString;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    /// How often `/run` is listed while the prompt is open.
    const LOOK_EVERY: Duration = Duration::from_millis(250);

    /// Runs `elevated` and calls `copied` once, from another thread, when
    /// root's staging folder appears while it runs.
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
        let prefix = format!("{}-update.", ck_core::app_update::PACKAGE);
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

/// `state/app-update.json`: the versions before and after, written just
/// before the prompt. Both are strict `X.Y.Z`, so the form is fixed and
/// needs no escaping.
#[cfg(any(target_os = "linux", test))]
fn render_marker(from: &str, to: &str) -> String {
    format!("{{\"from\":\"{from}\",\"to\":\"{to}\"}}\n")
}

/// The marker's `(from, to)`, only when it is exactly what
/// [`render_marker`] writes.
fn parse_marker(text: &str) -> Option<(String, String)> {
    let inner = text.strip_prefix("{\"from\":\"")?.strip_suffix("\"}\n")?;
    let (from, to) = inner.split_once("\",\"to\":\"")?;
    (parse_app_version(from).is_some() && parse_app_version(to).is_some())
        .then(|| (from.to_owned(), to.to_owned()))
}

/// What the marker an earlier window left says about this start.
#[derive(Debug, PartialEq, Eq)]
pub enum Marker {
    /// No update was in flight.
    None,
    /// This build is the version the update installed: restart the engine
    /// once.
    Finished,
    /// The update did not install; the version it meant, when readable.
    Unfinished(Option<String>),
}

/// Reads and removes the marker, so each outcome is acted on once.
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

/// What the marker `text` means to a build at version `own`: its version is
/// the one the update installed; a newer one means the update did install
/// (and another came after), so there is nothing to say.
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

/// After an in-app update: the first half of the one engine restart the
/// update promised, before the boot talks to any engine. The old engine
/// (which may speak another protocol) is stopped, so the boot that follows
/// starts this build's engine as a launch does, with its own rules for
/// which services come back (the login setting included). A failure before
/// the stop leaves the old engine running, and the "Restart the engine"
/// banner still offers the restart; only one after the stop is returned,
/// for the boot error's banner.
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

/// Stops the old engine, then starts this build's with the saved list.
async fn replace_engine(paths: &Paths) -> Result<(), Failed> {
    let listed = stop_old_engine(paths).await?;
    crate::start_services(paths, listed)
        .await
        .map_err(Failed::After)
}

/// Stops the running engine and returns the saved list. The checks that
/// can fail without the engine come first: this build's own file (a
/// replaced app is reopened, not restarted), the saved list, and every
/// store the new engine reads, its CA included.
async fn stop_old_engine(
    paths: &Paths,
) -> Result<Option<Vec<ck_core::service::ServiceId>>, Failed> {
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
    Ok(listed)
}

/// Reopen CK Dev: only when this window's executable was replaced. Waits
/// for the engine action in flight, then [`reopen`]s; the engine and its
/// services keep running (D32).
#[tauri::command]
pub async fn app_reopen(
    app: tauri::AppHandle,
    engine: tauri::State<'_, Engine>,
) -> Result<(), ErrorBody> {
    let _gate = engine.gate.lock().await;
    reopen(&app).await.map_err(|error| body(&error))
}

/// Checks the new file at the same path, releases the window guard,
/// starts the new file and exits. The caller holds the engine gate.
async fn reopen(app: &tauri::AppHandle) -> Result<(), Error> {
    if detect(None) != Some(Upgrade::App) {
        return Err(Error::Internal(
            "CK Dev was not replaced; there is nothing to reopen".to_owned(),
        ));
    }
    let program = new_program()?;
    instance::release(app).await;
    // No arguments: the new window opens shown, never as a login start.
    Command::new(&program).spawn().map_err(|error| {
        Error::Internal(format!(
            "cannot start {}: {error}; open CK Dev again from the menu",
            program.display()
        ))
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

    use super::{Marker, classify_marker, parse_marker, render_marker};

    /// The marker reads back exactly as written, and anything else (another
    /// shape, a version that is not `X.Y.Z`) is not a marker.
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

    /// Only a build older than the marker's version says the update did not
    /// finish; its own version is the finished update, a newer one is
    /// nothing to report.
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
