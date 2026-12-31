//! Adminer, the browser for CK Dev's PostgreSQL and Redis (Valkey): the
//! rules its install and its Open action share.
//!
//! Adminer is a single slot (`runtime::SINGLE_SLOTS`) that Nginx serves at
//! `http://adminer.localhost:<web port>/`, from its own server block, on
//! the newest installed PHP line, which must be 8.0 or newer (the config
//! module renders both; `build/adminer/README.md` is the contract with its
//! entry file). A site's own line does not matter, so a PHP 7.4 site is
//! unaffected; only a computer with no PHP 8.0 or newer is refused.
//!
//! Linux and macOS have the slot; Windows has no PHP-FPM, so the install
//! is refused there as every single slot's is, and Open says so.

use std::str::FromStr;

use crate::config::{self, PhpLine};
use crate::error::{Error, Result, escape_untrusted};
use crate::install;
use crate::paths::Paths;
use crate::php_manifest::Load;
use crate::ports;
use crate::service::spec::ServiceId;
use crate::supervisor::registry;

/// The one name Nginx answers Adminer on.
pub const HOST: &str = "adminer.localhost";

/// Why Adminer cannot be installed or opened without a PHP 8.0 or newer.
pub const NEEDS_PHP: &str = "Adminer needs PHP 8.0 or newer. Install one from the PHP page first.";

/// The oldest PHP line Adminer's source tree runs on (its `composer.json`).
pub(crate) const MIN_PHP: (u32, u32) = (8, 0);

/// What Open shows in Adminer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Postgresql,
    Redis,
}

impl FromStr for Target {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self> {
        match text {
            "postgresql" => Ok(Self::Postgresql),
            "redis" => Ok(Self::Redis),
            other => Err(Error::Internal(format!(
                "Adminer opens postgresql or redis, not \"{}\"",
                escape_untrusted(other)
            ))),
        }
    }
}

impl Target {
    /// The runtime, and the service, that holds the data.
    fn runtime(self) -> &'static str {
        match self {
            Self::Postgresql => "postgresql",
            Self::Redis => "valkey",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Postgresql => "PostgreSQL",
            Self::Redis => "Redis (Valkey)",
        }
    }
}

/// The page Open goes to: Adminer's login for CK Dev's own server of
/// `target`, on 127.0.0.1 (D20). Adminer asks for one Login click, and a
/// password too once PostgreSQL has one.
pub fn url(target: Target) -> String {
    let base = format!("http://{HOST}:{}/", ports::WEB);
    match target {
        Target::Postgresql => format!(
            "{base}?pgsql=127.0.0.1:{}&username=postgres",
            ports::POSTGRESQL
        ),
        Target::Redis => format!("{base}?redis=127.0.0.1:{}&username=", ports::VALKEY),
    }
}

/// The line Adminer runs on: the newest of `lines` when it is 8.0 or
/// newer.
pub(crate) fn php_line(lines: &[PhpLine]) -> Option<&PhpLine> {
    lines
        .iter()
        .filter_map(|line| Some((line_number(&line.line)?, line)))
        .max_by_key(|(number, _)| *number)
        .filter(|(number, _)| *number >= MIN_PHP)
        .map(|(_, line)| line)
}

/// "8.5" as (8, 5).
fn line_number(line: &str) -> Option<(u32, u32)> {
    let (major, minor) = line.split_once('.')?;
    Some((major.parse().ok()?, minor.parse().ok()?))
}

/// Refuses an install of Adminer, before anything stops or is fetched,
/// while no PHP 8.0 or newer is installed ([`NEEDS_PHP`]). Nothing is
/// installed for the user.
pub fn check_install(paths: &Paths) -> Result<()> {
    let lines = config::php_lines(paths, &install::installed(paths)?)?;
    match php_line(&lines) {
        Some(_) => Ok(()),
        None => Err(Error::Internal(NEEDS_PHP.to_owned())),
    }
}

/// What Open starts and where it goes.
#[derive(Debug, PartialEq, Eq)]
pub struct OpenPlan {
    /// The target's database, Adminer's PHP line and Nginx.
    pub services: Vec<ServiceId>,
    pub url: String,
}

/// Checks that Adminer can show `target`, reading only, and names the
/// services Open starts. Refused, naming the fix, when Adminer, the
/// target's database or Nginx is not installed, when no PHP 8.0 or newer
/// is ([`NEEDS_PHP`]), when the data folder's path is too long for
/// Adminer's private socket, and, for PostgreSQL, when Adminer's PHP line
/// loads neither `pgsql` nor `pdo_pgsql` (PHP builds before
/// `-20261230-01` have neither, and the user may turn them off).
pub fn open_plan(paths: &Paths, target: Target) -> Result<OpenPlan> {
    if !cfg!(unix) {
        return Err(Error::Internal(
            "Adminer is available only on Linux and macOS".to_owned(),
        ));
    }
    let installed = install::installed(paths)?;
    if registry::selected(paths, &installed, "adminer")?.is_none() {
        return Err(Error::Internal(
            "Adminer is not installed; install it first".to_owned(),
        ));
    }
    let lines = config::php_lines_configured(paths, &installed)?;
    let line = php_line(&lines).ok_or_else(|| Error::Internal(NEEDS_PHP.to_owned()))?;
    if registry::selected(paths, &installed, target.runtime())?.is_none() {
        return Err(Error::Internal(format!(
            "{} is not installed; install it from the Database page first",
            target.label()
        )));
    }
    if registry::selected(paths, &installed, "nginx")?.is_none() {
        return Err(Error::Internal(
            "Adminer needs Nginx installed; install it from the Runtimes page first".to_owned(),
        ));
    }
    if config::adminer_socket(paths)?.is_none() {
        return Err(Error::Internal(format!(
            "the data folder {} is too long a path for Adminer's private socket",
            paths.data.display()
        )));
    }
    if target == Target::Postgresql && !loads_pgsql(line) {
        return Err(Error::Internal(format!(
            "PHP {line} does not load the pgsql extension Adminer needs for PostgreSQL. \
             Update PHP {line} from the PHP page (builds before 30 December 2026 have none), \
             or turn pgsql on in its Extensions.",
            line = line.line
        )));
    }
    Ok(OpenPlan {
        services: vec![
            ServiceId::new(target.runtime())?,
            config::fpm_service_id(&line.line),
            ServiceId::new("nginx")?,
        ],
        url: url(target),
    })
}

/// Whether the line's ini loads a PostgreSQL driver Adminer can use.
fn loads_pgsql(line: &PhpLine) -> bool {
    line.extensions
        .load
        .iter()
        .any(|load| matches!(load, Load::Shared(name) if name == "pgsql" || name == "pdo_pgsql"))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::catalog::schema::{RuntimeName, RuntimeVersion};
    use crate::layout;
    use crate::paths::Profile;
    use crate::test_support::TempDir;

    fn profile(root: &TempDir) -> Paths {
        let paths = Paths {
            home: root.path().to_path_buf(),
            data: root.path().join("data"),
            profile: Profile::Isolated,
        };
        layout::ensure(&paths).unwrap();
        paths
    }

    /// A folder in `runtimes/` is an installed version.
    fn plant(paths: &Paths, name: &str, version: &str) -> std::path::PathBuf {
        let dir = paths.runtime_dir(
            &RuntimeName::new(name).unwrap(),
            &RuntimeVersion::new(version).unwrap(),
        );
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The install and Open refuse with the owner's warning while only PHP
    /// 7.4 is installed; the newest line runs Adminer once one is 8.0 or
    /// newer, compared as numbers.
    #[test]
    fn adminer_needs_a_php_line_of_8_0_or_newer() {
        let root = TempDir::new("adminer-php");
        let paths = profile(&root);
        let refused = check_install(&paths).unwrap_err();
        assert_eq!(refused.to_string(), NEEDS_PHP);
        plant(&paths, "php", "7.4.33-ck1");
        assert_eq!(check_install(&paths).unwrap_err().to_string(), NEEDS_PHP);
        plant(&paths, "adminer", "6.3.4-20261231-01");
        if cfg!(unix) {
            let refused = open_plan(&paths, Target::Redis).unwrap_err();
            assert_eq!(refused.to_string(), NEEDS_PHP);
        }

        plant(&paths, "php", "8.0.30-20261230-01");
        check_install(&paths).unwrap();
        let lines = config::php_lines(&paths, &install::installed(&paths).unwrap()).unwrap();
        assert_eq!(php_line(&lines).unwrap().line, "8.0");
        let line = |text: &str| PhpLine {
            line: text.to_owned(),
            version: RuntimeVersion::new("8.5.14-20261230-01").unwrap(),
            root: std::path::PathBuf::new(),
            settings: Default::default(),
            extensions: Default::default(),
            sendmail: None,
        };
        let picked = [line("7.4"), line("8.9"), line("8.10")];
        assert_eq!(php_line(&picked).unwrap().line, "8.10");
        assert!(php_line(&[line("7.4")]).is_none());
    }

    /// Open checks what it needs before anything starts, and names the
    /// target's database, Adminer's line and Nginx; PostgreSQL also needs
    /// the line to load a PostgreSQL driver.
    #[cfg(unix)]
    #[test]
    fn open_names_the_fix_or_the_three_services() {
        let root = TempDir::new_short();
        let paths = profile(&root);
        let not_installed = open_plan(&paths, Target::Postgresql).unwrap_err();
        assert!(
            not_installed
                .to_string()
                .contains("Adminer is not installed"),
            "{not_installed}"
        );
        plant(&paths, "adminer", "6.3.4-20261231-01");
        let php = plant(&paths, "php", "8.5.14-20261230-01");
        let missing = open_plan(&paths, Target::Postgresql).unwrap_err();
        assert!(
            missing.to_string().contains("PostgreSQL is not installed"),
            "{missing}"
        );
        plant(&paths, "postgresql", "18.7-20261230-01");
        plant(&paths, "valkey", "9.2.2-ck1");
        let no_nginx = open_plan(&paths, Target::Redis).unwrap_err();
        assert!(no_nginx.to_string().contains("needs Nginx"), "{no_nginx}");
        plant(&paths, "nginx", "1.30.8-ck2");

        let redis = open_plan(&paths, Target::Redis).unwrap();
        let ids = |list: &[&str]| -> Vec<ServiceId> {
            list.iter().map(|id| ServiceId::new(*id).unwrap()).collect()
        };
        assert_eq!(redis.services, ids(&["valkey", "php-8-5", "nginx"]));
        assert_eq!(
            redis.url,
            "http://adminer.localhost:8900/?redis=127.0.0.1:16379&username="
        );

        // A build without the PostgreSQL drivers (before -20261230-01).
        let refused = open_plan(&paths, Target::Postgresql).unwrap_err();
        assert!(
            refused
                .to_string()
                .contains("PHP 8.5 does not load the pgsql extension"),
            "{refused}"
        );
        fs::create_dir_all(php.join("ext")).unwrap();
        fs::write(php.join("ext").join("pgsql.so"), b"").unwrap();
        fs::write(
            php.join("ck-runtime.json"),
            br#"{"extensions": {"default": ["pgsql"]}}"#,
        )
        .unwrap();
        let postgresql = open_plan(&paths, Target::Postgresql).unwrap();
        assert_eq!(
            postgresql.services,
            ids(&["postgresql", "php-8-5", "nginx"])
        );
        assert_eq!(
            postgresql.url,
            "http://adminer.localhost:8900/?pgsql=127.0.0.1:15432&username=postgres"
        );
        assert!("mysql".parse::<Target>().is_err());
    }
}
