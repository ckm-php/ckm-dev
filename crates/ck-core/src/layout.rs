//! The data folder's layout, and private files and folders: 0700/0600 on Unix, a protected DACL on
//! Windows. `docs/ARCHITECTURE.md` lists the tree.

use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::catalog::schema::{AppVersion, RuntimeName, RuntimeVersion};
use crate::error::{Error, Result};
use crate::paths::Paths;
use crate::service::spec::ServiceId;

/// A log at or over this size is renamed to `<name>.1` when it is opened.
pub const LOG_ROTATE_BYTES: u64 = 5 * 1024 * 1024;

/// `run/`; the IPC socket lives there too.
pub(crate) const RUN_DIR: &str = "run";
const SERVICES_DIR: &str = "services";
const SITES_DIR: &str = "sites";
const LOGS_DIR: &str = "logs";
const STATE_DIR: &str = "state";
const CATALOG_DIR: &str = "catalog";
const DOWNLOADS_DIR: &str = "downloads";
const RUNTIMES_DIR: &str = "runtimes";
const STAGING_DIR: &str = ".staging";
const CONFIG_DIR: &str = "config";
const WEB_DIR: &str = "web";
const DB_DIR: &str = "db";
const NODE_DIR: &str = "node";
const MYSQL_DATA_DIR_NAME: &str = "mysql";
const POSTGRESQL_DIR_NAME: &str = "postgresql";
const VALKEY_DATA_DIR_NAME: &str = "valkey";
const MAILPIT_DATA_DIR_NAME: &str = "mailpit";
const PART_SUFFIX: &str = ".part";
/// A runtime name cannot hold `_`, so [`is_leftover`] never matches it.
const APP_PACKAGE_PREFIX: &str = "app_";
pub(crate) const PENDING_SUFFIX: &str = ".pending";

#[cfg(unix)]
use self::unix as sys;
#[cfg(windows)]
use self::windows as sys;

pub(crate) use sys::check_private_dir;

impl Paths {
    /// `<data>/run/supervisor.lock`
    pub fn run_dir(&self) -> PathBuf {
        self.data.join(RUN_DIR)
    }

    /// `<data>/run/supervisor.lock`
    pub fn lock_file(&self) -> PathBuf {
        self.run_dir().join("supervisor.lock")
    }

    /// `<data>/run/app.lock`: held by the one open window.
    pub fn app_lock_file(&self) -> PathBuf {
        self.run_dir().join("app.lock")
    }

    /// `<data>/run/services`
    pub fn records_dir(&self) -> PathBuf {
        self.run_dir().join(SERVICES_DIR)
    }

    /// `<data>/run/services/<id>.json`
    pub fn record_file(&self, id: &ServiceId) -> PathBuf {
        self.records_dir().join(format!("{id}.json"))
    }

    /// `<data>/logs`
    pub fn logs_dir(&self) -> PathBuf {
        self.data.join(LOGS_DIR)
    }

    /// `<data>/logs/supervisor.log`
    pub fn supervisor_log(&self) -> PathBuf {
        self.logs_dir().join("supervisor.log")
    }

    /// `<data>/logs/services/<id>.log`
    pub fn service_log(&self, id: &ServiceId) -> PathBuf {
        self.service_logs_dir().join(format!("{id}.log"))
    }

    /// `<data>/logs/sites`: each site's own Nginx logs.
    pub fn site_logs_dir(&self) -> PathBuf {
        self.logs_dir().join(SITES_DIR)
    }

    /// `<data>/logs/sites/<slug>.access.log`
    pub fn site_access_log(&self, slug: &str) -> PathBuf {
        self.site_logs_dir().join(format!("{slug}.access.log"))
    }

    /// `<data>/logs/sites/<slug>.error.log`
    pub fn site_error_log(&self, slug: &str) -> PathBuf {
        self.site_logs_dir().join(format!("{slug}.error.log"))
    }

    /// `<data>/state`
    pub fn state_dir(&self) -> PathBuf {
        self.data.join(STATE_DIR)
    }

    /// `<data>/state/dev-services.json`
    pub fn dev_services_file(&self) -> PathBuf {
        self.state_dir().join("dev-services.json")
    }

    /// The services the user last left running; written by the supervisor only.
    pub fn desired_services_file(&self) -> PathBuf {
        self.state_dir().join("desired-services.json")
    }

    /// The site list `nginx.conf` was last rendered from, so a change leaves other sites as served.
    pub fn applied_sites_file(&self) -> PathBuf {
        self.state_dir().join("applied-sites.json")
    }

    /// `<data>/state/settings.json`: the window's settings (`settings`).
    pub fn settings_file(&self) -> PathBuf {
        self.state_dir().join("settings.json")
    }

    /// An update of `slot` installed and selected but not yet checked or rolled back.
    pub fn pending_update_file(&self, slot: &str) -> PathBuf {
        self.state_dir().join(format!("{slot}{PENDING_SUFFIX}"))
    }

    /// Written before the window elevates an app update, so the reopened app can tell whether it
    /// finished.
    pub fn app_update_marker_file(&self) -> PathBuf {
        self.state_dir().join("app-update.json")
    }

    /// `<data>/state/catalog-state.json`
    pub fn catalog_state_file(&self) -> PathBuf {
        self.state_dir().join("catalog-state.json")
    }

    /// `<data>/state/catalog.lock`
    pub fn catalog_lock_file(&self) -> PathBuf {
        self.state_dir().join("catalog.lock")
    }

    /// `<data>/catalog`
    pub fn catalog_dir(&self) -> PathBuf {
        self.data.join(CATALOG_DIR)
    }

    /// `<data>/catalog/catalog.json`
    pub fn catalog_file(&self) -> PathBuf {
        self.catalog_dir().join("catalog.json")
    }

    /// `<data>/downloads`
    pub fn downloads_dir(&self) -> PathBuf {
        self.data.join(DOWNLOADS_DIR)
    }

    /// `<data>/downloads/<name>-<version>.lock`
    pub fn runtime_lock_file(&self, name: &RuntimeName, version: &RuntimeVersion) -> PathBuf {
        self.downloads_dir()
            .join(format!("{}.lock", target(name, version)))
    }

    /// A new name at every call, in and across processes.
    pub fn new_part_file(&self, name: &RuntimeName, version: &RuntimeVersion) -> PathBuf {
        self.downloads_dir()
            .join(format!("{}{PART_SUFFIX}", unique_name(name, version)))
    }

    /// A new name at every call, in and across processes.
    pub fn new_app_package_file(&self, version: AppVersion) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);

        let (major, minor, patch) = version;
        self.downloads_dir().join(format!(
            "{APP_PACKAGE_PREFIX}{major}.{minor}.{patch}.{}.{}{PART_SUFFIX}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ))
    }

    /// `<data>/runtimes`
    pub fn runtimes_dir(&self) -> PathBuf {
        self.data.join(RUNTIMES_DIR)
    }

    /// `<data>/runtimes/<name>`
    pub fn runtime_versions_dir(&self, name: &RuntimeName) -> PathBuf {
        self.runtimes_dir().join(name.as_str())
    }

    /// `<data>/runtimes/<name>/<version>`
    pub fn runtime_dir(&self, name: &RuntimeName, version: &RuntimeVersion) -> PathBuf {
        self.runtime_versions_dir(name).join(version.as_str())
    }

    /// `<data>/runtimes/.staging`
    pub fn staging_dir(&self) -> PathBuf {
        self.runtimes_dir().join(STAGING_DIR)
    }

    /// A new name at every call.
    pub fn new_staging_dir(&self, name: &RuntimeName, version: &RuntimeVersion) -> PathBuf {
        self.staging_dir().join(unique_name(name, version))
    }

    /// The generated service configs.
    pub fn config_dir(&self) -> PathBuf {
        self.data.join(CONFIG_DIR)
    }

    /// The web roots Nginx serves.
    pub fn web_dir(&self) -> PathBuf {
        self.data.join(WEB_DIR)
    }

    /// Outside `runtimes/`, so upgrades and uninstalls never touch databases.
    pub fn db_dir(&self) -> PathBuf {
        self.data.join(DB_DIR)
    }

    /// `<data>/db/mysql`: MySQL's datadir.
    pub fn mysql_data_dir(&self) -> PathBuf {
        self.db_dir().join(MYSQL_DATA_DIR_NAME)
    }

    /// One folder per major, plus the init staging folder.
    pub fn postgresql_dir(&self) -> PathBuf {
        self.db_dir().join(POSTGRESQL_DIR_NAME)
    }

    /// One folder per major: a new major needs a dump and restore.
    pub fn postgresql_data_dir(&self, major: &str) -> PathBuf {
        self.postgresql_dir().join(major)
    }

    /// `<data>/db/valkey`: Valkey's working folder, where it saves its snapshot.
    pub fn valkey_data_dir(&self) -> PathBuf {
        self.db_dir().join(VALKEY_DATA_DIR_NAME)
    }

    /// `<data>/db/mailpit`: the folder of Mailpit's message store.
    pub fn mailpit_data_dir(&self) -> PathBuf {
        self.db_dir().join(MAILPIT_DATA_DIR_NAME)
    }

    /// Outside `runtimes/`, so updates and uninstall keep global packages.
    pub fn node_dir(&self) -> PathBuf {
        self.data.join(NODE_DIR)
    }

    /// The npm `prefix` of one major.
    pub fn node_prefix_dir(&self, major: &str) -> PathBuf {
        self.node_dir().join(major)
    }

    /// `<data>/state/phpmyadmin-secret`: phpMyAdmin's `blowfish_secret`, created once and reused.
    pub fn phpmyadmin_secret_file(&self) -> PathBuf {
        self.state_dir().join("phpmyadmin-secret")
    }

    pub(crate) fn service_logs_dir(&self) -> PathBuf {
        self.logs_dir().join(SERVICES_DIR)
    }

    /// The local CA and site certificates, created lazily.
    pub fn ca_dir(&self) -> PathBuf {
        self.data.join("ca")
    }

    /// The CA `ck trust sync` installs.
    pub fn ca_cert_file(&self) -> PathBuf {
        self.ca_dir().join("ca.crt")
    }

    /// The CA's private key, read only by the issuer.
    pub fn ca_key_file(&self) -> PathBuf {
        self.ca_dir().join("ca.key")
    }

    /// `<data>/ca/sites/<slug>.crt`.
    pub fn site_cert_file(&self, slug: &str) -> PathBuf {
        self.ca_dir().join("sites").join(format!("{slug}.crt"))
    }

    /// `<data>/ca/sites/<slug>.key`.
    pub fn site_key_file(&self, slug: &str) -> PathBuf {
        self.ca_dir().join("sites").join(format!("{slug}.key"))
    }
}

/// Whether `file_name` is a leftover of `name` `version`. Exact match, so `8.2` never matches
/// `8.2.1`; only the lock holder removes.
pub fn is_leftover(file_name: &OsStr, name: &RuntimeName, version: &RuntimeVersion) -> bool {
    let Some(file_name) = file_name.to_str() else {
        return false;
    };
    let stem = file_name.strip_suffix(PART_SUFFIX).unwrap_or(file_name);
    let mut parts = stem.rsplitn(3, '.');
    let (Some(n), Some(pid), Some(rest)) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    let is_number = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    is_number(n) && is_number(pid) && rest == target(name, version)
}

/// Whether `file_name` is a leftover app package; only the one window removes them.
pub fn is_app_package_leftover(file_name: &OsStr) -> bool {
    let Some(stem) = file_name
        .to_str()
        .and_then(|name| name.strip_prefix(APP_PACKAGE_PREFIX))
        .and_then(|name| name.strip_suffix(PART_SUFFIX))
    else {
        return false;
    };
    // Five numbers.
    let parts: Vec<&str> = stem.split('.').collect();
    parts.len() == 5
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

fn target(name: &RuntimeName, version: &RuntimeVersion) -> String {
    format!("{name}-{version}")
}

fn unique_name(name: &RuntimeName, version: &RuntimeVersion) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);

    format!(
        "{}.{}.{}",
        target(name, version),
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// Creates or checks the folder tree. Every inner folder must be real, ours and private; loose ones
/// are refused, not repaired.
/// Errors: [`Error::NotPrivate`](crate::Error::NotPrivate).
pub fn ensure(paths: &Paths) -> Result<()> {
    sys::ensure_root(&paths.data)?;

    // Parents first, so nothing is created through a planted link.
    for dir in [
        paths.run_dir(),
        paths.records_dir(),
        paths.logs_dir(),
        paths.service_logs_dir(),
        paths.site_logs_dir(),
        paths.state_dir(),
        paths.catalog_dir(),
        paths.downloads_dir(),
        paths.runtimes_dir(),
        paths.staging_dir(),
        paths.config_dir(),
        paths.web_dir(),
        paths.db_dir(),
        paths.mysql_data_dir(),
        paths.postgresql_dir(),
        paths.valkey_data_dir(),
        paths.mailpit_data_dir(),
    ] {
        ensure_private_dir(&dir)?;
    }
    Ok(())
}

/// Appends to a 0600 log, rotating it at [`LOG_ROTATE_BYTES`].
pub fn open_log(path: &Path) -> Result<File> {
    rotate_if_full(path);
    private_file_options()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| Error::io("open", path, e))
}

/// Opens without following links; `None` when missing. Non-regular files are refused.
pub(crate) fn open_regular_no_follow(path: &Path) -> Result<Option<(File, u64)>> {
    let refuse = |why: &str| Error::Internal(format!("{} is refused: {why}", path.display()));
    let file = match sys::open_no_follow(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            if fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()) {
                return Err(refuse("it is a symbolic link"));
            }
            return Err(Error::io("open", path, e));
        }
    };
    let meta = file.metadata().map_err(|e| Error::io("inspect", path, e))?;
    if !meta.is_file() {
        return Err(refuse("it is not a regular file"));
    }
    Ok(Some((file, meta.len())))
}

/// Atomic replace via a 0600 temporary file.
pub fn write_atomic(path: &Path, contents: &[u8]) -> Result<()> {
    let temp = temp_sibling(path)?;
    let result = write_synced(&temp, contents)
        .and_then(|()| fs::rename(&temp, path).map_err(|e| Error::io("replace", path, e)));
    if result.is_err() {
        // Best effort: report the original error.
        let _ = fs::remove_file(&temp);
    }
    result
}

/// Refuses a planted link before creating. Public for `ck-certs`.
pub fn ensure_private_dir(path: &Path) -> Result<()> {
    let exists = real_dir_exists(path)?;
    if cfg!(unix) || !exists {
        create_private_dir(path)?;
    }
    check_private_dir(path)
}

/// Links and reparse points are errors.
fn real_dir_exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            let is_link = meta.file_type().is_symlink();
            #[cfg(windows)]
            let is_link = is_link || ck_sys::windows::is_reparse_point(&meta);
            let reason = if is_link {
                "it is a symbolic link"
            } else if !meta.is_dir() {
                "it is not a folder"
            } else {
                return Ok(true);
            };
            Err(Error::NotPrivate {
                path: path.to_path_buf(),
                reason: reason.to_owned(),
            })
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(Error::io("inspect", path, e)),
    }
}

pub(crate) fn create_private_dir(path: &Path) -> Result<()> {
    match sys::create_dir(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(Error::io("create", path, e)),
    }
}

/// 0600 on Unix; the caller adds the access mode.
pub(crate) fn private_file_options() -> OpenOptions {
    sys::file_options()
}

/// Also used for Nginx's own site logs. Best effort: a held log must not stop a start.
pub(crate) fn rotate_if_full(path: &Path) {
    let full = fs::metadata(path).is_ok_and(|meta| meta.len() >= LOG_ROTATE_BYTES);
    if full {
        let mut rotated = path.as_os_str().to_owned();
        rotated.push(".1");
        let _ = fs::rename(path, rotated);
    }
}

/// Unique in and across processes.
fn temp_sibling(path: &Path) -> Result<PathBuf> {
    static NEXT: AtomicU64 = AtomicU64::new(0);

    let name = path
        .file_name()
        .ok_or_else(|| Error::Internal(format!("{} has no file name", path.display())))?;
    let mut temp = OsString::from(".");
    temp.push(name);
    temp.push(format!(
        ".{}.{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    Ok(path.with_file_name(temp))
}

/// Closed on return, which Windows needs before a rename.
fn write_synced(path: &Path, contents: &[u8]) -> Result<()> {
    let mut file = private_file_options()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
        .map_err(|e| Error::io("create", path, e))?;
    file.write_all(contents)
        .map_err(|e| Error::io("write", path, e))?;
    file.sync_all().map_err(|e| Error::io("flush", path, e))
}

#[cfg(unix)]
mod unix {
    use std::fs::{self, DirBuilder, Metadata, OpenOptions, Permissions};
    use std::io;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
    use std::path::Path;

    use crate::error::{Error, Result};

    const DIR_MODE: u32 = 0o700;
    const FILE_MODE: u32 = 0o600;
    /// Permission bits plus setuid, setgid and sticky.
    const MODE_BITS: u32 = 0o7777;

    pub(super) fn create_dir(path: &Path) -> io::Result<()> {
        let mut builder = DirBuilder::new();
        builder.mode(DIR_MODE).create(path)
    }

    pub(super) fn file_options() -> OpenOptions {
        let mut options = OpenOptions::new();
        options.mode(FILE_MODE);
        options
    }

    /// A link fails and a planted FIFO does not block.
    pub(super) fn open_no_follow(path: &Path) -> io::Result<fs::File> {
        ck_sys::unix::open_no_follow(path)
    }

    /// `metadata` follows links: the data folder may link to another disk; what matters is its
    /// owner and mode.
    pub(super) fn ensure_root(data: &Path) -> Result<()> {
        if let Some(parent) = data.parent() {
            fs::create_dir_all(parent).map_err(|e| Error::io("create", parent, e))?;
        }
        super::create_private_dir(data)?;
        let meta = fs::metadata(data).map_err(|e| Error::io("inspect", data, e))?;
        if !meta.is_dir() {
            return Err(not_private(data, "it is not a folder".to_owned()));
        }
        if let Some(reason) = owner_problem(&meta, ck_sys::unix::effective_uid()) {
            return Err(not_private(data, reason));
        }
        if meta.mode() & MODE_BITS != DIR_MODE {
            fs::set_permissions(data, Permissions::from_mode(DIR_MODE))
                .map_err(|e| Error::io("set permissions on", data, e))?;
        }
        Ok(())
    }

    /// `lstat`: a real folder, ours, mode exactly 0700.
    pub(crate) fn check_private_dir(path: &Path) -> Result<()> {
        let meta = fs::symlink_metadata(path).map_err(|e| Error::io("inspect", path, e))?;
        match private_dir_problem(&meta, ck_sys::unix::effective_uid()) {
            None => Ok(()),
            Some(reason) => Err(not_private(path, reason)),
        }
    }

    fn private_dir_problem(meta: &Metadata, uid: u32) -> Option<String> {
        let file_type = meta.file_type();
        if file_type.is_symlink() {
            return Some("it is a symbolic link".to_owned());
        }
        if !file_type.is_dir() {
            return Some("it is not a folder".to_owned());
        }
        if let Some(reason) = owner_problem(meta, uid) {
            return Some(reason);
        }
        let mode = meta.mode() & MODE_BITS;
        if mode != DIR_MODE {
            return Some(format!("its mode is {mode:o}, not {DIR_MODE:o}"));
        }
        None
    }

    fn owner_problem(meta: &Metadata, uid: u32) -> Option<String> {
        let owner = meta.uid();
        (owner != uid).then(|| format!("it belongs to uid {owner}, not {uid}"))
    }

    fn not_private(path: &Path, reason: String) -> Error {
        Error::NotPrivate {
            path: path.to_path_buf(),
            reason,
        }
    }
}

#[cfg(windows)]
mod windows {
    use std::fs::OpenOptions;
    use std::io;
    use std::path::Path;

    pub(super) use ck_sys::windows::create_private_dir as create_dir;

    use crate::error::{Error, Result};

    pub(super) fn file_options() -> OpenOptions {
        OpenOptions::new()
    }

    /// Windows has no `O_NOFOLLOW`; the data folder's DACL keeps others from swapping the file.
    pub(super) fn open_no_follow(path: &Path) -> io::Result<std::fs::File> {
        let meta = std::fs::symlink_metadata(path)?;
        if meta.file_type().is_symlink() || ck_sys::windows::is_reparse_point(&meta) {
            return Err(io::Error::other("it is a link or a reparse point"));
        }
        std::fs::File::open(path)
    }

    /// New ancestors get private access at creation.
    pub(super) fn ensure_root(data: &Path) -> Result<()> {
        if let Some(parent) = data.parent() {
            ensure_parent(parent)?;
        }
        super::ensure_private_dir(data)
    }

    fn ensure_parent(path: &Path) -> Result<()> {
        // No component may be replaceable by another account before the next is opened.
        let ancestors: Vec<_> = path.ancestors().collect();
        for dir in ancestors
            .into_iter()
            .rev()
            .filter(|dir| !dir.as_os_str().is_empty())
        {
            match ck_sys::windows::is_trusted_ancestor(dir) {
                Ok(true) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    super::ensure_private_dir(dir)?;
                }
                result => {
                    return Err(Error::NotPrivate {
                        path: dir.to_path_buf(),
                        reason: match result {
                            Err(error) => format!("could not verify the Windows ancestor: {error}"),
                            Ok(_) => "it is a reparse point, not a folder, or can be changed by an untrusted account".to_owned(),
                        },
                    });
                }
            }
        }
        Ok(())
    }

    pub(crate) fn check_private_dir(data: &Path) -> Result<()> {
        if !super::real_dir_exists(data)? {
            return Err(Error::io("inspect", data, io::ErrorKind::NotFound.into()));
        }
        let reason = match ck_sys::windows::is_private_dir(data) {
            Ok(true) => return Ok(()),
            Ok(false) if matches!(ck_sys::windows::is_owned_by_current_user(data), Ok(false)) => {
                "it belongs to another account".to_owned()
            }
            Ok(false) => "it does not have the required protected Windows access rules".to_owned(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(Error::io("inspect", data, e));
            }
            Err(e) => format!("could not verify its Windows access rules: {e}"),
        };
        Err(Error::NotPrivate {
            path: data.to_path_buf(),
            reason,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::Profile;
    use crate::test_support::TempDir;

    fn profile(root: &TempDir) -> Paths {
        Paths {
            home: root.path().to_path_buf(),
            data: root.path().join("data"),
            profile: Profile::Isolated,
        }
    }

    #[test]
    fn ensure_creates_the_runtime_folders_privately() {
        let root = TempDir::new("layout");
        let paths = profile(&root);
        ensure(&paths).unwrap();
        #[cfg(windows)]
        assert!(ck_sys::windows::is_private_dir(&paths.data).unwrap());
        for dir in [
            paths.catalog_dir(),
            paths.downloads_dir(),
            paths.runtimes_dir(),
            paths.staging_dir(),
        ] {
            check_private_dir(&dir).unwrap();
        }
        ensure(&paths).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn missing_ancestors_are_created_privately() {
        let root = TempDir::new("layout");
        let mut paths = profile(&root);
        let parent = root.path().join("missing").join("also missing");
        paths.data = parent.join("data");
        ensure(&paths).unwrap();
        for dir in [root.path().join("missing"), parent, paths.data] {
            check_private_dir(&dir).unwrap();
        }
    }

    #[cfg(windows)]
    #[test]
    fn ensure_refuses_a_junction_above_an_existing_parent() {
        use std::os::windows::process::CommandExt;

        let root = TempDir::new("layout");
        let mut paths = profile(&root);
        let junction = root.path().join("junction");
        let target = root.path().join("target");
        fs::create_dir_all(target.join("existing")).unwrap();
        let cmd = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\cmd.exe");
        // `mklink` is a cmd built-in; paths go through the environment, quoted.
        let output = std::process::Command::new(cmd)
            .args(["/d", "/v:off", "/c", "mklink", "/j"])
            .raw_arg(r#""%CK_TEST_JUNCTION%""#)
            .raw_arg(r#""%CK_TEST_TARGET%""#)
            .env("CK_TEST_JUNCTION", &junction)
            .env("CK_TEST_TARGET", &target)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(ck_sys::windows::is_reparse_point(
            &fs::symlink_metadata(&junction).unwrap()
        ));

        let trusted = ck_sys::windows::is_trusted_ancestor(&junction);
        paths.data = junction.join("existing").join("data");
        let result = ensure(&paths);
        fs::remove_dir(&junction).unwrap();
        assert!(!trusted.unwrap());
        assert!(matches!(result, Err(Error::NotPrivate { path, .. }) if path == junction));
        assert!(!target.join("existing").join("data").exists());
    }

    #[cfg(windows)]
    #[test]
    fn ensure_refuses_an_ancestor_writable_by_everyone() {
        let root = TempDir::new("layout");
        let mut paths = profile(&root);
        let ancestor = root.path().join("ancestor");
        ck_sys::windows::create_private_dir(&ancestor).unwrap();
        let icacls =
            PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\icacls.exe");
        let grant = |rights: &str| {
            let output = std::process::Command::new(&icacls)
                .arg(&ancestor)
                .arg("/grant:r")
                .arg(format!("*S-1-1-0:{rights}"))
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
        };
        grant("(RX)");
        assert!(ck_sys::windows::is_trusted_ancestor(&ancestor).unwrap());
        grant("(M)");
        assert!(!ck_sys::windows::is_trusted_ancestor(&ancestor).unwrap());

        let parent = ancestor.join("existing");
        ck_sys::windows::create_private_dir(&parent).unwrap();
        paths.data = parent.join("data");
        assert!(matches!(ensure(&paths), Err(Error::NotPrivate { path, .. }) if path == ancestor));
        assert!(!paths.data.exists());
    }

    #[cfg(windows)]
    #[test]
    fn ensure_refuses_a_loose_child_before_creating_inside_it() {
        let root = TempDir::new("layout");
        let paths = profile(&root);
        ck_sys::windows::create_private_dir(&paths.data).unwrap();
        make_loose_dir(&paths.run_dir());

        let result = ensure(&paths);
        assert!(matches!(result, Err(Error::NotPrivate { path, .. }) if path == paths.run_dir()));
        assert!(!ck_sys::windows::is_private_dir(&paths.run_dir()).unwrap());
        assert!(!paths.records_dir().exists());
    }

    #[cfg(windows)]
    fn make_loose_dir(data: &Path) {
        // Set our user as owner even when elevated, then unprotect the DACL.
        ck_sys::windows::create_private_dir(data).unwrap();
        let icacls = PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32")
            .join("icacls.exe");
        let output = std::process::Command::new(icacls)
            .arg(data)
            .arg("/inheritancelevel:e")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(ck_sys::windows::is_owned_by_current_user(data).unwrap());
        assert!(!ck_sys::windows::is_private_dir(data).unwrap());
    }

    #[cfg(windows)]
    #[test]
    fn ensure_refuses_an_empty_loose_data_folder() {
        let root = TempDir::new("layout");
        let paths = profile(&root);
        make_loose_dir(&paths.data);

        let result = ensure(&paths);
        assert!(matches!(result, Err(Error::NotPrivate { ref path, .. }) if path == &paths.data));
        assert!(!ck_sys::windows::is_private_dir(&paths.data).unwrap());
        assert_eq!(fs::read_dir(&paths.data).unwrap().count(), 0);
    }

    #[cfg(windows)]
    #[test]
    fn ensure_refuses_a_loose_data_folder_with_a_file() {
        let root = TempDir::new("layout");
        let paths = profile(&root);
        make_loose_dir(&paths.data);
        let file = paths.data.join("existing.txt");
        fs::write(&file, b"keep me").unwrap();

        let result = ensure(&paths);
        assert!(matches!(result, Err(Error::NotPrivate { ref path, .. }) if path == &paths.data));
        assert!(!ck_sys::windows::is_private_dir(&paths.data).unwrap());
        assert_eq!(fs::read(&file).unwrap(), b"keep me");
        assert_eq!(fs::read_dir(&paths.data).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn ensure_refuses_a_planted_link_inside_the_data_folder() {
        let root = TempDir::new("layout");
        let paths = profile(&root);
        let elsewhere = root.path().join("elsewhere");
        create_private_dir(&elsewhere).unwrap();
        create_private_dir(&paths.data).unwrap();
        std::os::unix::fs::symlink(&elsewhere, paths.logs_dir()).unwrap();

        assert!(matches!(ensure(&paths), Err(Error::NotPrivate { .. })));
        // Nothing was created through the link.
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
    }

    #[test]
    fn ensure_creates_the_web_stack_folders_privately() {
        let root = TempDir::new("layout");
        let paths = profile(&root);
        ensure(&paths).unwrap();
        #[cfg(windows)]
        assert!(ck_sys::windows::is_private_dir(&paths.data).unwrap());
        for dir in [
            paths.config_dir(),
            paths.web_dir(),
            paths.db_dir(),
            paths.mysql_data_dir(),
            paths.postgresql_dir(),
            paths.valkey_data_dir(),
            paths.mailpit_data_dir(),
        ] {
            check_private_dir(&dir).unwrap();
        }
        ensure(&paths).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn ensure_refuses_a_planted_link_inside_any_web_stack_folder() {
        let root = TempDir::new("layout");
        let paths = profile(&root);
        let elsewhere = root.path().join("elsewhere");
        create_private_dir(&elsewhere).unwrap();
        create_private_dir(&paths.data).unwrap();
        for dir in [
            paths.config_dir(),
            paths.web_dir(),
            paths.db_dir(),
            paths.mysql_data_dir(),
            paths.postgresql_dir(),
            paths.valkey_data_dir(),
            paths.mailpit_data_dir(),
        ] {
            // A folder under `db/` needs its parent first.
            if dir.parent() != Some(paths.data.as_path()) {
                create_private_dir(dir.parent().unwrap()).unwrap();
            }
            std::os::unix::fs::symlink(&elsewhere, &dir).unwrap();

            assert!(
                matches!(ensure(&paths), Err(Error::NotPrivate { path, .. }) if path == dir),
                "a link at {} must be refused",
                dir.display()
            );
            // Nothing was created through the link.
            assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
            fs::remove_file(&dir).unwrap();
        }
    }

    #[test]
    fn leftovers_match_their_own_version_exactly() {
        let root = TempDir::new("layout");
        let paths = profile(&root);
        let php = RuntimeName::new("php").unwrap();
        let line = RuntimeVersion::new("8.2").unwrap();
        let patch = RuntimeVersion::new("8.2.1").unwrap();

        let part = paths.new_part_file(&php, &line);
        assert_ne!(part, paths.new_part_file(&php, &line));
        let staging = paths.new_staging_dir(&php, &line);
        for leftover in [&part, &staging] {
            let file_name = leftover.file_name().unwrap();
            assert!(
                is_leftover(file_name, &php, &line),
                "{}",
                leftover.display()
            );
            assert!(
                !is_leftover(file_name, &php, &patch),
                "{}",
                leftover.display()
            );
        }

        let patch_part = paths.new_part_file(&php, &patch);
        assert!(!is_leftover(patch_part.file_name().unwrap(), &php, &line));
        let lock = paths.runtime_lock_file(&php, &line);
        assert!(!is_leftover(lock.file_name().unwrap(), &php, &line));
        for other in [
            "php-8.2.part",
            "php-8.2.x.1.part",
            "php-8.2..1",
            "node-8.2.1.2",
        ] {
            assert!(!is_leftover(OsStr::new(other), &php, &line), "{other}");
        }
    }

    #[test]
    fn an_app_package_is_never_a_runtime_leftover_nor_the_other_way_round() {
        let root = TempDir::new("layout");
        let paths = profile(&root);
        let package = paths.new_app_package_file((0, 3, 1));
        assert_ne!(package, paths.new_app_package_file((0, 3, 1)));
        assert_eq!(package.parent(), Some(paths.downloads_dir().as_path()));
        let file_name = package.file_name().unwrap();
        assert!(is_app_package_leftover(file_name));
        // No runtime name holds `_`.
        let app = RuntimeName::new("app").unwrap();
        let version = RuntimeVersion::new("0.3.1").unwrap();
        assert!(!is_leftover(file_name, &app, &version));

        let php = RuntimeName::new("php").unwrap();
        let line = RuntimeVersion::new("8.2").unwrap();
        for other in [
            paths.new_part_file(&php, &line),
            paths.runtime_lock_file(&php, &line),
            paths.downloads_dir().join("app_0.3.1.part"),
            paths.downloads_dir().join("app_0.3.1.12.x.part"),
            paths.downloads_dir().join("app_0.3.1.12.3.deb"),
        ] {
            assert!(
                !is_app_package_leftover(other.file_name().unwrap()),
                "{}",
                other.display()
            );
        }
    }
}
