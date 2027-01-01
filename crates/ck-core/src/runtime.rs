//! Runtime lifecycle shared by the CLI and the desktop bridge.
//!
//! [`RuntimeService`] is the only app-facing place that takes a signed
//! catalog and installs from it. It uses the trust the caller passes, the
//! transport the caller passes and a catalog URL; it never reads a key and
//! never writes to `catalog/`. An installed version is returned before
//! any catalog request, so installed runtimes keep working when the catalog is
//! expired or no longer lists them.
//!
//! **One version per slot (D32).** A slot is Nginx, MySQL, PostgreSQL,
//! Valkey, Mailpit, phpMyAdmin, Adminer or one PHP line. On Linux and macOS a slot holds one version: a second
//! install is refused ("update it instead"), and an update replaces the old
//! version in two steps around a check the caller runs:
//!
//! 1. [`RuntimeService::begin_update`] pins the old selection, writes
//!    `state/<slot>.pending`, installs the new version and selects it.
//! 2. The caller restarts the engine and checks the slot's service, then
//!    calls [`finish`] (removes the old version and the marker) or
//!    [`rollback`] (selects the old version again, then removes the new one
//!    when the update installed it).
//!
//! The selection is always written before anything is deleted, so an
//! interrupted step never leaves a selection naming a missing folder.
//! [`pending`] lists the markers a crash left, for the next launch to
//! resolve. At launch, each single slot (`SINGLE_SLOTS`) keeps its newest
//! installed version (MySQL, PostgreSQL and Valkey within their line):
//! [`switch_targets`] names a slot whose newest allowed version is not the
//! selected one, [`begin_switch`] is the offline first half of the update
//! to it, and [`prune_extras`] then removes only versions older than the
//! selection, never a newer one. PHP
//! patches already on disk are left for the user. Windows has no slots
//! yet (D26): installs there are not refused and the launch rule
//! does nothing.
//!
//! **Tools (`TOOLS`: Composer and Node)** have no slot and no service.
//! Installing one never stops the engine; [`RuntimeService::update_tool`]
//! installs the newest catalog version, then removes the older ones, with
//! no marker. The version in use is the newest installed one. Node is a
//! tool with lines ([`version::major_lined`]): one patch per major, side by
//! side; a second patch of an installed major is refused ("update it
//! instead"), and [`RuntimeService::update_line`] replaces only that
//! major's patch.

use std::path::PathBuf;
use std::time::SystemTime;
use std::{fs, io};

use serde::{Deserialize, Serialize};

use crate::catalog::schema::{RuntimeName, RuntimeVersion};
use crate::catalog::trust::Trust;
use crate::catalog::{self, Catalog};
use crate::config;
use crate::download::transport::Transport;
use crate::install::{self, InstallOutcome, InstalledRuntime};
use crate::launchers;
use crate::layout;
use crate::paths::Paths;
use crate::service::spec::ServiceId;
use crate::supervisor::{lock::InstanceLock, registry};
use crate::version::{self, PatchVersion};
use crate::{Error, Result};

/// One runtime install path over an isolated profile.
pub struct RuntimeService<'a> {
    paths: &'a Paths,
    trust: &'a Trust,
    transport: &'a dyn Transport,
    catalog_url: &'a str,
}

/// An update that has installed and selected its new version and waits for
/// the caller's check: [`finish`] keeps it, [`rollback`] undoes it. It is
/// also what `state/<slot>.pending` records, so [`pending`] can hand an
/// interrupted one to the next launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingUpdate {
    pub name: RuntimeName,
    /// The version selected before the update; [`finish`] removes it.
    pub previous: RuntimeVersion,
    /// The version the update installed and selected; [`rollback`] removes
    /// it when the update installed it.
    pub next: RuntimeVersion,
    /// Whether the update installed `next` itself. A PHP patch that was
    /// already on disk is the user's, so a rollback leaves it.
    pub installed_next: bool,
}

impl PendingUpdate {
    /// The service that checks this slot: `nginx`, `mysql`, `valkey`,
    /// `mailpit` or `php-<line>`; `nginx` for phpMyAdmin and Adminer, which
    /// it serves.
    pub fn service_id(&self) -> Result<ServiceId> {
        self.slot()?.service_id()
    }

    /// Whether `next` is the slot's selected version, so a service running
    /// the slot runs `next`.
    pub fn next_selected(&self, paths: &Paths) -> Result<bool> {
        let installed = install::installed(paths)?;
        Ok(self.slot()?.selected(paths, &installed)?.as_ref() == Some(&self.next))
    }

    /// Whether the update can only go forward: `previous` is gone while
    /// `next` is installed and selected, so a rollback has nothing to go
    /// back to and [`finish`] just drops the marker.
    pub fn only_next_remains(&self, paths: &Paths) -> Result<bool> {
        Ok(
            install::installed_path(paths, &self.name, &self.previous)?.is_none()
                && install::installed_path(paths, &self.name, &self.next)?.is_some()
                && self.next_selected(paths)?,
        )
    }

    fn slot(&self) -> Result<VersionSlot> {
        let (slot, _) = VersionSlot::new(&self.name, &self.next)?;
        let (previous, _) = VersionSlot::new(&self.name, &self.previous)?;
        if previous.stem() != slot.stem() {
            return Err(Error::Internal(format!(
                "the update of {} from {} to {} crosses a line",
                self.name, self.previous, self.next
            )));
        }
        Ok(slot)
    }
}

/// `state/<slot>.pending`.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    version: u32,
    name: RuntimeName,
    previous: RuntimeVersion,
    next: RuntimeVersion,
    installed_next: bool,
}

/// The marker's schema version.
const MARKER_VERSION: u32 = 1;

/// The one PostgreSQL major CK Dev runs (D53): a later major needs a new
/// data folder and a dump and restore, so neither a fresh install nor an
/// update moves past it while the catalog lists a newer one.
pub(crate) const POSTGRESQL_MAJOR: &str = "18";

impl<'a> RuntimeService<'a> {
    /// Creates the data folders and binds the install path to one profile,
    /// trust set, transport and catalog URL.
    pub fn new(
        paths: &'a Paths,
        trust: &'a Trust,
        transport: &'a dyn Transport,
        catalog_url: &'a str,
    ) -> Result<Self> {
        layout::ensure(paths)?;
        Ok(Self {
            paths,
            trust,
            transport,
            catalog_url,
        })
    }

    /// Installs `name` `version` after refreshing the signed catalog.
    ///
    /// Adminer is refused before any request while no PHP 8.0 or newer is
    /// installed ([`check_install`]).
    ///
    /// A version already on disk returns [`InstallOutcome::AlreadyPresent`]
    /// without fetching the catalog. On Linux and macOS a slot that already
    /// holds another version (a single slot, or the same PHP line) is refused
    /// before any request: "… is already installed; update it instead".
    /// Another PHP line is a slot of its own (D11). `clock` is sampled once
    /// after the fetch, for the catalog's expiry check, and again before the
    /// artifact is selected. A refresh failure is returned to the caller:
    /// the cached catalog is left on disk but this call does not fall back
    /// to it.
    pub fn install<F>(&self, name: &str, version: &str, clock: F) -> Result<InstallOutcome>
    where
        F: Fn() -> SystemTime,
    {
        let name = RuntimeName::new(name)?;
        let version = RuntimeVersion::new(version)?;
        refreshed(
            self.paths,
            self.install_checked(&name, &version, None, clock),
        )
    }

    /// Installs the newest version of a single slot (`SINGLE_SLOTS`) or a
    /// tool (`TOOLS`) the signed catalog offers this computer, and returns
    /// it with the outcome; for PostgreSQL the newest of
    /// [`POSTGRESQL_MAJOR`]. PHP, Node and every other runtime need an
    /// explicit version: a PHP line or a Node major is the user's choice.
    pub fn install_newest<F>(
        &self,
        name: &str,
        clock: F,
    ) -> Result<(RuntimeVersion, InstallOutcome)>
    where
        F: Fn() -> SystemTime,
    {
        let name = RuntimeName::new(name)?;
        check_install(self.paths, name.as_str())?;
        let unnamed_allowed = SINGLE_SLOTS.contains(&name.as_str())
            || (is_tool(name.as_str()) && !version::major_lined(name.as_str()));
        if !unnamed_allowed {
            return Err(Error::Internal(format!(
                "{name} needs a version; choose one of the catalog's {name} versions"
            )));
        }
        let catalog = self.refresh(&clock)?;
        let newest = if name.as_str() == "postgresql" {
            catalog::listing::newest_in_line(&catalog, &name, POSTGRESQL_MAJOR)
        } else {
            catalog::listing::newest(&catalog, &name)
        };
        let version = newest.ok_or_else(|| {
            Error::Internal(format!("the catalog offers no {name} for this computer"))
        })?;
        let outcome = refreshed(
            self.paths,
            self.install_checked(&name, &version, Some(catalog), clock),
        )?;
        Ok((version, outcome))
    }

    fn install_checked<F>(
        &self,
        name: &RuntimeName,
        version: &RuntimeVersion,
        catalog: Option<Catalog>,
        clock: F,
    ) -> Result<InstallOutcome>
    where
        F: Fn() -> SystemTime,
    {
        if let Some(path) = install::installed_path(self.paths, name, version)? {
            return Ok(InstallOutcome::AlreadyPresent(path));
        }
        check_install(self.paths, name.as_str())?;
        if is_tool(name.as_str()) && version::major_lined(name.as_str()) {
            refuse_line_taken(self.paths, name, version)?;
        }
        if !has_slots(name) {
            return self.install_version(name, version, catalog, clock);
        }
        let (slot, _) = VersionSlot::new(name, version)?;
        // Checked before the lock too, so a refused install says so even
        // while the engine runs; checked again under it.
        refuse_occupied(self.paths, name, &slot)?;
        let _lock = maintenance_lock(self.paths, &slot)?;
        if let Some(path) = install::installed_path(self.paths, name, version)? {
            return Ok(InstallOutcome::AlreadyPresent(path));
        }
        refuse_occupied(self.paths, name, &slot)?;
        self.install_version(name, version, catalog, clock)
    }

    /// An update only for the install tests' fixtures: the
    /// window and the CLI update through `service::restart::update_in_place`.
    /// [`Self::begin_update`] without the check, so the old version stays on
    /// disk beside the new selection and no marker is left.
    #[cfg(all(test, unix))]
    pub(crate) fn update<F>(&self, name: &str, version: &str, clock: F) -> Result<()>
    where
        F: Fn() -> SystemTime,
    {
        if let Some(update) = self.begin_update(name, version, clock)? {
            remove_marker(self.paths, &update.slot()?)?;
        }
        Ok(())
    }

    /// The first half of an update, with the supervisor stopped: installs
    /// `version` and selects it, recording `state/<slot>.pending`. `None`
    /// when `version` is already the selected one. A version already on
    /// disk is used as it is, with no catalog request ([`begin_switch`]
    /// without the install).
    ///
    /// Refused unless `version` is newer than the selected version of its
    /// slot. PHP, MySQL, PostgreSQL and Valkey stay within their line
    /// (MySQL 8.4 moves only to a newer 8.4, PostgreSQL 18 to a newer 18);
    /// Nginx, Mailpit, phpMyAdmin and Adminer move to any newer version. An update already
    /// pending for the slot is refused until it is finished or rolled back.
    ///
    /// Order: the old selection is pinned, the marker is written, the new
    /// version is installed, then selected. A failed install removes the
    /// marker and leaves the old selection; a crash leaves the marker for
    /// [`pending`].
    pub fn begin_update<F>(
        &self,
        name: &str,
        version: &str,
        clock: F,
    ) -> Result<Option<PendingUpdate>>
    where
        F: Fn() -> SystemTime,
    {
        let install = |name: &RuntimeName, version: &RuntimeVersion| {
            self.install_version(name, version, None, &clock).map(drop)
        };
        refreshed(self.paths, begin(self.paths, name, version, Some(&install)))
    }

    fn refresh<F>(&self, clock: &F) -> Result<Catalog>
    where
        F: Fn() -> SystemTime,
    {
        catalog::refresh_with(
            self.paths,
            self.trust,
            self.transport,
            self.catalog_url,
            clock,
        )
    }

    fn install_version<F>(
        &self,
        name: &RuntimeName,
        version: &RuntimeVersion,
        catalog: Option<Catalog>,
        clock: F,
    ) -> Result<InstallOutcome>
    where
        F: Fn() -> SystemTime,
    {
        if let Some(path) = install::installed_path(self.paths, name, version)? {
            return Ok(InstallOutcome::AlreadyPresent(path));
        }
        let catalog = match catalog {
            Some(catalog) => catalog,
            None => self.refresh(&clock)?,
        };
        install::install(self.paths, &catalog, self.transport, name, version, clock())
    }

    /// The installed versions, sorted. This touches no catalog and no network.
    pub fn installed(&self) -> Result<Vec<InstalledRuntime>> {
        install::installed(self.paths)
    }

    /// Brings a tool (`TOOLS`) to the newest version the signed catalog
    /// offers this computer: installs it (verified like every install),
    /// then removes every installed version older than it, and returns the
    /// version with what was removed. A version newer than the catalog's is
    /// left. The engine is never stopped and no marker is written: no
    /// service runs a tool, and a removal that fails leaves an older
    /// version that the newest one still wins over.
    pub fn update_tool<F>(
        &self,
        name: &str,
        clock: F,
    ) -> Result<(RuntimeVersion, Vec<InstalledRuntime>)>
    where
        F: Fn() -> SystemTime,
    {
        let name = RuntimeName::new(name)?;
        if !is_tool(name.as_str()) {
            return Err(Error::Internal(format!("{name} is not a tool")));
        }
        if version::major_lined(name.as_str()) {
            return Err(Error::Internal(format!(
                "{name} updates within one major; name the major to update"
            )));
        }
        let catalog = self.refresh(&clock)?;
        let newest = catalog::listing::newest(&catalog, &name).ok_or_else(|| {
            Error::Internal(format!("the catalog offers no {name} for this computer"))
        })?;
        self.install_version(&name, &newest, Some(catalog), clock)?;
        let kept = version_number(&name, &newest)?;
        let removed = refreshed(self.paths, remove_older(self.paths, &name, &kept))?;
        Ok((newest, removed))
    }

    /// Brings one line of a tool with lines (Node's major, `"22"`) to the
    /// newest patch the signed catalog offers this computer in that line:
    /// installs it, then removes that line's older patch, and returns the
    /// version in use with what was removed. The other lines stay. Refused
    /// when the line is not installed. An installed patch at or above the
    /// catalog's newest is kept as it is, with nothing installed, so a line
    /// never holds two patches. No service runs a tool, so the engine is
    /// never stopped.
    pub fn update_line<F>(
        &self,
        name: &str,
        line: &str,
        clock: F,
    ) -> Result<(RuntimeVersion, Vec<InstalledRuntime>)>
    where
        F: Fn() -> SystemTime,
    {
        let name = RuntimeName::new(name)?;
        if !is_tool(name.as_str()) || !version::major_lined(name.as_str()) {
            return Err(Error::Internal(format!("{name} has no lines to update")));
        }
        let installed = install::installed(self.paths)?;
        let Some(current) = newest_by_line(&installed, name.as_str())
            .into_iter()
            .find(|(installed_line, _)| installed_line == line)
            .map(|(_, runtime)| runtime.version.clone())
        else {
            return Err(Error::Internal(format!(
                "{name} {} is not installed; install it first",
                crate::error::escape_untrusted(line)
            )));
        };
        let catalog = self.refresh(&clock)?;
        let newest = catalog::listing::newest_in_line(&catalog, &name, line).ok_or_else(|| {
            Error::Internal(format!(
                "the catalog offers no {name} {line} for this computer"
            ))
        })?;
        if version_number(&name, &newest)? <= version_number(&name, &current)? {
            return Ok((current, Vec::new()));
        }
        self.install_version(&name, &newest, Some(catalog), clock)?;
        if name.as_str() == "node" {
            // Best effort, before the old folder goes: the update is done
            // either way, and `corepack enable` writes the links again.
            let _ = launchers::repoint_node_links(
                self.paths,
                line,
                &self.paths.runtime_dir(&name, &current),
                &self.paths.runtime_dir(&name, &newest),
            );
        }
        let kept = version_number(&name, &newest)?;
        let removed = refreshed(self.paths, remove_older(self.paths, &name, &kept))?;
        Ok((newest, removed))
    }
}

/// [`RuntimeService::begin_update`] for a version already on disk, with no
/// catalog and no network: the launch's switch to the newest installed
/// version. The same rules, marker and order; refused before the marker
/// when `version` is not installed. The update never installed `version`,
/// so a [`rollback`] leaves it on disk.
pub fn begin_switch(paths: &Paths, name: &str, version: &str) -> Result<Option<PendingUpdate>> {
    refreshed(paths, begin(paths, name, version, None))
}

/// Removes every installed version of `name` that `kept` is an update of
/// ([`update_allowed`]), and returns them: every older Composer, but only
/// the older patches of `kept`'s own Node major, so the other majors stay.
fn remove_older(
    paths: &Paths,
    name: &RuntimeName,
    kept: &PatchVersion,
) -> Result<Vec<InstalledRuntime>> {
    let mut removed = Vec::new();
    for runtime in install::installed(paths)? {
        let older = runtime.name == *name
            && PatchVersion::parse_runtime(name.as_str(), runtime.version.as_str())
                .is_some_and(|version| update_allowed(name.as_str(), &version, kept));
        if older {
            remove_version(paths, &runtime.name, &runtime.version)?;
            removed.push(runtime);
        }
    }
    Ok(removed)
}

/// `result`, after the terminal commands' scripts are rewritten for what is
/// now installed and selected. Done whatever the result, because a failed
/// step may have changed either. A failed rewrite is not the change's
/// failure: the scripts are written again at the next start or launch.
fn refreshed<T>(paths: &Paths, result: Result<T>) -> Result<T> {
    let _ = launchers::refresh(paths);
    result
}

/// The installer an update uses for a version not on disk; `None` for a
/// switch, which refuses one.
type Fetch<'a> = Option<&'a dyn Fn(&RuntimeName, &RuntimeVersion) -> Result<()>>;

/// The one body of [`RuntimeService::begin_update`] and [`begin_switch`].
fn begin(
    paths: &Paths,
    name: &str,
    version: &str,
    fetch: Fetch<'_>,
) -> Result<Option<PendingUpdate>> {
    let name = RuntimeName::new(name)?;
    let version = RuntimeVersion::new(version)?;
    let (slot, target) = VersionSlot::new(&name, &version)?;
    let _lock = maintenance_lock(paths, &slot)?;
    if read_marker(paths, &slot)?.is_some() {
        return Err(Error::Internal(format!(
            "an earlier update of {name} did not finish; it is resolved the next time \
             {} opens, then try again",
            crate::branding::DISPLAY_NAME
        )));
    }
    let installed = install::installed(paths)?;
    let current = slot.selected(paths, &installed)?.ok_or_else(|| {
        Error::Internal(format!(
            "{name} is not installed for this version; install {name} {version} first"
        ))
    })?;
    if current == version {
        return Ok(None);
    }
    let current_number = version_number(&name, &current)?;
    if target <= current_number {
        return Err(Error::Internal(format!(
            "{name} {version} is not newer than {current}"
        )));
    }
    if !update_allowed(name.as_str(), &current_number, &target) {
        return Err(Error::Internal(format!(
            "{name} updates stay within the {} line; {version} is not in it",
            version::line_of(name.as_str(), &current_number)
        )));
    }
    let on_disk = install::installed_path(paths, &name, &version)?.is_some();
    if !on_disk && fetch.is_none() {
        return Err(Error::NotInstalled {
            name: name.to_string(),
            version: version.to_string(),
        });
    }

    // The old selection is written first, so a profile that relied on
    // the newest-version default keeps running the old version if this
    // stops anywhere below.
    write_selection(paths, &slot, &current)?;
    let update = PendingUpdate {
        installed_next: !on_disk,
        name,
        previous: current,
        next: version,
    };
    write_marker(paths, &slot, &update)?;
    if let Some(fetch) = fetch
        && let Err(error) = fetch(&update.name, &update.next)
    {
        // The install removed its own staging, so the old selection is
        // all that is left. The marker would only send a later launch
        // to roll back nothing.
        let _ = remove_marker(paths, &slot);
        return Err(error);
    }
    if let Err(error) = write_selection(paths, &slot, &update.next) {
        // Still the old selection: undo the install while the lock is
        // held. Best effort; the marker stays if this fails.
        if undo(paths, &slot, &update).is_ok() {
            let _ = remove_marker(paths, &slot);
        }
        return Err(error);
    }
    Ok(Some(update))
}

/// Undoes [`RuntimeService::begin_update`] or [`begin_switch`] with the
/// supervisor stopped:
/// selects `previous` again, then removes `next` when the update installed
/// it, then removes the marker. Safe to repeat. Refused while the
/// supervisor runs or the slot's service has a record, and when `previous`
/// is no longer installed (a selection must never name a missing folder);
/// the marker then stays.
pub fn rollback(paths: &Paths, update: &PendingUpdate) -> Result<()> {
    let slot = update.slot()?;
    let _lock = maintenance_lock(paths, &slot)?;
    let undone = undo(paths, &slot, update);
    refreshed(paths, undone)?;
    remove_marker(paths, &slot)
}

/// Keeps a checked update: removes `previous` and the marker. Safe to
/// repeat, and safe while the supervisor runs, because `previous` is no
/// longer selected; refused when `next` is not the selected version, so the
/// version that runs is never the one removed. The caller has seen the
/// slot's service reach `Running` on `next`.
pub fn finish(paths: &Paths, update: &PendingUpdate) -> Result<()> {
    let slot = update.slot()?;
    let installed = install::installed(paths)?;
    if slot.selected(paths, &installed)?.as_ref() != Some(&update.next) {
        return Err(Error::Internal(format!(
            "{} {} is not the selected version, so {} stays; roll the update back instead",
            update.name, update.next, update.previous
        )));
    }
    if update.previous != update.next {
        refreshed(paths, remove_version(paths, &update.name, &update.previous))?;
    }
    remove_marker(paths, &slot)
}

/// The updates an interrupted run left: one per `state/<slot>.pending`.
/// A marker that cannot be read is an error, never skipped.
pub fn pending(paths: &Paths) -> Result<Vec<PendingUpdate>> {
    let dir = paths.state_dir();
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(Error::io("read", dir, e)),
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| Error::io("read", &dir, e))?;
        let file_name = entry.file_name();
        let Some(stem) = file_name
            .to_str()
            .and_then(|text| text.strip_suffix(layout::PENDING_SUFFIX))
        else {
            continue;
        };
        if stem.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let update = parse_marker(&path)?;
        if update.slot()?.stem() != stem {
            return Err(Error::Internal(format!(
                "{} records an update of another slot",
                path.display()
            )));
        }
        found.push(update);
    }
    found.sort_by(|a, b| (&a.name, &a.next).cmp(&(&b.name, &b.next)));
    Ok(found)
}

/// Removes the single slots' versions older than the selected one, and
/// returns what it removed. A version newer than the selected one is never
/// removed, and a slot that still holds a newer version its update rule
/// allows ([`switch_targets`]) is left whole: the launch switches to that
/// version first, and a switch whose check failed keeps both. PHP is never
/// touched: patches already on disk are the user's (owner decision, round
/// 25). The selected version is written to its selection file first, and
/// a slot with an unfinished update is skipped, so its rollback target
/// stays. A slot whose service is in `active` (running, starting or
/// stopping) is skipped too: it may still run a version that was selected
/// before, and its folder is not removed under it. The selection is read
/// again just before each removal, so a version selected in the meantime
/// stays. A slot without a selection file is left whole. Does nothing on
/// Windows, which has no selection files yet (D26).
pub fn prune_extras(paths: &Paths, active: &[ServiceId]) -> Result<Vec<InstalledRuntime>> {
    let mut removed = Vec::new();
    if !cfg!(unix) {
        return Ok(removed);
    }
    let installed = install::installed(paths)?;
    for slot in VersionSlot::singles() {
        if active.contains(&slot.service_id()?) || read_marker(paths, &slot)?.is_some() {
            continue;
        }
        // Without a selection file nothing chose a version yet, so none is
        // an extra.
        if fs::symlink_metadata(slot.selection_path(paths)).is_err() {
            continue;
        }
        if newer_allowed(paths, &slot, &installed)?.is_some() {
            continue;
        }
        let Some(selected) = slot.selected(paths, &installed)? else {
            continue;
        };
        let Some(kept) = PatchVersion::parse_runtime(slot.name(), selected.as_str()) else {
            continue;
        };
        let older: Vec<&InstalledRuntime> = installed
            .iter()
            .filter(|runtime| {
                slot.includes(runtime)
                    && PatchVersion::parse_runtime(slot.name(), runtime.version.as_str())
                        .is_some_and(|version| version < kept)
            })
            .collect();
        if older.is_empty() {
            continue;
        }
        write_selection(paths, &slot, &selected)?;
        for extra in older {
            let now = slot.selected(paths, &install::installed(paths)?)?;
            if now.as_ref() != Some(&selected) || read_marker(paths, &slot)?.is_some() {
                break;
            }
            refreshed(paths, remove_version(paths, &extra.name, &extra.version))?;
            removed.push(extra.clone());
        }
    }
    Ok(removed)
}

/// The launch's switches: for each single slot, the newest installed
/// version the update rule allows from the selected one, when it is newer
/// (any newer Nginx, Mailpit, phpMyAdmin or Adminer; MySQL and Valkey within their line),
/// compared as numbers.
/// A slot whose service is in `skip` (it is up, so the Update action does
/// this on request) or that has an unfinished update has none. Reads only;
/// nothing on Windows (D26).
pub fn switch_targets(paths: &Paths, skip: &[ServiceId]) -> Result<Vec<InstalledRuntime>> {
    let mut targets = Vec::new();
    if !cfg!(unix) {
        return Ok(targets);
    }
    let installed = install::installed(paths)?;
    for slot in VersionSlot::singles() {
        if skip.contains(&slot.service_id()?) || read_marker(paths, &slot)?.is_some() {
            continue;
        }
        if let Some(target) = newer_allowed(paths, &slot, &installed)? {
            targets.push(target.clone());
        }
    }
    Ok(targets)
}

/// The newest installed version of `slot` the update rule allows from its
/// selection, when there is one. A folder name that is not a patch version
/// is never a target.
fn newer_allowed<'a>(
    paths: &Paths,
    slot: &VersionSlot,
    installed: &'a [InstalledRuntime],
) -> Result<Option<&'a InstalledRuntime>> {
    let Some(selected) = slot.selected(paths, installed)? else {
        return Ok(None);
    };
    let Some(current) = PatchVersion::parse_runtime(slot.name(), selected.as_str()) else {
        return Ok(None);
    };
    Ok(installed
        .iter()
        .filter(|runtime| slot.includes(runtime))
        .filter_map(|runtime| {
            PatchVersion::parse_runtime(slot.name(), runtime.version.as_str())
                .map(|version| (version, runtime))
        })
        .filter(|(version, runtime)| update_allowed(runtime.name.as_str(), &current, version))
        .max_by(|(a, _), (b, _)| a.cmp(b))
        .map(|(_, runtime)| runtime))
}

/// Whether installing `name` (`version`, or the newest when `None`) would
/// add a version to an empty slot, which takes the maintenance lock, so the
/// engine has to stop around it. False when the slot already holds a
/// version (the install is then present or refused), for a runtime without
/// slots, and for a name or version the install refuses on its own.
pub fn install_changes_slot(paths: &Paths, name: &str, version: Option<&str>) -> Result<bool> {
    let Ok(name) = RuntimeName::new(name) else {
        return Ok(false);
    };
    if !has_slots(&name) {
        return Ok(false);
    }
    let installed = install::installed(paths)?;
    let Some(version) = version else {
        return Ok(SINGLE_SLOTS.contains(&name.as_str())
            && !installed.iter().any(|runtime| runtime.name == name));
    };
    let Ok(version) = RuntimeVersion::new(version) else {
        return Ok(false);
    };
    let Ok((slot, _)) = VersionSlot::new(&name, &version) else {
        return Ok(false);
    };
    Ok(!installed.iter().any(|runtime| slot.includes(runtime)))
}

/// Whether `name` has version slots here, so selecting, uninstalling or
/// updating it changes what the engine runs: PHP and the single slots on
/// Linux and macOS.
pub fn has_version_slots(name: &str) -> bool {
    RuntimeName::new(name).is_ok_and(|name| has_slots(&name))
}

/// Selects an installed version of a slot without using the catalog.
pub fn select(paths: &Paths, name: &str, version: &str) -> Result<()> {
    let name = RuntimeName::new(name)?;
    let version = RuntimeVersion::new(version)?;
    let (slot, _) = VersionSlot::new(&name, &version)?;
    let _lock = maintenance_lock(paths, &slot)?;
    let installed = install::installed(paths)?;
    if !installed
        .iter()
        .any(|runtime| runtime.name == name && runtime.version == version)
    {
        return Err(Error::NotInstalled {
            name: name.to_string(),
            version: version.to_string(),
        });
    }
    refreshed(paths, write_selection(paths, &slot, &version))
}

/// Removes an installed version of a slot offline. Removing a selected version
/// with siblings requires an explicit switch first, and a version an
/// unfinished update names stays until that update is resolved. A tool's
/// version is removed directly: no service runs it.
pub fn uninstall(paths: &Paths, name: &str, version: &str) -> Result<()> {
    let name = RuntimeName::new(name)?;
    let version = RuntimeVersion::new(version)?;
    if is_tool(name.as_str()) {
        return refreshed(paths, install::uninstall(paths, &name, &version));
    }
    let (slot, _) = VersionSlot::new(&name, &version)?;
    let _lock = maintenance_lock(paths, &slot)?;
    if let Some(update) = read_marker(paths, &slot)?
        && (update.previous == version || update.next == version)
    {
        return Err(Error::Internal(format!(
            "{name} {version} is part of an unfinished update ({} to {}); it is resolved \
             the next time {} opens, then try again",
            update.previous,
            update.next,
            crate::branding::DISPLAY_NAME
        )));
    }
    let installed = install::installed(paths)?;
    let mut versions = installed.iter().filter(|runtime| slot.includes(runtime));
    if !versions.clone().any(|runtime| runtime.version == version) {
        return Err(Error::NotInstalled {
            name: name.to_string(),
            version: version.to_string(),
        });
    }
    if slot.selected(paths, &installed)?.as_ref() == Some(&version) {
        if versions.nth(1).is_some() {
            return Err(Error::Internal(format!(
                "{name} {version} is the selected version and others are installed; \
                 uninstall the others first"
            )));
        }
        // Clear before removal: if removal fails, the only installed patch
        // remains selected by default. A later fresh install has no stale pin.
        let path = slot.selection_path(paths);
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(Error::io("remove", path, e)),
        }
    }
    refreshed(paths, install::uninstall(paths, &name, &version))
}

/// Lists installed versions, marking the selected PHP patches, the
/// selected version of each single slot and the newest version of each
/// tool.
pub fn installed_with_selection(paths: &Paths) -> Result<Vec<(InstalledRuntime, bool)>> {
    let mut installed = install::installed(paths)?;
    let (php, singles) = match selected_versions(paths, &installed) {
        Ok(selected) => selected,
        Err(error) => {
            // An update can publish its new selection just after the first
            // directory scan. Retry only if the installed versions changed.
            let refreshed = install::installed(paths)?;
            if refreshed == installed {
                return Err(error);
            }
            installed = refreshed;
            selected_versions(paths, &installed)?
        }
    };
    Ok(installed
        .into_iter()
        .map(|runtime| {
            let active = match runtime.name.as_str() {
                "php" => php.iter().any(|line| line.version == runtime.version),
                name => singles
                    .iter()
                    .any(|(single, version)| *single == name && *version == runtime.version),
            };
            (runtime, active)
        })
        .collect())
}

/// The selected PHP patch of each line, and the selected version of each
/// single slot and the newest of each tool that has one installed (of each
/// installed line, for a tool with lines).
type Selections = (Vec<config::PhpLine>, Vec<(&'static str, RuntimeVersion)>);

fn selected_versions(paths: &Paths, installed: &[InstalledRuntime]) -> Result<Selections> {
    if !cfg!(unix) {
        return Ok((Vec::new(), Vec::new()));
    }
    let mut singles = Vec::new();
    for name in SINGLE_SLOTS {
        if let Some(selected) = registry::selected(paths, installed, name)? {
            singles.push((name, selected.version.clone()));
        }
    }
    for name in TOOLS {
        if version::major_lined(name) {
            for (_, newest) in newest_by_line(installed, name) {
                singles.push((name, newest.version.clone()));
            }
        } else if let Some(newest) = registry::newest(installed, name) {
            singles.push((name, newest.version.clone()));
        }
    }
    Ok((config::php_lines(paths, installed)?, singles))
}

/// The runtimes that hold one version in one slot, beside the PHP lines, in
/// the order the launch handles them. Each installs its newest catalog
/// version when none is named, and selects it in `state/<name>.active`.
pub(crate) const SINGLE_SLOTS: [&str; 7] = [
    "nginx",
    "mysql",
    "postgresql",
    "valkey",
    "mailpit",
    "phpmyadmin",
    "adminer",
];

/// Refuses, before anything stops or is fetched, an install whose
/// requirement is missing: Adminer needs a PHP 8.0 or newer installed
/// (`adminer::check_install`). Every other runtime passes. The CLI and the
/// window call it before they stop the engine for an install.
pub fn check_install(paths: &Paths, name: &str) -> Result<()> {
    match name {
        "adminer" => crate::adminer::check_install(paths),
        _ => Ok(()),
    }
}

/// The runtimes that are tools: no slot, no service, no selection file.
/// The newest installed version is the one in use; for a tool with lines
/// ([`version::major_lined`]: Node), the newest of each line.
pub const TOOLS: [&str; 2] = ["composer", "node"];

/// The newest installed version of each line of `name`, by line, the
/// lines in ascending numeric order: for Node, the patch each installed
/// major runs. A folder name that is not a version of `name` is left out.
pub(crate) fn newest_by_line<'a>(
    installed: &'a [InstalledRuntime],
    name: &str,
) -> Vec<(String, &'a InstalledRuntime)> {
    let mut lines: Vec<(PatchVersion, String, &InstalledRuntime)> = Vec::new();
    for runtime in installed
        .iter()
        .filter(|runtime| runtime.name.as_str() == name)
    {
        let Some(parsed) = PatchVersion::parse_runtime(name, runtime.version.as_str()) else {
            continue;
        };
        let line = version::line_of(name, &parsed);
        match lines.iter_mut().find(|(_, kept, _)| *kept == line) {
            Some(entry) if parsed > entry.0 => *entry = (parsed, line, runtime),
            Some(_) => {}
            None => lines.push((parsed, line, runtime)),
        }
    }
    lines.sort_by(|a, b| a.0.cmp(&b.0));
    lines
        .into_iter()
        .map(|(_, line, runtime)| (line, runtime))
        .collect()
}

/// Refuses a second patch in a line of a tool with lines (a Node major)
/// that already holds one: the same message a slot gives.
fn refuse_line_taken(paths: &Paths, name: &RuntimeName, version: &RuntimeVersion) -> Result<()> {
    let wanted = version_number(name, version)?;
    let line = version::line_of(name.as_str(), &wanted);
    let installed = install::installed(paths)?;
    match newest_by_line(&installed, name.as_str())
        .into_iter()
        .find(|(installed_line, _)| *installed_line == line)
    {
        Some((_, current)) => Err(Error::Internal(format!(
            "{name} {} is already installed; update it instead",
            current.version
        ))),
        None => Ok(()),
    }
}

/// Whether `name` is a tool (`TOOLS`): a change to it never stops the
/// engine.
pub fn is_tool(name: &str) -> bool {
    TOOLS.contains(&name)
}

enum VersionSlot {
    Php(String),
    Nginx,
    Mysql,
    Postgresql,
    Valkey,
    Mailpit,
    Phpmyadmin,
    Adminer,
}

impl VersionSlot {
    fn new(name: &RuntimeName, version: &RuntimeVersion) -> Result<(Self, PatchVersion)> {
        let single = Self::single(name.as_str());
        if !cfg!(unix) || (name.as_str() != "php" && single.is_none()) {
            return Err(Error::Internal(
                "this operation is available only for PHP, Nginx, MySQL, PostgreSQL, Valkey, \
                 Mailpit, phpMyAdmin and Adminer on Linux and macOS"
                    .to_owned(),
            ));
        }
        let parsed = version_number(name, version)?;
        let slot = match single {
            Some(slot) => slot,
            None => {
                let line = version::line_of(name.as_str(), &parsed);
                config::check_php_port(&line)?;
                Self::Php(line)
            }
        };
        Ok((slot, parsed))
    }

    /// The single slot named `name`; `None` for PHP and every other runtime.
    fn single(name: &str) -> Option<Self> {
        match name {
            "nginx" => Some(Self::Nginx),
            "mysql" => Some(Self::Mysql),
            "postgresql" => Some(Self::Postgresql),
            "valkey" => Some(Self::Valkey),
            "mailpit" => Some(Self::Mailpit),
            "phpmyadmin" => Some(Self::Phpmyadmin),
            "adminer" => Some(Self::Adminer),
            _ => None,
        }
    }

    /// Every single slot, in [`SINGLE_SLOTS`] order.
    fn singles() -> impl Iterator<Item = Self> {
        SINGLE_SLOTS.into_iter().filter_map(Self::single)
    }

    /// The runtime the slot holds.
    fn name(&self) -> &'static str {
        match self {
            Self::Php(_) => "php",
            Self::Nginx => "nginx",
            Self::Mysql => "mysql",
            Self::Postgresql => "postgresql",
            Self::Valkey => "valkey",
            Self::Mailpit => "mailpit",
            Self::Phpmyadmin => "phpmyadmin",
            Self::Adminer => "adminer",
        }
    }

    fn includes(&self, runtime: &InstalledRuntime) -> bool {
        match self {
            Self::Php(line) => {
                runtime.name.as_str() == "php"
                    && PatchVersion::parse_runtime("php", runtime.version.as_str())
                        .is_some_and(|parsed| version::line_of("php", &parsed) == *line)
            }
            _ => runtime.name.as_str() == self.name(),
        }
    }

    fn selected(
        &self,
        paths: &Paths,
        installed: &[InstalledRuntime],
    ) -> Result<Option<RuntimeVersion>> {
        match self {
            Self::Php(line) => Ok(config::php_lines(paths, installed)?
                .into_iter()
                .find(|selected| selected.line == *line)
                .map(|selected| selected.version)),
            _ => Ok(registry::selected(paths, installed, self.name())?
                .map(|selected| selected.version.clone())),
        }
    }

    /// The slot's file stem in `state/`: a single slot's runtime name or
    /// `php-<line>`, shared by its `.active` selection and its `.pending`
    /// marker.
    fn stem(&self) -> String {
        match self {
            Self::Php(line) => format!("php-{line}"),
            _ => self.name().to_owned(),
        }
    }

    fn selection_path(&self, paths: &Paths) -> PathBuf {
        match self {
            Self::Php(line) => config::php_selection_path(paths, line),
            _ => registry::selection_path(paths, self.name()),
        }
    }

    /// The service that runs the slot, whose record the maintenance lock
    /// checks and whose start an update checks: a single slot's service id
    /// is its runtime name, except phpMyAdmin's and Adminer's, which Nginx
    /// serves.
    fn service_id(&self) -> Result<ServiceId> {
        match self {
            Self::Php(line) => ServiceId::new(format!("php-{}", line.replace('.', "-"))),
            Self::Phpmyadmin | Self::Adminer => ServiceId::new("nginx"),
            _ => ServiceId::new(self.name()),
        }
    }
}

fn version_number(name: &RuntimeName, version: &RuntimeVersion) -> Result<PatchVersion> {
    PatchVersion::parse_runtime(name.as_str(), version.as_str())
        .ok_or_else(|| Error::Internal(format!("{name} {version} must be an exact patch version")))
}

/// The guard every slot change holds: the supervisor's instance lock, so no
/// engine runs while a selection or a version folder changes. Callers stop
/// the engine around the change (`service::restart`), so this refuses only
/// when an engine started in between.
fn maintenance_lock(paths: &Paths, slot: &VersionSlot) -> Result<InstanceLock> {
    layout::ensure(paths)?;
    let lock = InstanceLock::try_acquire(paths)?.ok_or_else(|| {
        Error::Internal(format!(
            "the {} engine is running, so nothing was changed; try again",
            crate::branding::DISPLAY_NAME
        ))
    })?;
    let id = slot.service_id()?;
    let record = paths.record_file(&id);
    match fs::symlink_metadata(&record) {
        // A prior supervisor crash can leave a service alive after the lock
        // is released. Let the normal adoption path reconcile its record.
        Ok(_) => Err(Error::Internal(format!(
            "{id} still has a service record from an earlier run, so nothing was changed; \
             start and stop {id} once, then try again"
        ))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(lock),
        Err(e) => Err(Error::io("inspect", record, e)),
    }
}

fn write_selection(paths: &Paths, slot: &VersionSlot, version: &RuntimeVersion) -> Result<()> {
    layout::write_atomic(
        &slot.selection_path(paths),
        format!("{version}\n").as_bytes(),
    )
}

/// Refuses a second version in a slot that already holds one.
fn refuse_occupied(paths: &Paths, name: &RuntimeName, slot: &VersionSlot) -> Result<()> {
    let installed = install::installed(paths)?;
    if !installed.iter().any(|runtime| slot.includes(runtime)) {
        return Ok(());
    }
    let current = slot
        .selected(paths, &installed)?
        .map_or_else(|| "a version".to_owned(), |current| current.to_string());
    Err(Error::Internal(format!(
        "{name} {current} is already installed; update it instead"
    )))
}

/// Whether `name` has version slots here: PHP and the single slots, on
/// Linux and macOS. Windows has none (D26).
fn has_slots(name: &RuntimeName) -> bool {
    cfg!(unix) && (name.as_str() == "php" || SINGLE_SLOTS.contains(&name.as_str()))
}

/// The update rule `begin_update`, `update_tool` and the Runtimes listing
/// share: a newer version, within the same line ([`version::line_of`]) for
/// PHP, MySQL, Valkey, Node and PostgreSQL (MySQL 8.4 moves only to a newer
/// 8.4, Node 22 and PostgreSQL 18 only within their major; a newer Valkey
/// may write a snapshot the older one cannot read, which would break a
/// rollback), any newer version for Nginx, Mailpit, phpMyAdmin, Adminer and
/// the other tools. PostgreSQL also never leaves [`POSTGRESQL_MAJOR`].
pub(crate) fn update_allowed(name: &str, current: &PatchVersion, candidate: &PatchVersion) -> bool {
    let any_line = !version::major_lined(name)
        && (matches!(name, "nginx" | "mailpit" | "phpmyadmin" | "adminer") || is_tool(name));
    let held = name != "postgresql" || version::line_of(name, candidate) == POSTGRESQL_MAJOR;
    candidate > current
        && held
        && (any_line || version::line_of(name, candidate) == version::line_of(name, current))
}

/// Selects `previous` again, then removes `next` when the update installed
/// it. The selection comes first, so nothing ever selects a missing folder.
fn undo(paths: &Paths, slot: &VersionSlot, update: &PendingUpdate) -> Result<()> {
    if install::installed_path(paths, &update.name, &update.previous)?.is_none() {
        return Err(Error::Internal(format!(
            "cannot go back to {} {}: it is no longer installed",
            update.name, update.previous
        )));
    }
    write_selection(paths, slot, &update.previous)?;
    if update.installed_next && update.next != update.previous {
        remove_version(paths, &update.name, &update.next)?;
    }
    Ok(())
}

/// Removes one version folder; one that is already gone is not an error.
fn remove_version(paths: &Paths, name: &RuntimeName, version: &RuntimeVersion) -> Result<()> {
    match install::uninstall(paths, name, version) {
        Ok(()) | Err(Error::NotInstalled { .. }) => Ok(()),
        Err(error) => Err(error),
    }
}

fn write_marker(paths: &Paths, slot: &VersionSlot, update: &PendingUpdate) -> Result<()> {
    let marker = Marker {
        version: MARKER_VERSION,
        name: update.name.clone(),
        previous: update.previous.clone(),
        next: update.next.clone(),
        installed_next: update.installed_next,
    };
    let mut bytes = serde_json::to_vec(&marker)
        .map_err(|e| Error::Internal(format!("cannot encode the update marker: {e}")))?;
    bytes.push(b'\n');
    layout::write_atomic(&paths.pending_update_file(&slot.stem()), &bytes)
}

fn read_marker(paths: &Paths, slot: &VersionSlot) -> Result<Option<PendingUpdate>> {
    let path = paths.pending_update_file(&slot.stem());
    match fs::symlink_metadata(&path) {
        Ok(_) => parse_marker(&path).map(Some),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::io("inspect", path, e)),
    }
}

fn parse_marker(path: &std::path::Path) -> Result<PendingUpdate> {
    let bytes = fs::read(path).map_err(|e| Error::io("read", path, e))?;
    let marker: Marker = serde_json::from_slice(&bytes).map_err(|source| Error::BadFile {
        path: path.to_path_buf(),
        source,
    })?;
    if marker.version != MARKER_VERSION {
        return Err(Error::Internal(format!(
            "{} has version {}; this build reads version {MARKER_VERSION}",
            path.display(),
            marker.version
        )));
    }
    Ok(PendingUpdate {
        name: marker.name,
        previous: marker.previous,
        next: marker.next,
        installed_next: marker.installed_next,
    })
}

fn remove_marker(paths: &Paths, slot: &VersionSlot) -> Result<()> {
    let path = paths.pending_update_file(&slot.stem());
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::io("remove", path, e)),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::io::{self, Read};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, UNIX_EPOCH};

    use serde_json::json;

    use super::*;
    use crate::Error;
    use crate::catalog::schema::Platform;
    use crate::catalog::trust::SIGNING_CONTEXT;
    use crate::catalog::trust::test_signing::{self, TestKey};
    use crate::download::transport::{FakeReply, FakeTransport, Request, Response, Transport};
    use crate::paths::Profile;
    use crate::test_support::TempDir;

    const NOW: u64 = 1_800_000_000;
    const EXPIRES: u64 = NOW + 60;
    const FIXTURE_CATALOG_URL: &str =
        "https://github.com/example/runtimes/releases/download/v1/catalog-v1.json";
    const FIXTURE_ARTIFACT_URL: &str =
        "https://github.com/example/runtimes/releases/download/v1/demo.tar.gz";

    /// A signed catalog and artifact that expire 60 seconds after `NOW`.
    struct Fixture {
        _root: TempDir,
        paths: Paths,
        trust: Trust,
        transport: FakeTransport,
    }

    impl Fixture {
        fn new() -> Self {
            let root = TempDir::new("runtime");
            let paths = Paths {
                home: root.path().to_path_buf(),
                data: root.path().join("data"),
                profile: Profile::Isolated,
            };
            let key = TestKey::generate();
            let trust = Trust::new(vec![key.verifying_key()], 0).unwrap();
            let platform = Platform::current().expect("a v1 computer");
            let bytes = b"demo";
            let runtimes = json!([test_signing::runtime(
                "demo",
                "1.0.0",
                json!([test_signing::artifact(
                    platform.os.as_str(),
                    platform.arch.as_str(),
                    FIXTURE_ARTIFACT_URL,
                    "tar.gz",
                    bytes,
                )]),
            )]);
            let envelope = key
                .sign(
                    SIGNING_CONTEXT,
                    &test_signing::payload(1, EXPIRES, runtimes),
                )
                .to_bytes();
            let transport = FakeTransport::new();
            transport.reply(FIXTURE_CATALOG_URL, FakeReply::ok(envelope));
            transport.reply(FIXTURE_ARTIFACT_URL, FakeReply::ok(bytes.to_vec()));
            Self {
                _root: root,
                paths,
                trust,
                transport,
            }
        }

        fn service(&self) -> RuntimeService<'_> {
            RuntimeService::new(
                &self.paths,
                &self.trust,
                &self.transport,
                FIXTURE_CATALOG_URL,
            )
            .unwrap()
        }
    }

    fn at(unix_seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(unix_seconds)
    }

    /// An isolated profile with these runtime folders planted, nothing in
    /// them: the slot rules read only the folder names.
    #[cfg(unix)]
    fn planted(name: &str, runtimes: &[(&str, &str)]) -> (TempDir, Paths) {
        let root = TempDir::new(name);
        let paths = Paths {
            home: root.path().to_path_buf(),
            data: root.path().join("data"),
            profile: Profile::Isolated,
        };
        layout::ensure(&paths).unwrap();
        for &(name, version) in runtimes {
            let name = RuntimeName::new(name).unwrap();
            let version = RuntimeVersion::new(version).unwrap();
            layout::create_private_dir(&paths.runtime_versions_dir(&name)).unwrap();
            layout::create_private_dir(&paths.runtime_dir(&name, &version)).unwrap();
        }
        (root, paths)
    }

    #[cfg(unix)]
    fn versions(paths: &Paths) -> Vec<String> {
        install::installed(paths)
            .unwrap()
            .iter()
            .map(|runtime| format!("{} {}", runtime.name, runtime.version))
            .collect()
    }

    /// Prune keeps the selected Nginx and MySQL versions and removes only
    /// older ones: a version newer than the selection is never removed,
    /// and a slot that still has a newer version its update rule allows is
    /// left whole for the launch's switch. It pins the selection, skips a
    /// slot with an unfinished update or a service still up, and never
    /// removes a PHP patch (owner decision).
    #[cfg(unix)]
    #[test]
    fn prune_keeps_the_selected_versions_and_never_touches_php() {
        let root = TempDir::new("prune");
        let fresh = Paths {
            home: root.path().to_path_buf(),
            data: root.path().join("data"),
            profile: Profile::Isolated,
        };
        // A first launch prunes before the data folder exists: nothing to do.
        assert!(prune_extras(&fresh, &[]).unwrap().is_empty());

        let (_root, paths) = planted(
            "prune",
            &[
                ("nginx", "1.30.7-ck1"),
                ("nginx", "1.30.8-ck1"),
                ("nginx", "1.30.8-ck2"),
                ("mysql", "8.0.40-ck1"),
                ("mysql", "8.4.13-ck1"),
                ("mysql", "8.4.14-ck1"),
                ("mysql", "9.1.0-ck1"),
                ("php", "8.5.12-ck1"),
                ("php", "8.5.13-ck1"),
            ],
        );
        let all = versions(&paths);
        // No selection file yet: nothing chose a version, so nothing goes.
        assert!(prune_extras(&paths, &[]).unwrap().is_empty());
        assert_eq!(versions(&paths), all);
        // Nginx selects its older build, and the newer one on disk is the
        // one to keep.
        fs::write(registry::selection_path(&paths, "nginx"), "1.30.8-ck1\n").unwrap();
        fs::write(registry::selection_path(&paths, "mysql"), "8.4.13-ck1\n").unwrap();
        let unfinished = PendingUpdate {
            name: RuntimeName::new("mysql").unwrap(),
            previous: RuntimeVersion::new("8.4.13-ck1").unwrap(),
            next: RuntimeVersion::new("8.4.14-ck1").unwrap(),
            installed_next: true,
        };
        write_marker(&paths, &VersionSlot::Mysql, &unfinished).unwrap();

        // A running Nginx may still run a version selected before: skipped.
        let nginx = ServiceId::new("nginx").unwrap();
        assert!(
            prune_extras(&paths, std::slice::from_ref(&nginx))
                .unwrap()
                .is_empty()
        );
        // Nginx still has a newer version than its selection: nothing goes,
        // and least of all `ck2`. MySQL waits for its update.
        assert!(prune_extras(&paths, &[]).unwrap().is_empty());
        assert_eq!(versions(&paths), all);

        // Once the launch switched to `ck2`, the older builds go.
        fs::write(registry::selection_path(&paths, "nginx"), "1.30.8-ck2\n").unwrap();
        let removed = prune_extras(&paths, &[]).unwrap();
        assert_eq!(
            removed
                .iter()
                .map(|runtime| runtime.version.as_str())
                .collect::<Vec<_>>(),
            ["1.30.7-ck1", "1.30.8-ck1"]
        );

        // Once the MySQL update is resolved on 8.4.14, the older versions
        // go; 9.1 is newer than the kept one and outside its line, so it
        // stays. PHP still keeps both patches.
        remove_marker(&paths, &VersionSlot::Mysql).unwrap();
        fs::write(registry::selection_path(&paths, "mysql"), "8.4.14-ck1\n").unwrap();
        prune_extras(&paths, &[]).unwrap();
        assert_eq!(
            versions(&paths),
            [
                "mysql 8.4.14-ck1",
                "mysql 9.1.0-ck1",
                "nginx 1.30.8-ck2",
                "php 8.5.12-ck1",
                "php 8.5.13-ck1",
            ]
        );
        assert_eq!(
            fs::read_to_string(registry::selection_path(&paths, "mysql")).unwrap(),
            "8.4.14-ck1\n"
        );
        assert!(prune_extras(&paths, &[]).unwrap().is_empty());
    }

    /// A dated build is newer than every `-ck<N>` of its version: with the
    /// `-ck<N>` selected it is the switch target and nothing is pruned, and
    /// once it is selected the `-ck<N>` folder goes. A dated PHP patch has
    /// a slot like any other.
    #[cfg(unix)]
    #[test]
    fn prune_removes_the_ck_build_below_a_dated_one_and_never_the_dated() {
        let (_root, paths) = planted(
            "prune-dated",
            &[("nginx", "1.30.8-ck2"), ("nginx", "1.30.8-20261227-01")],
        );
        let all = versions(&paths);
        fs::write(registry::selection_path(&paths, "nginx"), "1.30.8-ck2\n").unwrap();
        assert!(prune_extras(&paths, &[]).unwrap().is_empty());
        assert_eq!(versions(&paths), all);
        let targets = switch_targets(&paths, &[]).unwrap();
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].version.as_str(), "1.30.8-20261227-01");

        fs::write(
            registry::selection_path(&paths, "nginx"),
            "1.30.8-20261227-01\n",
        )
        .unwrap();
        prune_extras(&paths, &[]).unwrap();
        assert_eq!(versions(&paths), ["nginx 1.30.8-20261227-01"]);

        let php = RuntimeName::new("php").unwrap();
        let dated = RuntimeVersion::new("8.5.13-20261227-01").unwrap();
        let (slot, _) = VersionSlot::new(&php, &dated).unwrap();
        assert_eq!(slot.stem(), "php-8.5");
    }

    /// Node and PostgreSQL update only within their major, and a Node
    /// update removes only the older patches of its own major, so the other
    /// majors stay; Composer still loses every older version.
    #[cfg(unix)]
    #[test]
    fn node_and_postgresql_stay_within_their_major() {
        let parse = |name: &str, text: &str| {
            PatchVersion::parse_runtime(name, text).unwrap_or_else(|| panic!("{name} {text}"))
        };
        let allowed = |name: &str, from: &str, to: &str| {
            update_allowed(name, &parse(name, from), &parse(name, to))
        };
        assert!(allowed(
            "node",
            "22.23.0-20261201-01",
            "22.24.0-20261230-01"
        ));
        assert!(!allowed(
            "node",
            "22.24.0-20261230-01",
            "24.24.0-20261230-01"
        ));
        assert!(!allowed(
            "node",
            "22.24.0-20261230-01",
            "22.23.0-20261230-01"
        ));
        assert!(allowed(
            "postgresql",
            "18.6-20261201-01",
            "18.7-20261230-01"
        ));
        assert!(!allowed(
            "postgresql",
            "18.7-20261230-01",
            "19.0-20261230-01"
        ));
        assert!(allowed("composer", "2.8.12-ck1", "2.9.0-ck1"));
        assert!(!allowed("mysql", "8.4.14-ck1", "9.1.0-ck1"));

        let (_root, paths) = planted(
            "remove-older",
            &[
                ("node", "16.20.2-20261230-01"),
                ("node", "22.23.0-20261201-01"),
                ("node", "22.24.0-20261230-01"),
                ("node", "26.15.1-20261230-01"),
                ("composer", "2.8.11-ck1"),
                ("composer", "2.8.12-ck1"),
                ("composer", "2.9.0-ck1"),
            ],
        );
        let removed = |name: &str, kept: &str| -> Vec<String> {
            remove_older(&paths, &RuntimeName::new(name).unwrap(), &parse(name, kept))
                .unwrap()
                .iter()
                .map(|runtime| runtime.version.to_string())
                .collect()
        };
        assert_eq!(
            removed("node", "22.24.0-20261230-01"),
            ["22.23.0-20261201-01"]
        );
        assert_eq!(
            removed("composer", "2.9.0-ck1"),
            ["2.8.11-ck1", "2.8.12-ck1"]
        );
        assert_eq!(
            versions(&paths),
            [
                "composer 2.9.0-ck1",
                "node 16.20.2-20261230-01",
                "node 22.24.0-20261230-01",
                "node 26.15.1-20261230-01",
            ]
        );
    }

    /// The launch's switch targets: for each single slot, the newest
    /// installed version the update rule allows from the selection,
    /// compared as numbers (`1.30.10` beats `1.30.9`), MySQL and Valkey
    /// within their line, Mailpit and phpMyAdmin across lines. A slot whose
    /// service is up or that has an unfinished update has none (Nginx's,
    /// for phpMyAdmin), and PHP never has one.
    #[cfg(unix)]
    #[test]
    fn the_launch_targets_the_newest_version_the_update_rule_allows() {
        let (_root, paths) = planted(
            "switch-targets",
            &[
                ("nginx", "1.30.8-ck2"),
                ("nginx", "1.30.9-ck1"),
                ("nginx", "1.30.10-ck1"),
                ("mysql", "8.4.13-ck1"),
                ("mysql", "8.4.14-ck1"),
                ("mysql", "9.1.0-ck1"),
                ("valkey", "9.2.2-ck1"),
                ("valkey", "9.2.3-ck1"),
                ("valkey", "9.3.0-ck1"),
                ("mailpit", "1.35.1-ck1"),
                ("mailpit", "1.36.0-ck1"),
                ("phpmyadmin", "5.2.3-ck1"),
                ("phpmyadmin", "6.0.0-ck1"),
                ("php", "8.5.12-ck1"),
                ("php", "8.5.13-ck1"),
            ],
        );
        fs::write(
            registry::selection_path(&paths, "phpmyadmin"),
            "5.2.3-ck1\n",
        )
        .unwrap();
        fs::write(registry::selection_path(&paths, "nginx"), "1.30.9-ck1\n").unwrap();
        fs::write(registry::selection_path(&paths, "mysql"), "8.4.13-ck1\n").unwrap();
        fs::write(registry::selection_path(&paths, "valkey"), "9.2.2-ck1\n").unwrap();
        fs::write(registry::selection_path(&paths, "mailpit"), "1.35.1-ck1\n").unwrap();
        select(&paths, "php", "8.5.12-ck1").unwrap();
        let targets = |skip: &[ServiceId]| -> Vec<String> {
            switch_targets(&paths, skip)
                .unwrap()
                .iter()
                .map(|runtime| format!("{} {}", runtime.name, runtime.version))
                .collect()
        };

        assert_eq!(
            targets(&[]),
            [
                "nginx 1.30.10-ck1",
                "mysql 8.4.14-ck1",
                "valkey 9.2.3-ck1",
                "mailpit 1.36.0-ck1",
                "phpmyadmin 6.0.0-ck1",
            ]
        );
        // Nginx serves phpMyAdmin, so a running Nginx holds both slots.
        let up = [
            ServiceId::new("nginx").unwrap(),
            ServiceId::new("valkey").unwrap(),
            ServiceId::new("mailpit").unwrap(),
        ];
        assert_eq!(targets(&up), ["mysql 8.4.14-ck1"]);
        let unfinished = PendingUpdate {
            name: RuntimeName::new("mysql").unwrap(),
            previous: RuntimeVersion::new("8.4.13-ck1").unwrap(),
            next: RuntimeVersion::new("8.4.14-ck1").unwrap(),
            installed_next: true,
        };
        write_marker(&paths, &VersionSlot::Mysql, &unfinished).unwrap();
        assert_eq!(
            targets(&up[1..]),
            ["nginx 1.30.10-ck1", "phpmyadmin 6.0.0-ck1"]
        );
        // Already on the newest: nothing to switch.
        fs::write(registry::selection_path(&paths, "nginx"), "1.30.10-ck1\n").unwrap();
        remove_marker(&paths, &VersionSlot::Mysql).unwrap();
        fs::write(registry::selection_path(&paths, "mysql"), "8.4.14-ck1\n").unwrap();
        fs::write(registry::selection_path(&paths, "valkey"), "9.2.3-ck1\n").unwrap();
        fs::write(registry::selection_path(&paths, "mailpit"), "1.36.0-ck1\n").unwrap();
        fs::write(
            registry::selection_path(&paths, "phpmyadmin"),
            "6.0.0-ck1\n",
        )
        .unwrap();
        assert!(targets(&[]).is_empty());
        // A first launch has nothing on disk.
        let root = TempDir::new("switch-targets-fresh");
        let fresh = Paths {
            home: root.path().to_path_buf(),
            data: root.path().join("data"),
            profile: Profile::Isolated,
        };
        assert!(switch_targets(&fresh, &[]).unwrap().is_empty());
    }

    /// Only an install into an empty slot needs the engine stopped; a
    /// second version is refused before the lock, so it says "update it
    /// instead" even while the engine runs, and fetches nothing.
    #[cfg(unix)]
    #[test]
    fn only_an_empty_slot_needs_the_engine_stopped() {
        let _spawns = crate::test_support::spawn_guard();
        let fixture = Fixture::new();
        let paths = &fixture.paths;
        layout::ensure(paths).unwrap();
        let changes =
            |name: &str, version: Option<&str>| install_changes_slot(paths, name, version).unwrap();
        assert!(changes("nginx", None));
        assert!(changes("valkey", None));
        assert!(changes("mailpit", None));
        assert!(changes("phpmyadmin", None), "Nginx's config names it");
        assert!(!changes("composer", None), "a tool runs no service");
        assert!(changes("php", Some("8.5.12-ck1")));
        assert!(!changes("php", None), "PHP needs a version");
        assert!(!changes("demo", Some("1.0.0")), "no slots");

        for (name, version) in [
            ("nginx", "1.30.8-ck1"),
            ("valkey", "9.2.2-ck1"),
            ("php", "8.5.12-ck1"),
        ] {
            let name = RuntimeName::new(name).unwrap();
            let version = RuntimeVersion::new(version).unwrap();
            fs::create_dir_all(paths.runtime_dir(&name, &version)).unwrap();
        }
        assert!(!changes("nginx", None));
        assert!(!changes("nginx", Some("1.30.8-ck1")), "already present");
        assert!(!changes("nginx", Some("1.30.8-ck2")), "refused");
        assert!(!changes("valkey", None));
        assert!(changes("mailpit", None), "a slot of its own");
        assert!(!changes("php", Some("8.5.13-ck1")), "refused");
        assert!(changes("php", Some("8.4.2-ck1")), "another line");

        let _engine = InstanceLock::try_acquire(paths).unwrap().unwrap();
        let service = fixture.service();
        let refused = service
            .install("nginx", "1.30.8-ck2", || at(NOW))
            .unwrap_err();
        assert!(
            refused
                .to_string()
                .contains("nginx 1.30.8-ck1 is already installed; update it instead"),
            "{refused}"
        );
        assert!(matches!(
            service.install("nginx", "1.30.8-ck1", || at(NOW)),
            Ok(InstallOutcome::AlreadyPresent(_))
        ));
        // One Valkey too, even within its line.
        let refused = service
            .install("valkey", "9.2.3-ck1", || at(NOW))
            .unwrap_err();
        assert!(
            refused
                .to_string()
                .contains("valkey 9.2.2-ck1 is already installed; update it instead"),
            "{refused}"
        );
        assert!(fixture.transport.requests().is_empty());
    }

    /// The catalog is accepted before it expires, then the clock advances
    /// before the artifact is chosen. The cache is written, but no artifact
    /// is requested from that expired catalog.
    #[test]
    fn a_clock_that_advances_after_the_refresh_installs_nothing_after_expiry() {
        let fixture = Fixture::new();
        let service = fixture.service();
        let ticks = Cell::new(0);
        let clock = || {
            let tick = ticks.get();
            ticks.set(tick + 1);
            at(if tick == 0 { EXPIRES - 1 } else { EXPIRES })
        };

        let result = service.install("demo", "1.0.0", clock);
        assert!(
            matches!(result, Err(Error::CatalogExpired { expires: EXPIRES })),
            "{result:?}"
        );
        assert_eq!(ticks.get(), 2);
        assert_eq!(
            fixture.transport.requests().len(),
            1,
            "the artifact was fetched"
        );
        assert_eq!(fixture.transport.requests()[0].url, FIXTURE_CATALOG_URL);
        assert!(
            catalog::cached(&fixture.paths, &fixture.trust)
                .unwrap()
                .is_some()
        );
    }

    /// Advances the shared clock while the catalog body is being read, so a
    /// sample taken before the fetch would see a live catalog and a sample
    /// taken after it sees an expired one.
    struct ExpiringTransport<'a> {
        inner: &'a FakeTransport,
        clock: Arc<AtomicU64>,
    }

    impl Transport for ExpiringTransport<'_> {
        fn get(&self, request: &Request<'_>) -> Result<Response> {
            let mut response = self.inner.get(request)?;
            if request.url.as_str() == FIXTURE_CATALOG_URL {
                response.body = Box::new(ExpiringBody {
                    inner: response.body,
                    clock: Arc::clone(&self.clock),
                });
            }
            Ok(response)
        }
    }

    struct ExpiringBody {
        inner: Box<dyn Read>,
        clock: Arc<AtomicU64>,
    }

    impl Read for ExpiringBody {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let read = self.inner.read(buf)?;
            self.clock.store(EXPIRES, Ordering::SeqCst);
            Ok(read)
        }
    }

    /// If the clock reaches `expires` while the fetch is in progress,
    /// `accept` refuses the catalog before any cache or artifact write.
    #[test]
    fn a_catalog_that_expires_during_the_fetch_is_not_cached_or_installed() {
        let fixture = Fixture::new();
        let clock = Arc::new(AtomicU64::new(NOW));
        let result = {
            let transport = ExpiringTransport {
                inner: &fixture.transport,
                clock: Arc::clone(&clock),
            };
            let service = RuntimeService::new(
                &fixture.paths,
                &fixture.trust,
                &transport,
                FIXTURE_CATALOG_URL,
            )
            .unwrap();
            service.install("demo", "1.0.0", || at(clock.load(Ordering::SeqCst)))
        };
        assert!(
            matches!(result, Err(Error::CatalogExpired { expires: EXPIRES })),
            "{result:?}"
        );
        assert_eq!(
            clock.load(Ordering::SeqCst),
            EXPIRES,
            "the body was not read"
        );
        assert_eq!(
            fixture.transport.requests().len(),
            1,
            "the artifact was fetched"
        );
        assert_eq!(fixture.transport.requests()[0].url, FIXTURE_CATALOG_URL);
        assert!(
            catalog::cached(&fixture.paths, &fixture.trust)
                .unwrap()
                .is_none()
        );
    }
}
