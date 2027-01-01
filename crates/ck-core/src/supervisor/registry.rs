//! Which services the supervisor manages. A standard profile registers the installed runtimes and
//! site start-up commands; a debug test profile reads `dev-services.json`; a release binary never
//! reads programs from the data folder.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config;
use crate::error::{Error, Result};
use crate::install::{self, InstalledRuntime};
use crate::paths::{Paths, Profile};
use crate::runtime_kinds::{self, Kind};
use crate::service::adapters;
use crate::service::restart;
use crate::service::spec::{ServiceId, ServiceSpec, StopSignal};
use crate::site;
use crate::version::Build;

/// `state/dev-services.json`. An entry may add a fast `restart` policy for tests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DevServicesFile {
    pub services: Vec<DevService>,
}

/// One entry of [`DevServicesFile`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DevService {
    pub id: ServiceId,
    pub program: PathBuf,
    pub args: Vec<String>,
    /// Added after the allow-list.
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

/// A restart policy in milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DevRestart {
    pub min_uptime_ms: u64,
    pub first_delay_ms: u64,
    pub max_in_window: u32,
    pub window_ms: u64,
}

/// `{"signal": "term"}` (Unix) or `{"command": …}`.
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
    pub program: PathBuf,
    pub args: Vec<String>,
}

/// Standard profiles derive services from the installed runtimes ([`real`]); a debug test profile
/// reads `dev-services.json`.
pub fn load(paths: &Paths) -> Result<Vec<ServiceSpec>> {
    match paths.profile {
        Profile::Standard => real(paths),
        Profile::Isolated => dev::load(paths),
    }
}

/// Reads every store a start reads and writes nothing, so Apply & restart refuses a bad store
/// before stopping anything.
pub fn preflight(paths: &Paths) -> Result<()> {
    preflight_with_ca(paths, None)
}

/// [`preflight`] with a CA profile check, which `ck-certs` provides.
pub fn preflight_with_ca(paths: &Paths, validate_ca: Option<CaValidator>) -> Result<()> {
    site::load(paths)?;
    match paths.profile {
        Profile::Standard => {
            let installed = install::installed(paths)?;
            for slot in runtime_kinds::of_kind(Kind::Slot) {
                selected(paths, &installed, slot.name)?;
            }
            // As `config::generate` reads them.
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

/// The CA checks a start would refuse: a certificate without its key, or a wrong profile.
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

/// Registers from installed runtimes and configs, never the catalog, in reverse stop order so the
/// database stops last. A command that cannot register is skipped.
fn real(paths: &Paths) -> Result<Vec<ServiceSpec>> {
    let installed = install::installed(paths)?;
    // A corrupt site store refuses the start.
    let sites = site::load(paths)?;
    for note in config::generate(paths, &installed, &sites)? {
        super::log::warn(note);
    }
    restart::save_applied_sites(paths, &sites)?;
    // Never refuses the start; old scripts stay.
    if let Err(error) = crate::launchers::refresh(paths) {
        super::log::warn(format!("the terminal commands were not rewritten: {error}"));
    }
    let mysql = selected(paths, &installed, "mysql")?;
    if mysql.is_some() && config::mysql_init_pending(paths) {
        // The slow part of a first start, said so the client's error tail explains it.
        super::log::info(
            "the one-time MySQL initialization is running; \
             the supervisor answers once it completes",
        );
    }
    // A fresh datadir is initialized once, by the binary about to run.
    crate::mysql_auth::sweep_check_files(paths);
    config::ensure_mysql_initialized(paths, mysql)?;
    // Unix only.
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

/// Writes each command's script and spec; one site's problem only leaves that command out. Removes
/// scripts of gone commands.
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

/// Refused when `taken` holds its id.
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

/// The selected version, else the newest; Windows has no selection files (D26).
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

/// The newest installed version: a service runs one at a time (D11 is a site's choice).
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

/// Ranks a folder name by dotted numbers then build part, agreeing with [`PatchVersion`]; other
/// names sort last.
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

    /// Like every runtime service.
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

    /// Real private folders, as install leaves them.
    fn plant(paths: &Paths, name: &str, version: &str) {
        let name = RuntimeName::new(name).unwrap();
        let version = RuntimeVersion::new(version).unwrap();
        layout::create_private_dir(&paths.runtime_versions_dir(&name)).unwrap();
        layout::create_private_dir(&paths.runtime_dir(&name, &version)).unwrap();
        if name.as_str() == "mysql" {
            // A planted runtime has no real `mysqld`, so mark the datadir initialized.
            fs::write(
                crate::config::mysql_initialized_path(paths),
                b"initialized\n",
            )
            .unwrap();
            fs::write(paths.mysql_data_dir().join("mysql"), b"system schema").unwrap();
        }
        if name.as_str() == "postgresql" {
            // Same for PostgreSQL.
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

    fn ids(specs: &[ServiceSpec]) -> Vec<String> {
        specs.iter().map(|spec| spec.id.to_string()).collect()
    }

    fn program(paths: &Paths, name: &str, version: &str, bin: &str) -> PathBuf {
        let name = RuntimeName::new(name).unwrap();
        let version = RuntimeVersion::new(version).unwrap();
        paths.runtime_dir(&name, &version).join("bin").join(bin)
    }

    #[test]
    fn only_an_isolated_profile_reads_dev_services() {
        let root = TempDir::new("registry-dev");
        let data = root.path().join("data");
        // Only the profile check can make the list empty.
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
        layout::ensure(&standard).unwrap();
        fs::write(
            standard.dev_services_file(),
            serde_json::to_vec(&file).unwrap(),
        )
        .unwrap();

        // The standard profile never reads the dev file.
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
        plant(&paths, "node", "22.11.0");

        let specs = load(&paths).unwrap();
        if cfg!(unix) {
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

        assert_eq!(load(&paths).unwrap(), specs);
        assert!(config::nginx_conf_path(&paths).exists());
        assert!(config::mysql_cnf_path(&paths).exists());
    }

    #[test]
    fn the_newest_installed_version_of_a_service_runtime_wins() {
        let (_root, paths) = standard("registry-newest");
        for version in ["1.9.0", "1.25.9", "1.25.10"] {
            plant(&paths, "nginx", version);
        }
        for version in ["8.4.3", "8.4.10"] {
            plant(&paths, "mysql", version);
        }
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
        assert!(version_rank("1.25.9") < version_rank("1.25.10"));
        assert!(version_rank("8.4") < version_rank("8.10"));
        assert!(version_rank("1.27") < version_rank("1.27.1"));
        assert!(version_rank("8.5.13") < version_rank("8.5.13-ck1"));
        assert!(version_rank("8.5.13-ck1") < version_rank("8.5.13-ck2"));
        assert!(version_rank("8.5.13-ck2") < version_rank("8.5.14"));
        assert!(version_rank("8.5.13-ck9") < version_rank("8.5.13-20261227-01"));
        assert!(version_rank("8.5.13-20261227-01") < version_rank("8.5.13-20261227-02"));
        assert!(version_rank("8.5.13-20261227-02") < version_rank("8.5.14"));
        assert!(version_rank("snapshot") < version_rank("0.0"));
        assert_eq!(version_rank("1.0"), version_rank("1.00"));
        // One spelling for the build part.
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
        assert!(load(&paths).unwrap().is_empty());
        plant(&paths, "node", "22.11.0");
        plant(&paths, "redis", "7.4.1");
        assert!(load(&paths).unwrap().is_empty());
        assert!(config::nginx_conf_path(&paths).exists());
    }

    #[test]
    fn the_registry_never_reads_the_catalog() {
        let (_root, paths) = standard("registry-no-catalog");
        // Only the installed layout decides, not the catalog.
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
        // PHP-FPM is not built on Windows.
        if cfg!(windows) {
            assert!(php.is_empty());
        } else {
            assert_eq!(php, ["php-8-5"]);
        }
    }

    #[test]
    fn the_preflight_refuses_the_ca_the_start_would_refuse() {
        fn refuse(path: &Path) -> Result<()> {
            Err(Error::Internal(format!("{} is not the CA", path.display())))
        }
        fn accept(_path: &Path) -> Result<()> {
            Ok(())
        }
        let (_root, paths) = standard("registry-ca");

        preflight(&paths).unwrap();
        preflight_with_ca(&paths, Some(refuse)).unwrap();

        layout::create_private_dir(&paths.ca_dir()).unwrap();
        fs::write(paths.ca_cert_file(), b"certificate").unwrap();
        let error = preflight(&paths).unwrap_err();
        assert!(error.to_string().contains("without its key"), "{error}");
        let error = preflight_with_ca(&paths, Some(accept)).unwrap_err();
        assert!(error.to_string().contains("without its key"), "{error}");

        fs::write(paths.ca_key_file(), b"key").unwrap();
        preflight(&paths).unwrap();
        preflight_with_ca(&paths, Some(accept)).unwrap();
        let error = preflight_with_ca(&paths, Some(refuse)).unwrap_err();
        assert!(error.to_string().contains("is not the CA"), "{error}");
    }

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

    /// A site with `script` (and `port`) and its registered spec.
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

    /// A zombie counts as gone.
    #[cfg(target_os = "linux")]
    fn alive(pid: &str) -> bool {
        fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| !stat.contains(") Z "))
    }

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

    /// Crash restart also covers start-up commands (D39).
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

    /// Only a hand-edited store can hold them.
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
