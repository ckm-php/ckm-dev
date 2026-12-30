//! The read-only config viewer behind the runtime dialog's Config tab.
//!
//! - **Ids, never paths:** `php-ini:<line>`, `php-fpm:<line>`, `nginx`,
//!   `mysql`, `postgresql`, `postgresql-hba` and `valkey`. Each maps to one generated file under `<data>/config/`
//!   (the config module's path helpers), and a line must be one with a
//!   fixed FPM port, so no id can name another file.
//! - **Never phpMyAdmin's config:** it holds the cookie key, and no id
//!   names it.
//! - **Reads** open the file without following a link, require a regular
//!   file and refuse one over [`MAX_VIEW_BYTES`] rather than show part of
//!   it.

use std::fmt;
use std::io::Read as _;
use std::path::PathBuf;
use std::str::FromStr;

use serde::Serialize;

use crate::config;
use crate::error::{Error, Result, escape_untrusted};
use crate::layout;
use crate::paths::Paths;
use crate::ports;

/// The largest config shown. A generated one is a few KiB; nginx.conf
/// grows by about 1 KiB per site.
pub const MAX_VIEW_BYTES: u64 = 512 * 1024;

const PHP_INI_PREFIX: &str = "php-ini:";
const PHP_FPM_PREFIX: &str = "php-fpm:";

/// A config the viewer can show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigId {
    /// `<data>/config/php-<line>.ini`
    PhpIni(String),
    /// `<data>/config/php-fpm.d/<line>.conf`
    PhpFpm(String),
    /// `<data>/config/nginx.conf`
    Nginx,
    /// `<data>/config/mysql.cnf`
    Mysql,
    /// `<data>/config/postgresql.conf`
    Postgresql,
    /// `<data>/config/pg_hba.conf`
    PostgresqlHba,
    /// `<data>/config/valkey.conf`
    Valkey,
}

impl ConfigId {
    pub(crate) fn path(&self, paths: &Paths) -> PathBuf {
        match self {
            Self::PhpIni(line) => config::php_ini_path(paths, line),
            Self::PhpFpm(line) => config::php_fpm_conf_path(paths, line),
            Self::Nginx => config::nginx_conf_path(paths),
            Self::Mysql => config::mysql_cnf_path(paths),
            Self::Postgresql => config::postgresql_conf_path(paths),
            Self::PostgresqlHba => config::postgresql_hba_path(paths),
            Self::Valkey => config::valkey_conf_path(paths),
        }
    }
}

impl FromStr for ConfigId {
    type Err = Error;

    fn from_str(id: &str) -> Result<Self> {
        let line = |line: &str| ports::php_fpm(line).is_some().then(|| line.to_owned());
        let parsed = match id {
            "nginx" => Some(Self::Nginx),
            "mysql" => Some(Self::Mysql),
            "postgresql" => Some(Self::Postgresql),
            "postgresql-hba" => Some(Self::PostgresqlHba),
            "valkey" => Some(Self::Valkey),
            _ => {
                if let Some(rest) = id.strip_prefix(PHP_INI_PREFIX) {
                    line(rest).map(Self::PhpIni)
                } else if let Some(rest) = id.strip_prefix(PHP_FPM_PREFIX) {
                    line(rest).map(Self::PhpFpm)
                } else {
                    None
                }
            }
        };
        parsed.ok_or_else(|| Error::Internal(format!("unknown config: {}", escape_untrusted(id))))
    }
}

impl fmt::Display for ConfigId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PhpIni(line) => write!(f, "{PHP_INI_PREFIX}{line}"),
            Self::PhpFpm(line) => write!(f, "{PHP_FPM_PREFIX}{line}"),
            Self::Nginx => f.write_str("nginx"),
            Self::Mysql => f.write_str("mysql"),
            Self::Postgresql => f.write_str("postgresql"),
            Self::PostgresqlHba => f.write_str("postgresql-hba"),
            Self::Valkey => f.write_str("valkey"),
        }
    }
}

/// One config as the viewer shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConfigText {
    pub id: String,
    /// `None` when the file has not been generated yet (the engine has not
    /// started since its runtime was installed).
    pub text: Option<String>,
}

/// The config `id` names, whole.
pub fn read(paths: &Paths, id: &ConfigId) -> Result<ConfigText> {
    let path = id.path(paths);
    let text = match layout::open_regular_no_follow(&path)? {
        None => None,
        Some((file, _)) => {
            let mut bytes = Vec::new();
            file.take(MAX_VIEW_BYTES + 1)
                .read_to_end(&mut bytes)
                .map_err(|e| Error::io("read", &path, e))?;
            if bytes.len() as u64 > MAX_VIEW_BYTES {
                return Err(Error::Internal(format!(
                    "{} is over {} KiB, too large to show",
                    path.display(),
                    MAX_VIEW_BYTES / 1024
                )));
            }
            Some(String::from_utf8_lossy(&bytes).into_owned())
        }
    };
    Ok(ConfigText {
        id: id.to_string(),
        text,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::paths::Profile;
    use crate::test_support::TempDir;

    fn profile(tag: &str) -> (TempDir, Paths) {
        let root = TempDir::new(tag);
        let paths = Paths {
            home: root.path().to_path_buf(),
            data: root.path().join("data"),
            profile: Profile::Isolated,
        };
        fs::create_dir_all(paths.config_dir().join("php-fpm.d")).unwrap();
        (root, paths)
    }

    #[test]
    fn only_the_generated_configs_have_ids() {
        for (id, expected) in [
            ("php-ini:8.5", ConfigId::PhpIni("8.5".into())),
            ("php-fpm:7.4", ConfigId::PhpFpm("7.4".into())),
            ("nginx", ConfigId::Nginx),
            ("mysql", ConfigId::Mysql),
            ("postgresql", ConfigId::Postgresql),
            ("postgresql-hba", ConfigId::PostgresqlHba),
            ("valkey", ConfigId::Valkey),
        ] {
            let parsed: ConfigId = id.parse().unwrap();
            assert_eq!(parsed, expected);
            assert_eq!(parsed.to_string(), id);
        }
        for id in [
            "phpmyadmin",
            "phpmyadmin/config.inc.php",
            "php-ini:9.9",
            "php-ini:8.5.13",
            "php-ini:../8.5",
            "php-fpm:",
            "php-ini:8.5/../../state/phpmyadmin-secret",
            "nginx.conf",
            "valkey.conf",
            "pg_hba.conf",
            "postgresql.conf",
            "mailpit",
            "../config/nginx.conf",
            "/etc/passwd",
            "",
        ] {
            assert!(id.parse::<ConfigId>().is_err(), "{id:?} was accepted");
        }
    }

    #[test]
    fn a_config_reads_whole_and_one_not_generated_yet_reads_as_none() {
        let (_root, paths) = profile("config-view");
        fs::write(config::nginx_conf_path(&paths), "worker_processes 1;\n").unwrap();
        assert_eq!(
            read(&paths, &ConfigId::Nginx).unwrap(),
            ConfigText {
                id: "nginx".into(),
                text: Some("worker_processes 1;\n".into()),
            }
        );
        assert_eq!(
            read(&paths, &ConfigId::PhpIni("8.5".into())).unwrap().text,
            None
        );
    }

    #[test]
    fn an_oversize_config_is_refused() {
        let (_root, paths) = profile("config-view-big");
        let path = config::mysql_cnf_path(&paths);
        fs::write(&path, vec![b'#'; MAX_VIEW_BYTES as usize]).unwrap();
        assert!(read(&paths, &ConfigId::Mysql).is_ok());
        fs::write(&path, vec![b'#'; MAX_VIEW_BYTES as usize + 1]).unwrap();
        let error = read(&paths, &ConfigId::Mysql).unwrap_err();
        assert!(error.to_string().contains("too large"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_config_is_refused() {
        let (root, paths) = profile("config-view-link");
        let secret = root.path().join("secret");
        fs::write(&secret, b"cookie key\n").unwrap();
        std::os::unix::fs::symlink(&secret, config::php_fpm_conf_path(&paths, "8.5")).unwrap();
        let error = read(&paths, &ConfigId::PhpFpm("8.5".into())).unwrap_err();
        assert!(error.to_string().contains("symbolic link"), "{error}");
    }
}
