//! The Nginx and MySQL basics the runtime dialog edits:
//! `<data>/state/nginx-settings.json` and `<data>/state/mysql-settings.json`,
//! and PostgreSQL's login choice, `<data>/state/postgresql-settings.json`
//! ([`PostgresqlSettings`], set only through `postgresql_auth`).
//!
//! ```json
//! {"client_max_body_size_mb":256,"keepalive_timeout":30}
//! ```
//!
//! - **Only what the user set is stored.** Every field is optional; a field
//!   left out keeps the generated config's value ([`NginxSettings::defaults`],
//!   [`MysqlSettings::defaults`]), so a missing file is no change at all.
//! - **Unknown fields are refused,** and every value is checked on save and
//!   again on load: a store that does not parse, or whose values break a
//!   rule, is an error naming the file, never a silent default.
//! - **Never fields:** the bind address, the ports and the paths. They stay
//!   fixed by the generated configs (D15, D20).
//!
//! The store rules here (bounded no-follow read, atomic private write, the
//! `<field>: <reason>` error) are shared with the PHP store
//! (`php_settings`).

use std::fmt;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::layout;
use crate::paths::Paths;

/// The largest settings store read. A real one is well under 16 KiB.
const MAX_STORE_BYTES: u64 = 256 * 1024;

/// Nginx's `http` basics. Units are in the field names.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NginxSettings {
    /// The largest request body, 1–65536 MB.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_max_body_size_mb: Option<u32>,
    /// Seconds an idle keep-alive connection stays open, 0–3600 (0 turns
    /// keep-alive off).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keepalive_timeout: Option<u32>,
}

impl NginxSettings {
    /// What each field is when it is not set: the generated config's
    /// `client_max_body_size 64m`, and Nginx's own keep-alive (75 s).
    pub fn defaults() -> Self {
        Self {
            client_max_body_size_mb: Some(64),
            keepalive_timeout: Some(75),
        }
    }

    pub fn validate(&self) -> Result<(), Invalid> {
        check_range(
            "client_max_body_size_mb",
            self.client_max_body_size_mb,
            1,
            65_536,
            "MB",
        )?;
        check_range("keepalive_timeout", self.keepalive_timeout, 0, 3_600, "s")
    }
}

/// MySQL's `[mysqld]` basics. Units are in the field names.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MysqlSettings {
    /// 1–100000, MySQL's own range.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_connections: Option<u32>,
    /// 16–65536 MB.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub innodb_buffer_pool_size_mb: Option<u32>,
    /// 1–1024 MB, MySQL's own upper limit (1 GB).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_allowed_packet_mb: Option<u32>,
}

impl MysqlSettings {
    /// What each field is when it is not set: MySQL 8.4's own defaults.
    pub fn defaults() -> Self {
        Self {
            max_connections: Some(151),
            innodb_buffer_pool_size_mb: Some(128),
            max_allowed_packet_mb: Some(64),
        }
    }

    pub fn validate(&self) -> Result<(), Invalid> {
        check_range(
            "max_connections",
            self.max_connections,
            1,
            100_000,
            "connections",
        )?;
        check_range(
            "innodb_buffer_pool_size_mb",
            self.innodb_buffer_pool_size_mb,
            16,
            65_536,
            "MB",
        )?;
        check_range(
            "max_allowed_packet_mb",
            self.max_allowed_packet_mb,
            1,
            1_024,
            "MB",
        )
    }
}

/// Whether PostgreSQL asks for the `postgres` password on 127.0.0.1; the
/// private socket never does. Only this flag and the major whose cluster
/// holds the verifier are stored: the password itself never is, and
/// PostgreSQL keeps only its verifier. `{}` (or no file) is no password.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PostgresqlSettings {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub password: bool,
    /// The PostgreSQL major ("18") the password was set on. Each major has
    /// its own cluster, so another one's flag does not count. A store
    /// without it was written before the field existed and counts for
    /// whichever cluster runs, as it did then.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub major: Option<String>,
}

impl PostgresqlSettings {
    /// The flag as it applies to `major`'s cluster.
    pub fn password_for(&self, major: &str) -> bool {
        self.password && self.major.as_deref().is_none_or(|set_on| set_on == major)
    }
}

/// `<data>/state/postgresql-settings.json`
pub fn postgresql_store_path(paths: &Paths) -> PathBuf {
    paths.state_dir().join("postgresql-settings.json")
}

/// The stored PostgreSQL login choice; no password when the file does not
/// exist.
pub fn load_postgresql(paths: &Paths) -> Result<PostgresqlSettings> {
    read_store(&postgresql_store_path(paths))
}

/// Stores the PostgreSQL login choice atomically. Only `postgresql_auth`
/// calls it, after the server took the matching verifier, and a fresh
/// cluster, which has none.
pub(crate) fn save_postgresql(paths: &Paths, settings: PostgresqlSettings) -> Result<()> {
    write_store(paths, &postgresql_store_path(paths), &settings)
}

/// The services with a basics store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Service {
    Nginx,
    Mysql,
}

impl Service {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Nginx => "nginx",
            Self::Mysql => "mysql",
        }
    }

    /// `<data>/state/<name>-settings.json`
    pub fn store_path(self, paths: &Paths) -> PathBuf {
        paths
            .state_dir()
            .join(format!("{}-settings.json", self.as_str()))
    }
}

impl FromStr for Service {
    type Err = Error;

    fn from_str(name: &str) -> Result<Self> {
        match name {
            "nginx" => Ok(Self::Nginx),
            "mysql" => Ok(Self::Mysql),
            _ => Err(Error::Internal(format!(
                "'{}' has no settings: only nginx and mysql do",
                crate::error::escape_untrusted(name)
            ))),
        }
    }
}

/// One service's stored settings, and what an unset field means.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "name", rename_all = "lowercase")]
pub enum ServiceSettingsInfo {
    Nginx {
        settings: NginxSettings,
        defaults: NginxSettings,
    },
    Mysql {
        settings: MysqlSettings,
        defaults: MysqlSettings,
    },
}

/// One service's settings, as the window sends them:
/// `{"name":"nginx","settings":{...}}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "name",
    content = "settings",
    rename_all = "lowercase",
    deny_unknown_fields
)]
pub enum ServiceSettings {
    Nginx(NginxSettings),
    Mysql(MysqlSettings),
}

impl ServiceSettings {
    pub fn service(&self) -> Service {
        match self {
            Self::Nginx(_) => Service::Nginx,
            Self::Mysql(_) => Service::Mysql,
        }
    }

    pub fn validate(&self) -> Result<(), Invalid> {
        match self {
            Self::Nginx(settings) => settings.validate(),
            Self::Mysql(settings) => settings.validate(),
        }
    }

    /// The settings with what an unset field means.
    pub fn info(self) -> ServiceSettingsInfo {
        match self {
            Self::Nginx(settings) => ServiceSettingsInfo::Nginx {
                settings,
                defaults: NginxSettings::defaults(),
            },
            Self::Mysql(settings) => ServiceSettingsInfo::Mysql {
                settings,
                defaults: MysqlSettings::defaults(),
            },
        }
    }
}

/// `service`'s stored settings; nothing set when the file does not exist.
pub fn load(paths: &Paths, service: Service) -> Result<ServiceSettings> {
    Ok(match service {
        Service::Nginx => ServiceSettings::Nginx(load_nginx(paths)?),
        Service::Mysql => ServiceSettings::Mysql(load_mysql(paths)?),
    })
}

/// The stored Nginx settings, checked; nothing set when the file does not
/// exist.
pub fn load_nginx(paths: &Paths) -> Result<NginxSettings> {
    let path = Service::Nginx.store_path(paths);
    let settings: NginxSettings = read_store(&path)?;
    settings
        .validate()
        .map_err(|invalid| invalid_store(&path, invalid))?;
    Ok(settings)
}

/// The stored MySQL settings, checked; nothing set when the file does not
/// exist.
pub fn load_mysql(paths: &Paths) -> Result<MysqlSettings> {
    let path = Service::Mysql.store_path(paths);
    let settings: MysqlSettings = read_store(&path)?;
    settings
        .validate()
        .map_err(|invalid| invalid_store(&path, invalid))?;
    Ok(settings)
}

/// Checks and stores `settings` atomically; only the fields set are
/// written.
pub fn save(paths: &Paths, settings: &ServiceSettings) -> Result<()> {
    settings.validate()?;
    let path = settings.service().store_path(paths);
    match settings {
        ServiceSettings::Nginx(value) => write_store(paths, &path, value),
        ServiceSettings::Mysql(value) => write_store(paths, &path, value),
    }
}

/// A setting that breaks its rule. It shows as `<field>: <reason>`, the
/// field being the store's own name for it, so a form can point at it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invalid {
    pub field: String,
    pub reason: String,
}

impl Invalid {
    pub(crate) fn new(field: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            reason: reason.into(),
        }
    }
}

impl fmt::Display for Invalid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.field, self.reason)
    }
}

impl From<Invalid> for Error {
    fn from(invalid: Invalid) -> Self {
        Self::Internal(invalid.to_string())
    }
}

/// `value`, when set, within `min..=max` (`unit` names the unit in the
/// message).
pub(crate) fn check_range<T>(
    field: &str,
    value: Option<T>,
    min: T,
    max: T,
    unit: &str,
) -> Result<(), Invalid>
where
    T: PartialOrd + fmt::Display + Copy,
{
    match value {
        Some(value) if value < min || value > max => Err(Invalid::new(
            field,
            format!("{value} is outside {min}–{max} {unit}"),
        )),
        _ => Ok(()),
    }
}

/// A settings store: `T`'s default when the file does not exist. The file
/// is opened without following a link and read up to [`MAX_STORE_BYTES`];
/// anything else, or JSON that is not `T`, is an error naming the file.
pub(crate) fn read_store<T: DeserializeOwned + Default>(path: &Path) -> Result<T> {
    let Some((file, _)) = layout::open_regular_no_follow(path)? else {
        return Ok(T::default());
    };
    let mut bytes = Vec::new();
    file.take(MAX_STORE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| Error::io("read", path, e))?;
    if bytes.len() as u64 > MAX_STORE_BYTES {
        return Err(invalid_store(
            path,
            format!("it is over {MAX_STORE_BYTES} bytes"),
        ));
    }
    serde_json::from_slice(&bytes).map_err(|source| Error::BadFile {
        path: path.to_path_buf(),
        source,
    })
}

/// The store's exact bytes, `None` when it does not exist, for
/// [`restore_store`]: opened and bounded like [`read_store`].
pub(crate) fn snapshot_store(path: &Path) -> Result<Option<Vec<u8>>> {
    let Some((file, _)) = layout::open_regular_no_follow(path)? else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    file.take(MAX_STORE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| Error::io("read", path, e))?;
    if bytes.len() as u64 > MAX_STORE_BYTES {
        return Err(invalid_store(
            path,
            format!("it is over {MAX_STORE_BYTES} bytes"),
        ));
    }
    Ok(Some(bytes))
}

/// Puts back a [`snapshot_store`] exactly: its bytes, or no file at all.
pub(crate) fn restore_store(path: &Path, snapshot: Option<Vec<u8>>) -> Result<()> {
    match snapshot {
        Some(bytes) => layout::write_atomic(path, &bytes),
        None => match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(Error::io("remove", path, e)),
        },
    }
}

/// A failed change's store rollback: puts `before` back only while the
/// store still holds what the change wrote (`written`; `Some(None)` when
/// the write may have stopped halfway, `None` when it never started), so
/// another change's store is left alone. Returns what went wrong.
pub(crate) fn restore_own_store(
    path: &Path,
    before: Option<Vec<u8>>,
    written: Option<Option<Vec<u8>>>,
) -> Option<String> {
    let written = written?;
    match snapshot_store(path) {
        Ok(now) if written.is_none() || now == written => restore_store(path, before)
            .err()
            .map(|error| format!("the settings could not be put back: {error}")),
        Ok(_) => Some("the settings were changed meanwhile; not restored".to_owned()),
        Err(error) => Some(format!("the settings could not be read: {error}")),
    }
}

/// Writes `value` to the store at `path` atomically, creating the data
/// and state folders privately first.
pub(crate) fn write_store<T: Serialize>(paths: &Paths, path: &Path, value: &T) -> Result<()> {
    layout::ensure_private_dir(&paths.data)?;
    layout::ensure_private_dir(&paths.state_dir())?;
    let mut bytes = serde_json::to_vec(value)
        .map_err(|e| Error::Internal(format!("cannot encode {}: {e}", path.display())))?;
    bytes.push(b'\n');
    layout::write_atomic(path, &bytes)
}

/// A store whose contents break a rule, naming the file to fix or delete.
pub(crate) fn invalid_store(path: &Path, reason: impl fmt::Display) -> Error {
    Error::Internal(format!("{} is not valid: {reason}", path.display()))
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
        (root, paths)
    }

    #[test]
    fn each_field_keeps_to_its_range() {
        let nginx = |f: fn(&mut NginxSettings)| {
            let mut settings = NginxSettings::default();
            f(&mut settings);
            ServiceSettings::Nginx(settings)
        };
        let mysql = |f: fn(&mut MysqlSettings)| {
            let mut settings = MysqlSettings::default();
            f(&mut settings);
            ServiceSettings::Mysql(settings)
        };
        // (settings, the field refused; None when accepted)
        let cases = [
            (nginx(|_| {}), None),
            (ServiceSettings::Nginx(NginxSettings::defaults()), None),
            (ServiceSettings::Mysql(MysqlSettings::defaults()), None),
            (
                nginx(|s| s.client_max_body_size_mb = Some(0)),
                Some("client_max_body_size_mb"),
            ),
            (nginx(|s| s.client_max_body_size_mb = Some(65_536)), None),
            (
                nginx(|s| s.client_max_body_size_mb = Some(65_537)),
                Some("client_max_body_size_mb"),
            ),
            (nginx(|s| s.keepalive_timeout = Some(0)), None),
            (
                nginx(|s| s.keepalive_timeout = Some(3_601)),
                Some("keepalive_timeout"),
            ),
            (
                mysql(|s| s.max_connections = Some(0)),
                Some("max_connections"),
            ),
            (
                mysql(|s| s.max_connections = Some(100_001)),
                Some("max_connections"),
            ),
            (
                mysql(|s| s.innodb_buffer_pool_size_mb = Some(15)),
                Some("innodb_buffer_pool_size_mb"),
            ),
            (mysql(|s| s.innodb_buffer_pool_size_mb = Some(16)), None),
            (mysql(|s| s.max_allowed_packet_mb = Some(1_024)), None),
            (
                mysql(|s| s.max_allowed_packet_mb = Some(1_025)),
                Some("max_allowed_packet_mb"),
            ),
        ];
        for (settings, refused) in cases {
            let result = settings.validate();
            assert_eq!(
                result.as_ref().err().map(|invalid| invalid.field.as_str()),
                refused,
                "{settings:?}: {result:?}"
            );
        }

        // The window's JSON: unknown fields, such as a port, are refused.
        let accepted: ServiceSettings = serde_json::from_value(serde_json::json!(
            {"name": "mysql", "settings": {"max_connections": 300}}
        ))
        .unwrap();
        assert_eq!(accepted.service(), Service::Mysql);
        for value in [
            serde_json::json!({"name": "nginx", "settings": {"listen": "0.0.0.0:80"}}),
            serde_json::json!({"name": "mysql", "settings": {"port": 3306}}),
            serde_json::json!({"name": "mysql", "settings": {"bind_address": "0.0.0.0"}}),
            serde_json::json!({"name": "nginx", "settings": {"gzip": true}}),
            serde_json::json!({"name": "mysql", "settings": {}, "port": 3306}),
            serde_json::json!({"name": "phpmyadmin", "settings": {}}),
        ] {
            assert!(
                serde_json::from_value::<ServiceSettings>(value.clone()).is_err(),
                "{value} was accepted"
            );
        }
        assert!("phpmyadmin".parse::<Service>().is_err());
    }

    #[test]
    fn only_the_fields_set_are_stored_and_a_bad_store_names_its_file() {
        let (_root, paths) = profile("service-settings");

        // No file: nothing set, and nothing created.
        assert_eq!(
            load(&paths, Service::Mysql).unwrap(),
            ServiceSettings::Mysql(MysqlSettings::default())
        );
        assert!(!paths.data.exists());

        let chosen = ServiceSettings::Nginx(NginxSettings {
            client_max_body_size_mb: Some(256),
            keepalive_timeout: Some(30),
        });
        save(&paths, &chosen).unwrap();
        let path = Service::Nginx.store_path(&paths);
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "{\"client_max_body_size_mb\":256,\"keepalive_timeout\":30}\n"
        );
        assert_eq!(load(&paths, Service::Nginx).unwrap(), chosen);

        // A value outside its range is not saved.
        let too_big = ServiceSettings::Nginx(NginxSettings {
            keepalive_timeout: Some(99_999),
            ..NginxSettings::default()
        });
        assert!(save(&paths, &too_big).is_err());
        assert_eq!(load(&paths, Service::Nginx).unwrap(), chosen);

        // A hand-edited store: an unknown field, a bad value or bad JSON is
        // an error that names the file.
        for text in [
            r#"{"keepalive_timeout":30,"listen":"0.0.0.0:80"}"#,
            r#"{"keepalive_timeout":99999}"#,
            "not json",
        ] {
            fs::write(&path, text).unwrap();
            let error = load(&paths, Service::Nginx).unwrap_err();
            assert!(
                error.to_string().contains(&path.display().to_string()),
                "{text}: {error}"
            );
        }
    }
}
