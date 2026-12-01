//! Runtime lifecycle shared by the CLI and, later, the desktop bridge.
//!
//! [`RuntimeService`] is the only app-facing place that takes a signed
//! catalog and installs from it. It uses the trust the caller passes, the
//! transport the caller passes and a catalog URL; it never reads a key and
//! never writes to `catalog/`. An installed version is returned before
//! any catalog request, so installed runtimes keep working when the catalog is
//! expired or no longer lists them.

use std::path::PathBuf;
use std::time::SystemTime;
use std::{fs, io};

use crate::catalog;
use crate::catalog::schema::{RuntimeName, RuntimeVersion};
use crate::catalog::trust::Trust;
use crate::config::{self, PatchVersion};
use crate::download::transport::Transport;
use crate::install::{self, InstallOutcome, InstalledRuntime};
use crate::layout;
use crate::paths::Paths;
use crate::service::spec::ServiceId;
use crate::supervisor::{lock::InstanceLock, registry};
use crate::{Error, Result};

/// One runtime install path over an isolated profile.
pub struct RuntimeService<'a> {
    paths: &'a Paths,
    trust: &'a Trust,
    transport: &'a dyn Transport,
    catalog_url: &'a str,
}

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
    /// A version already on disk returns [`InstallOutcome::AlreadyPresent`]
    /// without fetching the catalog. `clock` is sampled once after the fetch,
    /// for the catalog's expiry check, and again before the artifact is
    /// selected. A refresh failure is returned to the caller: the cached
    /// catalog is left on disk but this call does not fall back to it.
    pub fn install<F>(&self, name: &str, version: &str, clock: F) -> Result<InstallOutcome>
    where
        F: Fn() -> SystemTime,
    {
        let name = RuntimeName::new(name)?;
        let version = RuntimeVersion::new(version)?;
        if let Some(path) = install::installed_path(self.paths, &name, &version)? {
            return Ok(InstallOutcome::AlreadyPresent(path));
        }
        if cfg!(unix) && matches!(name.as_str(), "php" | "nginx" | "mysql") {
            let (slot, _) = VersionSlot::new(&name, &version)?;
            let _lock = maintenance_lock(self.paths, &slot)?;
            if let Some(path) = install::installed_path(self.paths, &name, &version)? {
                return Ok(InstallOutcome::AlreadyPresent(path));
            }
            let installed = install::installed(self.paths)?;
            if let Some(current) = slot.selected(self.paths, &installed)? {
                // Pin the existing default before another version can appear.
                write_selection(self.paths, &slot, &current)?;
            }
            return self.install_version(&name, &version, clock);
        }
        self.install_version(&name, &version, clock)
    }

    /// Stages and selects a newer Nginx version or a patch of an installed PHP line.
    pub fn update<F>(&self, name: &str, version: &str, clock: F) -> Result<()>
    where
        F: Fn() -> SystemTime,
    {
        let name = RuntimeName::new(name)?;
        let version = RuntimeVersion::new(version)?;
        let (slot, target) = VersionSlot::new(&name, &version)?;
        let _lock = maintenance_lock(self.paths, &slot)?;
        let installed = install::installed(self.paths)?;
        let current = slot.selected(self.paths, &installed)?.ok_or_else(|| {
            Error::Internal(format!(
                "{name} is not installed for this version; use `ck install {name} {version}` first"
            ))
        })?;
        if current == version {
            return Ok(());
        }
        if target <= version_number(&name, &current)? {
            return Err(Error::Internal(format!(
                "{name} {version} is not newer than {current}; use `ck use {name} {version}` to roll back"
            )));
        }

        // Persist the old selection first so even an interrupted update
        // inherits it when the supervisor next starts.
        write_selection(self.paths, &slot, &current)?;
        self.install_version(&name, &version, clock)?;
        write_selection(self.paths, &slot, &version)
    }

    fn install_version<F>(
        &self,
        name: &RuntimeName,
        version: &RuntimeVersion,
        clock: F,
    ) -> Result<InstallOutcome>
    where
        F: Fn() -> SystemTime,
    {
        if let Some(path) = install::installed_path(self.paths, name, version)? {
            return Ok(InstallOutcome::AlreadyPresent(path));
        }
        let catalog = catalog::refresh_with(
            self.paths,
            self.trust,
            self.transport,
            self.catalog_url,
            &clock,
        )?;
        install::install(self.paths, &catalog, self.transport, name, version, clock())
    }

    /// The installed versions, sorted. This touches no catalog and no network.
    pub fn installed(&self) -> Result<Vec<InstalledRuntime>> {
        install::installed(self.paths)
    }
}

/// Selects an installed PHP patch or Nginx version without using the catalog.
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
    write_selection(paths, &slot, &version)
}

/// Removes a PHP patch or Nginx version offline. Removing a selected version
/// with siblings requires an explicit switch first.
pub fn uninstall(paths: &Paths, name: &str, version: &str) -> Result<()> {
    let name = RuntimeName::new(name)?;
    let version = RuntimeVersion::new(version)?;
    let (slot, _) = VersionSlot::new(&name, &version)?;
    let _lock = maintenance_lock(paths, &slot)?;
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
                "{name} {version} is selected; use `ck use {name} <version>` to select another version first"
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
    install::uninstall(paths, &name, &version)
}

/// Lists installed versions, marking the selected PHP patches and the
/// selected Nginx and MySQL versions.
pub fn installed_with_selection(paths: &Paths) -> Result<Vec<(InstalledRuntime, bool)>> {
    let mut installed = install::installed(paths)?;
    let (php, nginx, mysql) = match selected_versions(paths, &installed) {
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
                "nginx" => nginx.as_ref() == Some(&runtime.version),
                "mysql" => mysql.as_ref() == Some(&runtime.version),
                _ => false,
            };
            (runtime, active)
        })
        .collect())
}

fn selected_versions(
    paths: &Paths,
    installed: &[InstalledRuntime],
) -> Result<(
    Vec<config::PhpLine>,
    Option<RuntimeVersion>,
    Option<RuntimeVersion>,
)> {
    if !cfg!(unix) {
        return Ok((Vec::new(), None, None));
    }
    Ok((
        config::php_lines(paths, installed)?,
        registry::selected(paths, installed, "nginx")?.map(|r| r.version.clone()),
        registry::selected(paths, installed, "mysql")?.map(|r| r.version.clone()),
    ))
}

enum VersionSlot {
    Php(String),
    Nginx,
    Mysql,
}

impl VersionSlot {
    fn new(name: &RuntimeName, version: &RuntimeVersion) -> Result<(Self, PatchVersion)> {
        if !cfg!(unix) || !matches!(name.as_str(), "php" | "nginx" | "mysql") {
            return Err(Error::Internal(
                "this operation is available only for PHP, Nginx and MySQL on Linux and macOS"
                    .to_owned(),
            ));
        }
        let parsed = version_number(name, version)?;
        let slot = if name.as_str() == "php" {
            let line = parsed.line();
            config::check_php_port(&line)?;
            Self::Php(line)
        } else if name.as_str() == "mysql" {
            Self::Mysql
        } else {
            Self::Nginx
        };
        Ok((slot, parsed))
    }

    fn includes(&self, runtime: &InstalledRuntime) -> bool {
        match self {
            Self::Php(line) => {
                runtime.name.as_str() == "php"
                    && PatchVersion::parse(runtime.version.as_str())
                        .is_some_and(|version| version.line() == *line)
            }
            Self::Nginx => runtime.name.as_str() == "nginx",
            Self::Mysql => runtime.name.as_str() == "mysql",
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
            Self::Nginx => Ok(registry::selected(paths, installed, "nginx")?
                .map(|selected| selected.version.clone())),
            Self::Mysql => Ok(registry::selected(paths, installed, "mysql")?
                .map(|selected| selected.version.clone())),
        }
    }

    fn selection_path(&self, paths: &Paths) -> PathBuf {
        match self {
            Self::Php(line) => config::php_selection_path(paths, line),
            Self::Nginx => registry::selection_path(paths, "nginx"),
            Self::Mysql => registry::selection_path(paths, "mysql"),
        }
    }

    fn service_id(&self) -> Result<ServiceId> {
        match self {
            Self::Php(line) => ServiceId::new(format!("php-{}", line.replace('.', "-"))),
            Self::Nginx => ServiceId::new("nginx"),
            Self::Mysql => ServiceId::new("mysql"),
        }
    }
}

fn version_number(name: &RuntimeName, version: &RuntimeVersion) -> Result<PatchVersion> {
    PatchVersion::parse(version.as_str())
        .ok_or_else(|| Error::Internal(format!("{name} {version} must be an exact patch version")))
}

fn maintenance_lock(paths: &Paths, slot: &VersionSlot) -> Result<InstanceLock> {
    layout::ensure(paths)?;
    let lock = InstanceLock::try_acquire(paths)?.ok_or_else(|| {
        Error::Internal(
            "runtime maintenance requires a stopped supervisor; run `ck supervisor stop` and try again"
                .to_owned(),
        )
    })?;
    let id = slot.service_id()?;
    let record = paths.record_file(&id);
    match fs::symlink_metadata(&record) {
        // A prior supervisor crash can leave a service alive after the lock
        // is released. Let the normal adoption path reconcile its record.
        Ok(_) => Err(Error::Internal(format!(
            "{id} still has a service record; run `ck start {id}` and `ck supervisor stop` before runtime maintenance"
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
