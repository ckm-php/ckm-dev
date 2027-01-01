//! Runtime lifecycle over the verified catalog. A slot holds one version (D32), updated by
//! [`RuntimeService::begin_update`] then [`finish`] or [`rollback`]; tools have no slot or service.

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
use crate::runtime_kinds::{self, Kind, RuntimeKind};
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

/// An installed and selected update awaiting the check; recorded in `state/<slot>.pending`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingUpdate {
    pub name: RuntimeName,
    /// Removed by [`finish`].
    pub previous: RuntimeVersion,
    /// Removed by [`rollback`] if the update installed it.
    pub next: RuntimeVersion,
    /// A patch already on disk is the user's; rollback leaves it.
    pub installed_next: bool,
}

impl PendingUpdate {
    /// The service that checks the slot (`nginx` for phpMyAdmin and Adminer).
    pub fn service_id(&self) -> Result<ServiceId> {
        self.slot()?.service_id()
    }

    /// Whether `next` is the slot's selected version, so its service runs `next`.
    pub fn next_selected(&self, paths: &Paths) -> Result<bool> {
        let installed = install::installed(paths)?;
        Ok(self.slot()?.selected(paths, &installed)?.as_ref() == Some(&self.next))
    }

    /// `previous` is gone and `next` selected: only [`finish`] is possible.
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

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    version: u32,
    name: RuntimeName,
    previous: RuntimeVersion,
    next: RuntimeVersion,
    installed_next: bool,
}

const MARKER_VERSION: u32 = 1;

/// Only this major (D53): a newer one needs a dump and restore.
pub(crate) const POSTGRESQL_MAJOR: &str = "18";

impl<'a> RuntimeService<'a> {
    /// Creates the data folders and binds installs to one profile, trust set and transport.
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

    /// Installs `name` `version` after refreshing the catalog. An installed version returns without
    /// fetching; an occupied slot is refused before any request. A refresh failure never falls back
    /// to the cache.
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

    /// The newest version of a slot or tool (PostgreSQL: of [`POSTGRESQL_MAJOR`]). PHP and Node
    /// need an explicit version.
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
        let unnamed_allowed = VersionSlot::single(name.as_str()).is_some()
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
        // Checked before the lock too, so the refusal shows while the engine runs.
        refuse_occupied(self.paths, name, &slot)?;
        let _lock = maintenance_lock(self.paths, &slot)?;
        if let Some(path) = install::installed_path(self.paths, name, version)? {
            return Ok(InstallOutcome::AlreadyPresent(path));
        }
        refuse_occupied(self.paths, name, &slot)?;
        self.install_version(name, version, catalog, clock)
    }

    /// [`Self::begin_update`] without the check, for test fixtures.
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

    /// Installs and selects a newer `version` with the supervisor stopped, recording
    /// `state/<slot>.pending`; `None` if already selected. PHP, MySQL, PostgreSQL and Valkey stay
    /// within their line.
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

    /// No catalog, no network.
    pub fn installed(&self) -> Result<Vec<InstalledRuntime>> {
        install::installed(self.paths)
    }

    /// Installs the newest catalog version of a tool and removes older ones; a newer installed one
    /// is kept. Never stops the engine.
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

    /// Like [`Self::update_tool`] for one Node major; other majors stay.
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
            // Best effort: `corepack enable` writes the links again.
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

/// [`RuntimeService::begin_update`] for a version on disk, offline: the launch's switch to the
/// newest installed.
pub fn begin_switch(paths: &Paths, name: &str, version: &str) -> Result<Option<PendingUpdate>> {
    refreshed(paths, begin(paths, name, version, None))
}

/// Only versions `kept` updates, so other Node majors stay.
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

/// Rewrites the command scripts whatever the result; a failed rewrite is repaired at the next
/// start.
fn refreshed<T>(paths: &Paths, result: Result<T>) -> Result<T> {
    let _ = launchers::refresh(paths);
    result
}

/// `None` for a switch, which needs the version on disk.
type Fetch<'a> = Option<&'a dyn Fn(&RuntimeName, &RuntimeVersion) -> Result<()>>;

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

    // Old selection first, so a crash keeps the old version running.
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
        // Nothing to undo but the marker.
        let _ = remove_marker(paths, &slot);
        return Err(error);
    }
    if let Err(error) = write_selection(paths, &slot, &update.next) {
        // Undo while the lock is held; the marker stays if this fails.
        if undo(paths, &slot, &update).is_ok() {
            let _ = remove_marker(paths, &slot);
        }
        return Err(error);
    }
    Ok(Some(update))
}

/// Undoes an update: selects `previous`, removes `next` if it installed it, drops the marker.
/// Refused while the engine runs or `previous` is gone.
pub fn rollback(paths: &Paths, update: &PendingUpdate) -> Result<()> {
    let slot = update.slot()?;
    let _lock = maintenance_lock(paths, &slot)?;
    let undone = undo(paths, &slot, update);
    refreshed(paths, undone)?;
    remove_marker(paths, &slot)
}

/// Keeps a checked update. Refused unless `next` is selected, so the running version is never
/// removed.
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

/// One per `state/<slot>.pending`; an unreadable one is an error.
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

/// Removes slot versions older than the selection; never a newer one, never PHP. Skips slots with a
/// pending update or a running service. Nothing on Windows (D26).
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
        // Without a selection nothing is an extra.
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

/// For each single slot, the newest installed version the update rule allows; skips running or
/// pending slots. Nothing on Windows (D26).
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

/// Only an install into an empty slot needs the engine stopped.
pub fn install_changes_slot(paths: &Paths, name: &str, version: Option<&str>) -> Result<bool> {
    let Ok(name) = RuntimeName::new(name) else {
        return Ok(false);
    };
    if !has_slots(&name) {
        return Ok(false);
    }
    let installed = install::installed(paths)?;
    let Some(version) = version else {
        return Ok(VersionSlot::single(name.as_str()).is_some()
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

/// Whether `name` has version slots, so changing it changes what the engine runs.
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

/// Refuses a selected version with siblings, and one an update names.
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
        // Cleared first: if removal fails, the remaining patch is the default.
        let path = slot.selection_path(paths);
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(Error::io("remove", path, e)),
        }
    }
    refreshed(paths, install::uninstall(paths, &name, &version))
}

/// Installed versions, marking selected PHP patches, slot versions and newest tools.
pub fn installed_with_selection(paths: &Paths) -> Result<Vec<(InstalledRuntime, bool)>> {
    let mut installed = install::installed(paths)?;
    let (php, singles) = match selected_versions(paths, &installed) {
        Ok(selected) => selected,
        Err(error) => {
            // A new selection may land after the first scan; retry if versions changed.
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

type Selections = (Vec<config::PhpLine>, Vec<(&'static str, RuntimeVersion)>);

fn selected_versions(paths: &Paths, installed: &[InstalledRuntime]) -> Result<Selections> {
    if !cfg!(unix) {
        return Ok((Vec::new(), Vec::new()));
    }
    let mut singles = Vec::new();
    for runtime in runtime_kinds::of_kind(Kind::Slot) {
        let name = runtime.name;
        if let Some(selected) = registry::selected(paths, installed, name)? {
            singles.push((name, selected.version.clone()));
        }
    }
    for runtime in runtime_kinds::of_kind(Kind::Tool) {
        let name = runtime.name;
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

/// Refuses, before anything stops or is fetched, a missing requirement (Adminer needs PHP 8.0+).
pub fn check_install(paths: &Paths, name: &str) -> Result<()> {
    match name {
        "adminer" => crate::adminer::check_install(paths),
        _ => Ok(()),
    }
}

/// The patch each installed line (Node major) runs.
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

/// Whether `name` is a tool (`Kind::Tool`): a change to it never stops the engine.
pub fn is_tool(name: &str) -> bool {
    runtime_kinds::find(name).is_some_and(|runtime| runtime.kind == Kind::Tool)
}

enum VersionSlot {
    Php(String),
    Single(&'static RuntimeKind),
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

    fn single(name: &str) -> Option<Self> {
        runtime_kinds::find(name)
            .filter(|runtime| runtime.kind == Kind::Slot)
            .map(Self::Single)
    }

    fn singles() -> impl Iterator<Item = Self> {
        runtime_kinds::of_kind(Kind::Slot).map(Self::Single)
    }

    fn name(&self) -> &'static str {
        match self {
            Self::Php(_) => "php",
            Self::Single(runtime) => runtime.name,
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

    /// Shared by its `.active` and `.pending` files.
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

    /// phpMyAdmin and Adminer are served by Nginx.
    fn service_id(&self) -> Result<ServiceId> {
        match self {
            Self::Php(line) => ServiceId::new(format!("php-{}", line.replace('.', "-"))),
            Self::Single(runtime) => ServiceId::new(runtime.service.unwrap_or(runtime.name)),
        }
    }
}

fn version_number(name: &RuntimeName, version: &RuntimeVersion) -> Result<PatchVersion> {
    PatchVersion::parse_runtime(name.as_str(), version.as_str())
        .ok_or_else(|| Error::Internal(format!("{name} {version} must be an exact patch version")))
}

/// The supervisor's instance lock, so no engine runs during the change.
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
        // A crashed supervisor may leave a service alive; adoption reconciles it.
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

/// Windows has no slots (D26).
fn has_slots(name: &RuntimeName) -> bool {
    cfg!(unix) && (name.as_str() == "php" || VersionSlot::single(name.as_str()).is_some())
}

/// The update rule: newer, within the line for PHP, MySQL, Valkey, Node and PostgreSQL (a newer
/// Valkey may write snapshots the older cannot read).
pub(crate) fn update_allowed(name: &str, current: &PatchVersion, candidate: &PatchVersion) -> bool {
    let any_line = runtime_kinds::find(name).is_some_and(|runtime| runtime.any_line_update);
    let held = name != "postgresql" || version::line_of(name, candidate) == POSTGRESQL_MAJOR;
    candidate > current
        && held
        && (any_line || version::line_of(name, candidate) == version::line_of(name, current))
}

/// Selection first, so nothing selects a missing folder.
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

    /// The slot rules read only folder names.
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

    #[cfg(unix)]
    #[test]
    fn prune_keeps_the_selected_versions_and_never_touches_php() {
        let root = TempDir::new("prune");
        let fresh = Paths {
            home: root.path().to_path_buf(),
            data: root.path().join("data"),
            profile: Profile::Isolated,
        };
        // Nothing to prune before the data folder exists.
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
        assert!(prune_extras(&paths, &[]).unwrap().is_empty());
        assert_eq!(versions(&paths), all);
        fs::write(registry::selection_path(&paths, "nginx"), "1.30.8-ck1\n").unwrap();
        fs::write(registry::selection_path(&paths, "mysql"), "8.4.13-ck1\n").unwrap();
        let unfinished = PendingUpdate {
            name: RuntimeName::new("mysql").unwrap(),
            previous: RuntimeVersion::new("8.4.13-ck1").unwrap(),
            next: RuntimeVersion::new("8.4.14-ck1").unwrap(),
            installed_next: true,
        };
        write_marker(&paths, &VersionSlot::single("mysql").unwrap(), &unfinished).unwrap();

        // A running Nginx may still run a previously selected version.
        let nginx = ServiceId::new("nginx").unwrap();
        assert!(
            prune_extras(&paths, std::slice::from_ref(&nginx))
                .unwrap()
                .is_empty()
        );
        assert!(prune_extras(&paths, &[]).unwrap().is_empty());
        assert_eq!(versions(&paths), all);

        fs::write(registry::selection_path(&paths, "nginx"), "1.30.8-ck2\n").unwrap();
        let removed = prune_extras(&paths, &[]).unwrap();
        assert_eq!(
            removed
                .iter()
                .map(|runtime| runtime.version.as_str())
                .collect::<Vec<_>>(),
            ["1.30.7-ck1", "1.30.8-ck1"]
        );

        // 9.1 is outside MySQL's line, so it stays.
        remove_marker(&paths, &VersionSlot::single("mysql").unwrap()).unwrap();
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

    /// A dated build is newer than every `-ck<N>` of its version.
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
        // Nginx serves phpMyAdmin.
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
        write_marker(&paths, &VersionSlot::single("mysql").unwrap(), &unfinished).unwrap();
        assert_eq!(
            targets(&up[1..]),
            ["nginx 1.30.10-ck1", "phpmyadmin 6.0.0-ck1"]
        );
        fs::write(registry::selection_path(&paths, "nginx"), "1.30.10-ck1\n").unwrap();
        remove_marker(&paths, &VersionSlot::single("mysql").unwrap()).unwrap();
        fs::write(registry::selection_path(&paths, "mysql"), "8.4.14-ck1\n").unwrap();
        fs::write(registry::selection_path(&paths, "valkey"), "9.2.3-ck1\n").unwrap();
        fs::write(registry::selection_path(&paths, "mailpit"), "1.36.0-ck1\n").unwrap();
        fs::write(
            registry::selection_path(&paths, "phpmyadmin"),
            "6.0.0-ck1\n",
        )
        .unwrap();
        assert!(targets(&[]).is_empty());
        let root = TempDir::new("switch-targets-fresh");
        let fresh = Paths {
            home: root.path().to_path_buf(),
            data: root.path().join("data"),
            profile: Profile::Isolated,
        };
        assert!(switch_targets(&fresh, &[]).unwrap().is_empty());
    }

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
        // One Valkey even within a line.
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

    /// The expired catalog's artifact is never requested.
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

    /// Advances the clock during the fetch.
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
