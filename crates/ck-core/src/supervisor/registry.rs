//! Which services the supervisor manages.
//!
//! A standard profile registers the real web stack: the installed
//! `nginx`, the installed `mysql`, and on Unix the installed `postgresql`,
//! `valkey` and `mailpit` and one `php-<line>` service per installed PHP
//! line — PHP-FPM, PostgreSQL, Valkey and Mailpit are not built for
//! Windows — and on Unix each site's start-up command, last. The specs
//! come from the service adapters, the installed layout and the site list
//! alone: no catalog, no network, and the IPC still carries service ids
//! only.
//!
//! A debug build's isolated test profile keeps `state/dev-services.json`
//! instead, so tests can run the dummy service. A release binary cannot
//! read programs from the data folder at all, so its isolated branch
//! registers nothing.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config;
use crate::error::{Error, Result};
use crate::install::{self, InstalledRuntime};
use crate::paths::{Paths, Profile};
use crate::runtime;
use crate::service::adapters;
use crate::service::spec::{ServiceId, ServiceSpec, StopSignal};
use crate::site;
use crate::version::Build;

/// `state/dev-services.json`.
///
/// ```json
/// {"services": [{"id": "dummy", "program": "/abs/ck-test-service",
///   "args": ["--port", "47001"], "env": [], "port": 47001,
///   "stop": {"signal": "term"},
///   "protected": false, "ready_timeout_ms": 5000, "stop_timeout_ms": 2000}]}
/// ```
///
/// An entry may add `"restart": {"min_uptime_ms": 300, "first_delay_ms": 200,
/// "max_in_window": 2, "window_ms": 60000}`, so tests of restart on crash
/// run in seconds; without it the service has the production policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DevServicesFile {
    pub services: Vec<DevService>,
}

/// One entry of [`DevServicesFile`]. Every field is required except `env`
/// and `restart`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DevService {
    pub id: ServiceId,
    /// Absolute path of the program.
    pub program: PathBuf,
    pub args: Vec<String>,
    /// Added after the cleared environment's short allow-list.
    #[serde(default)]
    pub env: Vec<(String, String)>,
    pub port: u16,
    pub stop: DevStop,
    pub protected: bool,
    pub ready_timeout_ms: u64,
    pub stop_timeout_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart: Option<DevRestart>,
}

/// A restart on crash policy for a test service (`RestartPolicy`, in
/// milliseconds).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DevRestart {
    pub min_uptime_ms: u64,
    pub first_delay_ms: u64,
    pub max_in_window: u32,
    pub window_ms: u64,
}

/// `{"signal": "term"}` (Unix only) or `{"command": {"program": …, "args": […]}}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DevStop {
    Signal(StopSignal),
    Command(DevStopCommand),
}

/// The `command` form of [`DevStop`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DevStopCommand {
    /// Absolute path of the program.
    pub program: PathBuf,
    pub args: Vec<String>,
}

/// The services to register.
///
/// A standard profile derives the real web-stack services from the
/// installed runtimes ([`real`]). A debug build's isolated profile reads
/// `dev-services.json` (a missing file means none) and validates each
/// spec; a file that is not valid JSON for [`DevServicesFile`] is an
/// error. A release build's isolated branch registers nothing, so a
/// release binary never reads programs from the data folder.
pub fn load(paths: &Paths) -> Result<Vec<ServiceSpec>> {
    match paths.profile {
        Profile::Standard => real(paths),
        Profile::Isolated => dev::load(paths),
    }
}

/// Reads every store a supervisor start reads — the site list, the
/// installed runtimes and their selections, the PHP settings with each
/// line's build manifest, the Nginx, MySQL and PostgreSQL settings, or a debug
/// build's dev services — and writes nothing. Apply & restart calls it before it stops
/// anything, so a store the new supervisor would refuse is refused while
/// every service still runs.
///
/// It also rehearses the read-only half of the start's CA check
/// ([`check_ca`]) with no profile validator; [`preflight_with_ca`] adds
/// one.
///
/// The configs, the MySQL initialization and the certificate issuance are
/// not rehearsed here: they write, and their failures are reported by the
/// start itself.
pub fn preflight(paths: &Paths) -> Result<()> {
    preflight_with_ca(paths, None)
}

/// [`preflight`], with `validate_ca` checking an existing CA's profile as
/// the start does (`ck_certs::validate_ca_profile`, which this crate
/// cannot name: ck-certs depends on it).
pub fn preflight_with_ca(paths: &Paths, validate_ca: Option<CaValidator>) -> Result<()> {
    site::load(paths)?;
    match paths.profile {
        Profile::Standard => {
            let installed = install::installed(paths)?;
            for name in runtime::SINGLE_SLOTS {
                selected(paths, &installed, name)?;
            }
            // The PHP lines with their settings store and extension
            // choices, and the Nginx, MySQL and PostgreSQL settings, as
            // `config::generate` reads them on every OS.
            config::php_lines_configured(paths, &installed)?;
            config::service_stores(paths)?;
        }
        Profile::Isolated => {
            dev::load(paths)?;
        }
    }
    check_ca(paths, validate_ca)
}

/// Checks a CA file's profile; an error refuses the CA.
pub type CaValidator = fn(&Path) -> Result<()>;

/// What the start's CA step refuses without writing (the certificate
/// provider runs it before any service is registered): a certificate
/// without its key, which is never regenerated, and, when both exist and
/// `validate` is given, a certificate whose profile is not the CA's. No CA
/// at all is fine: the start issues one.
fn check_ca(paths: &Paths, validate: Option<CaValidator>) -> Result<()> {
    let cert = paths.ca_cert_file();
    let key = paths.ca_key_file();
    match (cert.exists(), key.exists()) {
        (true, true) => validate.map_or(Ok(()), |validate| validate(&cert)),
        (true, false) => Err(Error::Internal(format!(
            "{} exists without its key {}; a CA that may already be trusted \
             is never silently regenerated. Restore the key, or remove both \
             files to build a new CA (and trust it again).",
            cert.display(),
            key.display(),
        ))),
        (false, _) => Ok(()),
    }
}

/// The real web-stack services of a standard profile.
///
/// 1. [`install::installed`] lists `runtimes/` directly: no catalog and no
///    network, so an expired or missing catalog never stops an installed
///    runtime from running, and nothing is fetched here.
/// 2. [`config::generate`] writes the configs those services run with,
///    and its notes on skipped PHP extensions go to the log; the terminal
///    commands' scripts are rewritten beside them (`launchers::refresh`).
/// 3. One adapter builds each spec: the selected or newest installed
///    `nginx` and `mysql` ([`selected`]), and on Unix the selected
///    `postgresql` (its data folder initialized once first), `valkey` and
///    `mailpit` and one `php-<line>` per installed PHP line —
///    none of those is built for Windows, so none is registered there.
///
/// The specs are registered in reverse stop order: the manager's
/// `stop_all` walks them backwards, so the sites' start-up commands stop
/// first, then the front door (nginx), and the database goes down last.
/// Starts run one at a time, so a command waiting on its port never holds
/// up the web stack. A runtime that is not installed produces no service,
/// and every spec is validated before it is returned; a site's start-up
/// command that cannot be registered is logged and left out
/// ([`site_commands`]), never refusing the start.
fn real(paths: &Paths) -> Result<Vec<ServiceSpec>> {
    let installed = install::installed(paths)?;
    // A corrupt or invalid site store refuses the start (fail closed), the
    // same way the catalog state does; a missing store is simply no sites.
    let sites = site::load(paths)?;
    for note in config::generate(paths, &installed, &sites)? {
        super::log::warn(note);
    }
    // The terminal commands run what this start runs. They never refuse
    // the start: a failure is logged and the old scripts stay.
    if let Err(error) = crate::launchers::refresh(paths) {
        super::log::warn(format!("the terminal commands were not rewritten: {error}"));
    }
    let mysql = selected(paths, &installed, "mysql")?;
    if mysql.is_some() && config::mysql_init_pending(paths) {
        // The block below is the only slow part of a first start; say so,
        // because the client's not-started error carries this log's tail.
        super::log::info(
            "the one-time MySQL initialization is running; \
             the supervisor answers once it completes",
        );
    }
    // A fresh MySQL datadir is initialized once, before any service starts;
    // a failure refuses the supervisor start. The binary that builds it is
    // the one about to run, so the schema and the server always match.
    crate::mysql_auth::sweep_check_files(paths);
    config::ensure_mysql_initialized(paths, mysql)?;
    // PostgreSQL's data folder the same way, on Unix only (not built for
    // Windows).
    let postgresql = if cfg!(unix) {
        selected(paths, &installed, "postgresql")?
    } else {
        None
    };
    if postgresql.is_some() && config::postgresql_init_pending(paths) {
        super::log::info(
            "the one-time PostgreSQL initialization is running; \
             the supervisor answers once it completes",
        );
    }
    config::ensure_postgresql_initialized(paths, postgresql)?;
    let mut specs = Vec::new();
    if let Some(mysql) = mysql {
        specs.push(adapters::mysql(
            paths,
            &paths.runtime_dir(&mysql.name, &mysql.version),
        )?);
    }
    #[cfg(unix)]
    if let Some(postgresql) = postgresql {
        specs.push(adapters::postgresql(
            paths,
            &paths.runtime_dir(&postgresql.name, &postgresql.version),
            &config::postgresql_major(postgresql)?,
        )?);
    }
    #[cfg(unix)]
    if let Some(valkey) = selected(paths, &installed, "valkey")? {
        specs.push(adapters::valkey(
            paths,
            &paths.runtime_dir(&valkey.name, &valkey.version),
        )?);
    }
    #[cfg(unix)]
    if let Some(mailpit) = selected(paths, &installed, "mailpit")? {
        specs.push(adapters::mailpit(
            paths,
            &paths.runtime_dir(&mailpit.name, &mailpit.version),
        )?);
    }
    #[cfg(unix)]
    for line in config::php_lines(paths, &installed)? {
        specs.push(adapters::php_fpm(paths, &line.line, &line.root)?);
    }
    if let Some(nginx) = selected(paths, &installed, "nginx")? {
        specs.push(adapters::nginx(
            paths,
            &paths.runtime_dir(&nginx.name, &nginx.version),
        )?);
    }
    for spec in &specs {
        spec.validate()?;
    }
    #[cfg(unix)]
    specs.extend(site_commands(
        paths,
        &sites,
        std::env::var_os("PATH").as_deref(),
    ));
    Ok(specs)
}

/// The start-up commands of `sites` (Unix): each script written to its
/// private file, then its spec. One site's problem — a script that cannot
/// be written, an id another site's command already has — is logged with
/// its slug, never its script, and leaves that command out, so the rest
/// of the engine still starts. Then the scripts of commands that are gone
/// are removed. `engine_path` is the engine's own `PATH`.
#[cfg(unix)]
fn site_commands(
    paths: &Paths,
    sites: &[site::Site],
    engine_path: Option<&std::ffi::OsStr>,
) -> Vec<ServiceSpec> {
    let mut specs: Vec<ServiceSpec> = Vec::new();
    for site in sites {
        let Some(startup) = &site.startup else {
            continue;
        };
        match site_command(paths, site, startup, engine_path, &specs) {
            Ok(spec) => specs.push(spec),
            Err(error) => super::log::warn(format!(
                "site {}'s start-up command is not registered: {error}",
                site.slug
            )),
        }
    }
    let kept: Vec<ServiceId> = specs.iter().map(|spec| spec.id.clone()).collect();
    for problem in config::prune_site_commands(paths, &kept) {
        super::log::warn(format!("an old start-up script stays: {problem}"));
    }
    specs
}

/// One site's start-up command, refused when `taken` already holds its id.
#[cfg(unix)]
fn site_command(
    paths: &Paths,
    site: &site::Site,
    startup: &site::Startup,
    engine_path: Option<&std::ffi::OsStr>,
    taken: &[ServiceSpec],
) -> Result<ServiceSpec> {
    let id = site::startup::service_id(&site.slug)?;
    if let Some(other) = taken.iter().find(|spec| spec.id == id) {
        return Err(Error::Internal(format!(
            "another site's start-up command already has its service id {}; rename one \
             of the two sites",
            other.id
        )));
    }
    let script = config::write_site_command(paths, &id, &startup.script)?;
    let spec = adapters::site_command(paths, site, startup, &script, engine_path)?;
    spec.validate()?;
    Ok(spec)
}

pub(crate) fn selection_path(paths: &Paths, name: &str) -> PathBuf {
    paths.state_dir().join(format!("{name}.active"))
}

/// The installed version of a single slot `name` (`nginx`, `mysql`,
/// `postgresql`, `valkey`, `mailpit`, `phpmyadmin` or `adminer`) to register or serve: the recorded selection when one
/// exists, else the newest. The selection file
/// is a Linux/macOS convention (D26 keeps Windows as it stands), so on
/// Windows this is just the newest.
pub(crate) fn selected<'a>(
    paths: &Paths,
    installed: &'a [InstalledRuntime],
    name: &str,
) -> Result<Option<&'a InstalledRuntime>> {
    let newest = newest(installed, name);
    if newest.is_none() || !cfg!(unix) {
        return Ok(newest);
    }
    let path = selection_path(paths, name);
    let Some(selected_version) = config::read_selection(&path)? else {
        return Ok(newest);
    };
    let selected = installed
        .iter()
        .find(|runtime| runtime.name.as_str() == name && runtime.version == selected_version)
        .ok_or_else(|| {
            Error::Internal(format!(
                "{} does not select an installed {name} version",
                path.display()
            ))
        })?;
    Ok(Some(selected))
}

/// The installed version of `name` to run, when any is installed: the
/// newest, because a service runs one version at a time (D11 is a site's
/// choice, not a service's).
///
/// Versions compare numerically, never as strings: `1.25.10` is newer than
/// `1.25.9` ([`version_rank`]). Ties break by the folder name, so the
/// choice never depends on the order of the list.
pub(crate) fn newest<'a>(
    installed: &'a [InstalledRuntime],
    name: &str,
) -> Option<&'a InstalledRuntime> {
    installed
        .iter()
        .filter(|runtime| runtime.name.as_str() == name)
        .max_by_key(|runtime| {
            (
                version_rank(runtime.version.as_str()),
                runtime.version.as_str(),
            )
        })
}

/// The rank of one version folder name among its siblings: its dotted
/// numbers, read laxly (any count, leading zeros allowed), then the build
/// part as [`Build`] orders it, so it agrees with [`PatchVersion`] on which
/// build is newest; nothing for any other name, which sorts below every
/// shaped one. Ties break by the name itself in [`newest`].
///
/// [`PatchVersion`]: crate::version::PatchVersion
fn version_rank(version: &str) -> Option<(Vec<u64>, Build)> {
    let (numbers, build) = match version.split_once('-') {
        Some((numbers, suffix)) => (numbers, Build::parse_suffix(suffix)?),
        None => (version, Build::None),
    };
    let mut rank = Vec::new();
    for number in numbers.split('.') {
        rank.push(number.parse().ok()?);
    }
    Some((rank, build))
}

/// The loader exists only in debug builds, so a release binary cannot read
/// programs from the data folder at all.
#[cfg(debug_assertions)]
mod dev {
    use std::ffi::OsString;
    use std::fs;
    use std::io;
    use std::time::Duration;

    use super::{DevService, DevServicesFile, DevStop};
    use crate::error::{Error, Result};
    use crate::paths::{Paths, Profile};
    use crate::service::spec::{ReadyCheck, ServiceSpec, StopMethod};
    use crate::service::supervise::RestartPolicy;

    pub(super) fn load(paths: &Paths) -> Result<Vec<ServiceSpec>> {
        if paths.profile != Profile::Isolated {
            return Ok(Vec::new());
        }
        let path = paths.dev_services_file();
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(Error::io("read", path, e)),
        };
        let file: DevServicesFile =
            serde_json::from_slice(&bytes).map_err(|source| Error::BadFile { path, source })?;
        file.services
            .into_iter()
            .map(|service| {
                let spec = into_spec(service);
                spec.validate()?;
                Ok(spec)
            })
            .collect()
    }

    /// A test service is ready by its port, runs in the data folder and
    /// inherits nothing, like every runtime service.
    fn into_spec(service: DevService) -> ServiceSpec {
        let stop = match service.stop {
            DevStop::Signal(signal) => StopMethod::Signal(signal),
            DevStop::Command(command) => StopMethod::Command {
                program: command.program,
                args: command.args.into_iter().map(OsString::from).collect(),
            },
        };
        ServiceSpec {
            id: service.id,
            program: service.program,
            args: service.args.into_iter().map(OsString::from).collect(),
            env: service
                .env
                .into_iter()
                .map(|(name, value)| (OsString::from(name), OsString::from(value)))
                .collect(),
            port: service.port,
            extra_ports: Vec::new(),
            ready: ReadyCheck::Port,
            working_dir: None,
            inherit_env: Vec::new(),
            stop,
            protected: service.protected,
            ready_timeout: Duration::from_millis(service.ready_timeout_ms),
            stop_timeout: Duration::from_millis(service.stop_timeout_ms),
            restart: service
                .restart
                .map_or(RestartPolicy::PRODUCTION, |restart| RestartPolicy {
                    min_uptime: Duration::from_millis(restart.min_uptime_ms),
                    first_delay: Duration::from_millis(restart.first_delay_ms),
                    max_in_window: restart.max_in_window,
                    window: Duration::from_millis(restart.window_ms),
                }),
        }
    }
}

/// A release binary never reads programs from the data folder, so its
/// isolated branch registers nothing.
#[cfg(not(debug_assertions))]
mod dev {
    use crate::error::Result;
    use crate::paths::Paths;
    use crate::service::spec::ServiceSpec;

    pub(super) fn load(_paths: &Paths) -> Result<Vec<ServiceSpec>> {
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;

    use super::*;
    use crate::catalog::schema::{RuntimeName, RuntimeVersion};
    use crate::layout;
    use crate::paths::Profile;
    use crate::ports;
    use crate::test_support::TempDir;

    /// A standard profile with its layout ensured, as the supervisor has it
    /// before the registry runs.
    fn standard(tag: &str) -> (TempDir, Paths) {
        let root = TempDir::new(tag);
        let paths = Paths {
            home: root.path().to_path_buf(),
            data: root.path().join("data"),
            profile: Profile::Standard,
        };
        layout::ensure(&paths).unwrap();
        (root, paths)
    }

    /// Plants one installed runtime version folder, as an install leaves it:
    /// a private `runtimes/<name>/` first, then the version folder in it.
    /// Real private folders are all [`install::installed`] needs: it lists
    /// the layout, never a catalog.
    fn plant(paths: &Paths, name: &str, version: &str) {
        let name = RuntimeName::new(name).unwrap();
        let version = RuntimeVersion::new(version).unwrap();
        layout::create_private_dir(&paths.runtime_versions_dir(&name)).unwrap();
        layout::create_private_dir(&paths.runtime_dir(&name, &version)).unwrap();
        if name.as_str() == "mysql" {
            // The registry runs the one-time initialization when its
            // completion marker is missing and the datadir is empty; a
            // planted test runtime has no real mysqld, so it stands as
            // fully initialized: the marker, and data in the datadir.
            fs::write(
                crate::config::mysql_initialized_path(paths),
                b"initialized\n",
            )
            .unwrap();
            fs::write(paths.mysql_data_dir().join("mysql"), b"system schema").unwrap();
        }
        if name.as_str() == "postgresql" {
            // The same for PostgreSQL's one-time initialization.
            let major = version.as_str().split('.').next().unwrap();
            fs::write(
                crate::config::postgresql_initialized_path(paths, major),
                b"initialized\n",
            )
            .unwrap();
            let data = paths.postgresql_data_dir(major);
            fs::create_dir(&data).unwrap();
            fs::write(data.join("PG_VERSION"), b"18\n").unwrap();
        }
    }

    /// The ids of `specs`, in registration order.
    fn ids(specs: &[ServiceSpec]) -> Vec<String> {
        specs.iter().map(|spec| spec.id.to_string()).collect()
    }

    /// `paths`'s program path of one planted runtime.
    fn program(paths: &Paths, name: &str, version: &str, bin: &str) -> PathBuf {
        let name = RuntimeName::new(name).unwrap();
        let version = RuntimeVersion::new(version).unwrap();
        paths.runtime_dir(&name, &version).join("bin").join(bin)
    }

    #[test]
    fn only_an_isolated_profile_reads_dev_services() {
        let root = TempDir::new("registry-dev");
        let data = root.path().join("data");
        // Absolute on every OS, and a stop command passes `validate` on
        // Windows too, so only the profile check can make the list empty.
        let program = root.path().join("service");
        let file = DevServicesFile {
            services: vec![DevService {
                id: ServiceId::new("dummy").unwrap(),
                program: program.clone(),
                args: vec!["--port".to_owned(), "47001".to_owned()],
                env: Vec::new(),
                port: 47_001,
                stop: DevStop::Command(DevStopCommand {
                    program,
                    args: vec!["--stop".to_owned()],
                }),
                protected: false,
                ready_timeout_ms: 5000,
                stop_timeout_ms: 2000,
                restart: None,
            }],
        };
        let standard = Paths {
            home: root.path().to_path_buf(),
            data,
            profile: Profile::Standard,
        };
        // The standard profile runs the real registry, which needs the
        // layout the supervisor ensures before it.
        layout::ensure(&standard).unwrap();
        fs::write(
            standard.dev_services_file(),
            serde_json::to_vec(&file).unwrap(),
        )
        .unwrap();

        // The dummy stays a test-profile service: nothing is installed, and
        // the standard profile never reads the file that names it.
        assert!(load(&standard).unwrap().is_empty());

        let isolated = Paths {
            profile: Profile::Isolated,
            ..standard
        };
        let loaded = load(&isolated).unwrap();
        if cfg!(debug_assertions) {
            assert_eq!(loaded.len(), 1);
            assert_eq!(loaded[0].id.as_str(), "dummy");
        } else {
            assert!(loaded.is_empty());
        }
    }

    #[test]
    fn an_installed_layout_maps_to_valid_deterministic_unique_specs() {
        let (_root, paths) = standard("registry-layout");
        plant(&paths, "nginx", "1.27.3");
        plant(&paths, "mysql", "8.4.3");
        plant(&paths, "php", "8.5.13-ck1");
        plant(&paths, "php", "8.4.8");
        plant(&paths, "valkey", "9.2.2-ck1");
        plant(&paths, "mailpit", "1.35.1-ck1");
        plant(&paths, "postgresql", "18.7-20261230-01");
        // A runtime no adapter serves is installed but never registered.
        plant(&paths, "node", "22.11.0");

        let specs = load(&paths).unwrap();
        if cfg!(unix) {
            // The backing services, then the PHP lines, then the front door.
            assert_eq!(
                ids(&specs),
                [
                    "mysql",
                    "postgresql",
                    "valkey",
                    "mailpit",
                    "php-8-4",
                    "php-8-5",
                    "nginx"
                ]
            );
        } else {
            assert_eq!(ids(&specs), ["mysql", "nginx"]);
        }
        for spec in &specs {
            spec.validate().unwrap();
        }
        let unique: BTreeSet<_> = specs.iter().map(|spec| spec.id.clone()).collect();
        assert_eq!(unique.len(), specs.len(), "ids repeat: {:?}", ids(&specs));

        // Every program sits in its runtime's own bin/, never on a PATH.
        let nginx = specs
            .iter()
            .find(|spec| spec.id.as_str() == "nginx")
            .unwrap();
        let mysql = specs
            .iter()
            .find(|spec| spec.id.as_str() == "mysql")
            .unwrap();
        assert_eq!(nginx.program, program(&paths, "nginx", "1.27.3", "nginx"));
        assert_eq!(mysql.program, program(&paths, "mysql", "8.4.3", "mysqld"));
        assert_eq!(nginx.port, ports::WEB);
        assert_eq!(mysql.port, ports::MYSQL);
        assert!(mysql.protected, "the manager must never kill a database");
        assert!(!nginx.protected);
        if cfg!(unix) {
            let php = specs
                .iter()
                .find(|spec| spec.id.as_str() == "php-8-5")
                .unwrap();
            assert_eq!(php.program, program(&paths, "php", "8.5.13-ck1", "php-fpm"));
            assert_eq!(php.port, ports::php_fpm("8.5").unwrap());
            assert!(config::valkey_conf_path(&paths).exists());
            assert!(config::postgresql_conf_path(&paths).exists());
            assert!(config::postgresql_hba_path(&paths).exists());
            let postgresql = specs
                .iter()
                .find(|spec| spec.id.as_str() == "postgresql")
                .unwrap();
            assert!(
                postgresql.protected,
                "the manager must never kill a database"
            );
            assert_eq!(postgresql.port, ports::POSTGRESQL);
        }

        // The same layout gives the same specs on a second load, and the
        // configs they run with were generated beside them.
        assert_eq!(load(&paths).unwrap(), specs);
        assert!(config::nginx_conf_path(&paths).exists());
        assert!(config::mysql_cnf_path(&paths).exists());
    }

    #[test]
    fn the_newest_installed_version_of_a_service_runtime_wins() {
        let (_root, paths) = standard("registry-newest");
        // Lexically "1.25.10" sorts below "1.25.9"; numerically it is newer.
        for version in ["1.9.0", "1.25.9", "1.25.10"] {
            plant(&paths, "nginx", version);
        }
        for version in ["8.4.3", "8.4.10"] {
            plant(&paths, "mysql", version);
        }
        // The newest patch of a PHP line is the one its service runs, with
        // a `-ck<N>` rebuild of one patch ranking above the plain patch.
        for version in ["8.5.12", "8.5.13", "8.5.13-ck1"] {
            plant(&paths, "php", version);
        }

        let specs = load(&paths).unwrap();
        let spec = |id: &str| {
            specs
                .iter()
                .find(|spec| spec.id.as_str() == id)
                .unwrap_or_else(|| panic!("no {id} service: {:?}", ids(&specs)))
        };
        assert_eq!(
            spec("nginx").program,
            program(&paths, "nginx", "1.25.10", "nginx")
        );
        assert_eq!(
            spec("mysql").program,
            program(&paths, "mysql", "8.4.10", "mysqld")
        );
        if cfg!(unix) {
            assert_eq!(
                spec("php-8-5").program,
                program(&paths, "php", "8.5.13-ck1", "php-fpm")
            );
        }
    }

    #[test]
    fn version_ranks_are_numeric_not_lexical() {
        // The case a folder-name sort gets wrong: "1.25.10" < "1.25.9" as
        // strings, newer as versions.
        assert!(version_rank("1.25.9") < version_rank("1.25.10"));
        // Components compare left to right, however many there are.
        assert!(version_rank("8.4") < version_rank("8.10"));
        assert!(version_rank("1.27") < version_rank("1.27.1"));
        // A `-ck<N>` rebuild ranks above the plain patch, below the next.
        assert!(version_rank("8.5.13") < version_rank("8.5.13-ck1"));
        assert!(version_rank("8.5.13-ck1") < version_rank("8.5.13-ck2"));
        assert!(version_rank("8.5.13-ck2") < version_rank("8.5.14"));
        // A dated build ranks above every `-ck<N>` of the same version,
        // below the next.
        assert!(version_rank("8.5.13-ck9") < version_rank("8.5.13-20261227-01"));
        assert!(version_rank("8.5.13-20261227-01") < version_rank("8.5.13-20261227-02"));
        assert!(version_rank("8.5.13-20261227-02") < version_rank("8.5.14"));
        // A name outside the shape sorts below every shaped one; equal
        // ranks break by name in `newest`.
        assert!(version_rank("snapshot") < version_rank("0.0"));
        assert_eq!(version_rank("1.0"), version_rank("1.00"));
        // The build part has one spelling, as `PatchVersion` reads it.
        for other in [
            "snapshot",
            "8.5.13-x1",
            "8.5.13-ck",
            "8.5.13-ck0",
            "8.5.13-ck01",
            "8.5.13-ck+1",
            "8.5.13-20261327-01",
            "8.5.13-20261227-1",
            "8..5",
            "",
        ] {
            assert_eq!(version_rank(other), None, "{other}");
        }
    }

    #[test]
    fn a_runtime_without_an_adapter_or_an_install_produces_no_service() {
        let (_root, paths) = standard("registry-none");
        // Nothing at all is installed.
        assert!(load(&paths).unwrap().is_empty());
        // Installed runtimes no adapter serves stay unregistered too.
        plant(&paths, "node", "22.11.0");
        plant(&paths, "redis", "7.4.1");
        assert!(load(&paths).unwrap().is_empty());
        // The configs were still generated, so a later install only adds.
        assert!(config::nginx_conf_path(&paths).exists());
    }

    #[test]
    fn the_registry_never_reads_the_catalog() {
        let (_root, paths) = standard("registry-no-catalog");
        // A catalog no reader could accept: were the registry to read it,
        // loading would fail. Only the installed layout decides.
        fs::write(paths.catalog_file(), b"not a catalog").unwrap();
        plant(&paths, "php", "8.4.8");

        let loaded = ids(&load(&paths).unwrap());
        if cfg!(unix) {
            assert_eq!(loaded, ["php-8-4"]);
        } else {
            assert!(loaded.is_empty());
        }
        assert_eq!(fs::read(paths.catalog_file()).unwrap(), b"not a catalog");
    }

    #[test]
    fn php_services_follow_the_os() {
        let (_root, paths) = standard("registry-os");
        plant(&paths, "php", "8.5.13-ck1");
        let php: Vec<_> = ids(&load(&paths).unwrap())
            .into_iter()
            .filter(|id| id.starts_with("php-"))
            .collect();
        // PHP-FPM is not built on Windows, so only Unix registers a line.
        if cfg!(windows) {
            assert!(php.is_empty());
        } else {
            assert_eq!(php, ["php-8-5"]);
        }
    }

    /// The CA failures a supervisor start would refuse are refused by the
    /// preflight, before Apply & restart or an update stops anything.
    #[test]
    fn the_preflight_refuses_the_ca_the_start_would_refuse() {
        fn refuse(path: &Path) -> Result<()> {
            Err(Error::Internal(format!("{} is not the CA", path.display())))
        }
        fn accept(_path: &Path) -> Result<()> {
            Ok(())
        }
        let (_root, paths) = standard("registry-ca");

        // No CA yet: the start issues one.
        preflight(&paths).unwrap();
        preflight_with_ca(&paths, Some(refuse)).unwrap();

        // A certificate without its key is never regenerated.
        layout::create_private_dir(&paths.ca_dir()).unwrap();
        fs::write(paths.ca_cert_file(), b"certificate").unwrap();
        let error = preflight(&paths).unwrap_err();
        assert!(error.to_string().contains("without its key"), "{error}");
        let error = preflight_with_ca(&paths, Some(accept)).unwrap_err();
        assert!(error.to_string().contains("without its key"), "{error}");

        // Both files: the profile check decides, when the caller has one.
        fs::write(paths.ca_key_file(), b"key").unwrap();
        preflight(&paths).unwrap();
        preflight_with_ca(&paths, Some(accept)).unwrap();
        let error = preflight_with_ca(&paths, Some(refuse)).unwrap_err();
        assert!(error.to_string().contains("is not the CA"), "{error}");
    }

    /// A PHP settings store the start would refuse is refused by the
    /// preflight, naming the file, before anything stops.
    #[test]
    fn the_preflight_refuses_a_bad_php_settings_store() {
        let (_root, paths) = standard("registry-php-settings");
        preflight(&paths).unwrap();
        let store = crate::php_settings::store_path(&paths);
        fs::write(&store, r#"{"8.5":{"fpm":{"max_children":0}}}"#).unwrap();
        let error = preflight(&paths).unwrap_err();
        assert!(
            error.to_string().contains(&store.display().to_string()),
            "{error}"
        );
    }

    /// So is an Nginx or MySQL settings store.
    #[test]
    fn the_preflight_refuses_a_bad_service_settings_store() {
        use crate::service_settings::Service;

        for (service, text) in [
            (Service::Nginx, r#"{"listen":"0.0.0.0:80"}"#),
            (Service::Nginx, r#"{"keepalive_timeout":99999}"#),
            (Service::Mysql, r#"{"bind_address":"0.0.0.0"}"#),
            (Service::Mysql, "not json"),
        ] {
            let (_root, paths) = standard("registry-service-settings");
            preflight(&paths).unwrap();
            let store = service.store_path(&paths);
            fs::write(&store, text).unwrap();
            let error = preflight(&paths).unwrap_err();
            assert!(
                error.to_string().contains(&store.display().to_string()),
                "{text}: {error}"
            );
        }
    }

    /// A profile with one site, `myapp` in a folder with a space, whose
    /// start-up command is `script` (and `port`), and that command's spec
    /// as the registry registers it.
    #[cfg(target_os = "linux")]
    fn with_command(tag: &str, script: &str, port: Option<u16>) -> (TempDir, Paths, ServiceSpec) {
        let (root, paths) = standard(tag);
        let project = root.path().join("my project");
        fs::create_dir(&project).unwrap();
        let site = site::Site {
            slug: "myapp".to_owned(),
            root: project,
            php_line: "8.5".to_owned(),
            rewrite: site::Rewrite::CleanUrls,
            web_dir: String::new(),
            https: false,
            node: None,
            startup: Some(site::Startup {
                script: script.to_owned(),
                port,
            }),
        };
        site::save(&paths, &[site]).unwrap();
        let spec = load(&paths)
            .unwrap()
            .into_iter()
            .find(|spec| site::startup::is_service(&spec.id))
            .expect("the start-up command registers");
        (root, paths, spec)
    }

    #[cfg(target_os = "linux")]
    fn block_on<T>(work: impl std::future::Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(work)
    }

    /// Whether `pid` is a live process, a zombie counting as gone.
    #[cfg(target_os = "linux")]
    fn alive(pid: &str) -> bool {
        fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| !stat.contains(") Z "))
    }

    /// The real `/bin/sh` runs the script from its private file in the
    /// site directory, with CK Dev's commands first on PATH and the site's
    /// variables; its output lands in its log; a stop leaves no process of
    /// its group behind; and taking the command away removes the file.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_start_up_command_runs_logs_and_stops_with_its_whole_group() {
        let _spawns = crate::test_support::spawn_guard();
        let script = "echo \"hello $SITE_NAME in $(pwd)\"\necho \"path=$PATH\"\n\
                      sleep 300 &\necho $! > child.pid\nwait\n";
        let (root, paths, spec) = with_command("registry-command", script, None);
        let file = config::site_command_path(&paths, &spec.id);
        assert_eq!(fs::read_to_string(&file).unwrap(), script);
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(&file).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let project = root.path().join("my project");
        let id = spec.id.to_string();
        block_on(async {
            let manager = crate::service::Manager::new(paths.clone(), vec![spec]).unwrap();
            let status = manager.start(&id).await.unwrap();
            assert_eq!(status.state, crate::service::ServiceState::Running);
            let log = fs::read_to_string(paths.service_log(&ServiceId::new(id.as_str()).unwrap()))
                .unwrap();
            assert!(
                log.contains(&format!("hello myapp in {}", project.display())),
                "{log}"
            );
            let ours = crate::launchers::commands_dir(&paths);
            assert!(log.contains(&format!("path={}:", ours.display())), "{log}");
            let child = fs::read_to_string(project.join("child.pid")).unwrap();
            let child = child.trim().to_owned();
            assert!(alive(&child));

            let stopped = manager.stop(&id).await.unwrap();
            assert_eq!(stopped.state, crate::service::ServiceState::Stopped);
            for _ in 0..50 {
                if !alive(&child) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            assert!(!alive(&child), "the script's child outlived the stop");
        });

        site::set_startup(&paths, "myapp", None).unwrap();
        assert!(load(&paths).unwrap().is_empty());
        assert!(!file.exists(), "a command taken away leaves no script");
    }

    /// A script that exits at once fails its start, and the reason carries
    /// the end of its log.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_start_up_command_that_exits_at_once_fails_with_its_log() {
        let _spawns = crate::test_support::spawn_guard();
        let script = "echo 'cannot reach the tunnel host' >&2\nexit 3\n";
        let (_root, paths, spec) = with_command("registry-command-exit", script, None);
        let id = spec.id.to_string();
        block_on(async {
            let manager = crate::service::Manager::new(paths.clone(), vec![spec]).unwrap();
            let error = manager.start(&id).await.unwrap_err().to_string();
            assert!(error.contains("cannot reach the tunnel host"), "{error}");
            assert_eq!(
                manager.status()[0].state,
                crate::service::ServiceState::Failed
            );
        });
    }

    /// A command that crashes after its minimum uptime is started again
    /// (D39), as any service is.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_crashed_start_up_command_is_restarted() {
        use std::time::Duration;

        let _spawns = crate::test_support::spawn_guard();
        let script = "echo run >> runs.log\nsleep 3\nexit 7\n";
        let (root, paths, spec) = with_command("registry-command-crash", script, None);
        let spec = ServiceSpec {
            restart: crate::service::RestartPolicy {
                min_uptime: Duration::from_millis(100),
                first_delay: Duration::from_millis(100),
                max_in_window: 5,
                window: Duration::from_secs(60),
            },
            ..spec
        };
        crate::service::desired::add(&paths, &spec.id).unwrap();
        let runs = root.path().join("my project").join("runs.log");
        let id = spec.id.to_string();
        block_on(async {
            let manager = crate::service::Manager::new(paths.clone(), vec![spec]).unwrap();
            manager.start(&id).await.unwrap();
            let mut count = 0;
            for _ in 0..150 {
                count = fs::read_to_string(&runs).map_or(0, |text| text.lines().count());
                if count >= 2 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            assert!(count >= 2, "the crashed command was not started again");
            assert!(manager.status()[0].restarts >= 1);
            manager.stop_all().await.unwrap();
        });
    }

    /// A declared port another program holds refuses the start, naming the
    /// port, which is never changed.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_busy_start_up_port_refuses_the_start() {
        let _spawns = crate::test_support::spawn_guard();
        let holder = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = holder.local_addr().unwrap().port();
        let (_root, paths, spec) =
            with_command("registry-command-port", "exec sleep 300\n", Some(port));
        assert_eq!(spec.port, port);
        let id = spec.id.to_string();
        block_on(async {
            let manager = crate::service::Manager::new(paths.clone(), vec![spec]).unwrap();
            let error = manager.start(&id).await.unwrap_err();
            assert!(
                matches!(&error, Error::PortInUse { port: busy, .. } if *busy == port),
                "{error:?}"
            );
            assert!(error.to_string().contains(&port.to_string()), "{error}");
        });
        drop(holder);
    }

    /// Two stored sites whose commands would share an id (only a hand-edited
    /// store can hold them): the first registers, the second is left out,
    /// and the engine still starts.
    #[cfg(unix)]
    #[test]
    fn a_start_up_id_collision_leaves_one_command_out_without_refusing_the_start() {
        let (root, paths) = standard("registry-command-collision");
        let sites: Vec<site::Site> = ["a-very-long-site-name-16053", "a-very-long-site-name-32373"]
            .into_iter()
            .map(|slug| site::Site {
                slug: slug.to_owned(),
                root: root.path().to_path_buf(),
                php_line: "8.5".to_owned(),
                rewrite: site::Rewrite::CleanUrls,
                web_dir: String::new(),
                https: false,
                node: None,
                startup: Some(site::Startup {
                    script: "exec sleep 300".to_owned(),
                    port: None,
                }),
            })
            .collect();
        site::save(&paths, &sites).unwrap();
        let commands: Vec<String> = load(&paths)
            .unwrap()
            .iter()
            .filter(|spec| site::startup::is_service(&spec.id))
            .map(|spec| spec.id.to_string())
            .collect();
        assert_eq!(
            commands,
            [site::startup::service_id("a-very-long-site-name-16053")
                .unwrap()
                .to_string()]
        );
    }
}
