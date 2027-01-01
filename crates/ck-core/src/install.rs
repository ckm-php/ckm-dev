//! Installing and removing versions: one folder per `runtimes/<name>/<version>/`, never touching
//! another. A per-version lock covers fetch, unpack and rename. Callers run `layout::ensure` first.

use std::fs::{self, File, TryLockError};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use crate::catalog::Catalog;
use crate::catalog::schema::{Platform, RuntimeName, RuntimeVersion};
use crate::download::fetch::fetch_artifact;
use crate::download::policy::TransportPolicy;
use crate::download::transport::Transport;
use crate::error::{Error, Result};
use crate::extract;
use crate::layout;
use crate::paths::Paths;

#[cfg(unix)]
use self::unix as sys;
#[cfg(windows)]
use self::windows as sys;

/// A sibling's uninstall may remove the empty parent folder between the two.
const PARENT_TRIES: u32 = 3;

/// What [`install`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallOutcome {
    Installed(PathBuf),
    AlreadyPresent(PathBuf),
}

/// One installed version, as found on disk.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct InstalledRuntime {
    pub name: RuntimeName,
    pub version: RuntimeVersion,
}

/// Installs `name` `version` from the catalog. An existing folder is returned without reading the
/// catalog, so it works offline (D5). Otherwise: refuse an expired catalog before locking, fetch,
/// unpack into staging and rename into place. A failure leaves nothing behind and nothing is ever
/// replaced.
pub fn install(
    paths: &Paths,
    catalog: &Catalog,
    transport: &dyn Transport,
    name: &RuntimeName,
    version: &RuntimeVersion,
    now: SystemTime,
) -> Result<InstallOutcome> {
    if let Some(path) = installed_path(paths, name, version)? {
        return Ok(InstallOutcome::AlreadyPresent(path));
    }
    let dest = paths.runtime_dir(name, version);
    let platform = Platform::current().ok_or_else(|| Error::NotInCatalog {
        name: name.to_string(),
        version: version.to_string(),
        platform: format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
    })?;
    let artifact = catalog.artifact(name, version, platform, now)?;

    sys::check_private_folders(paths)?;
    let _lock = RuntimeLock::try_acquire(paths, name, version)?;
    if let Some(path) = installed_path(paths, name, version)? {
        return Ok(InstallOutcome::AlreadyPresent(path));
    }
    remove_leftovers(&paths.downloads_dir(), name, version)?;
    remove_leftovers(&paths.staging_dir(), name, version)?;

    let policy = TransportPolicy::current(paths.profile);
    let archive = fetch_artifact(transport, &policy, paths, name, version, artifact)?;
    let staging = paths.new_staging_dir(name, version);
    extract::unpack(archive, &staging)?;
    if let Err(error) = flatten_official_wrapper(&staging, name)
        .and_then(|()| move_into_place(paths, name, &staging, &dest))
    {
        // Best effort: the next install removes leftovers.
        let _ = fs::remove_dir_all(&staging);
        return Err(error);
    }
    Ok(InstallOutcome::Installed(dest))
}

/// Official tarballs wrap their tree in one `<name>-…` folder; that single folder is unpacked as
/// the root.
fn flatten_official_wrapper(staging: &Path, name: &RuntimeName) -> Result<()> {
    let wrapper_prefix = format!("{}-", name.as_str());
    let entries: Vec<_> = fs::read_dir(staging)
        .map_err(|e| Error::io("read", staging, e))?
        .collect::<std::result::Result<_, _>>()
        .map_err(|e| Error::io("read", staging, e))?;
    let [only] = entries.as_slice() else {
        return Ok(());
    };
    let wrapper = only.path();
    let is_named = only
        .file_name()
        .to_str()
        .is_some_and(|folder| folder.starts_with(&wrapper_prefix));
    let meta = fs::symlink_metadata(&wrapper).map_err(|e| Error::io("inspect", &wrapper, e))?;
    if !is_named || !meta.is_dir() || meta.file_type().is_symlink() {
        return Ok(());
    }
    // List first, so moving does not disturb the listing.
    let children: Vec<_> = fs::read_dir(&wrapper)
        .map_err(|e| Error::io("read", &wrapper, e))?
        .collect::<std::result::Result<_, _>>()
        .map_err(|e| Error::io("read", &wrapper, e))?;
    for child in &children {
        let from = child.path();
        let to = staging.join(child.file_name());
        fs::rename(&from, &to).map_err(|e| Error::io("move up", &from, e))?;
    }
    fs::remove_dir(&wrapper).map_err(|e| Error::io("remove", &wrapper, e))?;
    check_links(staging)?;
    #[cfg(unix)]
    {
        fs::File::open(staging)
            .and_then(|folder| folder.sync_data())
            .map_err(|e| Error::io("sync", staging, e))?;
    }
    Ok(())
}

/// Links moved up a level are checked again.
fn check_links(root: &Path) -> Result<()> {
    let mut folders = vec![(root.to_path_buf(), 0)];
    while let Some((folder, depth)) = folders.pop() {
        for entry in fs::read_dir(&folder).map_err(|e| Error::io("read", &folder, e))? {
            let entry = entry.map_err(|e| Error::io("read", &folder, e))?;
            let path = entry.path();
            let kind = entry
                .file_type()
                .map_err(|e| Error::io("inspect", &path, e))?;
            if kind.is_dir() {
                folders.push((path, depth + 1));
            } else if kind.is_symlink() {
                let target = fs::read_link(&path).map_err(|e| Error::io("read", &path, e))?;
                if !stays_inside(depth, &target) {
                    return Err(Error::ArchiveEntryRefused {
                        entry: path
                            .strip_prefix(root)
                            .unwrap_or(&path)
                            .to_string_lossy()
                            .into_owned(),
                        reason: format!(
                            "is a link to {:?}, which leads out of the version folder",
                            target.to_string_lossy()
                        ),
                    });
                }
            }
        }
    }
    Ok(())
}

/// Whether `target` never climbs above the version folder.
fn stays_inside(depth: usize, target: &Path) -> bool {
    target
        .components()
        .try_fold(depth, |depth, part| match part {
            Component::ParentDir => depth.checked_sub(1),
            Component::Normal(_) => Some(depth + 1),
            Component::CurDir => Some(depth),
            Component::RootDir | Component::Prefix(_) => None,
        })
        .is_some()
}

/// Removes a version under its lock: rename into staging, then delete, so it is never half
/// installed.
/// Errors: [`Error::NotInstalled`].
pub fn uninstall(paths: &Paths, name: &RuntimeName, version: &RuntimeVersion) -> Result<()> {
    sys::check_private_folders(paths)?;
    let _lock = RuntimeLock::try_acquire(paths, name, version)?;
    // So a link at `runtimes/<name>/` is rejected before cleaning through it.
    let installed = installed_path(paths, name, version)?;
    remove_leftovers(&paths.staging_dir(), name, version)?;
    let Some(dest) = installed else {
        return Err(Error::NotInstalled {
            name: name.to_string(),
            version: version.to_string(),
        });
    };
    let staging = paths.new_staging_dir(name, version);
    sys::rename_dir(&dest, &staging).map_err(|e| Error::io("move aside", &dest, e))?;
    let deleted = fs::remove_dir_all(&staging).map_err(|e| {
        Error::Internal(format!(
            "{name} {version} is uninstalled, but {} is left behind ({e}); the next install \
             or uninstall of this version removes it",
            staging.display()
        ))
    });
    let emptied = remove_if_empty(&paths.runtime_versions_dir(name));
    deleted.and(emptied)
}

/// The installed versions, sorted. Only real folders count; links are never followed.
pub fn installed(paths: &Paths) -> Result<Vec<InstalledRuntime>> {
    let mut found = Vec::new();
    for folder in folders_in(&paths.runtimes_dir())? {
        let Ok(name) = RuntimeName::new(folder) else {
            continue;
        };
        for folder in folders_in(&paths.runtime_versions_dir(&name))? {
            if let Ok(version) = RuntimeVersion::new(folder) {
                found.push(InstalledRuntime {
                    name: name.clone(),
                    version,
                });
            }
        }
    }
    found.sort();
    Ok(found)
}

/// Never removed: a process that opened it would lock a file nobody else sees.
struct RuntimeLock {
    _file: File,
}

impl RuntimeLock {
    /// Tries the lock once; [`Error::RuntimeBusy`] when held. Per open file, so the same process is
    /// refused too.
    fn try_acquire(paths: &Paths, name: &RuntimeName, version: &RuntimeVersion) -> Result<Self> {
        let path = paths.runtime_lock_file(name, version);
        // Write access is needed to create it, and Windows locks only read or write handles.
        let file = layout::private_file_options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|e| Error::io("open", &path, e))?;
        match file.try_lock() {
            Ok(()) => Ok(Self { _file: file }),
            Err(TryLockError::WouldBlock) => Err(Error::RuntimeBusy {
                name: name.to_string(),
                version: version.to_string(),
            }),
            Err(TryLockError::Error(e)) => Err(Error::io("lock", path, e)),
        }
    }
}

/// The folder of an installed version. Checks the disk, so case-insensitive volumes resolve; every
/// level must be a real directory.
pub fn installed_path(
    paths: &Paths,
    name: &RuntimeName,
    version: &RuntimeVersion,
) -> Result<Option<PathBuf>> {
    let versions = paths.runtime_versions_dir(name);
    if !real_dir(&paths.runtimes_dir())? || !real_dir(&versions)? {
        return Ok(None);
    }
    let dest = versions.join(version.as_str());
    if real_dir(&dest)? {
        Ok(Some(dest))
    } else {
        Ok(None)
    }
}

fn real_dir(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => Ok(true),
        Ok(meta) => {
            let reason = if meta.file_type().is_symlink() {
                "it is a symbolic link"
            } else {
                "it is not a folder"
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

/// Removes this version's leftovers; only the lock holder calls it.
fn remove_leftovers(dir: &Path, name: &RuntimeName, version: &RuntimeVersion) -> Result<()> {
    let entries = fs::read_dir(dir).map_err(|e| Error::io("list", dir, e))?;
    for entry in entries {
        let entry = entry.map_err(|e| Error::io("list", dir, e))?;
        if !layout::is_leftover(&entry.file_name(), name, version) {
            continue;
        }
        let path = entry.path();
        // `file_type` does not follow a link.
        let file_type = entry
            .file_type()
            .map_err(|e| Error::io("inspect", &path, e))?;
        let removed = if file_type.is_dir() {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        match removed {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(Error::io("remove", &path, e)),
        }
    }
    Ok(())
}

/// Renames `staging` to `dest`. The lock holder found nothing at `dest`, which matters because Unix
/// rename replaces an empty folder.
fn move_into_place(paths: &Paths, name: &RuntimeName, staging: &Path, dest: &Path) -> Result<()> {
    let versions = paths.runtime_versions_dir(name);
    let mut tries = 0;
    loop {
        tries += 1;
        layout::create_private_dir(&versions)?;
        let moved = sys::check_private_folder(&versions).and_then(|()| {
            sys::rename_dir(staging, dest)
                .map_err(|e| Error::io("rename the unpacked runtime to", dest, e))
        });
        match moved {
            Ok(()) => break,
            Err(Error::Io { source, .. })
                if source.kind() == io::ErrorKind::NotFound && tries < PARENT_TRIES => {}
            Err(error) => return Err(error),
        }
    }
    // Best effort: the version is already in place.
    for dir in [versions, paths.runtimes_dir()] {
        let _ = sys::sync_dir(&dir);
    }
    Ok(())
}

fn remove_if_empty(dir: &Path) -> Result<()> {
    match fs::remove_dir(dir) {
        Ok(()) => Ok(()),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
            ) =>
        {
            Ok(())
        }
        Err(e) => Err(Error::io("remove", dir, e)),
    }
}

fn folders_in(dir: &Path) -> Result<Vec<String>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(Error::io("list", dir, e)),
    };
    let mut folders = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| Error::io("list", dir, e))?;
        let file_type = entry
            .file_type()
            .map_err(|e| Error::io("inspect", entry.path(), e))?;
        if file_type.is_dir()
            && !file_type.is_symlink()
            && let Ok(name) = entry.file_name().into_string()
        {
            folders.push(name);
        }
    }
    Ok(folders)
}

#[cfg(unix)]
mod unix {
    use std::fs::{self, File};
    use std::io;
    use std::path::Path;

    use crate::error::Result;
    use crate::layout;
    use crate::paths::Paths;

    /// Must be real folders owned by this user, mode 0700.
    pub(super) fn check_private_folders(paths: &Paths) -> Result<()> {
        layout::check_private_dir(&paths.runtimes_dir())?;
        layout::check_private_dir(&paths.downloads_dir())?;
        layout::check_private_dir(&paths.staging_dir())
    }

    pub(super) fn check_private_folder(dir: &Path) -> Result<()> {
        layout::check_private_dir(dir)
    }

    pub(super) fn rename_dir(from: &Path, to: &Path) -> io::Result<()> {
        fs::rename(from, to)
    }

    pub(super) fn sync_dir(dir: &Path) -> io::Result<()> {
        File::open(dir)?.sync_all()
    }
}

#[cfg(windows)]
mod windows {
    use std::fs;
    use std::io;
    use std::path::Path;
    use std::thread;
    use std::time::Duration;

    use crate::error::Result;
    use crate::layout;
    use crate::paths::Paths;

    /// Windows errors while another process (virus scanner, indexer) has a file open. `ck-core` has
    /// no `windows-sys`.
    const ERROR_ACCESS_DENIED: i32 = 5;
    const ERROR_SHARING_VIOLATION: i32 = 32;

    /// About one second in total.
    const RENAME_TRIES: u32 = 10;
    const RENAME_PAUSE: Duration = Duration::from_millis(100);

    pub(super) fn check_private_folders(paths: &Paths) -> Result<()> {
        layout::check_private_dir(&paths.downloads_dir())?;
        layout::check_private_dir(&paths.runtimes_dir())?;
        layout::check_private_dir(&paths.staging_dir())
    }

    pub(super) fn check_private_folder(dir: &Path) -> Result<()> {
        layout::check_private_dir(dir)
    }

    /// Retried while another process has a file open.
    pub(super) fn rename_dir(from: &Path, to: &Path) -> io::Result<()> {
        let mut tries = 1;
        loop {
            match fs::rename(from, to) {
                Err(e)
                    if matches!(
                        e.raw_os_error(),
                        Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION)
                    ) && tries < RENAME_TRIES =>
                {
                    tries += 1;
                    thread::sleep(RENAME_PAUSE);
                }
                result => return result,
            }
        }
    }

    /// Windows cannot sync a folder.
    pub(super) fn sync_dir(_dir: &Path) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    mod nginx;

    #[cfg(unix)]
    mod sites;

    #[cfg(unix)]
    mod mysql;

    #[cfg(unix)]
    mod valkey;

    #[cfg(target_os = "linux")]
    mod postgresql;

    #[cfg(target_os = "linux")]
    mod adminer;

    #[cfg(unix)]
    mod mailpit;

    #[cfg(target_os = "linux")]
    mod node;

    use std::sync::Barrier;
    use std::thread;
    use std::time::{Duration, UNIX_EPOCH};

    use flate2::Compression;
    use flate2::write::GzEncoder;
    use serde_json::{Value, json};
    use tar::{Builder, EntryType, Header};

    use super::*;
    use crate::catalog::trust::test_signing::{self, TestKey};
    use crate::catalog::trust::{SIGNING_CONTEXT, Trust};
    use crate::catalog::{accept, cached};
    use crate::download::transport::{FakeReply, FakeTransport};
    use crate::paths::Profile;
    use crate::test_support::{self, TempDir};

    const NOW: u64 = 1_800_000_000;
    const EXPIRES: u64 = NOW + 90 * 24 * 60 * 60;
    #[cfg(unix)]
    const CATALOG_URL: &str =
        "https://github.com/example/runtimes/releases/download/v1/catalog-v1.json";

    fn at(unix_seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(unix_seconds)
    }

    fn php() -> RuntimeName {
        RuntimeName::new("php").unwrap()
    }

    fn ver(text: &str) -> RuntimeVersion {
        RuntimeVersion::new(text).unwrap()
    }

    /// On the first-hop host, so the policy accepts it.
    fn artifact_url(name: &str, version: &str) -> String {
        format!("https://github.com/example/runtimes/releases/download/v1/{name}-{version}.tar.gz")
    }

    fn archive(text: &str) -> Vec<u8> {
        wrapped_archive("bin/tool", text)
    }

    fn wrapped_archive(name: &str, text: &str) -> Vec<u8> {
        let mut header = Header::new_ustar();
        header.set_entry_type(EntryType::Regular);
        header.set_mode(0o755);
        header.set_size(text.len() as u64);
        let mut builder = Builder::new(GzEncoder::new(Vec::new(), Compression::default()));
        builder
            .append_data(&mut header, name, text.as_bytes())
            .unwrap();
        builder.into_inner().unwrap().finish().unwrap()
    }

    /// An isolated data folder with a pinned catalog served by the fake.
    struct Setup {
        paths: Paths,
        trust: Trust,
        catalog: Catalog,
        transport: FakeTransport,
        _root: TempDir,
    }

    impl Setup {
        fn new(versions: &[(&str, Vec<u8>)]) -> Self {
            Self::for_runtime("php", versions)
        }

        fn for_runtime(name: &str, versions: &[(&str, Vec<u8>)]) -> Self {
            Self::for_runtime_at(TempDir::new("install"), name, versions)
        }

        /// A short temp path: MySQL refuses socket paths over 107 bytes.
        #[cfg(unix)]
        fn for_runtime_short(name: &str, versions: &[(&str, Vec<u8>)]) -> Self {
            Self::for_runtime_at(TempDir::new_short(), name, versions)
        }

        #[cfg(target_os = "linux")]
        fn for_runtimes_short(runtimes: &[(&str, &str, Vec<u8>)]) -> Self {
            Self::for_set_at(TempDir::new_short(), runtimes)
        }

        fn for_runtime_at(root: TempDir, name: &str, versions: &[(&str, Vec<u8>)]) -> Self {
            let runtimes: Vec<(&str, &str, Vec<u8>)> = versions
                .iter()
                .map(|(version, bytes)| (name, *version, bytes.clone()))
                .collect();
            Self::for_set_at(root, &runtimes)
        }

        fn for_set_at(root: TempDir, runtimes: &[(&str, &str, Vec<u8>)]) -> Self {
            let paths = Paths {
                home: root.path().to_path_buf(),
                data: root.path().join("data with spaces"),
                profile: Profile::Isolated,
            };
            layout::ensure(&paths).unwrap();
            let platform = Platform::current().expect("a v1 computer");
            let transport = FakeTransport::new();
            let runtimes = runtimes
                .iter()
                .map(|(name, version, bytes)| {
                    let url = artifact_url(name, version);
                    transport.reply(&url, FakeReply::ok(bytes.clone()));
                    test_signing::runtime(
                        name,
                        version,
                        json!([test_signing::artifact(
                            platform.os.as_str(),
                            platform.arch.as_str(),
                            &url,
                            "tar.gz",
                            bytes,
                        )]),
                    )
                })
                .collect();
            let key = TestKey::generate();
            let trust = Trust::new(vec![key.verifying_key()], 0).unwrap();
            let payload = test_signing::payload(1, EXPIRES, Value::Array(runtimes));
            let envelope = key.sign(SIGNING_CONTEXT, &payload).to_bytes();
            let catalog = accept(&paths, &trust, &envelope, at(NOW)).unwrap();
            #[cfg(unix)]
            transport.reply(CATALOG_URL, FakeReply::ok(envelope));
            Self {
                paths,
                trust,
                catalog,
                transport,
                _root: root,
            }
        }

        fn install(&self, version: &str) -> Result<InstallOutcome> {
            self.install_as("php", version)
        }

        fn install_as(&self, name: &str, version: &str) -> Result<InstallOutcome> {
            install(
                &self.paths,
                &self.catalog,
                &self.transport,
                &RuntimeName::new(name).unwrap(),
                &ver(version),
                at(NOW),
            )
        }

        fn uninstall(&self, version: &str) -> Result<()> {
            uninstall(&self.paths, &php(), &ver(version))
        }

        fn requests(&self) -> usize {
            self.transport.requests().len()
        }

        fn lock_name(&self, version: &str) -> String {
            name_of(&self.paths.runtime_lock_file(&php(), &ver(version)))
        }

        #[cfg(unix)]
        fn standard(&self) -> Paths {
            Paths {
                profile: Profile::Standard,
                ..self.paths.clone()
            }
        }

        #[cfg(unix)]
        fn runtime_service(&self) -> crate::runtime::RuntimeService<'_> {
            crate::runtime::RuntimeService::new(
                &self.paths,
                &self.trust,
                &self.transport,
                CATALOG_URL,
            )
            .unwrap()
        }
    }

    /// A locally or CI-built archive named by `CK_<NAME>_ARCHIVE`, checked against its descriptor.
    #[cfg(unix)]
    fn candidate(name: &str) -> (String, Vec<u8>) {
        use crate::catalog::schema::Sha256Digest;

        let upper = name.to_ascii_uppercase();
        let archive = std::env::var_os(format!("CK_{upper}_ARCHIVE"))
            .map(PathBuf::from)
            .unwrap_or_else(|| panic!("set CK_{upper}_ARCHIVE"));
        let descriptor = std::env::var_os(format!("CK_{upper}_DESCRIPTOR"))
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                let file = archive.file_name().unwrap().to_str().unwrap();
                archive.with_file_name(format!("{}.json", file.strip_suffix(".tar.gz").unwrap()))
            });
        let descriptor: Value = serde_json::from_slice(&fs::read(&descriptor).unwrap()).unwrap();
        let bytes = fs::read(&archive).unwrap();
        let platform = Platform::current().unwrap();
        assert_eq!(descriptor["name"], name);
        assert_eq!(descriptor["os"], platform.os.as_str());
        assert_eq!(descriptor["cpu"], platform.arch.as_str());
        assert_eq!(descriptor["size"].as_u64().unwrap(), bytes.len() as u64);
        assert_eq!(descriptor["sha256"], Sha256Digest::of(&bytes).to_string());
        (descriptor["version"].as_str().unwrap().to_owned(), bytes)
    }

    /// A free port that is not a fixed one, so real CK Dev ports are never touched.
    #[cfg(unix)]
    fn free_port() -> u16 {
        loop {
            let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let port = listener.local_addr().unwrap().port();
            if ![
                crate::ports::POSTGRESQL,
                crate::ports::VALKEY,
                crate::ports::MAIL_SMTP,
                crate::ports::MAIL_UI,
            ]
            .contains(&port)
            {
                return port;
            }
        }
    }

    /// Stops a service a failed test left running: `SIGTERM` to the recorded pid only, never by
    /// name.
    #[cfg(unix)]
    struct Reaper {
        record: PathBuf,
    }

    #[cfg(unix)]
    impl Reaper {
        fn new(paths: &Paths, id: &str) -> Self {
            let id = crate::service::ServiceId::new(id).unwrap();
            Self {
                record: paths.record_file(&id),
            }
        }
    }

    #[cfg(unix)]
    impl Drop for Reaper {
        fn drop(&mut self) {
            let Ok(text) = fs::read(&self.record) else {
                return;
            };
            let Ok(record) = serde_json::from_slice::<Value>(&text) else {
                return;
            };
            let Some(pid) = record["pid"].as_u64() else {
                return;
            };
            let _ = std::process::Command::new("kill")
                .arg("-TERM")
                .arg(pid.to_string())
                .status();
            // Gone, or a zombie waiting for this test to reap it.
            let stat = PathBuf::from(format!("/proc/{pid}/stat"));
            for _ in 0..150 {
                match fs::read_to_string(&stat) {
                    Ok(stat) if !stat.contains(") Z ") => {}
                    _ => return,
                }
                thread::sleep(Duration::from_millis(200));
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn php_lifecycle_preserves_selection_across_staging_failure_and_rollback() {
        use crate::runtime::{
            installed_with_selection, select as select_php, uninstall as uninstall_php,
        };
        use crate::supervisor::registry;

        let _spawns = test_support::spawn_guard();
        let old = "8.5.12-ck1";
        let staged = "8.5.13-ck1";
        let latest = "8.5.13-ck2";
        let setup = Setup::new(&[
            (old, archive(old)),
            (staged, archive(staged)),
            (latest, archive(latest)),
        ]);
        let service = setup.runtime_service();
        let standard = Paths {
            profile: Profile::Standard,
            ..setup.paths.clone()
        };
        let assert_selected = |version: &str| {
            let root = setup.paths.runtime_dir(&php(), &ver(version));
            let specs = registry::load(&standard).unwrap();
            assert_eq!(specs.len(), 1);
            assert_eq!(specs[0].program, root.join("bin/php-fpm"));
            let ini = fs::read_to_string(setup.paths.config_dir().join("php-8.5.ini")).unwrap();
            assert!(ini.contains(&format!("php/{version}/ext")), "{ini}");
            let selected: Vec<_> = installed_with_selection(&setup.paths)
                .unwrap()
                .into_iter()
                .filter_map(|(runtime, selected)| selected.then_some(runtime.version))
                .collect();
            assert_eq!(selected, [ver(version)]);
        };

        // A profile with no saved selection.
        setup.install(old).unwrap();
        assert_selected(old);
        let requests = setup.requests();
        let refused = service.install("php", staged, || at(NOW)).unwrap_err();
        assert!(
            refused
                .to_string()
                .contains("php 8.5.12-ck1 is already installed; update it instead"),
            "{refused}"
        );
        assert_selected(old);

        assert!(service.update("php", "8.4.2-ck1", || at(NOW)).is_err());
        assert_eq!(setup.requests(), requests);
        service.update("php", staged, || at(NOW)).unwrap();
        assert_selected(staged);
        let requests = setup.requests();
        assert!(service.update("php", old, || at(NOW)).is_err());
        assert_eq!(setup.requests(), requests);

        let latest_url = artifact_url("php", latest);
        setup
            .transport
            .reply(&latest_url, FakeReply::ok(Vec::new()));
        assert!(service.update("php", latest, || at(NOW)).is_err());
        assert_selected(staged);
        assert!(crate::runtime::pending(&setup.paths).unwrap().is_empty());
        setup
            .transport
            .reply(&latest_url, FakeReply::ok(archive(latest)));
        service.update("php", latest, || at(NOW)).unwrap();
        assert_selected(latest);

        let requests = setup.requests();
        select_php(&setup.paths, "php", old).unwrap();
        assert_selected(old);
        uninstall_php(&setup.paths, "php", latest).unwrap();
        uninstall_php(&setup.paths, "php", staged).unwrap();
        uninstall_php(&setup.paths, "php", old).unwrap();
        assert!(installed_with_selection(&setup.paths).unwrap().is_empty());
        assert!(!crate::config::php_selection_path(&setup.paths, "8.5").exists());
        assert_eq!(setup.requests(), requests);
    }

    #[cfg(unix)]
    #[test]
    fn mysql_lifecycle_selects_and_removes_versions_independently() {
        use crate::runtime::{
            installed_with_selection, select as select_runtime, uninstall as uninstall_runtime,
        };
        use crate::supervisor::registry;

        let _spawns = test_support::spawn_guard();
        let old = "8.4.13-ck1";
        let new = "8.4.13.1-ck1";
        let setup = Setup::for_runtime("mysql", &[(old, archive(old)), (new, archive(new))]);
        let service = setup.runtime_service();
        let standard = Paths {
            profile: Profile::Standard,
            ..setup.paths.clone()
        };
        // A fixture has no real `mysqld`, so mark the datadir initialized.
        fs::write(
            crate::config::mysql_initialized_path(&standard),
            b"initialized\n",
        )
        .unwrap();
        fs::write(standard.mysql_data_dir().join("mysql"), b"system schema").unwrap();
        let verify_selected = |version: &str| {
            let mysql = RuntimeName::new("mysql").unwrap();
            let specs = registry::load(&standard).unwrap();
            assert_eq!(
                specs
                    .iter()
                    .find(|spec| spec.id.as_str() == "mysql")
                    .map(|spec| spec.program.clone()),
                Some(
                    standard
                        .runtime_dir(&mysql, &ver(version))
                        .join("bin/mysqld")
                ),
                "the selected mysql version runs"
            );
            let selected: Vec<_> = installed_with_selection(&setup.paths)
                .unwrap()
                .into_iter()
                .filter_map(|(runtime, selected)| selected.then_some(runtime.version))
                .collect();
            assert_eq!(selected, [ver(version)]);
        };

        service.install("mysql", old, || at(NOW)).unwrap();
        // A second MySQL is refused so it never silently takes over the databases.
        let refused = service.install("mysql", new, || at(NOW)).unwrap_err();
        assert!(
            refused
                .to_string()
                .contains("mysql 8.4.13-ck1 is already installed; update it instead"),
            "{refused}"
        );
        verify_selected(old);
        service.update("mysql", new, || at(NOW)).unwrap();
        verify_selected(new);
        assert!(uninstall_runtime(&setup.paths, "mysql", new).is_err());
        verify_selected(new);

        let requests = setup.requests();
        assert!(service.update("mysql", old, || at(NOW)).is_err());
        assert_eq!(setup.requests(), requests);
        select_runtime(&setup.paths, "mysql", old).unwrap();
        verify_selected(old);
        select_runtime(&setup.paths, "mysql", new).unwrap();
        verify_selected(new);
        uninstall_runtime(&setup.paths, "mysql", old).unwrap();
        verify_selected(new);
        uninstall_runtime(&setup.paths, "mysql", new).unwrap();
        assert!(registry::load(&standard).unwrap().is_empty());
        assert_eq!(setup.requests(), requests);
    }

    #[cfg(unix)]
    #[test]
    fn another_php_line_installs_beside_the_first() {
        let _spawns = test_support::spawn_guard();
        let setup = Setup::new(&[("8.5.12-ck1", archive("85")), ("8.4.2-ck1", archive("84"))]);
        setup.install("8.5.12-ck1").unwrap();
        let outcome = setup
            .runtime_service()
            .install("php", "8.4.2-ck1", || at(NOW))
            .unwrap();
        assert!(
            matches!(outcome, InstallOutcome::Installed(_)),
            "{outcome:?}"
        );
        assert_eq!(
            setup.runtime_service().installed().unwrap(),
            installed_php(&["8.4.2-ck1", "8.5.12-ck1"])
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_update_rolls_back_to_the_old_selection_or_finishes_without_it() {
        use crate::runtime::{finish, pending, prune_extras, rollback, uninstall};
        use crate::supervisor::registry;

        let _spawns = test_support::spawn_guard();
        let old = "1.30.8-ck1";
        let new = "1.30.8-ck2";
        let nginx = RuntimeName::new("nginx").unwrap();
        let setup = Setup::for_runtime("nginx", &[(old, archive(old)), (new, archive(new))]);
        let service = setup.runtime_service();
        let selection = registry::selection_path(&setup.paths, "nginx");
        service.install("nginx", old, || at(NOW)).unwrap();

        let update = service
            .begin_update("nginx", new, || at(NOW))
            .unwrap()
            .expect("a newer version is an update");
        assert_eq!((update.previous.as_str(), update.next.as_str()), (old, new));
        assert!(update.installed_next);
        assert_eq!(update.service_id().unwrap().as_str(), "nginx");
        assert_eq!(fs::read_to_string(&selection).unwrap(), format!("{new}\n"));
        assert_eq!(
            pending(&setup.paths).unwrap(),
            std::slice::from_ref(&update)
        );
        assert!(service.begin_update("nginx", new, || at(NOW)).is_err());
        assert!(prune_extras(&setup.paths, &[]).unwrap().is_empty());
        let err = uninstall(&setup.paths, "nginx", old).unwrap_err();
        assert!(err.to_string().contains("unfinished update"), "{err}");

        rollback(&setup.paths, &update).unwrap();
        assert_eq!(fs::read_to_string(&selection).unwrap(), format!("{old}\n"));
        assert!(setup.paths.runtime_dir(&nginx, &ver(old)).is_dir());
        assert!(is_gone(&setup.paths.runtime_dir(&nginx, &ver(new))));
        assert!(pending(&setup.paths).unwrap().is_empty());
        rollback(&setup.paths, &update).unwrap();
        assert!(finish(&setup.paths, &update).is_err());
        assert!(setup.paths.runtime_dir(&nginx, &ver(old)).is_dir());

        let update = service
            .begin_update("nginx", new, || at(NOW))
            .unwrap()
            .unwrap();
        finish(&setup.paths, &update).unwrap();
        finish(&setup.paths, &update).unwrap();
        assert_eq!(fs::read_to_string(&selection).unwrap(), format!("{new}\n"));
        assert!(is_gone(&setup.paths.runtime_dir(&nginx, &ver(old))));
        assert!(pending(&setup.paths).unwrap().is_empty());
    }

    /// A patch already on disk is the user's: rollback leaves it.
    #[cfg(unix)]
    #[test]
    fn a_rollback_keeps_a_php_patch_the_update_did_not_install() {
        use crate::runtime::{pending, rollback, select};

        let _spawns = test_support::spawn_guard();
        let old = "8.5.12-ck1";
        let new = "8.5.13-ck1";
        let setup = Setup::new(&[(old, archive(old)), (new, archive(new))]);
        setup.install(old).unwrap();
        setup.install(new).unwrap();
        select(&setup.paths, "php", old).unwrap();
        let requests = setup.requests();

        let update = setup
            .runtime_service()
            .begin_update("php", new, || at(NOW))
            .unwrap()
            .unwrap();
        assert!(!update.installed_next);
        assert_eq!(setup.requests(), requests, "nothing was downloaded");
        rollback(&setup.paths, &update).unwrap();
        let selection = crate::config::php_selection_path(&setup.paths, "8.5");
        assert_eq!(fs::read_to_string(selection).unwrap(), format!("{old}\n"));
        assert_eq!(
            setup.runtime_service().installed().unwrap(),
            installed_php(&[old, new])
        );
        assert!(pending(&setup.paths).unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_version_less_install_takes_the_newest_single_slot_and_refuses_php() {
        let _spawns = test_support::spawn_guard();
        let setup = Setup::for_runtime(
            "nginx",
            &[
                ("1.30.8-ck1", archive("ck1")),
                ("1.30.8-ck2", archive("ck2")),
            ],
        );
        let service = setup.runtime_service();
        let refused = service.install_newest("php", || at(NOW)).unwrap_err();
        assert!(refused.to_string().contains("needs a version"), "{refused}");
        assert_eq!(setup.requests(), 0);

        let (version, outcome) = service.install_newest("nginx", || at(NOW)).unwrap();
        assert_eq!(version.as_str(), "1.30.8-ck2");
        assert!(
            matches!(outcome, InstallOutcome::Installed(_)),
            "{outcome:?}"
        );

        for (name, older, newest) in [
            ("valkey", "9.2.2-ck1", "9.2.3-ck1"),
            ("mailpit", "1.35.1-ck1", "1.36.0-ck1"),
            ("phpmyadmin", "5.2.2-ck1", "5.2.3-ck1"),
            ("composer", "2.11.3-ck1", "2.11.4-ck1"),
        ] {
            let setup =
                Setup::for_runtime(name, &[(older, archive(older)), (newest, archive(newest))]);
            let (version, outcome) = setup
                .runtime_service()
                .install_newest(name, || at(NOW))
                .unwrap();
            assert_eq!(version.as_str(), newest, "{name}");
            assert!(
                matches!(outcome, InstallOutcome::Installed(_)),
                "{name}: {outcome:?}"
            );
        }

        // A published 19 waits.
        let versions = ["18.6-20261201-01", "18.7-20261230-01", "19.0-20261230-01"];
        let setup = Setup::for_runtime(
            "postgresql",
            &versions.map(|version| (version, archive(version))),
        );
        let (version, outcome) = setup
            .runtime_service()
            .install_newest("postgresql", || at(NOW))
            .unwrap();
        assert_eq!(version.as_str(), "18.7-20261230-01");
        assert!(
            matches!(outcome, InstallOutcome::Installed(_)),
            "{outcome:?}"
        );
    }

    /// Lines never change, so a rollback can still read the data.
    #[cfg(unix)]
    #[test]
    fn a_mysql_or_valkey_update_stays_within_its_line_and_the_others_take_any_newer() {
        use crate::runtime::{installed_with_selection, pending};

        let _spawns = test_support::spawn_guard();
        for (name, old, patch, next_line, line) in [
            ("mysql", "8.4.13-ck1", None, "9.1.0-ck1", "8.4"),
            ("valkey", "9.2.2-ck1", Some("9.2.3-ck1"), "9.3.0-ck1", "9.2"),
        ] {
            let mut versions = vec![(old, archive(old)), (next_line, archive(next_line))];
            versions.extend(patch.map(|patch| (patch, archive(patch))));
            let setup = Setup::for_runtime(name, &versions);
            let service = setup.runtime_service();
            service.install(name, old, || at(NOW)).unwrap();
            let requests = setup.requests();
            let refused = service
                .begin_update(name, next_line, || at(NOW))
                .unwrap_err();
            assert!(
                refused
                    .to_string()
                    .contains(&format!("within the {line} line")),
                "{refused}"
            );
            assert_eq!(setup.requests(), requests);
            assert!(pending(&setup.paths).unwrap().is_empty());
            if let Some(patch) = patch {
                service.update(name, patch, || at(NOW)).unwrap();
                let selected: Vec<_> = installed_with_selection(&setup.paths)
                    .unwrap()
                    .into_iter()
                    .filter_map(|(runtime, selected)| selected.then_some(runtime.version))
                    .collect();
                assert_eq!(selected, [ver(patch)], "{name}");
            }
        }

        for (name, old, next_line) in [
            ("mailpit", "1.35.1-ck1", "1.36.0-ck1"),
            ("phpmyadmin", "5.2.3-ck1", "6.0.0-ck1"),
        ] {
            let setup = Setup::for_runtime(
                name,
                &[(old, archive(old)), (next_line, archive(next_line))],
            );
            let service = setup.runtime_service();
            service.install(name, old, || at(NOW)).unwrap();
            let refused = service.install(name, next_line, || at(NOW)).unwrap_err();
            assert!(
                refused.to_string().contains(&format!(
                    "{name} {old} is already installed; update it instead"
                )),
                "{refused}"
            );
            let update = service
                .begin_update(name, next_line, || at(NOW))
                .unwrap()
                .expect("a newer version is an update");
            let checked_by = if name == "phpmyadmin" { "nginx" } else { name };
            assert_eq!(update.service_id().unwrap().as_str(), checked_by);
            crate::runtime::finish(&setup.paths, &update).unwrap();
            assert_eq!(
                fs::read_to_string(crate::supervisor::registry::selection_path(
                    &setup.paths,
                    name
                ))
                .unwrap(),
                format!("{next_line}\n")
            );
            let name = RuntimeName::new(name).unwrap();
            assert!(is_gone(&setup.paths.runtime_dir(&name, &ver(old))));
        }
    }

    #[cfg(unix)]
    #[test]
    fn adminer_needs_php_8_and_holds_one_version() {
        use crate::runtime::{check_install, finish, uninstall};

        let _spawns = test_support::spawn_guard();
        let (old, next) = ("6.3.4-20261231-01", "6.4.0-20270115-01");
        let setup = Setup::for_runtime("adminer", &[(old, archive(old)), (next, archive(next))]);
        let service = setup.runtime_service();
        let php_dir = |version: &str| setup.paths.runtime_dir(&php(), &ver(version));
        fs::create_dir_all(php_dir("7.4.33-ck1")).unwrap();
        for refused in [
            check_install(&setup.paths, "adminer").unwrap_err(),
            service.install_newest("adminer", || at(NOW)).unwrap_err(),
            service.install("adminer", old, || at(NOW)).unwrap_err(),
        ] {
            assert_eq!(refused.to_string(), crate::adminer::NEEDS_PHP);
        }
        assert_eq!(setup.requests(), 0);

        fs::create_dir_all(php_dir("8.5.14-20261230-01")).unwrap();
        let newest = service.install_newest("adminer", || at(NOW)).unwrap();
        assert_eq!(newest.0, ver(next));
        uninstall(&setup.paths, "adminer", next).unwrap();
        service.install("adminer", old, || at(NOW)).unwrap();
        let refused = service.install("adminer", next, || at(NOW)).unwrap_err();
        assert!(
            refused.to_string().contains(&format!(
                "adminer {old} is already installed; update it instead"
            )),
            "{refused}"
        );
        let update = service
            .begin_update("adminer", next, || at(NOW))
            .unwrap()
            .expect("a newer version is an update");
        assert_eq!(update.service_id().unwrap().as_str(), "nginx");
        finish(&setup.paths, &update).unwrap();
        let adminer = RuntimeName::new("adminer").unwrap();
        assert!(is_gone(&setup.paths.runtime_dir(&adminer, &ver(old))));
        let selection = crate::supervisor::registry::selection_path(&setup.paths, "adminer");
        assert_eq!(fs::read_to_string(&selection).unwrap(), format!("{next}\n"));
        uninstall(&setup.paths, "adminer", next).unwrap();
        assert!(!selection.exists());
        assert!(is_gone(&setup.paths.runtime_dir(&adminer, &ver(next))));
    }

    /// A tool update runs while the engine holds its lock and leaves newer versions alone.
    #[cfg(unix)]
    #[test]
    fn a_tool_update_replaces_older_versions_without_touching_the_engine() {
        use crate::supervisor::lock::InstanceLock;

        let _spawns = test_support::spawn_guard();
        let (old, newest) = ("2.11.3-ck1", "2.11.4-ck1");
        let setup = Setup::for_runtime(
            "composer",
            &[(old, archive(old)), (newest, archive(newest))],
        );
        let service = setup.runtime_service();
        service.install("composer", old, || at(NOW)).unwrap();
        let composer = RuntimeName::new("composer").unwrap();
        let ahead = setup.paths.runtime_dir(&composer, &ver("2.12.0-ck1"));
        fs::create_dir_all(&ahead).unwrap();
        let state = fs::read_dir(setup.paths.state_dir()).unwrap().count();

        let _engine = InstanceLock::try_acquire(&setup.paths).unwrap().unwrap();
        let (version, removed) = service.update_tool("composer", || at(NOW)).unwrap();
        assert_eq!(version.as_str(), newest);
        assert_eq!(
            removed
                .iter()
                .map(|runtime| runtime.version.as_str())
                .collect::<Vec<_>>(),
            [old]
        );
        assert!(is_gone(&setup.paths.runtime_dir(&composer, &ver(old))));
        assert!(setup.paths.runtime_dir(&composer, &ver(newest)).is_dir());
        assert!(ahead.is_dir());
        assert_eq!(
            fs::read_dir(setup.paths.state_dir()).unwrap().count(),
            state
        );
        let (_, removed) = service.update_tool("composer", || at(NOW)).unwrap();
        assert!(removed.is_empty());
        assert!(service.update_tool("nginx", || at(NOW)).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn node_majors_install_side_by_side_and_update_within_themselves() {
        use crate::supervisor::lock::InstanceLock;

        let _spawns = test_support::spawn_guard();
        let (old22, new22, only16) = (
            "22.23.0-20261201-01",
            "22.24.0-20261230-01",
            "16.20.2-20261230-01",
        );
        let setup = Setup::for_runtime(
            "node",
            &[
                (old22, archive(old22)),
                (
                    new22,
                    wrapped_archive("lib/node_modules/corepack/dist/yarn.js", "yarn"),
                ),
                (only16, archive(only16)),
            ],
        );
        let service = setup.runtime_service();
        let _engine = InstanceLock::try_acquire(&setup.paths).unwrap().unwrap();
        service.install("node", old22, || at(NOW)).unwrap();
        let requests = setup.requests();
        let refused = service.install("node", new22, || at(NOW)).unwrap_err();
        assert!(
            refused.to_string().contains(&format!(
                "node {old22} is already installed; update it instead"
            )),
            "{refused}"
        );
        assert_eq!(setup.requests(), requests);
        service.install("node", only16, || at(NOW)).unwrap();

        let refused = service.install_newest("node", || at(NOW)).unwrap_err();
        assert!(refused.to_string().contains("needs a version"), "{refused}");
        assert!(service.update_tool("node", || at(NOW)).is_err());
        assert!(service.update_line("node", "18", || at(NOW)).is_err());

        // Links as `corepack enable` writes them.
        #[cfg(target_os = "linux")]
        let (bin, yarn) = {
            use std::os::unix::fs::symlink;

            let node = RuntimeName::new("node").unwrap();
            let bin = setup.paths.node_prefix_dir("22").join("bin");
            fs::create_dir_all(&bin).unwrap();
            let dist = |version: &str, file: &str| {
                let path = setup
                    .paths
                    .runtime_dir(&node, &ver(version))
                    .join("lib/node_modules/corepack/dist")
                    .join(file);
                std::path::Path::new("../../..").join(path.strip_prefix(&setup.paths.data).unwrap())
            };
            symlink(dist(old22, "yarn.js"), bin.join("yarn")).unwrap();
            symlink(dist(old22, "pnpm.js"), bin.join("pnpm")).unwrap();
            symlink("/usr/bin/env", bin.join("other")).unwrap();
            (bin, dist(new22, "yarn.js"))
        };

        let (version, removed) = service.update_line("node", "22", || at(NOW)).unwrap();
        assert_eq!(version.as_str(), new22);
        #[cfg(target_os = "linux")]
        {
            assert_eq!(fs::read_link(bin.join("yarn")).unwrap(), yarn);
            assert_eq!(fs::read_to_string(bin.join("yarn")).unwrap(), "yarn");
            assert!(fs::symlink_metadata(bin.join("pnpm")).is_err());
            assert_eq!(
                fs::read_link(bin.join("other")).unwrap(),
                std::path::Path::new("/usr/bin/env")
            );
        }
        assert_eq!(
            removed
                .iter()
                .map(|runtime| runtime.version.as_str())
                .collect::<Vec<_>>(),
            [old22]
        );
        let node = RuntimeName::new("node").unwrap();
        assert!(is_gone(&setup.paths.runtime_dir(&node, &ver(old22))));
        for kept in [new22, only16] {
            assert!(
                setup.paths.runtime_dir(&node, &ver(kept)).is_dir(),
                "{kept}"
            );
        }
        let (version, removed) = service.update_line("node", "22", || at(NOW)).unwrap();
        assert_eq!(version.as_str(), new22);
        assert!(removed.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn php_maintenance_refuses_a_busy_supervisor_or_a_leftover_service_record() {
        use crate::runtime::{select as select_php, uninstall as uninstall_php};
        use crate::service::ServiceId;
        use crate::supervisor::lock::InstanceLock;

        let _spawns = test_support::spawn_guard();
        let setup = Setup::new(&[("8.5.12-ck1", archive("old"))]);
        let service = setup.runtime_service();
        let lock = InstanceLock::try_acquire(&setup.paths).unwrap().unwrap();
        let result = service.install("php", "8.5.12-ck1", || at(NOW));
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("engine is running, so nothing was changed")
        );
        assert_eq!(setup.requests(), 0);
        drop(lock);

        service.install("php", "8.5.12-ck1", || at(NOW)).unwrap();
        fs::write(
            setup.paths.record_file(&ServiceId::new("php-8-5").unwrap()),
            b"unreconciled record",
        )
        .unwrap();
        for result in [
            select_php(&setup.paths, "php", "8.5.12-ck1"),
            uninstall_php(&setup.paths, "php", "8.5.12-ck1"),
        ] {
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("still has a service record")
            );
        }
        assert_eq!(service.installed().unwrap(), installed_php(&["8.5.12-ck1"]));
    }

    fn installed_php(versions: &[&str]) -> Vec<InstalledRuntime> {
        versions
            .iter()
            .map(|version| InstalledRuntime {
                name: php(),
                version: ver(version),
            })
            .collect()
    }

    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn name_of(path: &Path) -> String {
        path.file_name().unwrap().to_str().unwrap().to_owned()
    }

    fn is_gone(path: &Path) -> bool {
        fs::symlink_metadata(path).is_err()
    }

    #[test]
    fn an_install_lands_in_its_version_folder_and_a_second_one_fetches_nothing() {
        let setup = Setup::new(&[("8.4.3", archive("php 8.4.3"))]);
        let dir = setup.paths.runtime_dir(&php(), &ver("8.4.3"));

        assert_eq!(
            setup.install("8.4.3").unwrap(),
            InstallOutcome::Installed(dir.clone())
        );
        assert_eq!(
            fs::read(dir.join("bin").join("tool")).unwrap(),
            b"php 8.4.3"
        );
        assert_eq!(setup.requests(), 1);
        assert_eq!(
            names_in(&setup.paths.downloads_dir()),
            [setup.lock_name("8.4.3")]
        );
        assert!(names_in(&setup.paths.staging_dir()).is_empty());

        assert_eq!(
            setup.install("8.4.3").unwrap(),
            InstallOutcome::AlreadyPresent(dir)
        );
        assert_eq!(setup.requests(), 1);

        assert_eq!(installed(&setup.paths).unwrap(), installed_php(&["8.4.3"]));

        // A linked name folder is never followed.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(
                setup.paths.runtime_versions_dir(&php()),
                setup.paths.runtimes_dir().join("node"),
            )
            .unwrap();
            assert_eq!(installed(&setup.paths).unwrap(), installed_php(&["8.4.3"]));
            let node = RuntimeName::new("node").unwrap();
            assert!(matches!(
                installed_path(&setup.paths, &node, &ver("8.4.3")),
                Err(Error::NotPrivate { .. })
            ));
        }
    }

    #[test]
    fn two_installs_at_once_fetch_once() {
        for _ in 0..10 {
            let setup = Setup::new(&[("8.4.3", archive("php 8.4.3"))]);
            let barrier = Barrier::new(2);
            let race = || {
                barrier.wait();
                setup.install("8.4.3")
            };
            let outcomes = thread::scope(|scope| {
                let first = scope.spawn(race);
                let second = scope.spawn(race);
                [first.join().unwrap(), second.join().unwrap()]
            });

            let installs = outcomes
                .iter()
                .filter(|outcome| matches!(outcome, Ok(InstallOutcome::Installed(_))))
                .count();
            assert_eq!(installs, 1, "{outcomes:?}");
            assert!(
                outcomes.iter().all(|outcome| matches!(
                    outcome,
                    Ok(InstallOutcome::Installed(_) | InstallOutcome::AlreadyPresent(_))
                        | Err(Error::RuntimeBusy { .. })
                )),
                "{outcomes:?}"
            );
            assert_eq!(setup.requests(), 1, "{outcomes:?}");
            assert_eq!(installed(&setup.paths).unwrap(), installed_php(&["8.4.3"]));
        }
    }

    #[test]
    fn an_official_wrapper_folder_unpacks_as_the_root() {
        // The MySQL shape: one wrapper folder, flattened.
        let mysql = RuntimeName::new("mysql").unwrap();
        let setup = Setup::for_runtime(
            "mysql",
            &[(
                "8.4.13.1-ck1",
                wrapped_archive("mysql-8.4.13.1-linux-glibc2.28-x86_64/bin/mysqld", "server"),
            )],
        );
        let dir = setup.paths.runtime_dir(&mysql, &ver("8.4.13.1-ck1"));
        assert_eq!(
            setup.install_as("mysql", "8.4.13.1-ck1").unwrap(),
            InstallOutcome::Installed(dir.clone())
        );
        assert_eq!(fs::read(dir.join("bin").join("mysqld")).unwrap(), b"server");
        assert!(
            fs::symlink_metadata(dir.join("mysql-8.4.13.1-linux-glibc2.28-x86_64")).is_err(),
            "the wrapper folder must be gone"
        );
    }

    /// The link passes extraction but not after the flatten.
    #[cfg(unix)]
    #[test]
    fn a_link_that_leaves_the_version_folder_after_the_flatten_fails_the_install() {
        let mut builder = Builder::new(GzEncoder::new(Vec::new(), Compression::default()));
        let mut file = Header::new_ustar();
        file.set_entry_type(EntryType::Regular);
        file.set_mode(0o755);
        file.set_size(6);
        builder
            .append_data(&mut file, "mysql-8.4.13.1/bin/mysqld", &b"server"[..])
            .unwrap();
        let mut link = Header::new_ustar();
        link.set_entry_type(EntryType::Symlink);
        link.set_mode(0o777);
        link.set_size(0);
        builder
            .append_link(&mut link, "mysql-8.4.13.1/escape", "../outside")
            .unwrap();
        let bytes = builder.into_inner().unwrap().finish().unwrap();

        let mysql = RuntimeName::new("mysql").unwrap();
        let setup = Setup::for_runtime("mysql", &[("8.4.13.1-ck1", bytes)]);
        let error = setup
            .install_as("mysql", "8.4.13.1-ck1")
            .unwrap_err()
            .to_string();
        assert!(error.contains("leads out of the version folder"), "{error}");
        assert!(names_in(&setup.paths.staging_dir()).is_empty());
        assert!(is_gone(
            &setup.paths.runtime_dir(&mysql, &ver("8.4.13.1-ck1"))
        ));
    }

    #[test]
    fn a_single_folder_the_runtime_is_not_named_after_stays() {
        // `bin/` is content, not a wrapper.
        let setup = Setup::new(&[("8.4.3", archive("php 8.4.3"))]);
        let dir = setup.paths.runtime_dir(&php(), &ver("8.4.3"));
        assert_eq!(
            setup.install("8.4.3").unwrap(),
            InstallOutcome::Installed(dir.clone())
        );
        assert_eq!(
            fs::read(dir.join("bin").join("tool")).unwrap(),
            b"php 8.4.3"
        );
    }

    #[test]
    fn an_install_removes_its_own_leftovers_and_keeps_a_sibling_versions() {
        let setup = Setup::new(&[("8.4.3", archive("php 8.4.3"))]);
        let paths = &setup.paths;
        // Only an exact match may remove.
        let leave = |version: &str| {
            let part = paths.new_part_file(&php(), &ver(version));
            fs::write(&part, b"partial").unwrap();
            let staging = paths.new_staging_dir(&php(), &ver(version));
            fs::create_dir_all(staging.join("bin")).unwrap();
            fs::write(staging.join("bin").join("tool"), b"half").unwrap();
            (part, staging)
        };
        let (stale_part, stale_staging) = leave("8.4.3");
        let (kept_part, kept_staging) = leave("8.4");

        setup.install("8.4.3").unwrap();
        assert!(is_gone(&stale_part), "{}", stale_part.display());
        assert!(is_gone(&stale_staging), "{}", stale_staging.display());
        let mut downloads = vec![setup.lock_name("8.4.3"), name_of(&kept_part)];
        downloads.sort();
        assert_eq!(names_in(&paths.downloads_dir()), downloads);
        assert_eq!(names_in(&paths.staging_dir()), [name_of(&kept_staging)]);
        assert_eq!(
            fs::read(kept_staging.join("bin").join("tool")).unwrap(),
            b"half"
        );
    }

    #[test]
    fn an_uninstall_removes_one_version_and_leaves_its_sibling() {
        // A forked child would keep the lock after the drop.
        let _spawns = test_support::spawn_guard();
        let setup = Setup::new(&[
            ("8.4.3", archive("php 8.4.3")),
            ("8.4.2", archive("php 8.4.2")),
        ]);
        let paths = &setup.paths;
        for version in ["8.4.3", "8.4.2"] {
            setup.install(version).unwrap();
        }

        setup.uninstall("8.4.3").unwrap();
        assert!(is_gone(&paths.runtime_dir(&php(), &ver("8.4.3"))));
        assert_eq!(
            fs::read(
                paths
                    .runtime_dir(&php(), &ver("8.4.2"))
                    .join("bin")
                    .join("tool")
            )
            .unwrap(),
            b"php 8.4.2"
        );
        assert!(names_in(&paths.staging_dir()).is_empty());
        assert_eq!(installed(paths).unwrap(), installed_php(&["8.4.2"]));

        let result = setup.uninstall("8.4.3");
        assert!(
            matches!(result, Err(Error::NotInstalled { .. })),
            "{result:?}"
        );

        setup.uninstall("8.4.2").unwrap();
        assert!(is_gone(&paths.runtime_versions_dir(&php())));
        assert_eq!(names_in(&paths.runtimes_dir()), [".staging"]);
        assert!(names_in(&paths.staging_dir()).is_empty());
        assert!(installed(paths).unwrap().is_empty());
    }

    #[test]
    fn a_failed_install_leaves_nothing_behind() {
        // A version already installed needs no catalog.
        let expired = Setup::new(&[
            ("8.4.3", archive("php 8.4.3")),
            ("8.4.2", archive("php 8.4.2")),
        ]);
        expired.install("8.4.2").unwrap();
        let catalog = cached(&expired.paths, &expired.trust).unwrap().unwrap();
        let at_expiry = |version: &str| {
            install(
                &expired.paths,
                &catalog,
                &expired.transport,
                &php(),
                &ver(version),
                at(EXPIRES),
            )
        };
        let result = at_expiry("8.4.3");
        assert!(
            matches!(result, Err(Error::CatalogExpired { expires: EXPIRES })),
            "{result:?}"
        );
        assert_eq!(expired.requests(), 1);
        assert_eq!(
            names_in(&expired.paths.downloads_dir()),
            [expired.lock_name("8.4.2")]
        );
        assert!(is_gone(&expired.paths.runtime_dir(&php(), &ver("8.4.3"))));
        assert_eq!(
            at_expiry("8.4.2").unwrap(),
            InstallOutcome::AlreadyPresent(expired.paths.runtime_dir(&php(), &ver("8.4.2")))
        );
        assert_eq!(expired.requests(), 1);

        let corrupt = Setup::new(&[("8.4.3", b"not a tar.gz".to_vec())]);
        let result = corrupt.install("8.4.3");
        assert!(
            matches!(result, Err(Error::ArchiveRefused { .. })),
            "{result:?}"
        );
        assert_eq!(corrupt.requests(), 1);
        assert_eq!(
            names_in(&corrupt.paths.downloads_dir()),
            [corrupt.lock_name("8.4.3")]
        );
        assert!(names_in(&corrupt.paths.staging_dir()).is_empty());
        assert!(is_gone(&corrupt.paths.runtime_versions_dir(&php())));
        assert!(installed(&corrupt.paths).unwrap().is_empty());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            let loose = Setup::new(&[("8.4.3", archive("php 8.4.3"))]);
            let versions = loose.paths.runtime_versions_dir(&php());
            fs::create_dir(&versions).unwrap();
            fs::set_permissions(&versions, fs::Permissions::from_mode(0o755)).unwrap();
            let result = loose.install("8.4.3");
            assert!(
                matches!(result, Err(Error::NotPrivate { .. })),
                "{result:?}"
            );
            assert!(names_in(&loose.paths.staging_dir()).is_empty());
            assert!(names_in(&versions).is_empty());
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_rename_waits_while_a_file_inside_is_open() {
        use std::sync::mpsc;

        let root = TempDir::new("rename");
        let from = root.path().join("from");
        let to = root.path().join("to");
        fs::create_dir(&from).unwrap();
        let held = from.join("held");
        fs::write(&held, b"x").unwrap();

        // Held 300 ms, inside the 10 x 100 ms retry budget.
        let (opened, wait) = mpsc::channel();
        let holder = thread::spawn(move || {
            let file = fs::File::open(&held).unwrap();
            opened.send(()).unwrap();
            thread::sleep(Duration::from_millis(300));
            drop(file);
        });
        wait.recv().unwrap();
        super::windows::rename_dir(&from, &to).unwrap();
        holder.join().unwrap();
        assert_eq!(fs::read(to.join("held")).unwrap(), b"x");
    }
}
