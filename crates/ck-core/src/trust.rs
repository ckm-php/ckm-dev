//! The trust stores (D30): the CA goes into the system store and browser NSS databases only
//! on an explicit sync, and only after its `.test`-only profile is proved. A sandbox store is
//! never opened in place: its own `pkcs11.txt` could load code into an unconfined `certutil`.

#[cfg(target_os = "linux")]
use std::{
    cell::Cell,
    ffi::OsString,
    io::{Read, Write as _},
    os::fd::AsRawFd as _,
    os::unix::fs::{
        DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _,
    },
    path::Component,
    process::{Output, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};
use std::{fs, io, path::Path, path::PathBuf, process::Command};

use serde::Serialize;

#[cfg(target_os = "linux")]
use crate::error::escape_untrusted;
use crate::error::{Error, Result};
use crate::paths::Paths;
#[cfg(target_os = "linux")]
use crate::proc_run::{self, Stopped};

/// The one file name CK Dev owns in the system's local certificate folder.
pub const INSTALLED_NAME: &str = "ck-dev-ca.crt";

/// Same as `ck-certs`' common name; `ck-core` cannot depend on `ck-certs`.
pub const CA_NICKNAME: &str = "CK Dev Local CA";

/// Debian and Ubuntu's local certificate folder, merged into the system
/// bundle by `update-ca-certificates`.
#[cfg(target_os = "linux")]
pub const SYSTEM_CA_DIR: &str = "/usr/local/share/ca-certificates";

/// Where the installed CA lives.
#[cfg(target_os = "linux")]
pub fn installed_path() -> PathBuf {
    Path::new(SYSTEM_CA_DIR).join(INSTALLED_NAME)
}

/// One store's verdict about this profile's CA.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreStatus {
    /// The store holds exactly this profile's CA.
    Current,
    /// Our name, other bytes.
    NeedsSync,
    /// Nothing under our name.
    NotInstalled,
    /// The store cannot be read; the panel must not claim trust.
    Unknown,
}

impl StoreStatus {
    /// The `--json` and panel spelling: `current`, `needs_sync`,
    /// `not_installed` or `unknown`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::NeedsSync => "needs_sync",
            Self::NotInstalled => "not_installed",
            Self::Unknown => "unknown",
        }
    }
}

/// One browser NSS database and its verdict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BrowserStore {
    /// `browsers` for `~/.pki/nssdb`, `snap:brave`, `flatpak:org.mozilla…`.
    pub label: String,
    pub status: StoreStatus,
}

/// The Firefox half: every profile that holds a certificate database, how
/// many already trust this CA, and how many could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct FirefoxStores {
    pub profiles: usize,
    pub trusted: usize,
    pub unreadable: usize,
}

impl FirefoxStores {
    /// The one verdict for the UI, from the counts.
    pub fn status(&self) -> StoreStatus {
        if self.profiles == 0 {
            return StoreStatus::NotInstalled;
        }
        if self.unreadable > 0 && self.trusted == 0 {
            return StoreStatus::Unknown;
        }
        if self.trusted == self.profiles {
            StoreStatus::Current
        } else if self.trusted == 0 {
            StoreStatus::NotInstalled
        } else {
            StoreStatus::NeedsSync
        }
    }
}

/// Every store a browser or tool reads, each read without elevation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TrustStores {
    pub system: StoreStatus,
    /// The browser NSS databases on this machine, the user's own first.
    pub nss: Vec<BrowserStore>,
    pub firefox_profiles: FirefoxStores,
}

impl TrustStores {
    /// One verdict over every store that exists: all current is `Current`; a partial trust is
    /// `NeedsSync`; none is `NotInstalled`; otherwise `Unknown`.
    pub fn overall(&self) -> StoreStatus {
        let mut statuses = vec![self.system];
        statuses.extend(self.nss.iter().map(|store| store.status));
        if self.firefox_profiles.profiles > 0 {
            statuses.push(self.firefox_profiles.status());
        }
        if statuses
            .iter()
            .all(|status| *status == StoreStatus::Current)
        {
            return StoreStatus::Current;
        }
        if statuses
            .iter()
            .all(|status| *status == StoreStatus::NotInstalled)
        {
            return StoreStatus::NotInstalled;
        }
        if statuses
            .iter()
            .any(|status| matches!(status, StoreStatus::Current | StoreStatus::NeedsSync))
        {
            return StoreStatus::NeedsSync;
        }
        StoreStatus::Unknown
    }
}

/// One store that a user-level sync or removal could not change, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StoreFailure {
    /// The store's label: `browsers`, `snap:brave`, `firefox (<profile>)`…
    pub store: String,
    pub reason: String,
}

/// What the user-level halves of a sync (or a removal) did. Each store is
/// best-effort: one that fails is in `failed`, and the rest still ran.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserStores {
    /// Browser NSS databases that took (or gave back) the CA.
    pub browser_databases: usize,
    /// Firefox profiles imported into (or cleared).
    pub firefox_profiles: usize,
    /// The stores that could not be changed, each with its reason.
    pub failed: Vec<StoreFailure>,
}

/// One browser home and its NSS databases: `.pki/nssdb` and the XDG `<data>/pki/nssdb`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserHome {
    /// `browsers`, `snap:<app>` or `flatpak:<id>`.
    pub label: String,
    /// The home that browser sees as `$HOME`.
    pub home: PathBuf,
    /// The folder that browser sees as `$XDG_DATA_HOME`: `.local/share` in
    /// the user's and a snap's home, `data` in a flatpak's.
    pub data: PathBuf,
    /// The folder the app may write; `None` for the user's own home. Sandbox stores are only
    /// worked on as a private copy.
    pub sandbox: Option<PathBuf>,
}

impl BrowserHome {
    /// `<home>/.pki/nssdb`.
    pub fn legacy_nss_db(&self) -> PathBuf {
        self.home.join(".pki").join("nssdb")
    }

    /// `<data>/pki/nssdb`.
    pub fn xdg_nss_db(&self) -> PathBuf {
        self.data.join("pki").join("nssdb")
    }

    /// Each existing NSS folder, else the one a sync creates. An `lstat` check, so a planted
    /// link counts.
    pub fn nss_dbs(&self) -> Vec<PathBuf> {
        let found: Vec<PathBuf> = [self.xdg_nss_db(), self.legacy_nss_db()]
            .into_iter()
            .filter(|dir| fs::symlink_metadata(dir).is_ok())
            .collect();
        if !found.is_empty() {
            return found;
        }
        if self.sandbox.is_some() {
            vec![self.xdg_nss_db()]
        } else {
            vec![self.legacy_nss_db()]
        }
    }
}

/// The Chromium-family snap and flatpak names whose sandbox home holds the
/// NSS store the browser reads.
fn is_browser(name: &str) -> bool {
    matches!(
        name,
        "brave"
            | "brave-browser"
            | "chromium"
            | "chromium-browser"
            | "google-chrome"
            | "microsoft-edge"
            | "opera"
            | "vivaldi"
            | "com.brave.Browser"
            | "com.google.Chrome"
            | "com.microsoft.Edge"
            | "org.chromium.Chromium"
            | "com.opera.Opera"
            | "com.vivaldi.Vivaldi"
    )
}

/// The user's own home, the first store of every walk.
#[cfg(target_os = "linux")]
fn own_home(home: &Path) -> BrowserHome {
    BrowserHome {
        label: "browsers".to_owned(),
        home: home.to_path_buf(),
        data: home.join(".local").join("share"),
        sandbox: None,
    }
}

/// The user's home plus the sandbox home of each known snap or flatpak Chromium browser.
/// Other apps are left alone, whatever their home holds.
#[cfg(target_os = "linux")]
pub fn browser_homes(home: &Path) -> Result<Vec<BrowserHome>> {
    let mut homes = vec![own_home(home)];
    for (parent, prefix) in [("snap", "snap"), (".var/app", "flatpak")] {
        for app in app_dirs(&home.join(parent))? {
            let name = app
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            if !is_browser(&name) {
                continue;
            }
            let Some(app_home) = sandbox_home(&app, prefix == "snap") else {
                continue;
            };
            let data = if prefix == "snap" {
                app_home.join(".local").join("share")
            } else {
                app_home.join("data")
            };
            homes.push(BrowserHome {
                label: format!("{prefix}:{name}"),
                sandbox: Some(app_home.clone()),
                home: app_home,
                data,
            });
        }
    }
    Ok(homes)
}

/// A snap or flatpak app's `$HOME`, resolved, if it is a real folder this user owns. Each use
/// rechecks the folders below it.
#[cfg(target_os = "linux")]
fn sandbox_home(app: &Path, snap: bool) -> Option<PathBuf> {
    let app = fs::canonicalize(app).ok()?;
    let home = if snap {
        let current = fs::canonicalize(app.join("current")).ok()?;
        if current == app || !current.starts_with(&app) {
            return None;
        }
        current
    } else {
        app
    };
    let meta = fs::symlink_metadata(&home).ok()?;
    not_own(&meta, ck_sys::unix::effective_uid(), true)
        .is_none()
        .then_some(home)
}

fn app_dirs(dir: &Path) -> Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(Error::io("list", dir, e)),
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| Error::io("list", dir, e))?;
        let file_type = entry
            .file_type()
            .map_err(|e| Error::io("inspect", entry.path(), e))?;
        if file_type.is_dir() {
            found.push(entry.path());
        }
    }
    found.sort();
    Ok(found)
}

/// Every store, read without elevation.
#[cfg(target_os = "linux")]
pub fn status(paths: &Paths) -> Result<TrustStores> {
    status_with(&Certutil::system(), paths)
}

#[cfg(target_os = "linux")]
fn status_with(runner: &dyn Runner, paths: &Paths) -> Result<TrustStores> {
    status_within(runner, paths, SANDBOX_BUDGET)
}

#[cfg(target_os = "linux")]
fn status_within(runner: &dyn Runner, paths: &Paths, budget: Duration) -> Result<TrustStores> {
    let ca = paths.ca_cert_file();
    let scratch = scratch_root(paths);
    let mut pass = Pass::new(runner, budget);
    let nss = nss_stores(&browser_homes(&paths.home)?)
        .iter()
        .map(|store| BrowserStore {
            label: store.label.clone(),
            status: pass.status(store, &scratch, &ca),
        })
        .collect();
    Ok(TrustStores {
        system: system_status(paths),
        nss,
        firefox_profiles: firefox_status(&mut pass, &scratch, &paths.home, &ca),
    })
}

/// Whether the system store holds this profile's CA. Site setup asks only this, so an
/// unreadable browser store never forces a prompt.
#[cfg(target_os = "linux")]
pub fn system_status(paths: &Paths) -> StoreStatus {
    let Ok(installed) = fs::read(installed_path()) else {
        return StoreStatus::NotInstalled;
    };
    match fs::read(paths.ca_cert_file()) {
        Ok(ours) if ours == installed => StoreStatus::Current,
        _ => StoreStatus::NeedsSync,
    }
}

/// Installs the CA as root. It takes the bytes already validated and never re-opens a path,
/// so the source cannot change between check and write.
#[cfg(target_os = "linux")]
pub fn install(bytes: &[u8]) -> Result<()> {
    install_file(&installed_path(), bytes)?;
    refresh_bundle()
}

/// Writes through a new, randomly named temporary file, so nothing planted is written through.
#[cfg(target_os = "linux")]
fn install_file(installed: &Path, bytes: &[u8]) -> Result<()> {
    let (dir, name) = installed
        .parent()
        .zip(installed.file_name())
        .ok_or_else(|| Error::Internal(format!("{} is not a file", installed.display())))?;
    let tmp = dir.join(format!(
        ".{}.ck-new.{}",
        name.to_string_lossy(),
        crate::hosts::random_suffix()?
    ));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|e| Error::io("create", &tmp, e))?;
    file.write_all(bytes)
        .and_then(|()| file.set_permissions(fs::Permissions::from_mode(0o644)))
        .and_then(|()| file.sync_all())
        .map_err(|e| Error::io("write", &tmp, e))
        .and_then(|()| fs::rename(&tmp, installed).map_err(|e| Error::io("install", installed, e)))
        .inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })
}

/// Where `update-ca-certificates` keeps the per-certificate links it makes.
#[cfg(target_os = "linux")]
pub const SYSTEM_LINKS_DIR: &str = "/etc/ssl/certs";

/// Removes `update-ca-certificates`' links to our file, which the bundle refresh leaves
/// dangling. Only symlinks that point at our file or at its name link are touched.
#[cfg(target_os = "linux")]
fn remove_links(dir: &Path, installed: &Path) -> Result<()> {
    let name_link = installed
        .file_name()
        .map(|name| dir.join(Path::new(name).with_extension("pem")));
    let resolve = |target: PathBuf| {
        if target.is_absolute() {
            target
        } else {
            dir.join(target)
        }
    };
    // Decided before any link goes: folder order is unspecified.
    let name_link_ours =
        name_link
            .as_ref()
            .is_some_and(|name_link| match fs::symlink_metadata(name_link) {
                Err(e) => e.kind() == io::ErrorKind::NotFound,
                Ok(_) => fs::read_link(name_link).is_ok_and(|target| resolve(target) == installed),
            });
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(Error::io("list", dir, e)),
    };
    for entry in entries {
        let entry = entry.map_err(|e| Error::io("list", dir, e))?;
        let path = entry.path();
        let Ok(target) = fs::read_link(&path) else {
            continue;
        };
        let target = resolve(target);
        let via_name_link = name_link_ours && name_link.as_ref() == Some(&target);
        if target == installed || via_name_link {
            fs::remove_file(&path).map_err(|e| Error::io("remove", &path, e))?;
        }
    }
    Ok(())
}

/// Removes the installed CA (by name, even a foreign file there) and its links, and refreshes
/// the bundle. Runs as root.
#[cfg(target_os = "linux")]
pub fn remove() -> Result<()> {
    remove_in(
        Path::new(SYSTEM_LINKS_DIR),
        &installed_path(),
        refresh_bundle,
    )
}

/// The bundle is refreshed even after a failure, so it never keeps a removed CA.
#[cfg(target_os = "linux")]
fn remove_in(dir: &Path, installed: &Path, refresh: impl FnOnce() -> Result<()>) -> Result<()> {
    let links = remove_links(dir, installed);
    let file = match fs::remove_file(installed) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(Error::io("remove", installed, e)),
        _ => Ok(()),
    };
    let refreshed = refresh();
    links.and(file).and(refreshed)
}

/// Run by absolute path only, so `PATH` never picks what root runs.
#[cfg(target_os = "linux")]
fn refresh_bundle() -> Result<()> {
    let tools = [
        "/usr/sbin/update-ca-certificates",
        "/sbin/update-ca-certificates",
    ];
    for tool in tools {
        match Command::new(tool).status() {
            Ok(status) if status.success() => return Ok(()),
            Ok(status) => {
                return Err(Error::Internal(format!(
                    "update-ca-certificates did not finish (exit {}); \
                     run it by hand to complete the change",
                    status.code().unwrap_or(-1),
                )));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(Error::os("run update-ca-certificates", e)),
        }
    }
    Err(Error::Internal(
        "update-ca-certificates cannot be found (looked in /usr/sbin and /sbin); \
         only Debian and Ubuntu are supported so far (D26)"
            .to_owned(),
    ))
}

/// The trust flags a Chromium-family browser store gets: a CA for TLS.
#[cfg(target_os = "linux")]
const BROWSER_TRUST: &str = "C,,";

/// The trust flags a Firefox profile gets, as `mkcert` sets them.
#[cfg(target_os = "linux")]
const FIREFOX_TRUST: &str = "CT,C,C";

/// Bounds one cleanup of certificates under our nickname.
#[cfg(target_os = "linux")]
const MAX_DUPLICATES: usize = 16;

/// Time limit for one `certutil` run: a hostile `cert9.db` could hang it forever.
#[cfg(target_os = "linux")]
const CERTUTIL_TIMEOUT: Duration = Duration::from_secs(10);

#[cfg(target_os = "linux")]
const CERTUTIL_POLL: Duration = Duration::from_millis(10);

/// The rest is read and dropped, so the tool never blocks on a full pipe.
#[cfg(target_os = "linux")]
const MAX_OUTPUT: usize = 4 * 1024 * 1024;

/// Where `libnss3-tools`, or a local build, puts `certutil`.
#[cfg(target_os = "linux")]
const CERTUTIL_PATHS: [&str; 2] = ["/usr/bin/certutil", "/usr/local/bin/certutil"];

/// The largest sandbox database file copied; a real one is a few hundred KiB.
#[cfg(target_os = "linux")]
const MAX_DB_BYTES: u64 = 64 * 1024 * 1024;

/// The most profiles read from one Firefox root, and entries listed to find them.
#[cfg(target_os = "linux")]
const MAX_PROFILES: usize = 32;
#[cfg(target_os = "linux")]
const MAX_ROOT_ENTRIES: usize = 1024;

/// Files of an unfinished SQLite write; a copy taken while one exists is wrong.
#[cfg(target_os = "linux")]
const UNFINISHED: [&str; 4] = [
    "cert9.db-journal",
    "key4.db-journal",
    "cert9.db-wal",
    "key4.db-wal",
];

/// The age after which a private copy is stale whoever made it.
#[cfg(target_os = "linux")]
const STALE_SCRATCH: Duration = Duration::from_secs(60 * 60);

/// Time budget for the sandbox stores of one operation; the user's own stores always run.
#[cfg(target_os = "linux")]
const SANDBOX_BUDGET: Duration = Duration::from_secs(30);

/// One sandbox home's share of the budget, so one hostile app cannot starve the others.
#[cfg(target_os = "linux")]
const SANDBOX_HOME_SHARE: Duration = Duration::from_secs(10);

/// Time limit for the open-files scan before a write-back fails closed.
#[cfg(target_os = "linux")]
const HELD_OPEN_LIMIT: Duration = Duration::from_secs(2);

/// Holds the private copies of sandbox stores, each 0700.
#[cfg(target_os = "linux")]
const SCRATCH_DIR: &str = "trust-scratch";

#[cfg(target_os = "linux")]
fn scratch_root(paths: &Paths) -> PathBuf {
    paths.data.join(SCRATCH_DIR)
}

/// Runs one `certutil` command on one database folder; tests use a fake.
#[cfg(target_os = "linux")]
trait Runner {
    /// `certutil -d sql:<db> <args> [file]`. `Ok(None)` when `certutil` is not installed.
    fn run(&self, db: &Path, args: &[&str], file: Option<&Path>) -> Result<Option<Output>>;

    /// [`Runner::run`] that also stops at `until`.
    fn run_until(
        &self,
        db: &Path,
        args: &[&str],
        file: Option<&Path>,
        until: Option<Instant>,
    ) -> Result<Option<Output>> {
        let _ = until;
        self.run(db, args, file)
    }
}

/// The real tool, run by absolute path with an empty environment and a time limit. A
/// missing `certutil` is "skipped", not a failure.
#[cfg(target_os = "linux")]
struct Certutil {
    /// `None` when no `certutil` was found.
    program: Option<PathBuf>,
    timeout: Duration,
}

#[cfg(target_os = "linux")]
impl Certutil {
    /// Never from `PATH`, where a user-writable file could run as the tool.
    fn system() -> Self {
        Self::first_of(&CERTUTIL_PATHS.map(Path::new))
    }

    fn first_of(candidates: &[&Path]) -> Self {
        Self {
            program: candidates
                .iter()
                .find(|candidate| candidate.is_file())
                .map(|candidate| candidate.to_path_buf()),
            timeout: CERTUTIL_TIMEOUT,
        }
    }
}

#[cfg(target_os = "linux")]
impl Runner for Certutil {
    fn run(&self, db: &Path, args: &[&str], file: Option<&Path>) -> Result<Option<Output>> {
        self.run_until(db, args, file, None)
    }

    fn run_until(
        &self,
        db: &Path,
        args: &[&str],
        file: Option<&Path>,
        until: Option<Instant>,
    ) -> Result<Option<Output>> {
        let Some(program) = &self.program else {
            return Ok(None);
        };
        let mut deadline = Instant::now() + self.timeout;
        if let Some(until) = until {
            deadline = deadline.min(until);
        }
        let mut database = OsString::from("sql:");
        database.push(db);
        let mut command = Command::new(program);
        command
            .env_clear()
            .arg("-d")
            .arg(database)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(file) = file {
            command.arg(file);
        }
        let child = match command.spawn() {
            Ok(child) => child,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(Error::os("run certutil", e)),
        };
        proc_run::wait_bounded(child, deadline, CERTUTIL_POLL, MAX_OUTPUT)
            .map(Some)
            .map_err(|stopped| match stopped {
                Stopped::TimedOut => {
                    Error::Timeout("certutil, which was stopped; CK Dev leaves this store alone")
                }
                Stopped::Wait(e) => Error::os("wait for certutil", e),
                Stopped::Read(e) => Error::os("read from certutil", e),
            })
    }
}

/// The first output line can quote a sandbox-chosen path; it is escaped before any output.
#[cfg(target_os = "linux")]
fn certutil_failed(what: &str, db: &Path, output: &Output) -> Error {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let detail = stderr
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("no message");
    Error::Internal(format!(
        "certutil could not {what} the NSS database in {} (exit {}): {detail}",
        db.display(),
        output.status.code().unwrap_or(-1),
    ))
}

/// What a database's `certutil -L` table says about our nickname.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Listing {
    /// No row for our nickname.
    Absent,
    /// No `C` in SSL trust, as a `cert9.db` without its matching `key4.db` lists.
    Untrusted,
    /// Every row for our nickname is trusted as a TLS CA.
    Trusted,
}

/// Reads our row. The whole list is searched, because `certutil -L -n` fails the same way
/// for a missing nickname and a bad database.
#[cfg(target_os = "linux")]
fn listed(runner: &dyn Runner, db: &Path) -> Result<Option<Listing>> {
    let Some(output) = runner.run(db, &["-L"], None)? else {
        return Ok(None);
    };
    if !output.status.success() {
        return Err(certutil_failed("read", db, &output));
    }
    Ok(Some(listing(&output.stdout)))
}

/// Matches the exact nickname; the SSL trust field must hold `C`.
#[cfg(target_os = "linux")]
fn listing(table: &[u8]) -> Listing {
    let mut found = Listing::Absent;
    for line in String::from_utf8_lossy(table).lines() {
        let Some((nickname, flags)) = line.trim_end().rsplit_once(char::is_whitespace) else {
            continue;
        };
        if nickname.trim_end() != CA_NICKNAME {
            continue;
        }
        let ssl = flags.split(',').next().unwrap_or_default();
        if !ssl.contains('C') {
            return Listing::Untrusted;
        }
        found = Listing::Trusted;
    }
    found
}

/// Call only after [`listed`] found the nickname.
#[cfg(target_os = "linux")]
fn matches(runner: &dyn Runner, db: &Path, ca: &Path) -> Result<Option<bool>> {
    let Some(output) = runner.run(db, &["-L", "-n", CA_NICKNAME, "-a"], None)? else {
        return Ok(None);
    };
    if !output.status.success() {
        return Err(certutil_failed("read", db, &output));
    }
    Ok(Some(same_pem(&output.stdout, ca)))
}

/// One readable database's verdict: `Current` only for this profile's CA
/// trusted as a TLS CA; our name without that trust needs a sync.
#[cfg(target_os = "linux")]
fn verdict(runner: &dyn Runner, db: &Path, ca: &Path) -> StoreStatus {
    match listed(runner, db) {
        Ok(Some(Listing::Trusted)) => {}
        Ok(Some(Listing::Untrusted)) => return StoreStatus::NeedsSync,
        Ok(Some(Listing::Absent)) => return StoreStatus::NotInstalled,
        Ok(None) | Err(_) => return StoreStatus::Unknown,
    }
    match matches(runner, db, ca) {
        Ok(Some(true)) => StoreStatus::Current,
        Ok(Some(false)) => StoreStatus::NeedsSync,
        Ok(None) | Err(_) => StoreStatus::Unknown,
    }
}

/// Deletes every certificate under our nickname; `certutil -D` takes one at a time.
#[cfg(target_os = "linux")]
fn delete_all(runner: &dyn Runner, db: &Path) -> Result<Option<bool>> {
    let mut deleted = false;
    for _ in 0..MAX_DUPLICATES {
        match listed(runner, db)? {
            None => return Ok(None),
            Some(Listing::Absent) => return Ok(Some(deleted)),
            Some(Listing::Untrusted | Listing::Trusted) => {}
        }
        let Some(output) = runner.run(db, &["-D", "-n", CA_NICKNAME], None)? else {
            return Ok(None);
        };
        if !output.status.success() {
            return Err(certutil_failed("remove the CA from", db, &output));
        }
        deleted = true;
    }
    Err(Error::Internal(format!(
        "the NSS database in {} still lists {CA_NICKNAME} after {MAX_DUPLICATES} removals",
        db.display()
    )))
}

/// Imports the CA under our nickname, after clearing any older one.
/// `None` without `certutil`.
#[cfg(target_os = "linux")]
fn import(runner: &dyn Runner, db: &Path, ca: &Path, trust: &str) -> Result<Option<()>> {
    if delete_all(runner, db)?.is_none() {
        return Ok(None);
    }
    let Some(output) = runner.run(db, &["-A", "-t", trust, "-n", CA_NICKNAME, "-i"], Some(ca))?
    else {
        return Ok(None);
    };
    if !output.status.success() {
        let error = certutil_failed("import the CA into", db, &output);
        return Err(Error::Internal(format!(
            "{error}; a browser holding the database open must be closed first"
        )));
    }
    Ok(Some(()))
}

/// Creates `dir` and its missing parents, each 0700; existing folders keep
/// their mode.
#[cfg(target_os = "linux")]
fn create_private_dirs(dir: &Path) -> Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|e| Error::io("create", dir, e))
}

/// `certutil -A` will not create a database itself.
#[cfg(target_os = "linux")]
fn create_db(runner: &dyn Runner, db: &Path) -> Result<Option<()>> {
    let Some(output) = runner.run(db, &["-N", "--empty-password"], None)? else {
        return Ok(None);
    };
    if !output.status.success() {
        return Err(certutil_failed("create", db, &output));
    }
    Ok(Some(()))
}

/// Every PEM block with whitespace removed, so line wrapping does not matter. A stray END is
/// skipped.
fn pem_bodies(text: &str) -> Vec<String> {
    let begin = "-----BEGIN CERTIFICATE-----";
    let end = "-----END CERTIFICATE-----";
    let mut bodies = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(begin) {
        let after = &rest[start..];
        let Some(stop) = after.find(end) else {
            break;
        };
        let stop = stop + end.len();
        bodies.push(
            after[..stop]
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect(),
        );
        rest = &after[stop..];
    }
    bodies
}

/// Compares every block, so a second certificate under our name is not current.
fn same_pem(printed: &[u8], ca: &Path) -> bool {
    let Ok(ours) = fs::read_to_string(ca) else {
        return false;
    };
    let printed = pem_bodies(&String::from_utf8_lossy(printed));
    !printed.is_empty() && printed == pem_bodies(&ours)
}

/// Why `meta` is not a real folder (or, with `dir` false, a regular file)
/// that `uid` owns; `None` when it is.
#[cfg(target_os = "linux")]
fn not_own(meta: &fs::Metadata, uid: u32, dir: bool) -> Option<&'static str> {
    let kind = meta.file_type();
    if kind.is_symlink() {
        return Some("it is a symbolic link");
    }
    if dir && !kind.is_dir() {
        return Some("it is not a folder");
    }
    if !dir && !kind.is_file() {
        return Some("it is not a regular file");
    }
    if meta.uid() != uid {
        return Some("another user owns it");
    }
    None
}

/// A sandbox entry CK Dev will not touch.
#[cfg(target_os = "linux")]
fn refused(path: &Path, reason: &str) -> Error {
    Error::Internal(format!(
        "{} is refused: {reason}; CK Dev leaves this browser store alone",
        path.display()
    ))
}

/// Why `entry` could not be opened without following a link. The reason comes from `lstat`,
/// because `O_NOFOLLOW` reports a link as "not a folder".
#[cfg(target_os = "linux")]
fn open_refused(entry: &Path, shown: &Path, dir: bool, error: io::Error) -> Error {
    match fs::symlink_metadata(entry)
        .ok()
        .and_then(|meta| not_own(&meta, ck_sys::unix::effective_uid(), dir))
    {
        Some(reason) => refused(shown, reason),
        None => Error::io("open", shown, error),
    }
}

/// A sandbox folder held open. It is walked down without following links, each folder owned
/// by this user, and used through `/proc/self/fd`, so a later swap changes nothing.
#[cfg(target_os = "linux")]
#[derive(Debug)]
struct Anchor {
    dir: fs::File,
    /// For messages only: nothing is opened by it.
    path: PathBuf,
}

#[cfg(target_os = "linux")]
impl Anchor {
    /// Walks from the sandbox `root` to `dir`; with `create`, missing folders below the root are
    /// created 0700.
    fn open(root: &Path, dir: &Path, create: bool) -> Result<Option<Self>> {
        let below = dir.strip_prefix(root).map_err(|_| {
            Error::Internal(format!(
                "{} is not inside the sandbox {}",
                dir.display(),
                root.display()
            ))
        })?;
        let Some(mut held) = Self::open_one(root, root)? else {
            return Ok(None);
        };
        let mut path = root.to_path_buf();
        for component in below.components() {
            let Component::Normal(name) = component else {
                return Err(refused(dir, "it is not a plain path inside the sandbox"));
            };
            path.push(name);
            let entry = held.entry(name);
            held = match Self::open_one(&entry, &path)? {
                Some(next) => next,
                None if create => {
                    match fs::DirBuilder::new().mode(0o700).create(&entry) {
                        Ok(()) => {}
                        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                        Err(e) => return Err(Error::io("create", &path, e)),
                    }
                    Self::open_one(&entry, &path)?
                        .ok_or_else(|| refused(&path, "it disappeared as CK Dev created it"))?
                }
                None => return Ok(None),
            };
        }
        Ok(Some(held))
    }

    fn open_one(open: &Path, shown: &Path) -> Result<Option<Self>> {
        let dir = match ck_sys::unix::open_dir_no_follow(open) {
            Ok(dir) => dir,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(open_refused(open, shown, true, e)),
        };
        let meta = dir.metadata().map_err(|e| Error::io("inspect", shown, e))?;
        if let Some(reason) = not_own(&meta, ck_sys::unix::effective_uid(), true) {
            return Err(refused(shown, reason));
        }
        let held = Self {
            dir,
            path: shown.to_path_buf(),
        };
        // Without `/proc` every entry would look missing, so fail hard.
        match fs::metadata(held.fd_path()) {
            Ok(seen) if seen.dev() == meta.dev() && seen.ino() == meta.ino() => Ok(Some(held)),
            _ => Err(Error::Internal(format!(
                "{} cannot be reached through /proc/self/fd (is /proc mounted?); CK Dev \
                 leaves this browser store alone",
                shown.display()
            ))),
        }
    }

    /// The held folder itself, as a path the kernel resolves through the
    /// descriptor.
    fn fd_path(&self) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}", self.dir.as_raw_fd()))
    }

    /// The sandbox controls the last name: open it without following links.
    fn entry(&self, name: impl AsRef<Path>) -> PathBuf {
        self.fd_path().join(name)
    }

    fn shown(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }

    /// Errors if a SQLite journal shows an unfinished write.
    fn no_unfinished_write(&self) -> Result<()> {
        for name in UNFINISHED {
            match fs::symlink_metadata(self.entry(name)) {
                Ok(_) => {
                    return Err(Error::Internal(format!(
                        "{} holds an unfinished database write ({name}); open and close the \
                         browser that uses it, then try again",
                        self.path.display()
                    )));
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(Error::io("inspect", self.shown(name), e)),
            }
        }
        Ok(())
    }

    /// Errors while Firefox holds its record lock on `.parentlock`; the lock is only queried.
    /// The `lock` link is no use, as snap Firefox leaves it behind. Anything unclear refuses.
    fn no_running_firefox(&self) -> Result<()> {
        const PARENT_LOCK: &str = ".parentlock";
        let shown = self.shown(PARENT_LOCK);
        let entry = self.entry(PARENT_LOCK);
        let unchecked = |error: Error| {
            Error::Internal(format!(
                "could not check whether Firefox is open ({error}); close Firefox and try again"
            ))
        };
        let file = match ck_sys::unix::open_no_follow(&entry) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => {
                return Err(match open_refused(&entry, &shown, false, e) {
                    error @ Error::Io { .. } => unchecked(error),
                    refusal => refusal,
                });
            }
        };
        let meta = file
            .metadata()
            .map_err(|e| unchecked(Error::io("inspect", &shown, e)))?;
        if let Some(reason) = not_own(&meta, ck_sys::unix::effective_uid(), false) {
            return Err(refused(&shown, reason));
        }
        match ck_sys::unix::record_lock_holder(&file) {
            Ok(None) => Ok(()),
            Ok(Some(_)) => Err(Error::Internal(
                "Firefox is open — close it and try again".to_owned(),
            )),
            Err(e) => Err(unchecked(Error::io("query the lock on", &shown, e))),
        }
    }

    /// What `name` is now (its own `lstat`), or `None` when it is absent.
    fn snapshot(&self, name: &str) -> Result<Option<Snapshot>> {
        match fs::symlink_metadata(self.entry(name)) {
            Ok(meta) => Ok(Some(Snapshot::of(&meta))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(Error::io("inspect", self.shown(name), e)),
        }
    }

    /// An error unless `name` is exactly what it was when it was copied.
    fn unchanged(&self, name: &str, copied: Option<Snapshot>) -> Result<()> {
        if self.snapshot(name)? == copied {
            return Ok(());
        }
        Err(Error::Internal(format!(
            "{} changed while CK Dev worked on a copy of it; close the browser that uses it \
             and try again",
            self.shown(name).display()
        )))
    }
}

/// Any later write or swap changes one of these fields.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Snapshot {
    dev: u64,
    ino: u64,
    size: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
}

#[cfg(target_os = "linux")]
impl Snapshot {
    fn of(meta: &fs::Metadata) -> Self {
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
            size: meta.size(),
            mtime: (meta.mtime(), meta.mtime_nsec()),
            ctime: (meta.ctime(), meta.ctime_nsec()),
        }
    }
}

/// A fresh 0700 folder for one private copy, removed on drop.
#[cfg(target_os = "linux")]
struct Scratch {
    dir: PathBuf,
}

#[cfg(target_os = "linux")]
impl Scratch {
    fn new(root: &Path) -> Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        crate::layout::ensure_private_dir(root)?;
        Self::sweep(root);
        let dir = root.join(format!(
            "{}.{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        // A folder left by an earlier process with this pid, inside our own 0700 folder.
        if fs::symlink_metadata(&dir).is_ok() {
            fs::remove_dir_all(&dir).map_err(|e| Error::io("remove", &dir, e))?;
        }
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .map_err(|e| Error::io("create", &dir, e))?;
        Ok(Self { dir })
    }

    /// Removes copies left by a crash: dead pids, or older than [`STALE_SCRATCH`].
    fn sweep(root: &Path) {
        let Ok(entries) = fs::read_dir(root) else {
            return;
        };
        let own = std::process::id();
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(pid) = name
                .to_str()
                .and_then(|name| name.split_once('.'))
                .and_then(|(pid, _)| pid.parse::<u32>().ok())
            else {
                continue;
            };
            let stale = entry
                .metadata()
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|modified| modified.elapsed().ok())
                .is_some_and(|age| age > STALE_SCRATCH);
            let gone = pid != own
                && ck_sys::unix::Pid::new(pid)
                    .is_ok_and(|pid| matches!(ck_sys::unix::process_exists(pid), Ok(false)));
            if stale || gone {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Copies `name` without following a link or waiting on a FIFO: only a regular file this
/// user owns, up to [`MAX_DB_BYTES`]. `Ok(None)` when absent.
#[cfg(target_os = "linux")]
fn copy_in(store: &Anchor, to: &Path, name: &str) -> Result<Option<Snapshot>> {
    let shown = store.shown(name);
    let entry = store.entry(name);
    let mut file = match ck_sys::unix::open_no_follow(&entry) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(open_refused(&entry, &shown, false, e)),
    };
    let meta = file
        .metadata()
        .map_err(|e| Error::io("inspect", &shown, e))?;
    if let Some(reason) = not_own(&meta, ck_sys::unix::effective_uid(), false) {
        return Err(refused(&shown, reason));
    }
    let too_large = format!("it is larger than {} MiB", MAX_DB_BYTES >> 20);
    if meta.len() > MAX_DB_BYTES {
        return Err(refused(&shown, &too_large));
    }
    let target = to.join(name);
    let mut copy = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&target)
        .map_err(|e| Error::io("create", &target, e))?;
    let copied = io::copy(&mut (&mut file).take(MAX_DB_BYTES + 1), &mut copy)
        .map_err(|e| Error::io("copy", &shown, e))?;
    if copied > MAX_DB_BYTES {
        return Err(refused(&shown, &too_large));
    }
    Ok(Some(Snapshot::of(&meta)))
}

/// A new file in the held folder, removed on drop unless it was renamed
/// into place.
#[cfg(target_os = "linux")]
struct Staged<'a> {
    store: &'a Anchor,
    name: String,
    placed: bool,
}

#[cfg(target_os = "linux")]
impl<'a> Staged<'a> {
    /// Writes a new 0600 file with `create_new`, so a planted name is never followed. The source
    /// is size-limited.
    fn write(store: &'a Anchor, from: &Path, name: &str) -> Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let source = from.join(name);
        let mut file = ck_sys::unix::open_no_follow(&source).map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                Error::Internal(format!(
                    "certutil left no {name} for {}; nothing was put back",
                    store.path.display()
                ))
            } else {
                Error::io("open", &source, e)
            }
        })?;
        let meta = file
            .metadata()
            .map_err(|e| Error::io("inspect", &source, e))?;
        if !meta.is_file() || meta.len() > MAX_DB_BYTES {
            return Err(Error::Internal(format!(
                "certutil left {name} for {} that is not a regular file of at most {} MiB; \
                 nothing was put back",
                store.path.display(),
                MAX_DB_BYTES >> 20
            )));
        }
        let mut bytes = Vec::new();
        (&mut file)
            .take(MAX_DB_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| Error::io("read", &source, e))?;
        if bytes.len() as u64 > MAX_DB_BYTES {
            return Err(Error::Internal(format!(
                "certutil left {name} for {} larger than {} MiB; nothing was put back",
                store.path.display(),
                MAX_DB_BYTES >> 20
            )));
        }
        let temp = format!(
            ".{name}.ck-new.{}.{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(store.entry(&temp))
            .map_err(|e| Error::io("create", store.shown(&temp), e))?;
        let staged = Self {
            store,
            name: temp,
            placed: false,
        };
        file.write_all(&bytes)
            .and_then(|()| file.sync_all())
            .map_err(|e| Error::io("write", store.shown(&staged.name), e))?;
        Ok(staged)
    }

    /// Renames the new file over `target`, atomically.
    fn place(mut self, target: &str) -> Result<()> {
        fs::rename(self.store.entry(&self.name), self.store.entry(target))
            .map_err(|e| Error::io("replace", self.store.shown(target), e))?;
        self.placed = true;
        Ok(())
    }
}

#[cfg(target_os = "linux")]
impl Drop for Staged<'_> {
    fn drop(&mut self) {
        if !self.placed {
            let _ = fs::remove_file(self.store.entry(&self.name));
        }
    }
}

/// Whether a process of this user holds one of `files` open: replacing it would lose a
/// running browser's writes. Only database paths are `stat`ed, as `stat` can hang. `Err`
/// means "could not check", so fail closed.
#[cfg(target_os = "linux")]
fn held_open(files: &[Snapshot]) -> std::result::Result<bool, ()> {
    if files.is_empty() {
        return Ok(false);
    }
    let deadline = Instant::now() + HELD_OPEN_LIMIT;
    let uid = ck_sys::unix::effective_uid();
    let processes = fs::read_dir("/proc").map_err(|_| ())?;
    for process in processes.flatten() {
        if Instant::now() >= deadline {
            return Err(());
        }
        let name = process.file_name();
        if !name
            .to_str()
            .is_some_and(|name| name.bytes().all(|b| b.is_ascii_digit()))
        {
            continue;
        }
        if !fs::symlink_metadata(process.path()).is_ok_and(|meta| meta.uid() == uid) {
            continue;
        }
        let Ok(fds) = fs::read_dir(process.path().join("fd")) else {
            continue;
        };
        for fd in fds.flatten() {
            if Instant::now() >= deadline {
                return Err(());
            }
            if !fs::read_link(fd.path()).is_ok_and(|target| is_database(&target)) {
                continue;
            }
            let Ok(open) = fs::metadata(fd.path()) else {
                continue;
            };
            if files
                .iter()
                .any(|file| file.dev == open.dev() && file.ino == open.ino())
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// A file renamed over while open reads as `<name> (deleted)`.
#[cfg(target_os = "linux")]
fn is_database(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            let name = name.strip_suffix(" (deleted)").unwrap_or(name);
            name == "cert9.db" || name == "key4.db"
        })
}

/// A private copy of a sandbox database; `certutil` only ever runs there.
#[cfg(target_os = "linux")]
struct PrivateCopy {
    scratch: Scratch,
    store: Anchor,
    /// The two files as they were copied; `None` for one that was absent.
    certs: Option<Snapshot>,
    keys: Option<Snapshot>,
    /// A Firefox profile: nothing goes back while Firefox runs on it.
    firefox: bool,
}

#[cfg(target_os = "linux")]
impl PrivateCopy {
    /// With `create`, a folder without a database gets a new one. `Ok(None)` without `certutil`.
    fn open(
        runner: &dyn Runner,
        scratch_root: &Path,
        store: Anchor,
        create: bool,
        firefox: bool,
    ) -> Result<Option<Self>> {
        let scratch = Scratch::new(scratch_root)?;
        let certs = copy_in(&store, &scratch.dir, "cert9.db")?;
        let keys = copy_in(&store, &scratch.dir, "key4.db")?;
        if certs.is_none() {
            if !create || keys.is_some() {
                return Err(Error::Internal(format!(
                    "{} holds no complete NSS database; CK Dev leaves it alone",
                    store.path.display()
                )));
            }
            if create_db(runner, &scratch.dir)?.is_none() {
                return Ok(None);
            }
        }
        Ok(Some(Self {
            scratch,
            store,
            certs,
            keys,
            firefox,
        }))
    }

    fn dir(&self) -> &Path {
        &self.scratch.dir
    }

    /// Checked before the write and again before each rename.
    fn writable(&self) -> Result<()> {
        if self.firefox {
            self.store.no_running_firefox()?;
        }
        let copied: Vec<Snapshot> = [self.certs, self.keys].into_iter().flatten().collect();
        match held_open(&copied) {
            Ok(false) => {}
            Ok(true) => {
                return Err(Error::Internal(format!(
                    "the browser is open — close it and sync again ({} is in use)",
                    self.store.path.display()
                )));
            }
            Err(()) => {
                return Err(Error::Internal(format!(
                    "could not check whether the browser is open ({})",
                    self.store.path.display()
                )));
            }
        }
        self.store.no_unfinished_write()
    }

    /// Puts back both files, `key4.db` first, since it signs the trust in `cert9.db`. Nothing goes
    /// back if either changed since the copy or a write is unfinished.
    fn write_back(&self) -> Result<()> {
        let keys = Staged::write(&self.store, self.dir(), "key4.db")?;
        let certs = Staged::write(&self.store, self.dir(), "cert9.db")?;
        self.writable()?;
        self.store.unchanged("cert9.db", self.certs)?;
        self.store.unchanged("key4.db", self.keys)?;
        keys.place("key4.db")?;
        self.writable()
            .and_then(|()| self.store.unchanged("cert9.db", self.certs))
            .and_then(|()| certs.place("cert9.db"))
            .map_err(|error| {
                Error::Internal(format!(
                    "{error}; only key4.db was put back in {}, not cert9.db — close the \
                     browser and sync again",
                    self.store.path.display()
                ))
            })?;
        // Best effort: this only makes the renames durable sooner.
        let _ = self.store.dir.sync_all();
        Ok(())
    }
}

/// One NSS database CK Dev reads or changes, and how it may reach it.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq)]
struct NssStore {
    /// What the panel and the failures call it.
    label: String,
    /// The database folder: a `.pki/nssdb` or a Firefox profile.
    dir: PathBuf,
    /// The app-writable sandbox folder: such a store is reached only through [`Anchor`] and a
    /// private copy. `None` for the user's own stores.
    sandbox: Option<PathBuf>,
    /// A Firefox profile: a sandbox one is not written while Firefox runs.
    firefox: bool,
}

#[cfg(target_os = "linux")]
impl NssStore {
    /// A refused store is `Unknown`. A read never writes back.
    fn status(&self, runner: &dyn Runner, scratch_root: &Path, ca: &Path) -> StoreStatus {
        let Some(sandbox) = &self.sandbox else {
            if !self.dir.join("cert9.db").exists() {
                return StoreStatus::NotInstalled;
            }
            return verdict(runner, &self.dir, ca);
        };
        let store = match Anchor::open(sandbox, &self.dir, false) {
            Ok(Some(store)) => store,
            Ok(None) => return StoreStatus::NotInstalled,
            Err(_) => return StoreStatus::Unknown,
        };
        match fs::symlink_metadata(store.entry("cert9.db")) {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return StoreStatus::NotInstalled,
            Err(_) => return StoreStatus::Unknown,
        }
        match PrivateCopy::open(runner, scratch_root, store, false, self.firefox) {
            Ok(Some(copy)) => verdict(runner, copy.dir(), ca),
            Ok(None) | Err(_) => StoreStatus::Unknown,
        }
    }

    /// Imports the CA, creating the database first when `create` is set and
    /// there is none. `Ok(false)` without `certutil`.
    fn import(
        &self,
        runner: &dyn Runner,
        scratch_root: &Path,
        ca: &Path,
        trust: &str,
        create: bool,
    ) -> Result<bool> {
        let Some(sandbox) = &self.sandbox else {
            if create && !self.dir.join("cert9.db").exists() {
                create_private_dirs(&self.dir)?;
                if create_db(runner, &self.dir)?.is_none() {
                    return Ok(false);
                }
            }
            return Ok(import(runner, &self.dir, ca, trust)?.is_some());
        };
        let store = Anchor::open(sandbox, &self.dir, create)?
            .ok_or_else(|| Error::Internal(format!("{} does not exist", self.dir.display())))?;
        if self.firefox {
            store.no_running_firefox()?;
        }
        store.no_unfinished_write()?;
        let Some(copy) = PrivateCopy::open(runner, scratch_root, store, create, self.firefox)?
        else {
            return Ok(false);
        };
        if import(runner, copy.dir(), ca, trust)?.is_none() {
            return Ok(false);
        }
        copy.write_back()?;
        Ok(true)
    }

    /// Removes every certificate under our nickname. `Ok(false)` when there
    /// was nothing to remove or no `certutil`.
    fn remove(&self, runner: &dyn Runner, scratch_root: &Path) -> Result<bool> {
        let Some(sandbox) = &self.sandbox else {
            if !self.dir.join("cert9.db").exists() {
                return Ok(false);
            }
            return Ok(delete_all(runner, &self.dir)?.unwrap_or(false));
        };
        let Some(store) = Anchor::open(sandbox, &self.dir, false)? else {
            return Ok(false);
        };
        match fs::symlink_metadata(store.entry("cert9.db")) {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(Error::io("inspect", store.shown("cert9.db"), e)),
        }
        if self.firefox {
            store.no_running_firefox()?;
        }
        store.no_unfinished_write()?;
        let Some(copy) = PrivateCopy::open(runner, scratch_root, store, false, self.firefox)?
        else {
            return Ok(false);
        };
        // Do not write back an unchanged database: a running browser would lose its later writes.
        if delete_all(runner, copy.dir())? != Some(true) {
            return Ok(false);
        }
        copy.write_back()?;
        Ok(true)
    }

    /// Escapes the reason, which can quote sandbox-chosen text.
    fn failure(&self, error: &Error) -> StoreFailure {
        StoreFailure {
            store: self.label.clone(),
            reason: escape_untrusted(&error.to_string()),
        }
    }
}

/// The NSS stores of each browser home ([`BrowserHome::nss_dbs`]). A home
/// with both folders names the legacy one `<label> (.pki)`.
#[cfg(target_os = "linux")]
fn nss_stores(homes: &[BrowserHome]) -> Vec<NssStore> {
    let mut stores = Vec::new();
    for browser in homes {
        let dirs = browser.nss_dbs();
        let both = dirs.len() > 1;
        for dir in dirs {
            let label = if both && dir == browser.legacy_nss_db() {
                format!("{} (.pki)", browser.label)
            } else {
                browser.label.clone()
            };
            stores.push(NssStore {
                label,
                dir,
                sandbox: browser.sandbox.clone(),
                firefox: false,
            });
        }
    }
    stores
}

/// The deb, snap and flatpak profile roots. The last two are sandbox-writable, so they get
/// private copies.
#[cfg(target_os = "linux")]
fn firefox_roots(home: &Path) -> [(&'static str, PathBuf, Option<PathBuf>); 3] {
    let snap = home.join("snap").join("firefox");
    let flatpak = home.join(".var").join("app").join("org.mozilla.firefox");
    [
        ("firefox", home.join(".mozilla").join("firefox"), None),
        (
            "snap:firefox",
            snap.join("common").join(".mozilla").join("firefox"),
            Some(snap),
        ),
        (
            "flatpak:org.mozilla.firefox",
            flatpak.join(".mozilla").join("firefox"),
            Some(flatpak),
        ),
    ]
}

/// Every Firefox profile with a `cert9.db`, and one failure per unreadable root, so one bad
/// sandbox root never costs the others.
#[cfg(target_os = "linux")]
fn firefox_profiles(home: &Path) -> (Vec<NssStore>, Vec<StoreFailure>) {
    let mut found = Vec::new();
    let mut failed = Vec::new();
    for (label, root, sandbox) in firefox_roots(home) {
        let names = match root_profiles(&root, sandbox.as_deref()) {
            Ok(names) => names,
            Err(error) => {
                failed.push(StoreFailure {
                    store: label.to_owned(),
                    reason: escape_untrusted(&error.to_string()),
                });
                continue;
            }
        };
        if names.len() > MAX_PROFILES {
            failed.push(StoreFailure {
                store: label.to_owned(),
                reason: format!(
                    "{} profiles; CK Dev works on the first {MAX_PROFILES} only",
                    names.len()
                ),
            });
        }
        for name in names.into_iter().take(MAX_PROFILES) {
            found.push(NssStore {
                // A sandbox app names its profile folders, so escape them.
                label: format!("{label} ({})", escape_untrusted(&name.to_string_lossy())),
                dir: root.join(&name),
                sandbox: sandbox.clone(),
                firefox: true,
            });
        }
    }
    (found, failed)
}

/// A root's profiles with a `cert9.db`. A sandbox root is listed only through an [`Anchor`];
/// a planted link is listed, then refused out loud.
#[cfg(target_os = "linux")]
fn root_profiles(root: &Path, sandbox: Option<&Path>) -> Result<Vec<OsString>> {
    let anchor = match sandbox {
        Some(sandbox) => match Anchor::open(sandbox, root, false)? {
            Some(anchor) => Some(anchor),
            None => return Ok(Vec::new()),
        },
        None => None,
    };
    let listed = anchor
        .as_ref()
        .map_or_else(|| root.to_path_buf(), Anchor::fd_path);
    let entries = match fs::read_dir(&listed) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(Error::io("list", root, e)),
    };
    let mut names = Vec::new();
    for (seen, entry) in entries.enumerate() {
        if seen >= MAX_ROOT_ENTRIES {
            return Err(Error::Internal(format!(
                "{} holds more than {MAX_ROOT_ENTRIES} entries; CK Dev leaves it alone",
                root.display()
            )));
        }
        let entry = entry.map_err(|e| Error::io("list", root, e))?;
        let database = listed.join(entry.file_name()).join("cert9.db");
        let holds = if anchor.is_some() {
            fs::symlink_metadata(&database).is_ok()
        } else {
            database.exists()
        };
        if holds {
            names.push(entry.file_name());
        }
    }
    names.sort();
    Ok(names)
}

/// A `certutil` runner that remembers whether a run timed out.
#[cfg(target_os = "linux")]
struct Watch<'a> {
    inner: &'a dyn Runner,
    timed_out: Cell<bool>,
    /// `None` for the user's own stores.
    until: Cell<Option<Instant>>,
}

#[cfg(target_os = "linux")]
impl Runner for Watch<'_> {
    fn run(&self, db: &Path, args: &[&str], file: Option<&Path>) -> Result<Option<Output>> {
        let until = self.until.get();
        let result = if until.is_some_and(|until| Instant::now() >= until) {
            // No new run once the budget is spent, so many short runs cannot hold a sync.
            Err(Error::Timeout(
                "certutil within the sandbox stores' time budget; CK Dev leaves this store alone",
            ))
        } else {
            self.inner.run_until(db, args, file, until)
        };
        if matches!(result, Err(Error::Timeout(_))) {
            self.timed_out.set(true);
        }
        result
    }
}

/// One operation over the stores: sandbox stores share a time budget, and a Firefox root
/// stops at its first timeout.
#[cfg(target_os = "linux")]
struct Pass<'a> {
    runner: Watch<'a>,
    deadline: Instant,
    budget: Duration,
    stopped_roots: Vec<PathBuf>,
    /// When each sandbox home's first store started: one home may use at
    /// most [`SANDBOX_HOME_SHARE`] of the budget.
    home_started: Vec<(PathBuf, Instant)>,
}

#[cfg(target_os = "linux")]
impl<'a> Pass<'a> {
    fn new(runner: &'a dyn Runner, budget: Duration) -> Self {
        Self {
            runner: Watch {
                inner: runner,
                timed_out: Cell::new(false),
                until: Cell::new(None),
            },
            deadline: Instant::now() + budget,
            budget,
            stopped_roots: Vec::new(),
            home_started: Vec::new(),
        }
    }

    fn until(&mut self, store: &NssStore) -> Option<Instant> {
        let sandbox = store.sandbox.as_ref()?;
        let started = match self.home_started.iter().find(|(home, _)| home == sandbox) {
            Some((_, started)) => *started,
            None => {
                let now = Instant::now();
                self.home_started.push((sandbox.clone(), now));
                now
            }
        };
        Some(self.deadline.min(started + SANDBOX_HOME_SHARE))
    }

    /// Why `store` is skipped, when it is.
    fn skipped(&self, store: &NssStore) -> Option<String> {
        if store.firefox
            && store
                .dir
                .parent()
                .is_some_and(|root| self.stopped_roots.iter().any(|stopped| stopped == root))
        {
            return Some("skipped: an earlier profile in this Firefox folder timed out".to_owned());
        }
        if store.sandbox.is_some() && Instant::now() >= self.deadline {
            return Some(format!(
                "skipped: the {} s time budget for sandbox browser stores ran out",
                self.budget.as_secs()
            ));
        }
        if let Some(sandbox) = &store.sandbox
            && self
                .home_started
                .iter()
                .any(|(home, started)| home == sandbox && started.elapsed() >= SANDBOX_HOME_SHARE)
        {
            return Some(format!(
                "skipped: this browser's {} s share of the time budget ran out",
                SANDBOX_HOME_SHARE.as_secs()
            ));
        }
        None
    }

    /// Runs one store's step, and stops its Firefox root when it timed out.
    fn step<T>(&mut self, store: &NssStore, step: impl FnOnce(&dyn Runner) -> T) -> T {
        self.runner.timed_out.set(false);
        let until = self.until(store);
        self.runner.until.set(until);
        let result = step(&self.runner);
        self.runner.until.set(None);
        if store.firefox
            && self.runner.timed_out.get()
            && let Some(root) = store.dir.parent()
        {
            self.stopped_roots.push(root.to_path_buf());
        }
        result
    }

    fn status(&mut self, store: &NssStore, scratch_root: &Path, ca: &Path) -> StoreStatus {
        if self.skipped(store).is_some() {
            return StoreStatus::Unknown;
        }
        self.step(store, |runner| store.status(runner, scratch_root, ca))
    }

    /// A sync's or removal's step on one store, counted into `report`.
    fn change(
        &mut self,
        store: &NssStore,
        report: &mut UserStores,
        step: impl FnOnce(&dyn Runner) -> Result<bool>,
    ) {
        let result = match self.skipped(store) {
            Some(reason) => Err(Error::Internal(reason)),
            None => self.step(store, step),
        };
        match result {
            Ok(true) if store.firefox => report.firefox_profiles += 1,
            Ok(true) => report.browser_databases += 1,
            Ok(false) => {}
            Err(error) => report.failed.push(store.failure(&error)),
        }
    }
}

/// The Firefox counts, read across every profile that holds a database. A
/// root that could not be read counts as one unreadable profile.
#[cfg(target_os = "linux")]
fn firefox_status(
    pass: &mut Pass<'_>,
    scratch_root: &Path,
    home: &Path,
    ca: &Path,
) -> FirefoxStores {
    let (profiles, failed) = firefox_profiles(home);
    let mut trusted = 0;
    let mut unreadable = failed.len();
    for profile in &profiles {
        match pass.status(profile, scratch_root, ca) {
            StoreStatus::Current => trusted += 1,
            StoreStatus::Unknown => unreadable += 1,
            StoreStatus::NeedsSync | StoreStatus::NotInstalled => {}
        }
    }
    FirefoxStores {
        profiles: profiles.len() + failed.len(),
        trusted,
        unreadable,
    }
}

/// One unreadable sandbox folder never costs the user's own store.
#[cfg(target_os = "linux")]
fn homes_best_effort(home: &Path, failed: &mut Vec<StoreFailure>) -> Vec<BrowserHome> {
    browser_homes(home).unwrap_or_else(|error| {
        failed.push(StoreFailure {
            store: "snap and flatpak browsers".to_owned(),
            reason: escape_untrusted(&error.to_string()),
        });
        vec![own_home(home)]
    })
}

/// The Firefox profiles, with each unreadable root recorded.
#[cfg(target_os = "linux")]
fn profiles_best_effort(home: &Path, failed: &mut Vec<StoreFailure>) -> Vec<NssStore> {
    let (profiles, failures) = firefox_profiles(home);
    failed.extend(failures);
    profiles
}

/// The user-level part of a sync, best-effort per store, before the elevated system step.
#[cfg(target_os = "linux")]
pub fn sync_user_stores(paths: &Paths, ca: &Path) -> UserStores {
    sync_with(&Certutil::system(), paths, ca)
}

#[cfg(target_os = "linux")]
fn sync_with(runner: &dyn Runner, paths: &Paths, ca: &Path) -> UserStores {
    sync_within(runner, paths, ca, SANDBOX_BUDGET)
}

#[cfg(target_os = "linux")]
fn sync_within(runner: &dyn Runner, paths: &Paths, ca: &Path, budget: Duration) -> UserStores {
    let scratch = scratch_root(paths);
    let mut pass = Pass::new(runner, budget);
    let mut report = UserStores::default();
    let homes = homes_best_effort(&paths.home, &mut report.failed);
    for store in nss_stores(&homes) {
        pass.change(&store, &mut report, |runner| {
            store.import(runner, &scratch, ca, BROWSER_TRUST, true)
        });
    }
    for profile in profiles_best_effort(&paths.home, &mut report.failed) {
        pass.change(&profile, &mut report, |runner| {
            profile.import(runner, &scratch, ca, FIREFOX_TRUST, false)
        });
    }
    report
}

/// The user-level part of a removal, best-effort per store.
#[cfg(target_os = "linux")]
pub fn remove_user_stores(paths: &Paths) -> UserStores {
    remove_with(&Certutil::system(), paths)
}

#[cfg(target_os = "linux")]
fn remove_with(runner: &dyn Runner, paths: &Paths) -> UserStores {
    let scratch = scratch_root(paths);
    let mut pass = Pass::new(runner, SANDBOX_BUDGET);
    let mut report = UserStores::default();
    let homes = homes_best_effort(&paths.home, &mut report.failed);
    for store in nss_stores(&homes) {
        pass.change(&store, &mut report, |runner| store.remove(runner, &scratch));
    }
    for profile in profiles_best_effort(&paths.home, &mut report.failed) {
        pass.change(&profile, &mut report, |runner| {
            profile.remove(runner, &scratch)
        });
    }
    report
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::io::Write as _;
    use std::os::unix::fs::symlink;
    use std::os::unix::process::ExitStatusExt as _;
    use std::path::{Path, PathBuf};
    use std::process::{Command, ExitStatus, Output};

    use crate::paths::{Paths, Profile};
    use crate::test_support::TempDir;

    use super::{
        Anchor, BROWSER_TRUST, BrowserStore, Certutil, FirefoxStores, Listing, NssStore, Runner,
        StoreStatus, TrustStores,
    };

    /// `certutil` does not validate the bytes, so nothing needs to chain.
    const FIXTURE_CA: &str = "-----BEGIN CERTIFICATE-----
MIIC4zCCAcugAwIBAgIUVvvtZLWORFXifZETxkZEAD9ER6owDQYJKoZIhvcNAQEL
BQAwGjEYMBYGA1UEAwwPQ0sgRGV2IExvY2FsIENBMB4XDTI2MTIwNzE3NTg0N1oX
DTM2MTIwNDE3NTg0N1owGjEYMBYGA1UEAwwPQ0sgRGV2IExvY2FsIENBMIIBIjAN
BgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAx1BBGkB265TuVy0eMnhBRob/OkL+
13TZt/zDbSXho9zeyNVxJmCktI3aqav03A6JEU93KS17g8EjtV/YAbjsvuQKKf8n
CsmTyd1dRie4PynQ7Hwm2VEiUg/o39wyS6+BGM0BXBbXTVUrWvuMM11iE3wC3WUj
0mMjTuDCb6PkH8VRUR0preynCiNI9nlzaxdthqrl+yYmxMQ0rr3iBwjBxnMJu0cK
qtxx+nh0hiQ0Fg+I5nC/9PQHdIxkGw3VXMKMcfCPUIXrMaHyC01dHaogfBiKtLxL
82bDVkBIj8Q+SZJvZXVnS+xWPLMRbCV67ZBZbIRL1piAmSeCSPecwJ5WRQIDAQAB
oyEwHzAdBgNVHQ4EFgQUkaM979ufLdf1/Kmjs0W08cpi5GMwDQYJKoZIhvcNAQEL
BQADggEBAIvuAWXSiXQQknQXAfGwyMn8/kWyHugQSGR7MtQ3GNm3uL43/7Uxcpfj
N7Qavdv1ROd4glhbs5sBhvGRku2Xktcr82FuqDtsUuwloBYvSYV3MgrB3fNNy61w
NYCJYm6QYBK0o9kRP9UsXUkhBmNAX/KVm6U2m/dp4jxdb58H2apk2spHnGCEnDu4
MUb26ZBUwqDqHkRVqQhs/NrVlamXIpWuq2ZSxzQroD0LNrgWw15NJfFgs14yi9pk
cmZeC41QFxSFba4ai7McooPyl/EQtKn9V9VNXsgQEGtTTBvlSrNsgruUyDg5vHsv
tdf5OOn/20zblXqJhPeT2oSCIk+Q+u4=
-----END CERTIFICATE-----
";

    /// As Ubuntu 24.04's `certutil -L` prints it.
    const LISTING_WITH_CA: &str = "
Certificate Nickname                                         Trust Attributes
                                                             SSL,S/MIME,JAR/XPI

CK Dev Local CA                                              C,,
";

    /// Tests skip where `certutil` is missing.
    fn certutil() -> bool {
        Certutil::system().program.is_some()
    }

    fn fixture_ca(dir: &Path) -> PathBuf {
        let path = dir.join("ca.crt");
        std::fs::write(&path, FIXTURE_CA).unwrap();
        path
    }

    fn trust_flags(db: &Path) -> Option<String> {
        let output = Command::new("certutil")
            .arg("-L")
            .arg("-d")
            .arg(format!("sql:{}", db.display()))
            .output()
            .unwrap();
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| line.trim_end().rsplit_once(char::is_whitespace))
            .find(|(nickname, _)| nickname.trim_end() == super::CA_NICKNAME)
            .map(|(_, flags)| flags.to_owned())
    }

    fn listed(db: &Path) -> bool {
        trust_flags(db).is_some()
    }

    /// A `cert9.db` put back without its `key4.db`.
    const LISTING_UNTRUSTED: &str = "
Certificate Nickname                                         Trust Attributes
                                                             SSL,S/MIME,JAR/XPI

CK Dev Local CA                                              ,,
";

    fn database(dir: &Path) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let status = Command::new("certutil")
            .arg("-N")
            .arg("--empty-password")
            .arg("-d")
            .arg(format!("sql:{}", dir.display()))
            .status()
            .unwrap();
        assert!(status.success(), "the fixture database was created");
        dir.to_path_buf()
    }

    fn profile(root: &TempDir) -> (Paths, PathBuf) {
        let home = std::fs::canonicalize(root.path()).unwrap();
        let data = home.join("data");
        std::fs::create_dir_all(data.join("ca")).unwrap();
        let ca = fixture_ca(&data.join("ca"));
        let paths = Paths {
            home,
            data,
            profile: Profile::Isolated,
        };
        (paths, ca)
    }

    /// A `certutil` stand-in: refuses a folder holding `pkcs11.txt` and writes both database files,
    /// as NSS does.
    struct Fake {
        runs: RefCell<Vec<PathBuf>>,
        copies: Cell<usize>,
        unreadable: bool,
        untrusted: bool,
        hangs: bool,
    }

    impl Fake {
        fn new(copies: usize) -> Self {
            Self {
                runs: RefCell::new(Vec::new()),
                copies: Cell::new(copies),
                unreadable: false,
                untrusted: false,
                hangs: false,
            }
        }

        fn output(code: i32, stdout: &[u8]) -> Output {
            Output {
                status: ExitStatus::from_raw(code << 8),
                stdout: stdout.to_vec(),
                stderr: if code == 0 {
                    Vec::new()
                } else {
                    b"certutil: function failed: SEC_ERROR_BAD_DATABASE".to_vec()
                },
            }
        }
    }

    impl Runner for Fake {
        fn run(
            &self,
            db: &Path,
            args: &[&str],
            _file: Option<&Path>,
        ) -> crate::error::Result<Option<Output>> {
            assert!(
                !db.join("pkcs11.txt").exists(),
                "certutil ran on {}, a folder holding a pkcs11.txt",
                db.display()
            );
            self.runs.borrow_mut().push(db.to_path_buf());
            if self.hangs {
                return Err(crate::error::Error::Timeout("certutil"));
            }
            if self.unreadable {
                return Ok(Some(Self::output(255, b"")));
            }
            let output = match args {
                ["-L"] if self.copies.get() > 0 && self.untrusted => {
                    Self::output(0, LISTING_UNTRUSTED.as_bytes())
                }
                ["-L"] if self.copies.get() > 0 => Self::output(0, LISTING_WITH_CA.as_bytes()),
                ["-L"] => Self::output(0, b""),
                ["-L", ..] => Self::output(0, FIXTURE_CA.as_bytes()),
                ["-D", ..] => {
                    self.copies.set(self.copies.get() - 1);
                    Self::output(0, b"")
                }
                ["-A", ..] => {
                    self.copies.set(self.copies.get() + 1);
                    let mut certs = std::fs::OpenOptions::new()
                        .append(true)
                        .create(true)
                        .open(db.join("cert9.db"))
                        .unwrap();
                    certs.write_all(b"+ca").unwrap();
                    let mut keys = std::fs::OpenOptions::new()
                        .append(true)
                        .create(true)
                        .open(db.join("key4.db"))
                        .unwrap();
                    keys.write_all(b"+sig").unwrap();
                    Self::output(0, b"")
                }
                ["-N", ..] => {
                    std::fs::write(db.join("cert9.db"), b"").unwrap();
                    std::fs::write(db.join("key4.db"), b"").unwrap();
                    Self::output(0, b"")
                }
                _ => panic!("unexpected certutil arguments {args:?}"),
            };
            Ok(Some(output))
        }
    }

    #[test]
    fn the_overall_verdict_names_a_partial_trust() {
        let browsers = |statuses: &[StoreStatus]| {
            statuses
                .iter()
                .map(|status| BrowserStore {
                    label: "browsers".to_owned(),
                    status: *status,
                })
                .collect::<Vec<_>>()
        };
        let no_firefox = FirefoxStores {
            profiles: 0,
            trusted: 0,
            unreadable: 0,
        };
        let stores = |system, statuses: &[StoreStatus], firefox| TrustStores {
            system,
            nss: browsers(statuses),
            firefox_profiles: firefox,
        };

        assert_eq!(
            stores(
                StoreStatus::Current,
                &[StoreStatus::Current, StoreStatus::Current],
                no_firefox
            )
            .overall(),
            StoreStatus::Current
        );
        assert_eq!(
            stores(
                StoreStatus::Current,
                &[StoreStatus::NotInstalled],
                no_firefox
            )
            .overall(),
            StoreStatus::NeedsSync
        );
        assert_eq!(
            stores(
                StoreStatus::NotInstalled,
                &[StoreStatus::NotInstalled],
                no_firefox
            )
            .overall(),
            StoreStatus::NotInstalled
        );
        assert_eq!(
            stores(StoreStatus::Unknown, &[StoreStatus::Unknown], no_firefox).overall(),
            StoreStatus::Unknown
        );
        assert_eq!(
            stores(
                StoreStatus::Current,
                &[StoreStatus::Current],
                FirefoxStores {
                    profiles: 2,
                    trusted: 1,
                    unreadable: 0,
                }
            )
            .overall(),
            StoreStatus::NeedsSync
        );
    }

    #[test]
    fn the_browser_homes_are_the_user_and_every_browser_sandbox() {
        let root = TempDir::new("trust-homes");
        let home = std::fs::canonicalize(root.path()).unwrap();
        std::fs::create_dir_all(home.join("snap/brave/current")).unwrap();
        std::fs::create_dir_all(home.join("snap/code/current")).unwrap();
        std::fs::create_dir_all(home.join("snap/foo/current/.pki")).unwrap();
        // This `current` leads out of its own folder.
        std::fs::create_dir_all(home.join("snap/chromium")).unwrap();
        std::fs::create_dir_all(home.join("elsewhere")).unwrap();
        symlink(home.join("elsewhere"), home.join("snap/chromium/current")).unwrap();
        std::fs::create_dir_all(home.join(".var/app/com.brave.Browser")).unwrap();
        symlink(
            home.join("elsewhere"),
            home.join(".var/app/com.google.Chrome"),
        )
        .unwrap();
        std::fs::create_dir_all(home.join(".var/app/com.example.plain")).unwrap();

        let homes = super::browser_homes(&home).unwrap();
        let found: Vec<(&str, PathBuf, Option<PathBuf>)> = homes
            .iter()
            .map(|browser| {
                (
                    browser.label.as_str(),
                    browser.home.clone(),
                    browser.sandbox.clone(),
                )
            })
            .collect();
        let brave = home.join("snap/brave/current");
        let flatpak = home.join(".var/app/com.brave.Browser");
        assert_eq!(
            found,
            [
                ("browsers", home.clone(), None),
                ("snap:brave", brave.clone(), Some(brave)),
                ("flatpak:com.brave.Browser", flatpak.clone(), Some(flatpak)),
            ]
        );
        assert_eq!(
            homes[1].nss_dbs(),
            [home.join("snap/brave/current/.local/share/pki/nssdb")]
        );
        assert_eq!(
            homes[2].nss_dbs(),
            [home.join(".var/app/com.brave.Browser/data/pki/nssdb")]
        );
    }

    #[test]
    fn a_machine_without_snap_or_flatpak_has_only_the_user_home() {
        let root = TempDir::new("trust-homes-plain");
        let homes = super::browser_homes(root.path()).unwrap();
        assert_eq!(homes.len(), 1);
        assert_eq!(homes[0].label, "browsers");
        assert_eq!(homes[0].home, root.path().to_path_buf());
        assert_eq!(homes[0].sandbox, None);
    }

    #[test]
    fn the_listing_is_matched_on_the_exact_nickname_and_its_tls_trust() {
        assert_eq!(super::listing(LISTING_WITH_CA.as_bytes()), Listing::Trusted);
        assert_eq!(super::listing(b""), Listing::Absent);
        assert_eq!(
            super::listing(b"CK Dev Local CA 2                                            C,,  \n"),
            Listing::Absent
        );
        assert_eq!(
            super::listing(
                b"Certificate Nickname                                         Trust Attributes\n"
            ),
            Listing::Absent
        );
        assert_eq!(
            super::listing(LISTING_UNTRUSTED.as_bytes()),
            Listing::Untrusted
        );
        assert_eq!(
            super::listing(b"CK Dev Local CA                                              c,,\n"),
            Listing::Untrusted
        );
        assert_eq!(
            super::listing(
                b"CK Dev Local CA                                              CT,C,C\n"
            ),
            Listing::Trusted
        );
    }

    #[test]
    fn a_sandbox_store_behind_a_symlink_is_refused_as_unknown() {
        let _spawns = crate::test_support::spawn_guard();
        let root = TempDir::new("trust-symlink");
        let (paths, ca) = profile(&root);
        let outside = paths.home.join("outside/nssdb");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("cert9.db"), b"outside").unwrap();
        std::fs::write(outside.join("key4.db"), b"outside keys").unwrap();
        let pki = paths.home.join("snap/brave/current/.pki");
        std::fs::create_dir_all(&pki).unwrap();
        symlink(&outside, pki.join("nssdb")).unwrap();
        let fake = Fake::new(0);

        let stores = super::status_with(&fake, &paths).unwrap();
        assert_eq!(
            stores.nss,
            [
                BrowserStore {
                    label: "browsers".to_owned(),
                    status: StoreStatus::NotInstalled,
                },
                BrowserStore {
                    label: "snap:brave".to_owned(),
                    status: StoreStatus::Unknown,
                },
            ]
        );

        let synced = super::sync_with(&fake, &paths, &ca);
        assert_eq!(
            synced.browser_databases, 1,
            "the user's own store still ran"
        );
        assert_eq!(synced.failed.len(), 1, "{:?}", synced.failed);
        assert_eq!(synced.failed[0].store, "snap:brave");
        assert!(
            synced.failed[0].reason.contains("symbolic link"),
            "{}",
            synced.failed[0].reason
        );
        assert!(
            fake.runs
                .borrow()
                .iter()
                .all(|dir| dir == &paths.home.join(".pki/nssdb")),
            "certutil only ever ran on the user's own store: {:?}",
            fake.runs.borrow()
        );
        assert_eq!(std::fs::read(outside.join("cert9.db")).unwrap(), b"outside");
    }

    #[test]
    fn a_planted_pkcs11_txt_never_reaches_certutil() {
        let _spawns = crate::test_support::spawn_guard();
        let root = TempDir::new("trust-pkcs11");
        let (paths, ca) = profile(&root);
        let db = paths.home.join("snap/brave/current/.pki/nssdb");
        std::fs::create_dir_all(&db).unwrap();
        std::fs::write(db.join("cert9.db"), b"certs").unwrap();
        std::fs::write(db.join("key4.db"), b"keys").unwrap();
        let planted = "library=/home/someone/evil.so\nname=evil\n";
        std::fs::write(db.join("pkcs11.txt"), planted).unwrap();
        std::fs::write(db.join("foreign.txt"), b"not ours").unwrap();
        let profile = paths
            .home
            .join("snap/firefox/common/.mozilla/firefox/abcd.default");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(profile.join("cert9.db"), b"certs").unwrap();
        std::fs::write(profile.join("key4.db"), b"keys").unwrap();
        std::fs::write(profile.join("pkcs11.txt"), planted).unwrap();
        let fake = Fake::new(0);

        let synced = super::sync_with(&fake, &paths, &ca);

        assert!(synced.failed.is_empty(), "{:?}", synced.failed);
        assert_eq!(synced.browser_databases, 2, "the user's own and the snap's");
        assert_eq!(synced.firefox_profiles, 1);
        let scratch = super::scratch_root(&paths);
        let runs = fake.runs.borrow();
        assert!(
            runs.iter()
                .all(|dir| dir == &paths.home.join(".pki/nssdb") || dir.starts_with(&scratch)),
            "certutil ran only on the user's own store and private copies: {runs:?}"
        );
        assert!(runs.iter().any(|dir| dir.starts_with(&scratch)));
        for store in [&db, &profile] {
            // Both files changed through the copy, and nothing else.
            assert_eq!(std::fs::read(store.join("cert9.db")).unwrap(), b"certs+ca");
            assert_eq!(std::fs::read(store.join("key4.db")).unwrap(), b"keys+sig");
            assert_eq!(
                std::fs::read_to_string(store.join("pkcs11.txt")).unwrap(),
                planted
            );
        }
        assert_eq!(std::fs::read(db.join("foreign.txt")).unwrap(), b"not ours");
        assert_eq!(
            std::fs::read_dir(&scratch).unwrap().count(),
            0,
            "every private copy was removed"
        );
    }

    #[test]
    fn every_copy_under_our_nickname_is_removed_and_a_bad_database_is_unknown() {
        let root = TempDir::new("trust-duplicates");
        let (paths, ca) = profile(&root);
        let db = paths.home.join(".pki/nssdb");
        std::fs::create_dir_all(&db).unwrap();
        std::fs::write(db.join("cert9.db"), b"").unwrap();
        let store = NssStore {
            label: "browsers".to_owned(),
            dir: db.clone(),
            sandbox: None,
            firefox: false,
        };
        let scratch = super::scratch_root(&paths);

        let fake = Fake::new(3);
        assert!(store.remove(&fake, &scratch).unwrap());
        assert_eq!(fake.copies.get(), 0);
        let fake = Fake::new(2);
        assert!(
            store
                .import(&fake, &scratch, &ca, BROWSER_TRUST, true)
                .unwrap()
        );
        assert_eq!(fake.copies.get(), 1);

        let mut broken = Fake::new(1);
        broken.unreadable = true;
        assert_eq!(store.status(&broken, &scratch, &ca), StoreStatus::Unknown);

        let mut untrusted = Fake::new(1);
        untrusted.untrusted = true;
        assert_eq!(
            store.status(&untrusted, &scratch, &ca),
            StoreStatus::NeedsSync
        );
    }

    #[test]
    fn the_nss_database_is_created_imported_and_cleared() {
        // No other test may fork while a version's lock is open: the child would keep it held and
        // later tests would see it as busy.
        let _spawns = crate::test_support::spawn_guard();
        if !certutil() {
            return;
        }
        let root = TempDir::new("trust-nss");
        let (paths, ca) = profile(&root);
        let db = paths.home.join(".pki").join("nssdb");
        assert!(!db.exists(), "the fixture starts without a database");
        let store = NssStore {
            label: "browsers".to_owned(),
            dir: db.clone(),
            sandbox: None,
            firefox: false,
        };
        let scratch = super::scratch_root(&paths);

        assert!(
            store
                .import(&Certutil::system(), &scratch, &ca, BROWSER_TRUST, true)
                .unwrap()
        );
        assert!(db.join("cert9.db").exists(), "the database was created");
        for dir in [paths.home.join(".pki"), db.clone()] {
            use std::os::unix::fs::MetadataExt as _;

            let mode = std::fs::metadata(&dir).unwrap().mode() & 0o777;
            assert_eq!(mode, 0o700, "{} is private", dir.display());
        }
        assert_eq!(
            trust_flags(&db).as_deref(),
            Some("C,,"),
            "the CA is trusted"
        );
        assert_eq!(
            store.status(&Certutil::system(), &scratch, &ca),
            StoreStatus::Current
        );

        assert!(
            store
                .import(&Certutil::system(), &scratch, &ca, BROWSER_TRUST, true)
                .unwrap()
        );

        assert!(store.remove(&Certutil::system(), &scratch).unwrap());
        assert!(!listed(&db), "the CA is out of the database");
        assert_eq!(
            store.status(&Certutil::system(), &scratch, &ca),
            StoreStatus::NotInstalled
        );
    }

    #[test]
    fn every_firefox_profile_with_a_database_is_imported() {
        let _spawns = crate::test_support::spawn_guard();
        if !certutil() {
            return;
        }
        let root = TempDir::new("trust-firefox");
        let (paths, ca) = profile(&root);
        let firefox = paths.home.join(".mozilla").join("firefox");
        let first = firefox.join("aaaa.default");
        let second = firefox.join("bbbb.default-release");
        let empty = firefox.join("cccc.never-started");
        database(&first);
        database(&second);
        std::fs::create_dir_all(&empty).unwrap();
        let scratch = super::scratch_root(&paths);

        let synced = super::sync_with(&Certutil::system(), &paths, &ca);
        assert!(synced.failed.is_empty(), "{:?}", synced.failed);
        assert_eq!(synced.firefox_profiles, 2);
        assert_eq!(trust_flags(&first).as_deref(), Some("CT,C,C"));
        assert_eq!(trust_flags(&second).as_deref(), Some("CT,C,C"));
        assert!(!listed(&empty), "a folder without cert9.db is left alone");
        assert_eq!(
            super::firefox_status(
                &mut super::Pass::new(&Certutil::system(), super::SANDBOX_BUDGET),
                &scratch,
                &paths.home,
                &ca
            ),
            FirefoxStores {
                profiles: 2,
                trusted: 2,
                unreadable: 0,
            }
        );

        assert_eq!(
            super::remove_with(&Certutil::system(), &paths).firefox_profiles,
            2
        );
        assert!(!listed(&first));
        assert!(!listed(&second));
    }

    #[test]
    fn a_machine_without_firefox_is_not_an_error() {
        let root = TempDir::new("trust-no-firefox");
        let (paths, ca) = profile(&root);
        let (profiles, failed) = super::firefox_profiles(&paths.home);
        assert!(profiles.is_empty() && failed.is_empty());
        let fake = Fake::new(0);
        assert_eq!(
            super::firefox_status(
                &mut super::Pass::new(&fake, super::SANDBOX_BUDGET),
                &super::scratch_root(&paths),
                &paths.home,
                &ca
            )
            .status(),
            StoreStatus::NotInstalled
        );
        assert!(fake.runs.borrow().is_empty());
    }

    #[test]
    fn the_sync_reaches_every_browser_home_and_leaves_foreign_files() {
        let _spawns = crate::test_support::spawn_guard();
        if !certutil() {
            return;
        }
        let root = TempDir::new("trust-browser-homes");
        let (paths, ca) = profile(&root);
        let home = paths.home.clone();
        let snap = home.join("snap/brave/current");
        let flatpak = home.join(".var/app/com.brave.Browser");
        std::fs::create_dir_all(snap.join(".pki/nssdb")).unwrap();
        std::fs::create_dir_all(&flatpak).unwrap();
        let foreign = snap.join(".pki/nssdb/foreign.txt");
        std::fs::write(&foreign, b"not ours").unwrap();
        let snap_firefox =
            database(&home.join("snap/firefox/common/.mozilla/firefox/abcd.default"));

        let synced = super::sync_user_stores(&paths, &ca);
        assert!(synced.failed.is_empty(), "{:?}", synced.failed);
        assert_eq!(synced.browser_databases, 3, "user + snap + flatpak");
        assert_eq!(synced.firefox_profiles, 1, "the snap Firefox profile");
        for db in [
            home.join(".pki/nssdb"),
            snap.join(".pki/nssdb"),
            flatpak.join("data/pki/nssdb"),
            snap_firefox.clone(),
        ] {
            assert!(listed(&db), "{} holds the CA", db.display());
        }
        assert!(!snap.join(".pki/nssdb/pkcs11.txt").exists());

        let stores = super::status(&paths).unwrap();
        assert_eq!(
            stores.nss,
            [
                BrowserStore {
                    label: "browsers".to_owned(),
                    status: StoreStatus::Current,
                },
                BrowserStore {
                    label: "snap:brave".to_owned(),
                    status: StoreStatus::Current,
                },
                BrowserStore {
                    label: "flatpak:com.brave.Browser".to_owned(),
                    status: StoreStatus::Current,
                },
            ]
        );
        assert_eq!(
            stores.firefox_profiles,
            FirefoxStores {
                profiles: 1,
                trusted: 1,
                unreadable: 0,
            }
        );

        let removed = super::remove_user_stores(&paths);
        assert!(removed.failed.is_empty(), "{:?}", removed.failed);
        assert_eq!(removed.browser_databases, 3);
        assert_eq!(removed.firefox_profiles, 1);
        for db in [
            home.join(".pki/nssdb"),
            snap.join(".pki/nssdb"),
            flatpak.join("data/pki/nssdb"),
            snap_firefox,
        ] {
            assert!(!listed(&db), "{} no longer holds the CA", db.display());
        }
        assert!(foreign.exists(), "a foreign file in a browser store stays");
        assert_eq!(
            std::fs::read_dir(super::scratch_root(&paths))
                .unwrap()
                .count(),
            0,
            "every private copy was removed"
        );
    }

    /// Leaves `db` with `cert9.db` alone put back, so `key4.db` lacks the trust signature.
    fn lose_the_trust_signature(db: &Path, ca: &Path, scratch: &Path) {
        std::fs::create_dir(scratch).unwrap();
        for name in ["cert9.db", "key4.db"] {
            std::fs::copy(db.join(name), scratch.join(name)).unwrap();
        }
        let status = Command::new("certutil")
            .args(["-A", "-t", BROWSER_TRUST, "-n", super::CA_NICKNAME, "-i"])
            .arg(ca)
            .arg("-d")
            .arg(format!("sql:{}", scratch.display()))
            .status()
            .unwrap();
        assert!(status.success());
        std::fs::copy(scratch.join("cert9.db"), db.join("cert9.db")).unwrap();
        std::fs::remove_dir_all(scratch).unwrap();
    }

    #[test]
    fn an_existing_sandbox_store_that_lost_its_trust_is_repaired() {
        let _spawns = crate::test_support::spawn_guard();
        if !certutil() {
            return;
        }
        let root = TempDir::new("trust-existing");
        let (paths, ca) = profile(&root);
        let own = database(&paths.home.join(".pki/nssdb"));
        let snap = database(&paths.home.join("snap/brave/current/.pki/nssdb"));
        let firefox = database(
            &paths
                .home
                .join("snap/firefox/common/.mozilla/firefox/abcd.default"),
        );
        lose_the_trust_signature(&snap, &ca, &paths.home.join("regressed-snap"));
        lose_the_trust_signature(&firefox, &ca, &paths.home.join("regressed-firefox"));
        assert_eq!(trust_flags(&snap).as_deref(), Some(",,"));
        assert_eq!(trust_flags(&firefox).as_deref(), Some(",,"));
        let tool = Certutil::system();

        let files =
            |db: &Path| ["cert9.db", "key4.db"].map(|name| std::fs::read(db.join(name)).unwrap());
        let before = [files(&own), files(&snap), files(&firefox)];
        let stores = super::status_with(&tool, &paths).unwrap();
        assert_eq!(stores.nss[1].status, StoreStatus::NeedsSync);
        assert_eq!(
            stores.firefox_profiles,
            FirefoxStores {
                profiles: 1,
                trusted: 0,
                unreadable: 0,
            }
        );
        assert_eq!([files(&own), files(&snap), files(&firefox)], before);

        let synced = super::sync_with(&tool, &paths, &ca);
        assert!(synced.failed.is_empty(), "{:?}", synced.failed);
        assert_eq!(trust_flags(&snap).as_deref(), Some("C,,"));
        assert_eq!(trust_flags(&firefox).as_deref(), Some("CT,C,C"));
        let stores = super::status_with(&tool, &paths).unwrap();
        assert!(
            stores
                .nss
                .iter()
                .all(|store| store.status == StoreStatus::Current),
            "{:?}",
            stores.nss
        );
        assert_eq!(stores.firefox_profiles.trusted, 1);
        let mut names: Vec<String> = std::fs::read_dir(&snap)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["cert9.db", "key4.db", "pkcs11.txt"]);
    }

    #[test]
    fn the_anchor_holds_the_folder_it_checked() {
        let root = TempDir::new("trust-anchor");
        let base = std::fs::canonicalize(root.path()).unwrap();
        let sandbox = base.join("sandbox");
        let store = sandbox.join("a/b");
        std::fs::create_dir_all(&store).unwrap();
        std::fs::write(store.join("cert9.db"), b"original").unwrap();
        std::fs::write(store.join("key4.db"), b"keys").unwrap();
        let held = Anchor::open(&sandbox, &store, false).unwrap().unwrap();

        std::fs::rename(sandbox.join("a"), sandbox.join("a-moved")).unwrap();
        let planted = base.join("planted");
        std::fs::create_dir_all(planted.join("b")).unwrap();
        std::fs::write(planted.join("b/cert9.db"), b"planted").unwrap();
        symlink(&planted, sandbox.join("a")).unwrap();

        let scratch = base.join("scratch");
        std::fs::create_dir(&scratch).unwrap();
        assert!(
            super::copy_in(&held, &scratch, "cert9.db")
                .unwrap()
                .is_some()
        );
        assert_eq!(
            std::fs::read(scratch.join("cert9.db")).unwrap(),
            b"original"
        );
        let error = Anchor::open(&sandbox, &store, false)
            .unwrap_err()
            .to_string();
        assert!(error.contains("symbolic link"), "{error}");

        let moved = sandbox.join("a-moved/b");
        std::fs::remove_file(moved.join("key4.db")).unwrap();
        symlink(planted.join("b/cert9.db"), moved.join("key4.db")).unwrap();
        let error = super::copy_in(&held, &scratch, "key4.db")
            .unwrap_err()
            .to_string();
        assert!(error.contains("symbolic link"), "{error}");
        assert!(!error.contains("/proc/self/fd"), "{error}");
    }

    #[test]
    fn certutil_is_taken_from_the_fixed_paths_only() {
        let root = TempDir::new("trust-tool");
        let missing = root.path().join("certutil");
        assert!(Certutil::first_of(&[&missing]).program.is_none());
        std::fs::write(&missing, "").unwrap();
        assert_eq!(Certutil::first_of(&[&missing]).program, Some(missing));
        assert!(
            super::CERTUTIL_PATHS
                .iter()
                .all(|path| Path::new(path).is_absolute())
        );
    }

    #[test]
    fn a_hanging_certutil_is_stopped_at_the_deadline() {
        use std::os::unix::fs::PermissionsExt as _;

        let _spawns = crate::test_support::spawn_guard();
        let root = TempDir::new("trust-hang");
        let dir = std::fs::canonicalize(root.path()).unwrap();
        let pid_file = dir.join("pid");
        let env_file = dir.join("env");
        let script = dir.join("certutil");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho $$ > '{}'\n/usr/bin/env > '{}'\nexec /bin/sleep 30\n",
                pid_file.display(),
                env_file.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let tool = Certutil {
            program: Some(script),
            timeout: std::time::Duration::from_millis(500),
        };

        let started = std::time::Instant::now();
        let error = tool.run(&dir, &["-L"], None).unwrap_err().to_string();
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        assert!(error.contains("timed out"), "{error}");
        let pid: u32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(
            !ck_sys::unix::process_exists(ck_sys::unix::Pid::new(pid).unwrap()).unwrap(),
            "the hanging certutil was killed and reaped"
        );
        let env = std::fs::read_to_string(&env_file).unwrap();
        assert!(
            !env.lines()
                .any(|line| line.starts_with("HOME=") || line.starts_with("CK_DEV")),
            "{env}"
        );
    }

    #[test]
    fn one_unreadable_firefox_root_costs_only_itself() {
        let _spawns = crate::test_support::spawn_guard();
        let root = TempDir::new("trust-firefox-roots");
        let (paths, ca) = profile(&root);
        let own = paths.home.join(".mozilla/firefox/aaaa.default");
        std::fs::create_dir_all(&own).unwrap();
        std::fs::write(own.join("cert9.db"), b"certs").unwrap();
        std::fs::write(own.join("key4.db"), b"keys").unwrap();
        let outside = paths.home.join("outside-firefox");
        std::fs::create_dir_all(outside.join("zzzz.default")).unwrap();
        std::fs::write(outside.join("zzzz.default/cert9.db"), b"outside").unwrap();
        let mozilla = paths.home.join("snap/firefox/common/.mozilla");
        std::fs::create_dir_all(&mozilla).unwrap();
        symlink(&outside, mozilla.join("firefox")).unwrap();
        let odd = paths
            .home
            .join(".var/app/org.mozilla.firefox/.mozilla/firefox/evil\u{1b}[2J");
        std::fs::create_dir_all(&odd).unwrap();
        std::fs::write(odd.join("cert9.db"), b"certs").unwrap();
        std::fs::write(odd.join("key4.db"), b"keys").unwrap();
        let fake = Fake::new(0);

        let stores = super::status_with(&fake, &paths).unwrap();
        assert_eq!(
            stores.firefox_profiles,
            FirefoxStores {
                profiles: 3,
                trusted: 0,
                unreadable: 1,
            }
        );

        let synced = super::sync_with(&fake, &paths, &ca);
        assert_eq!(
            synced.firefox_profiles, 2,
            "the user's own and the flatpak's"
        );
        assert_eq!(synced.failed.len(), 1, "{:?}", synced.failed);
        assert_eq!(synced.failed[0].store, "snap:firefox");
        assert!(
            synced.failed[0].reason.contains("symbolic link"),
            "{}",
            synced.failed[0].reason
        );
        assert_eq!(std::fs::read(own.join("cert9.db")).unwrap(), b"certs+ca");
        assert_eq!(
            std::fs::read(outside.join("zzzz.default/cert9.db")).unwrap(),
            b"outside"
        );
        assert!(
            fake.runs
                .borrow()
                .iter()
                .all(|dir| !dir.starts_with(&outside)),
            "{:?}",
            fake.runs.borrow()
        );
        let (profiles, _) = super::firefox_profiles(&paths.home);
        let labels: Vec<&str> = profiles
            .iter()
            .map(|profile| profile.label.as_str())
            .collect();
        assert!(
            labels.contains(&"flatpak:org.mozilla.firefox (evil\\u{1b}[2J)"),
            "{labels:?}"
        );
        assert!(labels.iter().all(|label| !label.contains('\u{1b}')));
    }

    #[test]
    fn a_fifo_or_oversized_database_is_refused_without_blocking() {
        let _spawns = crate::test_support::spawn_guard();
        let root = TempDir::new("trust-fifo");
        let (paths, ca) = profile(&root);
        let fifo = paths.home.join("snap/brave/current/.pki/nssdb");
        std::fs::create_dir_all(&fifo).unwrap();
        let made = Command::new("mkfifo")
            .arg(fifo.join("cert9.db"))
            .status()
            .unwrap();
        assert!(made.success());
        let big = paths.home.join(".var/app/com.brave.Browser/.pki/nssdb");
        std::fs::create_dir_all(&big).unwrap();
        std::fs::File::create(big.join("cert9.db"))
            .unwrap()
            .set_len(super::MAX_DB_BYTES + 1)
            .unwrap();
        let fake = Fake::new(0);

        let stores = super::status_with(&fake, &paths).unwrap();
        assert_eq!(stores.nss[1].status, StoreStatus::Unknown);
        assert_eq!(stores.nss[2].status, StoreStatus::Unknown);

        let synced = super::sync_with(&fake, &paths, &ca);
        assert_eq!(synced.failed.len(), 2, "{:?}", synced.failed);
        assert!(
            synced.failed[0].reason.contains("not a regular file"),
            "{}",
            synced.failed[0].reason
        );
        assert!(
            synced.failed[1].reason.contains("larger than"),
            "{}",
            synced.failed[1].reason
        );
        assert!(
            fake.runs
                .borrow()
                .iter()
                .all(|dir| dir == &paths.home.join(".pki/nssdb")),
            "{:?}",
            fake.runs.borrow()
        );
    }

    struct Browser<'a> {
        fake: &'a Fake,
        db: PathBuf,
    }

    impl Runner for Browser<'_> {
        fn run(
            &self,
            db: &Path,
            args: &[&str],
            file: Option<&Path>,
        ) -> crate::error::Result<Option<Output>> {
            if args.first() == Some(&"-A") {
                std::fs::write(self.db.join("cert9.db"), b"the browser wrote").unwrap();
            }
            self.fake.run(db, args, file)
        }
    }

    #[test]
    fn a_store_changed_meanwhile_or_mid_write_is_not_written_back() {
        let _spawns = crate::test_support::spawn_guard();
        let root = TempDir::new("trust-changed");
        let (paths, ca) = profile(&root);
        let db = paths.home.join("snap/brave/current/.pki/nssdb");
        std::fs::create_dir_all(&db).unwrap();
        std::fs::write(db.join("cert9.db"), b"certs").unwrap();
        std::fs::write(db.join("key4.db"), b"keys").unwrap();

        let fake = Fake::new(0);
        let browser = Browser {
            fake: &fake,
            db: db.clone(),
        };
        let synced = super::sync_with(&browser, &paths, &ca);
        assert_eq!(synced.failed.len(), 1, "{:?}", synced.failed);
        assert_eq!(synced.failed[0].store, "snap:brave");
        assert!(
            synced.failed[0].reason.contains("changed while"),
            "{}",
            synced.failed[0].reason
        );
        assert_eq!(
            std::fs::read(db.join("cert9.db")).unwrap(),
            b"the browser wrote"
        );
        assert_eq!(std::fs::read(db.join("key4.db")).unwrap(), b"keys");
        assert!(
            std::fs::read_dir(&db).unwrap().all(|entry| !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".ck-new.")),
            "no staged file is left beside the database"
        );

        std::fs::write(db.join("cert9.db-journal"), b"hot").unwrap();
        let fake = Fake::new(0);
        let synced = super::sync_with(&fake, &paths, &ca);
        assert_eq!(synced.failed.len(), 1, "{:?}", synced.failed);
        assert!(
            synced.failed[0]
                .reason
                .contains("unfinished database write"),
            "{}",
            synced.failed[0].reason
        );
        assert!(
            fake.runs
                .borrow()
                .iter()
                .all(|dir| dir == &paths.home.join(".pki/nssdb")),
            "{:?}",
            fake.runs.borrow()
        );
        assert_eq!(
            std::fs::read(db.join("cert9.db")).unwrap(),
            b"the browser wrote"
        );
    }

    /// Holds a POSIX write lock from another process, as Firefox does; our own lock would not
    /// show to our query. Python's `lockf` is `fcntl`, unlike `flock(1)`. Skips without python3.
    struct LockHolder(std::process::Child);

    impl LockHolder {
        fn hold(file: &Path) -> Option<Self> {
            use std::io::BufRead as _;

            const SCRIPT: &str = "import fcntl, sys\n\
                f = open(sys.argv[1], 'r+')\n\
                fcntl.lockf(f, fcntl.LOCK_EX)\n\
                print('locked', flush=True)\n\
                sys.stdin.read()\n";
            let child = match Command::new("python3")
                .args(["-I", "-c", SCRIPT])
                .arg(file)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
            {
                Ok(child) => child,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    eprintln!("skipped: python3 is not installed to hold a record lock");
                    return None;
                }
                Err(e) => panic!("python3: {e}"),
            };
            let mut holder = Self(child);
            let mut line = String::new();
            std::io::BufReader::new(holder.0.stdout.as_mut().unwrap())
                .read_line(&mut line)
                .unwrap();
            assert_eq!(line.trim(), "locked", "the lock holder did not start");
            Some(holder)
        }
    }

    impl Drop for LockHolder {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn snap_firefox_profile(paths: &Paths, name: &str) -> PathBuf {
        let profile = paths
            .home
            .join("snap/firefox/common/.mozilla/firefox")
            .join(name);
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(profile.join("cert9.db"), b"certs").unwrap();
        std::fs::write(profile.join("key4.db"), b"keys").unwrap();
        std::fs::write(profile.join(".parentlock"), b"").unwrap();
        profile
    }

    #[test]
    fn a_sandbox_firefox_profile_is_not_written_while_firefox_runs() {
        let _spawns = crate::test_support::spawn_guard();
        let root = TempDir::new("trust-firefox-lock");
        let (paths, ca) = profile(&root);
        let open = snap_firefox_profile(&paths, "aaaa.default");
        let closed = snap_firefox_profile(&paths, "bbbb.default-release");
        let Some(firefox) = LockHolder::hold(&open.join(".parentlock")) else {
            return;
        };
        let fake = Fake::new(0);

        let stores = super::status_with(&fake, &paths).unwrap();
        assert_eq!(stores.firefox_profiles.profiles, 2);
        assert_eq!(stores.firefox_profiles.unreadable, 0);

        let synced = super::sync_with(&fake, &paths, &ca);
        assert_eq!(synced.firefox_profiles, 1, "the closed profile still syncs");
        assert_eq!(synced.failed.len(), 1, "{:?}", synced.failed);
        assert_eq!(synced.failed[0].store, "snap:firefox (aaaa.default)");
        assert_eq!(
            synced.failed[0].reason,
            "Firefox is open — close it and try again"
        );
        assert_eq!(std::fs::read(open.join("cert9.db")).unwrap(), b"certs");
        assert_eq!(std::fs::read(open.join("key4.db")).unwrap(), b"keys");
        assert_eq!(std::fs::read(closed.join("key4.db")).unwrap(), b"keys+sig");

        drop(firefox);
        let synced = super::sync_with(&fake, &paths, &ca);
        assert!(synced.failed.is_empty(), "{:?}", synced.failed);
        assert_eq!(std::fs::read(open.join("key4.db")).unwrap(), b"keys+sig");
    }

    #[test]
    fn a_lock_link_firefox_left_behind_does_not_block_the_sync() {
        let _spawns = crate::test_support::spawn_guard();
        let root = TempDir::new("trust-firefox-stale");
        let (paths, ca) = profile(&root);
        let stale = snap_firefox_profile(&paths, "aaaa.default");
        symlink("127.0.1.1:+31213", stale.join("lock")).unwrap();
        let fresh = snap_firefox_profile(&paths, "bbbb.default-release");
        std::fs::remove_file(fresh.join(".parentlock")).unwrap();

        let synced = super::sync_with(&Fake::new(0), &paths, &ca);
        assert!(synced.failed.is_empty(), "{:?}", synced.failed);
        assert_eq!(synced.firefox_profiles, 2);
        assert_eq!(std::fs::read(stale.join("key4.db")).unwrap(), b"keys+sig");
        assert_eq!(std::fs::read(fresh.join("key4.db")).unwrap(), b"keys+sig");
    }

    #[test]
    fn a_firefox_parentlock_that_cannot_be_checked_refuses_the_profile() {
        let _spawns = crate::test_support::spawn_guard();
        use std::os::unix::fs::PermissionsExt as _;

        let root = TempDir::new("trust-firefox-parentlock");
        let (paths, ca) = profile(&root);
        let linked = snap_firefox_profile(&paths, "aaaa.linked");
        std::fs::remove_file(linked.join(".parentlock")).unwrap();
        std::fs::write(linked.join("elsewhere"), b"").unwrap();
        symlink("elsewhere", linked.join(".parentlock")).unwrap();
        let folder = snap_firefox_profile(&paths, "bbbb.folder");
        std::fs::remove_file(folder.join(".parentlock")).unwrap();
        std::fs::create_dir(folder.join(".parentlock")).unwrap();
        // Root reads it anyway, so this case runs only as a user.
        let unreadable = snap_firefox_profile(&paths, "cccc.unreadable");
        let as_user = ck_sys::unix::effective_uid() != 0;
        if as_user {
            std::fs::set_permissions(
                unreadable.join(".parentlock"),
                std::fs::Permissions::from_mode(0o000),
            )
            .unwrap();
        }

        let synced = super::sync_with(&Fake::new(0), &paths, &ca);
        let failed: Vec<(&str, &str)> = synced
            .failed
            .iter()
            .map(|failure| (failure.store.as_str(), failure.reason.as_str()))
            .collect();
        assert_eq!(failed.len(), if as_user { 3 } else { 2 }, "{failed:?}");
        assert_eq!(failed[0].0, "snap:firefox (aaaa.linked)");
        assert!(
            failed[0].1.contains("it is a symbolic link"),
            "{}",
            failed[0].1
        );
        assert_eq!(failed[1].0, "snap:firefox (bbbb.folder)");
        assert!(
            failed[1].1.contains("not a regular file"),
            "{}",
            failed[1].1
        );
        if as_user {
            assert_eq!(failed[2].0, "snap:firefox (cccc.unreadable)");
            assert!(
                failed[2]
                    .1
                    .contains("could not check whether Firefox is open"),
                "{}",
                failed[2].1
            );
            assert!(failed[2].1.contains(".parentlock"), "{}", failed[2].1);
        }
        for profile in [&linked, &folder] {
            assert_eq!(std::fs::read(profile.join("key4.db")).unwrap(), b"keys");
        }
        if as_user {
            assert_eq!(std::fs::read(unreadable.join("key4.db")).unwrap(), b"keys");
        }
    }

    #[test]
    fn each_existing_nss_folder_is_used_and_the_legacy_one_is_never_added() {
        let _spawns = crate::test_support::spawn_guard();
        let root = TempDir::new("trust-xdg");
        let (paths, ca) = profile(&root);
        let home = paths.home.clone();
        let own = home.join(".local/share/pki/nssdb");
        let snap = home.join("snap/brave/current");
        let flatpak = home.join(".var/app/com.brave.Browser");
        for db in [
            own.clone(),
            snap.join(".local/share/pki/nssdb"),
            snap.join(".pki/nssdb"),
            flatpak.join("data/pki/nssdb"),
        ] {
            std::fs::create_dir_all(&db).unwrap();
            std::fs::write(db.join("cert9.db"), b"certs").unwrap();
            std::fs::write(db.join("key4.db"), b"keys").unwrap();
        }
        let homes = super::browser_homes(&home).unwrap();
        let stores: Vec<(String, PathBuf)> = super::nss_stores(&homes)
            .into_iter()
            .map(|store| (store.label, store.dir))
            .collect();
        assert_eq!(
            stores,
            [
                ("browsers".to_owned(), own.clone()),
                ("snap:brave".to_owned(), snap.join(".local/share/pki/nssdb")),
                ("snap:brave (.pki)".to_owned(), snap.join(".pki/nssdb")),
                (
                    "flatpak:com.brave.Browser".to_owned(),
                    flatpak.join("data/pki/nssdb")
                ),
            ]
        );

        let synced = super::sync_with(&Fake::new(0), &paths, &ca);
        assert!(synced.failed.is_empty(), "{:?}", synced.failed);
        assert_eq!(synced.browser_databases, 4);
        for db in [
            snap.join(".local/share/pki/nssdb"),
            snap.join(".pki/nssdb"),
            flatpak.join("data/pki/nssdb"),
        ] {
            assert_eq!(std::fs::read(db.join("cert9.db")).unwrap(), b"certs+ca");
        }
        assert!(!home.join(".pki").exists());
        assert!(!flatpak.join(".pki").exists());
    }

    #[test]
    fn the_sandbox_stores_share_one_time_budget() {
        let _spawns = crate::test_support::spawn_guard();
        let root = TempDir::new("trust-budget");
        let (paths, ca) = profile(&root);
        let own = paths.home.join(".pki/nssdb");
        let snap = paths.home.join("snap/brave/current/.pki/nssdb");
        for db in [&own, &snap] {
            std::fs::create_dir_all(db).unwrap();
            std::fs::write(db.join("cert9.db"), b"certs").unwrap();
            std::fs::write(db.join("key4.db"), b"keys").unwrap();
        }
        let fake = Fake::new(1);

        let stores = super::status_within(&fake, &paths, std::time::Duration::ZERO).unwrap();
        assert_eq!(stores.nss[0].status, StoreStatus::Current);
        assert_eq!(stores.nss[1].status, StoreStatus::Unknown);
        let synced = super::sync_within(&fake, &paths, &ca, std::time::Duration::ZERO);
        assert_eq!(synced.browser_databases, 1);
        assert_eq!(synced.failed.len(), 1, "{:?}", synced.failed);
        assert_eq!(synced.failed[0].store, "snap:brave");
        assert!(
            synced.failed[0].reason.contains("time budget"),
            "{}",
            synced.failed[0].reason
        );
        assert_eq!(std::fs::read(snap.join("cert9.db")).unwrap(), b"certs");
    }

    /// A hostile `certutil`: slow, and our CA never goes away. Only private copies are slow.
    struct Stuck {
        under: PathBuf,
        runs: Cell<usize>,
    }

    impl Runner for Stuck {
        fn run(
            &self,
            db: &Path,
            args: &[&str],
            _file: Option<&Path>,
        ) -> crate::error::Result<Option<Output>> {
            if !db.starts_with(&self.under) {
                return Ok(Some(Fake::output(0, b"")));
            }
            self.runs.set(self.runs.get() + 1);
            std::thread::sleep(std::time::Duration::from_millis(50));
            let stdout = match args {
                ["-L"] => LISTING_WITH_CA.as_bytes(),
                _ => b"",
            };
            Ok(Some(Fake::output(0, stdout)))
        }
    }

    #[test]
    fn a_store_that_never_finishes_is_stopped_at_the_budget() {
        let _spawns = crate::test_support::spawn_guard();
        let root = TempDir::new("trust-stuck");
        let (paths, ca) = profile(&root);
        let db = paths.home.join("snap/brave/current/.pki/nssdb");
        std::fs::create_dir_all(&db).unwrap();
        std::fs::write(db.join("cert9.db"), b"certs").unwrap();
        std::fs::write(db.join("key4.db"), b"keys").unwrap();
        let stuck = Stuck {
            under: super::scratch_root(&paths),
            runs: Cell::new(0),
        };
        let budget = std::time::Duration::from_millis(300);

        let started = std::time::Instant::now();
        let synced = super::sync_within(&stuck, &paths, &ca, budget);
        let took = started.elapsed();
        // Far below the 32 runs (1.6 s) the removal loop would take.
        assert!(
            took < budget + std::time::Duration::from_millis(550),
            "{took:?}, {} runs",
            stuck.runs.get()
        );
        assert_eq!(synced.failed.len(), 1, "{:?}", synced.failed);
        assert!(
            synced.failed[0].reason.contains("time budget"),
            "{}",
            synced.failed[0].reason
        );
        assert_eq!(std::fs::read(db.join("cert9.db")).unwrap(), b"certs");
    }

    #[test]
    fn a_firefox_folder_stops_at_its_first_timeout() {
        let _spawns = crate::test_support::spawn_guard();
        let root = TempDir::new("trust-firefox-timeout");
        let (paths, ca) = profile(&root);
        let firefox = paths.home.join("snap/firefox/common/.mozilla/firefox");
        for name in ["aaaa.default", "bbbb.default-release"] {
            let profile = firefox.join(name);
            std::fs::create_dir_all(&profile).unwrap();
            std::fs::write(profile.join("cert9.db"), b"certs").unwrap();
            std::fs::write(profile.join("key4.db"), b"keys").unwrap();
        }
        let mut fake = Fake::new(0);
        fake.hangs = true;

        let stores = super::status_with(&fake, &paths).unwrap();
        assert_eq!(stores.firefox_profiles.unreadable, 2);
        assert_eq!(fake.runs.borrow().len(), 1, "the second profile never ran");

        let synced = super::sync_with(&fake, &paths, &ca);
        let reasons: Vec<&str> = synced
            .failed
            .iter()
            .filter(|failure| failure.store.starts_with("snap:firefox"))
            .map(|failure| failure.reason.as_str())
            .collect();
        assert_eq!(reasons.len(), 2, "{:?}", synced.failed);
        assert!(reasons[0].contains("timed out"), "{}", reasons[0]);
        assert!(reasons[1].contains("earlier profile"), "{}", reasons[1]);
    }

    #[test]
    fn a_database_another_process_holds_open_is_not_replaced() {
        let _spawns = crate::test_support::spawn_guard();
        let root = TempDir::new("trust-held");
        let (paths, ca) = profile(&root);
        let db = paths.home.join("snap/brave/current/.pki/nssdb");
        std::fs::create_dir_all(&db).unwrap();
        std::fs::write(db.join("cert9.db"), b"certs").unwrap();
        std::fs::write(db.join("key4.db"), b"keys").unwrap();
        let mut browser = Command::new("/bin/sh")
            .arg("-c")
            .arg("exec 3<\"$1\"; exec /bin/sleep 30")
            .arg("sh")
            .arg(db.join("cert9.db"))
            .spawn()
            .unwrap();
        let fds = PathBuf::from(format!("/proc/{}/fd/3", browser.id()));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::fs::read_link(&fds).map_or(true, |target| !target.ends_with("cert9.db")) {
            assert!(
                std::time::Instant::now() < deadline,
                "the holder never opened it"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        let synced = super::sync_with(&Fake::new(0), &paths, &ca);
        let _ = browser.kill();
        let _ = browser.wait();
        assert_eq!(synced.failed.len(), 1, "{:?}", synced.failed);
        assert!(
            synced.failed[0]
                .reason
                .contains("the browser is open — close it and sync again"),
            "{}",
            synced.failed[0].reason
        );
        assert_eq!(std::fs::read(db.join("cert9.db")).unwrap(), b"certs");
        assert_eq!(std::fs::read(db.join("key4.db")).unwrap(), b"keys");
    }

    #[test]
    fn the_printed_certificates_are_compared_block_by_block() {
        let root = TempDir::new("trust-pem");
        let ca = fixture_ca(root.path());
        assert!(super::same_pem(FIXTURE_CA.as_bytes(), &ca));
        let twice = format!("{FIXTURE_CA}{FIXTURE_CA}");
        assert!(!super::same_pem(twice.as_bytes(), &ca));
        let backwards = format!("-----END CERTIFICATE-----\n{FIXTURE_CA}");
        assert!(super::same_pem(backwards.as_bytes(), &ca));
        assert!(!super::same_pem(
            b"-----END CERTIFICATE----- -----BEGIN CERTIFICATE-----",
            &ca
        ));
    }

    #[test]
    fn the_copies_of_a_process_that_is_gone_are_swept() {
        let root = TempDir::new("trust-sweep");
        let scratch = std::fs::canonicalize(root.path())
            .unwrap()
            .join("trust-scratch");
        crate::layout::ensure_private_dir(&scratch).unwrap();
        // No pid this high runs.
        let gone = scratch.join(format!("{}.0", i32::MAX));
        std::fs::create_dir(&gone).unwrap();
        std::fs::write(gone.join("cert9.db"), b"left behind").unwrap();
        let ours = scratch.join(format!("{}.999999", std::process::id()));
        std::fs::create_dir(&ours).unwrap();
        let other = scratch.join("not-a-copy");
        std::fs::create_dir(&other).unwrap();

        let old = scratch.join(format!("{}.999998", std::process::id()));
        std::fs::create_dir(&old).unwrap();
        std::fs::File::open(&old)
            .unwrap()
            .set_modified(
                std::time::SystemTime::now() - std::time::Duration::from_secs(2 * 60 * 60),
            )
            .unwrap();

        let copy = super::Scratch::new(&scratch).unwrap();
        assert!(!gone.exists(), "a gone process's copy is swept");
        assert!(!old.exists(), "an hour-old copy is swept");
        assert!(ours.exists(), "this process's own copies stay");
        assert!(other.exists(), "a folder that is no copy stays");
        drop(copy);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod link_tests {
    use std::os::unix::fs::symlink;

    use crate::test_support::TempDir;

    #[test]
    fn only_the_links_to_our_file_are_removed() {
        let dir = TempDir::new("trust-links");
        let installed = dir.path().join("ck-dev-ca.crt");
        std::fs::write(&installed, "the CA").unwrap();
        let name_link = dir.path().join("ck-dev-ca.pem");
        let hash_link = dir.path().join("79d0e99f.0");
        let absolute_hash_link = dir.path().join("79d0e99f.1");
        let foreign = dir.path().join("other-ca.pem");
        let foreign_hash = dir.path().join("0a1b2c3d.0");
        symlink(&installed, &name_link).unwrap();
        symlink("ck-dev-ca.pem", &hash_link).unwrap();
        symlink(&name_link, &absolute_hash_link).unwrap();
        symlink(dir.path().join("other-ca.crt"), &foreign).unwrap();
        symlink("other-ca.pem", &foreign_hash).unwrap();
        let bundle = dir.path().join("ca-certificates.crt");
        std::fs::write(&bundle, "bundle").unwrap();

        super::remove_links(dir.path(), &installed).unwrap();

        for (link, what) in [
            (&name_link, "the name link"),
            (&hash_link, "the hash link"),
            (&absolute_hash_link, "an absolute hash link"),
        ] {
            assert!(std::fs::symlink_metadata(link).is_err(), "{what} is gone");
        }
        for (link, what) in [
            (&foreign, "a foreign link"),
            (&foreign_hash, "a foreign hash link"),
        ] {
            assert!(std::fs::symlink_metadata(link).is_ok(), "{what} stays");
        }
        assert!(
            installed.exists(),
            "the installed file itself is not touched"
        );
        assert!(bundle.exists(), "a regular file in the folder stays");
    }

    #[test]
    fn the_installed_ca_is_world_readable() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = TempDir::new("trust-install");
        let installed = dir.path().join("ck-dev-ca.crt");
        std::fs::write(&installed, "an older CA").unwrap();

        super::install_file(&installed, b"the CA").unwrap();

        assert_eq!(std::fs::read(&installed).unwrap(), b"the CA");
        assert_eq!(
            std::fs::metadata(&installed).unwrap().permissions().mode() & 0o777,
            0o644
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn the_bundle_is_refreshed_whatever_happened_before() {
        let dir = TempDir::new("trust-remove-refresh");
        let installed = dir.path().join("ck-dev-ca.crt");
        let refreshed = std::cell::Cell::new(0);
        let refresh = || {
            refreshed.set(refreshed.get() + 1);
            Ok(())
        };

        super::remove_in(dir.path(), &installed, refresh).unwrap();
        assert_eq!(refreshed.get(), 1, "the file was already gone");

        std::fs::write(&installed, "the CA").unwrap();
        let not_a_dir = dir.path().join("certs");
        std::fs::write(&not_a_dir, "").unwrap();
        let error = super::remove_in(&not_a_dir, &installed, refresh).unwrap_err();
        assert!(error.to_string().contains("cannot list"), "{error}");
        assert!(!installed.exists());
        assert_eq!(refreshed.get(), 2);
    }

    #[test]
    fn a_dangling_hash_link_goes_and_a_foreign_name_link_stays() {
        let stale = TempDir::new("trust-links-stale");
        let hash_link = stale.path().join("79d0e99f.0");
        symlink("ck-dev-ca.pem", &hash_link).unwrap();

        super::remove_links(stale.path(), &stale.path().join("ck-dev-ca.crt")).unwrap();

        assert!(
            std::fs::symlink_metadata(&hash_link).is_err(),
            "the dangling hash link is gone"
        );

        let foreign = TempDir::new("trust-links-foreign");
        let name_link = foreign.path().join("ck-dev-ca.pem");
        let hash_link = foreign.path().join("79d0e99f.0");
        symlink(foreign.path().join("someone-else.crt"), &name_link).unwrap();
        symlink("ck-dev-ca.pem", &hash_link).unwrap();

        super::remove_links(foreign.path(), &foreign.path().join("ck-dev-ca.crt")).unwrap();

        assert!(
            std::fs::symlink_metadata(&name_link).is_ok(),
            "a name link to another file stays"
        );
        assert!(
            std::fs::symlink_metadata(&hash_link).is_ok(),
            "its hash link stays"
        );
    }
}
