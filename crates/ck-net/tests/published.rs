//! The published GitHub releases over real HTTPS, through the app's own calls. `#[ignore]`;
//! `catalog-check.yml` runs it with `CK_PUBLISHED_CHECK` (probe, fetch, install, run). The profile
//! is `Standard` so release rules apply; `run` executes PHP in CI only.

#[cfg(unix)]
#[path = "support/php.rs"]
mod php;

use std::env;
use std::fs::{self, DirBuilder};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use ck_core::Error;
use ck_core::app_update;
use ck_core::catalog::schema::{Platform, RuntimeName, RuntimeVersion};
use ck_core::catalog::trust::{CATALOG_URL, Trust, release_download_prefix};
use ck_core::catalog::{Catalog, refresh};
use ck_core::download::policy::TransportPolicy;
use ck_core::install::{InstallOutcome, install};
use ck_core::layout;
use ck_core::paths::{Paths, Profile};
use ck_net::HttpTransport;

const CHECK_VAR: &str = "CK_PUBLISHED_CHECK";
const MIN_DAYS_VAR: &str = "CK_PUBLISHED_MIN_DAYS";
#[cfg(unix)]
const SMOKE_VAR: &str = "CK_PHP_SMOKE";

const PROBE: &str = "catalog-v1/transport-probe.txt";

const DAY_SECONDS: u64 = 24 * 60 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Check {
    Probe,
    Fetch,
    Install,
    Run,
}

impl Check {
    /// No default, so a typo never checks less.
    fn from_env() -> Self {
        let value = env::var(CHECK_VAR).unwrap_or_default();
        match value.as_str() {
            "probe" => Self::Probe,
            "fetch" => Self::Fetch,
            "install" => Self::Install,
            "run" => Self::Run,
            _ => panic!("set {CHECK_VAR} to probe, fetch, install or run (it is {value:?})"),
        }
    }
}

#[test]
#[ignore = "network: GitHub Releases; catalog-check.yml runs it with CK_PUBLISHED_CHECK"]
fn the_published_catalog_and_runtimes_fetch_and_install_over_https() {
    let check = Check::from_env();
    // Before any request, so `--ignored` never runs PHP on a developer machine.
    let runner = (check == Check::Run).then(Runner::prepare);
    let min_days = min_days();

    let root = TempRoot::create("ck net-published");
    let paths = Paths {
        home: root.path().to_path_buf(),
        data: root.path().join("data"),
        profile: Profile::Standard,
    };
    layout::ensure(&paths).unwrap();
    let transport = HttpTransport::new(&TransportPolicy::current(paths.profile));
    let trust = Trust::release().unwrap();

    if check == Check::Probe {
        probe(&paths, &trust, &transport);
        return;
    }

    let catalog = fetch(&paths, &trust, &transport, min_days);
    let has_app = print_app(&catalog);
    if check == Check::Fetch {
        return;
    }

    if has_app {
        check_app_package(&paths, &trust, &transport, &catalog, root.path());
    }
    let installed = install_all(&paths, &catalog, &transport);
    if let Some(runner) = runner {
        runner.run(&installed);
    }
}

type Installed = (RuntimeName, RuntimeVersion, PathBuf);

#[cfg(unix)]
struct Runner {
    smoke: PathBuf,
}

#[cfg(unix)]
impl Runner {
    /// Refuses outside CI.
    fn prepare() -> Self {
        php::require_ci();
        let smoke = env::var_os(SMOKE_VAR)
            .map(PathBuf::from)
            .unwrap_or_else(|| panic!("run needs {SMOKE_VAR}: the smoke script's path"));
        assert!(smoke.is_absolute(), "{SMOKE_VAR} must be absolute");
        assert!(smoke.is_file(), "{SMOKE_VAR} is not a file");
        Self { smoke }
    }

    fn run(&self, installed: &[Installed]) {
        for (name, version, dir) in installed {
            if name.as_str() != "php" {
                eprintln!("{name} {version}: nothing to run");
                continue;
            }
            let patch = version.as_str().split('-').next().unwrap();
            let started = Instant::now();
            php::check_installed(dir, patch, Some(self.smoke.as_os_str()));
            eprintln!(
                "{name} {version}: php -v, the smoke script and each extension passed in {:?}",
                started.elapsed()
            );
        }
    }
}

#[cfg(not(unix))]
struct Runner;

#[cfg(not(unix))]
impl Runner {
    fn prepare() -> Self {
        Self
    }

    fn run(&self, installed: &[Installed]) {
        eprintln!(
            "run: nothing is run on this OS; {} installed",
            installed.len()
        );
    }
}

/// The probe reaching the catalog checks proves the transport steps.
fn probe(paths: &Paths, trust: &Trust, transport: &HttpTransport) {
    let prefix = release_download_prefix().expect("CATALOG_URL is a release download URL");
    let url = format!("{prefix}{PROBE}");
    let error = refresh(paths, trust, transport, &url, SystemTime::now())
        .expect_err("the probe file is not a catalog");
    eprintln!("probe: {error}");
    assert!(
        matches!(error, Error::CatalogInvalid { .. }),
        "expected a catalog-format error, which comes only once the bytes arrived; got {error:?}"
    );
    assert!(
        !paths.catalog_file().exists(),
        "a refused catalog was stored"
    );
}

fn fetch(
    paths: &Paths,
    trust: &Trust,
    transport: &HttpTransport,
    min_days: Option<u64>,
) -> Catalog {
    let url = CATALOG_URL.expect("a catalog URL is built in");
    let now = SystemTime::now();
    let catalog = refresh(paths, trust, transport, url, now)
        .unwrap_or_else(|error| panic!("the published catalog is refused: {error}"));

    let now_seconds = now.duration_since(UNIX_EPOCH).unwrap().as_secs();
    let left = catalog.expires().saturating_sub(now_seconds);
    eprintln!(
        "catalog: sequence {}, expires at {} (Unix seconds, {} days {} hours from now), \
         signed by key {}, {} runtime entries",
        catalog.sequence(),
        catalog.expires(),
        left / DAY_SECONDS,
        left % DAY_SECONDS / 3600,
        stored_key_id(paths),
        catalog.runtimes().len()
    );
    if let Some(days) = min_days {
        assert!(
            left >= days.saturating_mul(DAY_SECONDS),
            "the catalog expires in less than {days} days: sign a new one"
        );
    }
    catalog
}

/// Each package must be an asset of its own `v<version>` release.
fn print_app(catalog: &Catalog) -> bool {
    let Some(app) = catalog.app() else {
        eprintln!("app: the catalog has no app entry");
        return false;
    };
    let prefix = release_download_prefix().expect("CATALOG_URL is a release download URL");
    let release = format!("{prefix}v{}/", app.version);
    eprintln!(
        "app: {}, {} package(s), notes of {} line(s)",
        app.version,
        app.artifacts.len(),
        app.notes.lines().count()
    );
    for artifact in &app.artifacts {
        eprintln!(
            "app: {} {} {}: {} bytes, SHA-256 {}",
            artifact.os.as_str(),
            artifact.arch.as_str(),
            artifact.kind,
            artifact.size,
            artifact.sha256
        );
        assert!(
            artifact.url.starts_with(&release),
            "the app's {} {} package is not an asset of {release}",
            artifact.os.as_str(),
            artifact.arch.as_str()
        );
    }
    true
}

/// Downloads, plans and (Linux) copies the package like root would. Nothing is installed.
fn check_app_package(
    paths: &Paths,
    trust: &Trust,
    transport: &HttpTransport,
    catalog: &Catalog,
    scratch: &Path,
) {
    // Below every release.
    const OLDEST: &str = "0.0.0";

    let platform = Platform::current().expect("a v1 computer");
    let app = catalog.app().expect("the catalog has an app entry");
    if app_update::package_for(app, platform).is_none() {
        eprintln!("app: no package for {platform}");
        return;
    }
    let now = SystemTime::now();
    let started = Instant::now();
    let package = app_update::download(paths, transport, catalog, OLDEST, now)
        .unwrap_or_else(|error| panic!("the app package is refused: {error}"));
    eprintln!(
        "app: {} downloaded and matched its pins in {:?}",
        package.version(),
        started.elapsed()
    );
    let stored = fs::read(paths.catalog_file()).unwrap();
    let plan = app_update::plan_install(&stored, trust, OLDEST, Some(platform), now)
        .unwrap_or_else(|error| panic!("the root side would refuse the catalog: {error}"));

    #[cfg(target_os = "linux")]
    {
        let run = scratch.join("run");
        private_dir_builder().create(&run).unwrap();
        let staged = app_update::stage(&plan, package.path(), &run)
            .unwrap_or_else(|error| panic!("the root side would refuse the package: {error}"));
        eprintln!(
            "app: the root side's copy {} matched its pins",
            staged.deb().display()
        );
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (plan, scratch);
}

fn install_all(paths: &Paths, catalog: &Catalog, transport: &HttpTransport) -> Vec<Installed> {
    let platform = Platform::current().expect("a v1 computer");
    // A version may span several entries.
    let mut versions: Vec<(RuntimeName, RuntimeVersion)> = Vec::new();
    for runtime in catalog.runtimes() {
        let here = runtime
            .artifacts
            .iter()
            .any(|artifact| artifact.os == platform.os && artifact.arch == platform.arch);
        let version = (runtime.name.clone(), runtime.version.clone());
        if here && !versions.contains(&version) {
            versions.push(version);
        }
    }
    // Windows archives come later (M2c).
    if cfg!(unix) {
        assert!(
            !versions.is_empty(),
            "the catalog has nothing for {platform}"
        );
    } else if versions.is_empty() {
        eprintln!("install: the catalog has nothing for {platform} yet");
    }

    let mut installed = Vec::new();
    for (name, version) in versions {
        let now = SystemTime::now();
        let size = catalog
            .artifact(&name, &version, platform, now)
            .unwrap()
            .size;
        let started = Instant::now();
        let outcome = install(paths, catalog, transport, &name, &version, now)
            .unwrap_or_else(|error| panic!("installing {name} {version} failed: {error}"));
        let took = started.elapsed();
        let dir = paths.runtime_dir(&name, &version);
        assert_eq!(outcome, InstallOutcome::Installed(dir.clone()));
        eprintln!("{name} {version}: {size} bytes downloaded and installed in {took:?}");
        installed.push((name, version, dir));
    }
    installed
}

fn min_days() -> Option<u64> {
    let value = env::var(MIN_DAYS_VAR).ok()?;
    Some(
        value
            .parse()
            .unwrap_or_else(|_| panic!("{MIN_DAYS_VAR} is not a whole number of days: {value:?}")),
    )
}

/// Only a verified envelope reaches the cache.
fn stored_key_id(paths: &Paths) -> String {
    let bytes = fs::read(paths.catalog_file()).unwrap();
    let envelope: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    envelope["key_id"]
        .as_str()
        .expect("the envelope has a key id")
        .to_owned()
}

struct TempRoot(PathBuf);

impl TempRoot {
    fn create(label: &str) -> Self {
        // Keeps folders unique across runs and parallel tests.
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.subsec_nanos());
        let index = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = env::temp_dir().join(format!("{label}-{}-{nanos}-{index}", process::id()));
        private_dir_builder()
            .create(&path)
            .unwrap_or_else(|error| panic!("cannot create {}: {error}", path.display()));
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

#[cfg(unix)]
fn private_dir_builder() -> DirBuilder {
    use std::os::unix::fs::DirBuilderExt;

    let mut builder = DirBuilder::new();
    builder.mode(0o700);
    builder
}

#[cfg(windows)]
fn private_dir_builder() -> DirBuilder {
    DirBuilder::new()
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
