//! The trust stores (round 23, D30): the local CA installed on an explicit
//! sync, never at service start, into every store a browser on Linux reads.
//!
//! The contract every future round keeps:
//!
//! - The CA is installed only as `ck-dev-ca.crt` in the system's local
//!   folder, only by the `trust-apply` helper flag, and only after the
//!   caller proved the file carries our `.test`-only CA profile
//!   (`ck_certs::validate_ca_profile`): a local user cannot make root
//!   trust an arbitrary certificate, because the profile a planted file
//!   must match can only ever speak for `.test`.
//! - The same one click also imports the CA into every browser NSS database
//!   — the user's own `~/.pki/nssdb`, and the one inside each snap or
//!   flatpak Chromium-family browser's sandbox home — and into every Firefox
//!   profile (the deb's, the snap's and the flatpak's), all as the user and
//!   without elevation. The system store alone leaves Chrome, Brave and Edge
//!   warning, which is not a trust flow a user should have to finish by
//!   hand.
//! - Removal is the user's: `ck trust remove` takes the CA out of all the
//!   stores and refreshes the system bundle.
//!
//! Round 24: [`status`] reports each store on its own ([`TrustStores`]), and
//! [`browser_homes`] adds a snap/flatpak browser's sandbox home, whose
//! `.pki/nssdb` is the store that browser actually reads.
//!
//! **A sandbox store is never opened in place** (round 24 review, H1). A
//! confined snap or flatpak app can write its own home, and `certutil -d
//! sql:<dir>` loads every `library=` line of `<dir>/pkcs11.txt` — so running
//! the unconfined `certutil` on that folder would run the app's code outside
//! its sandbox. Every store under `~/snap` or `~/.var/app` is therefore
//! reached through an [`Anchor`] (round 24 re-audit, L-A): the folders from
//! the sandbox home down are opened one at a time through the descriptor of
//! the one above, never following a link, each proved a folder this user
//! owns, and everything inside the store folder is then opened, created and
//! renamed through that held descriptor. `cert9.db` and `key4.db` — never
//! `pkcs11.txt` — are copied out (regular files this user owns, at most
//! 64 MiB, no FIFO waited on: M-A) into a private 0700 folder under the data
//! folder, and `certutil` runs there. A change goes back as **both** files
//! (H-A: NSS signs a certificate's trust in `key4.db`, so a `cert9.db` alone
//! reads as untrusted), each a new file renamed over the old one, `key4.db`
//! first, and only while neither file changed since the copy and no SQLite
//! write is unfinished beside them. A store that fails any check reads as
//! `unknown` and is left alone. The user's own `~/.pki/nssdb` and
//! `~/.mozilla/firefox` are opened in place, as before.
//!
//! A store counts as trusted only when our row's SSL trust holds `C`; a CA
//! listed without it needs a sync (H-A). Every `certutil` run is the
//! absolute `/usr/bin/certutil` (else an absolute `PATH` folder's) with an
//! empty environment, and is killed after 10 s (M-A, L-F).
//!
//! Each user-level store is best-effort (M3): one that fails is recorded in
//! [`UserStores::failed`], and the others — and the elevated system step —
//! still run.

#[cfg(target_os = "linux")]
use std::{
    cell::Cell,
    ffi::OsString,
    io::{Read, Write as _},
    os::fd::AsRawFd as _,
    os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _},
    path::Component,
    process::{Output, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant},
};
use std::{fs, io, path::Path, path::PathBuf, process::Command};

use serde::Serialize;

#[cfg(target_os = "linux")]
use crate::error::escape_untrusted;
use crate::error::{Error, Result};
use crate::paths::Paths;

/// The one file name CK Dev owns in the system's local certificate folder.
pub const INSTALLED_NAME: &str = "ck-dev-ca.crt";

/// The nickname the CA carries in the NSS databases — the same name as
/// `ck-certs`' common name, spelled here because `ck-core` cannot depend
/// on `ck-certs`.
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
    /// The store answers to our name but holds other bytes (another
    /// profile's CA, or one from before this CA was reissued).
    NeedsSync,
    /// Nothing under our name.
    NotInstalled,
    /// The store cannot be read here: `certutil` is not installed, or a
    /// database cannot be opened. The panel must not claim trust.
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
    /// One verdict over every store that exists here, for callers that only
    /// have room for one word (the CLI's `status` field, the old bridge).
    ///
    /// Every store current is `Current`; any store current or stale while
    /// another is not is `NeedsSync` (a partial trust is the thing the
    /// per-store panel exists to explain); nothing anywhere is
    /// `NotInstalled`; the rest — unreadable stores — is `Unknown`. A
    /// machine without Firefox has no Firefox store to be missing from.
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

/// A browser home and the NSS databases in it: the legacy `.pki/nssdb` and
/// the XDG `<data>/pki/nssdb` that current NSS and Chromium use (final
/// re-audit M-1: the snap Brave on the owner's machine reads
/// `.local/share/pki/nssdb`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserHome {
    /// `browsers`, `snap:<app>` or `flatpak:<id>`.
    pub label: String,
    /// The home that browser sees as `$HOME`.
    pub home: PathBuf,
    /// The folder that browser sees as `$XDG_DATA_HOME`: `.local/share` in
    /// the user's and a snap's home, `data` in a flatpak's.
    pub data: PathBuf,
    /// The sandbox folder the app itself may write — the same as `home` for
    /// a snap or flatpak browser, `None` for the user's own home. A store
    /// inside a sandbox is only ever worked on as a private copy.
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

    /// The NSS database folders to work on: each of the two that exists
    /// (both when both do), else the one a sync creates — the XDG folder in
    /// a sandbox, what current Chromium and NSS create there, and
    /// `~/.pki/nssdb` in the user's own home, which deb Chromium browsers
    /// still read. The legacy folder is never created beside an XDG one.
    /// Existence is an `lstat`: a planted link counts, and is then refused
    /// out loud by the anchored walk.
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

/// Every home whose NSS database a browser on this machine reads: this
/// user's own, plus the sandbox home of each snap and flatpak app that is a
/// known Chromium-family browser. Any other app is left alone, whatever its
/// home holds (H1: an app's own `.pki` is not a reason to touch it).
///
/// The user's own home comes first even before `~/.pki` exists — the sync
/// creates that database, as it always has.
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

/// The home a snap or flatpak app sees as `$HOME`, resolved, when it is a
/// real folder this user owns. A snap's is its `current` link (snapd keeps
/// it), which must resolve inside the app's own folder; a flatpak's is the
/// app folder itself. Nothing below the home is trusted here: each use
/// checks every folder again.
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

/// The directories directly inside `dir`, sorted by name. A missing `dir`
/// has none. A link is not a directory here.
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

/// Every store, read without elevation: the system store, each browser NSS
/// database, and the Firefox profiles.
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

/// Whether the system store holds exactly this profile's CA. Reading the
/// installed file needs no elevation: the folder is world-readable. The
/// site setup asks only this, so a browser store that cannot be read never
/// forces a prompt.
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

/// Copies already-validated CA bytes into the system's local folder and
/// refreshes the bundle. Runs as root, from the `trust-apply` helper. The
/// bytes are the ones the caller read once and proved against the
/// `.test`-only profile — this never re-opens any path, so nothing can
/// change under the source between the check and the write, and a local
/// user cannot make root trust anything wider.
#[cfg(target_os = "linux")]
pub fn install(bytes: &[u8]) -> Result<()> {
    let installed = installed_path();
    let dir = installed
        .parent()
        .ok_or_else(|| Error::Internal(format!("{} has no parent folder", installed.display())))?;
    // Same folder, same name, hidden temporary: the bundle never sees a
    // half-written certificate, and the rename is atomic.
    let tmp = dir.join(format!(".{INSTALLED_NAME}.ck-new"));
    fs::write(&tmp, bytes).map_err(|e| Error::io("write", &tmp, e))?;
    fs::rename(&tmp, &installed).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        Error::io("install", &installed, e)
    })?;
    refresh_bundle()
}

/// Where `update-ca-certificates` keeps the per-certificate links it makes.
#[cfg(target_os = "linux")]
pub const SYSTEM_LINKS_DIR: &str = "/etc/ssl/certs";

/// Removes the links `update-ca-certificates` made for our file: the name
/// link (`ck-dev-ca.pem`, pointing at the installed file) and the hash link
/// `openssl rehash` derived from it (`<hash>.0`, pointing at the name link
/// by its bare name). The bundle refresh does not clean them — it only
/// looks at the folder it reads, and our file is already gone, so its own
/// change counter stays at zero — and they would otherwise dangle in
/// `/etc/ssl/certs` forever.
///
/// Only symlinks are touched, and only two kinds: those whose target is
/// exactly our installed path, and those whose target is exactly the name
/// link (bare or absolute). The second kind goes even when the name link is
/// already gone, so a hash link an earlier removal left dangling is still
/// taken; a name link that points at another file is not ours, and its hash
/// links stay.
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
    // Decided before any link goes: the folder's order is unspecified.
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
        // A folder holds files too; only links are ours to remove.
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

/// Removes the installed CA, its links and refreshes the bundle. Runs as
/// root, from the `trust-remove` helper. The file goes by name: a foreign
/// file at CK Dev's reserved name is exactly the thing worth removing.
#[cfg(target_os = "linux")]
pub fn remove() -> Result<()> {
    remove_in(
        Path::new(SYSTEM_LINKS_DIR),
        &installed_path(),
        refresh_bundle,
    )
}

/// [`remove`] on any folder. The bundle is refreshed every time, also when
/// the file was already gone or a link could not be removed, so the bundle
/// never keeps a CA whose file is gone; the first error is returned.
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

/// Merges the local folder into the system bundle. `update-ca-certificates`
/// is Debian and Ubuntu's tool, and it lives in `/usr/sbin` — a stripped
/// root environment (pkexec) has no `/usr/sbin` on PATH, so the absolute
/// paths come first and the bare name is only the last resort for a dev
/// machine where the tool may sit elsewhere.
#[cfg(target_os = "linux")]
fn refresh_bundle() -> Result<()> {
    let tools = [
        "/usr/sbin/update-ca-certificates",
        "/sbin/update-ca-certificates",
        "update-ca-certificates",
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
            // The next known location is tried before giving up.
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(Error::os("run update-ca-certificates", e)),
        }
    }
    Err(Error::Internal(
        "update-ca-certificates cannot be found (looked in /usr/sbin, /sbin and PATH); \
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

/// How many certificates under our nickname one cleanup deletes before it
/// gives up (L2). An import leaves one; this only bounds a store another
/// tool filled.
#[cfg(target_os = "linux")]
const MAX_DUPLICATES: usize = 16;

/// How long one `certutil` run may take before it is killed (re-audit M-A):
/// a hostile `cert9.db` (an endless recursive view) would otherwise hold a
/// status read, or the engine gate of a sync, forever. A real run takes
/// well under a second.
#[cfg(target_os = "linux")]
const CERTUTIL_TIMEOUT: Duration = Duration::from_secs(10);

/// How often the runner checks whether `certutil` has exited.
#[cfg(target_os = "linux")]
const CERTUTIL_POLL: Duration = Duration::from_millis(10);

/// The most bytes of one `certutil` output stream kept; the rest is read
/// and dropped, so the tool never blocks on a full pipe.
#[cfg(target_os = "linux")]
const MAX_OUTPUT: u64 = 4 * 1024 * 1024;

/// The largest sandbox database file CK Dev copies (M-A). A browser's own
/// `cert9.db` or `key4.db` is a few hundred KiB.
#[cfg(target_os = "linux")]
const MAX_DB_BYTES: u64 = 64 * 1024 * 1024;

/// The most profiles read from one Firefox root (M-A), and the most
/// entries listed to find them.
#[cfg(target_os = "linux")]
const MAX_PROFILES: usize = 32;
#[cfg(target_os = "linux")]
const MAX_ROOT_ENTRIES: usize = 1024;

/// The files an unfinished SQLite write leaves beside a database. A copy
/// taken while one exists is not the database the browser will see once it
/// rolls the write back, so a sync or removal refuses the store instead.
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

/// How long the sandbox stores of one status read, sync or removal may
/// take in all (final re-audit M-3). The user's own stores always run.
/// Every `certutil` run of a sandbox store is clipped to it.
#[cfg(target_os = "linux")]
const SANDBOX_BUDGET: Duration = Duration::from_secs(30);

/// The most of [`SANDBOX_BUDGET`] one sandbox home (or Firefox sandbox)
/// may use, so one hostile app cannot starve the others.
#[cfg(target_os = "linux")]
const SANDBOX_HOME_SHARE: Duration = Duration::from_secs(10);

/// The most one scan of the open files of this user's processes may take
/// before the write-back fails closed.
#[cfg(target_os = "linux")]
const HELD_OPEN_LIMIT: Duration = Duration::from_secs(2);

/// The folder under the data folder that holds the private copies of
/// sandbox stores: `<data>/trust-scratch/<pid>.<n>/`, each 0700 and removed
/// when its operation ends (or by the next run, after a crash).
#[cfg(target_os = "linux")]
const SCRATCH_DIR: &str = "trust-scratch";

#[cfg(target_os = "linux")]
fn scratch_root(paths: &Paths) -> PathBuf {
    paths.data.join(SCRATCH_DIR)
}

/// Runs one `certutil` command against one database folder. [`Certutil`]
/// is the real tool; the tests use a recording fake, which is how they
/// prove a sandbox's own folder never reaches `certutil`.
#[cfg(target_os = "linux")]
trait Runner {
    /// `certutil -d sql:<db> <args> [file]`, its output captured and its
    /// stdin closed. `Ok(None)` when `certutil` is not installed.
    fn run(&self, db: &Path, args: &[&str], file: Option<&Path>) -> Result<Option<Output>>;

    /// [`Runner::run`], stopped by `until` as well as by the tool's own
    /// limit (a sandbox store's share of the time budget). A fake runner
    /// ignores it; [`Watch`] refuses a run once `until` has passed.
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

/// `certutil` is `libnss3-tools`, which the deb depends on; a bare dev
/// machine may not have it, and every caller treats `None` as "skipped"
/// rather than failing a sync whose system-store half worked.
///
/// It is run by absolute path (re-audit L-F) with an empty environment —
/// NSS needs none of it with `-d` given — and is killed at [`Self::timeout`].
#[cfg(target_os = "linux")]
struct Certutil {
    /// `None` when no `certutil` was found.
    program: Option<PathBuf>,
    timeout: Duration,
}

#[cfg(target_os = "linux")]
impl Certutil {
    /// The installed tool: `/usr/bin/certutil` (where `libnss3-tools` puts
    /// it), else the first `certutil` in an absolute `PATH` folder. A
    /// relative `PATH` entry is never searched, so the working folder never
    /// supplies the tool.
    fn system() -> Self {
        let fixed = Path::new("/usr/bin/certutil");
        let program = if fixed.is_file() {
            Some(fixed.to_path_buf())
        } else {
            std::env::var_os("PATH").and_then(|path| {
                std::env::split_paths(&path)
                    .filter(|dir| dir.is_absolute())
                    .map(|dir| dir.join("certutil"))
                    .find(|candidate| candidate.is_file())
            })
        };
        Self {
            program,
            timeout: CERTUTIL_TIMEOUT,
        }
    }
}

/// Reads one output pipe to its end on its own thread, keeping the first
/// [`MAX_OUTPUT`] bytes.
#[cfg(target_os = "linux")]
fn drain<R: Read + Send + 'static>(pipe: Option<R>) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut kept = Vec::new();
        if let Some(mut pipe) = pipe {
            // A read error only shortens the captured text.
            let _ = pipe.by_ref().take(MAX_OUTPUT).read_to_end(&mut kept);
            let _ = io::copy(&mut pipe, &mut io::sink());
        }
        kept
    })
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
        // The run's limit: the tool's own, clipped to the store's budget.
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
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(Error::os("run certutil", e)),
        };
        let stdout = drain(child.stdout.take());
        let stderr = drain(child.stderr.take());
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() >= deadline => {
                    // Killed and reaped; the readers end with the pipes.
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(Error::Timeout(
                        "certutil, which was stopped; CK Dev leaves this store alone",
                    ));
                }
                Ok(None) => thread::sleep(CERTUTIL_POLL),
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(Error::os("wait for certutil", e));
                }
            }
        };
        Ok(Some(Output {
            status,
            stdout: stdout.join().unwrap_or_default(),
            stderr: stderr.join().unwrap_or_default(),
        }))
    }
}

/// A failed `certutil` run, with the first line it printed. That line can
/// quote a path a sandbox app chose; [`NssStore::failure`] escapes the whole
/// reason before it reaches any output.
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
    /// A row whose SSL trust lacks `C`: the certificate is there but a
    /// browser does not trust it for TLS (re-audit H-A: a `cert9.db` whose
    /// trust signature in `key4.db` does not match lists as `,,`).
    Untrusted,
    /// Every row for our nickname is trusted as a TLS CA.
    Trusted,
}

/// Lists the database and reads our row. `None` without `certutil`; an
/// error when the database cannot be read (L3: `certutil -L -n` exits the
/// same for "no such nickname" and "bad database", so the whole list is
/// read and searched instead).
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

/// Our row in `certutil -L`'s table, matched on the exact nickname. A row
/// is the nickname, padding, then the trust flags (`SSL,S/MIME,JAR/XPI`),
/// which hold no spaces; the SSL field must hold `C` (a trusted CA).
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

/// Whether the certificate under our nickname is this profile's exact CA.
/// Called only after [`listed`] found the nickname.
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

/// Deletes every certificate under our nickname (L2): `certutil -D` takes
/// one at a time, and an older CA under the same name would otherwise
/// survive an import beside the new one. `Some(true)` when anything was
/// deleted, `None` without `certutil`.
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

/// Creates an empty database in `db`: `certutil -A` will not create one
/// itself. `None` without `certutil`.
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

/// Every PEM certificate block of `text`, in order, each with every space
/// and newline removed, so the comparison does not depend on the two
/// writers' line wrapping. An END before its BEGIN is skipped, never
/// sliced backwards.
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

/// Whether `certutil` printed exactly the certificate in `ca`: every block
/// is compared, so a second certificate under our name is not current.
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

/// Why `entry` could not be opened without following a link: the reason
/// its `lstat` gives (Linux reports a link opened with `O_DIRECTORY |
/// O_NOFOLLOW` as "not a folder", so the message comes from here), else the
/// error itself. `shown` names it.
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

/// A folder inside a sandbox, held open (re-audit L-A). It was reached from
/// the sandbox root one folder at a time, each opened through the
/// descriptor of the one above with `O_DIRECTORY | O_NOFOLLOW` and proved a
/// folder this user owns. Everything inside it is then opened, created,
/// listed and renamed through `/proc/self/fd/<fd>/<name>`, so a folder
/// swapped for a link (or another folder) after the walk changes nothing:
/// the descriptor still names the folder that was checked.
#[cfg(target_os = "linux")]
#[derive(Debug)]
struct Anchor {
    dir: fs::File,
    /// The folder's path, for messages only: nothing is opened by it.
    path: PathBuf,
}

#[cfg(target_os = "linux")]
impl Anchor {
    /// Walks from the sandbox `root` down to `dir`. With `create`, a missing
    /// folder below the root is created (0700) the way a browser would at
    /// its first start; otherwise `Ok(None)` when one is missing. The root
    /// itself is never created.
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
                        // Created by someone else meanwhile: checked below.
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

    /// Opens one folder by `open` (a path, or an entry of the folder above)
    /// without following a link, and proves it a folder this user owns.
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
        // L-2: without `/proc` every entry would read as missing; that is a
        // hard error, never "no database here".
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

    /// `name` inside the held folder. Its last component is still a name
    /// the sandbox controls, so every caller opens it without following a
    /// link (or creates it exclusively, or only renames over it).
    fn entry(&self, name: impl AsRef<Path>) -> PathBuf {
        self.fd_path().join(name)
    }

    /// `name`'s real path, for messages.
    fn shown(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }

    /// An error when a SQLite write the browser has not finished left its
    /// journal beside the databases.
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

    /// An error while a Firefox runs on this profile: Firefox holds a POSIX
    /// record lock on the profile's `.parentlock` while it has the profile
    /// open, and the kernel drops it when Firefox exits, even after a crash.
    /// The lock is asked about, never taken; record locks are kernel-wide,
    /// so a Firefox inside the snap or flatpak sandbox is seen too. (The
    /// `lock` link says nothing: snap Firefox leaves it behind after a
    /// normal quit.) No `.parentlock` means Firefox never opened the
    /// profile. One that is not a plain file of this user, or cannot be
    /// opened or asked, refuses the profile: Firefox may be running.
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
            // The failure's label already names the profile.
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

/// A database file as it was when it was copied: any write since (by a
/// running browser, or a swap by the sandbox app) changes one of these.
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
        // L-4: a folder of an earlier process that had this pid. The root
        // is our own 0700 folder, so nothing in it is anyone else's.
        if fs::symlink_metadata(&dir).is_ok() {
            fs::remove_dir_all(&dir).map_err(|e| Error::io("remove", &dir, e))?;
        }
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .map_err(|e| Error::io("create", &dir, e))?;
        Ok(Self { dir })
    }

    /// Removes the copies a CK Dev process left behind (re-audit L-B: a
    /// crash skips the drop): a `<pid>.<n>` folder of a pid the kernel
    /// reports gone, and any `<pid>.<n>` folder older than [`STALE_SCRATCH`]
    /// (final re-audit L-3: a reused pid would otherwise keep it forever; no
    /// operation runs that long). Anything else stays.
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
                // Our own private folder: nothing in it is anyone else's.
                let _ = fs::remove_dir_all(entry.path());
            }
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for Scratch {
    fn drop(&mut self) {
        // Our own private folder: nothing in it is anyone else's.
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Copies the held folder's `name` into `to` (re-audit M-A): opened through
/// the anchor without following a link and without waiting on a FIFO, then
/// proved by `fstat` a regular file this user owns of at most
/// [`MAX_DB_BYTES`], and read through that bound. `Ok(None)` when there is
/// no such file; otherwise what the file was when it was opened.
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
    /// Writes `from/<name>` into a new 0600 file of the held folder
    /// (`create_new`, so a planted name is never followed), synced. The
    /// private copy must hold the file (L-3), as a regular file of at most
    /// [`MAX_DB_BYTES`], read through that bound (M-2).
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

    /// Renames the new file over `target`, atomically, inside the held
    /// folder.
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
            // Best effort: the error that stopped the write is the one
            // worth reporting.
            let _ = fs::remove_file(self.store.entry(&self.name));
        }
    }
}

/// Whether a process of this user holds a file with one of `files`' device
/// and inode open (final re-audit L-1): a running browser keeps its NSS
/// database open, and a file replaced under it would lose its later
/// writes. Every `/proc/<pid>/fd` of a process this uid owns is read; one
/// that cannot be read is skipped. The scan stops at [`HELD_OPEN_LIMIT`]
/// and then fails closed: `Err` means "could not check".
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

/// A sandbox store's database, copied into a private folder: `certutil`
/// only ever runs on [`PrivateCopy::dir`], which holds nothing but the two
/// database files (and whatever `certutil` itself writes there).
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
    /// Copies the held folder's database out. With `create`, a folder
    /// without one gets a new empty database in the copy. `Ok(None)` when
    /// that needs `certutil` and it is not installed.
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

    /// The checks every write runs first, and again before each rename: no
    /// Firefox running on a Firefox profile, no unfinished SQLite write.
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
                    "could not check whether the browser is open; nothing was put back in {}",
                    self.store.path.display()
                )));
            }
        }
        self.store.no_unfinished_write()
    }

    /// Puts the changed database back, both files (re-audit H-A: NSS keeps
    /// the signature of a certificate's trust in `key4.db`, so a `cert9.db`
    /// alone lists the CA untrusted). Each goes in as a new file renamed
    /// over the old one, `key4.db` first, so the browser never sees new
    /// trust without its signature. Nothing is put back when either file
    /// changed since it was copied (a running browser wrote to it), or a
    /// SQLite write is unfinished there; the check runs again before each
    /// rename.
    fn write_back(&self) -> Result<()> {
        let keys = Staged::write(&self.store, self.dir(), "key4.db")?;
        let certs = Staged::write(&self.store, self.dir(), "cert9.db")?;
        self.writable()?;
        self.store.unchanged("cert9.db", self.certs)?;
        self.store.unchanged("key4.db", self.keys)?;
        keys.place("key4.db")?;
        self.writable()?;
        self.store.unchanged("cert9.db", self.certs)?;
        certs.place("cert9.db")?;
        // Best effort: the renames are already visible; this only makes
        // them durable sooner.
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
    /// The sandbox folder an app may write, for a store inside one: the
    /// store is reached only through an [`Anchor`] walked from it, and
    /// `certutil` only sees a private copy. `None` for the user's own
    /// stores, opened in place.
    sandbox: Option<PathBuf>,
    /// A Firefox profile: a sandbox one is not written while Firefox runs.
    firefox: bool,
}

#[cfg(target_os = "linux")]
impl NssStore {
    /// This store's verdict. A refused sandbox store is `Unknown`: the panel
    /// must not claim trust it cannot check. A read never writes back.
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
                fs::create_dir_all(&self.dir).map_err(|e| Error::io("create", &self.dir, e))?;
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
        // An unchanged database is not written back: a running browser
        // keeps the old file open and would lose its own later writes.
        if delete_all(runner, copy.dir())? != Some(true) {
            return Ok(false);
        }
        copy.write_back()?;
        Ok(true)
    }

    /// The label a failure names: the store, and the profile for Firefox.
    /// The reason can quote paths and `certutil` text a sandbox app chose,
    /// so it is escaped here, once, before it reaches any output (L-C).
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

/// Where a Firefox keeps its profiles: the deb's own, the snap's (Ubuntu's
/// default Firefox since 22.04, under the snap's `common` folder) and the
/// flatpak's. The last two are sandbox-writable, so they get the private
/// copy like a sandboxed Chromium store (M5).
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

/// Every Firefox profile that holds a `cert9.db`, across the three roots,
/// and one failure per root that could not be read (re-audit M-B): each
/// root stands alone, so a sandbox root an app made unreadable costs only
/// itself, never the user's own `~/.mozilla` profiles. A root over
/// [`MAX_PROFILES`] keeps its first profiles and records a failure too.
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
                // A sandbox app names its profile folders (L-C).
                label: format!("{label} ({})", escape_untrusted(&name.to_string_lossy())),
                dir: root.join(&name),
                sandbox: sandbox.clone(),
                firefox: true,
            });
        }
    }
    (found, failed)
}

/// The profile folders of one Firefox root that hold a `cert9.db`, sorted.
/// A missing root has none. A sandbox root is proved first — every folder
/// from the sandbox down, through an [`Anchor`] — and listed only through
/// that anchor; inside it a profile counts by `symlink_metadata`, so a
/// planted link is still listed — and then refused out loud, not skipped
/// silently.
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
    /// The current sandbox store's deadline (its share of the budget);
    /// `None` for the user's own stores, which run unclipped.
    until: Cell<Option<Instant>>,
}

#[cfg(target_os = "linux")]
impl Runner for Watch<'_> {
    fn run(&self, db: &Path, args: &[&str], file: Option<&Path>) -> Result<Option<Output>> {
        let until = self.until.get();
        let result = if until.is_some_and(|until| Instant::now() >= until) {
            // No new run once the budget is spent (final re-audit: a store
            // whose every run stays just under the tool's limit, through the
            // removal loop, would otherwise hold a sync for minutes).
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

/// One status read, sync or removal over the stores (final re-audit M-3):
/// the sandbox stores share one time budget, after which the rest are
/// skipped (`unknown` in a status, a failure in a sync or removal), and a
/// Firefox root stops at its first profile that timed out.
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

    /// The deadline of a sandbox store: the budget's end, or its home's
    /// share, whichever comes first. `None` for the user's own stores.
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

/// The browser homes, or — when the snap and flatpak folders cannot be
/// listed — the user's own home alone, with that failure recorded: one
/// unreadable folder never costs the user's own store.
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

/// The user-level halves of a trust sync, before the elevated system-store
/// step: every browser NSS database (the user's own and each snap/flatpak
/// browser home) and every Firefox profile. Each store is best-effort: a
/// failure is recorded and the next store still runs, so one bad sandbox
/// never blocks the user's own stores or the system step.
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

/// The user-level halves of a trust removal, best-effort per store like
/// [`sync_user_stores`].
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

    /// A throwaway CA with the profile's name: `certutil` stores the bytes
    /// without validating them, so nothing here needs to chain to anything.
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

    /// `certutil -L` as it prints a database holding the CA (observed on
    /// Ubuntu 24.04's libnss3-tools).
    const LISTING_WITH_CA: &str = "
Certificate Nickname                                         Trust Attributes
                                                             SSL,S/MIME,JAR/XPI

CK Dev Local CA                                              C,,
";

    /// `certutil` is `libnss3-tools`: present on an installed app (the deb
    /// depends on it), absent on some bare dev machines. The tests skip
    /// there rather than fail a machine for a missing optional tool.
    fn certutil() -> bool {
        Command::new("certutil")
            .arg("-H")
            .output()
            .map(|_| true)
            .unwrap_or(false)
    }

    /// The CA written to a file the imports can read.
    fn fixture_ca(dir: &Path) -> PathBuf {
        let path = dir.join("ca.crt");
        std::fs::write(&path, FIXTURE_CA).unwrap();
        path
    }

    /// The trust flags of the CA's row in one NSS database, read straight
    /// from its files; `None` when it has no such row.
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

    /// Whether one NSS database lists the CA's nickname.
    fn listed(db: &Path) -> bool {
        trust_flags(db).is_some()
    }

    /// `certutil -L` for a database whose CA row lost its trust (H-A: a
    /// `cert9.db` put back without its `key4.db`).
    const LISTING_UNTRUSTED: &str = "
Certificate Nickname                                         Trust Attributes
                                                             SSL,S/MIME,JAR/XPI

CK Dev Local CA                                              ,,
";

    /// An empty NSS database, as a browser would create.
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

    /// A profile whose home is `root` and whose data folder (and CA) sit
    /// inside it, where `Paths::ca_cert_file` looks.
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

    /// A `certutil` stand-in: it records the folder of every run, refuses
    /// to run on a folder holding a `pkcs11.txt` (the H1 hole), and keeps
    /// a count of copies of the CA under our nickname. Its import writes
    /// both files, as NSS does (the trust signature lives in `key4.db`).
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

        // Every store that exists is current; no Firefox is not a gap.
        assert_eq!(
            stores(
                StoreStatus::Current,
                &[StoreStatus::Current, StoreStatus::Current],
                no_firefox
            )
            .overall(),
            StoreStatus::Current
        );
        // The system store alone is exactly the partial trust the panel
        // explains.
        assert_eq!(
            stores(
                StoreStatus::Current,
                &[StoreStatus::NotInstalled],
                no_firefox
            )
            .overall(),
            StoreStatus::NeedsSync
        );
        // Nothing anywhere.
        assert_eq!(
            stores(
                StoreStatus::NotInstalled,
                &[StoreStatus::NotInstalled],
                no_firefox
            )
            .overall(),
            StoreStatus::NotInstalled
        );
        // A store that cannot be read is never called trusted.
        assert_eq!(
            stores(StoreStatus::Unknown, &[StoreStatus::Unknown], no_firefox).overall(),
            StoreStatus::Unknown
        );
        // Firefox counts only when it exists.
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
        // A snap browser whose sandbox home has no `.pki` yet (Brave, as
        // installed on the owner's machine) is still discovered by name.
        std::fs::create_dir_all(home.join("snap/brave/current")).unwrap();
        // A non-browser snap is left alone, with or without a store of its
        // own (H1: an app's own `.pki` is no reason to touch it).
        std::fs::create_dir_all(home.join("snap/code/current")).unwrap();
        std::fs::create_dir_all(home.join("snap/foo/current/.pki")).unwrap();
        // A browser snap whose `current` leads out of its own folder is
        // not a sandbox home.
        std::fs::create_dir_all(home.join("snap/chromium")).unwrap();
        std::fs::create_dir_all(home.join("elsewhere")).unwrap();
        symlink(home.join("elsewhere"), home.join("snap/chromium/current")).unwrap();
        // A flatpak browser is discovered by its id.
        std::fs::create_dir_all(home.join(".var/app/com.brave.Browser")).unwrap();
        // A flatpak "browser" that is a link is not a folder.
        symlink(
            home.join("elsewhere"),
            home.join(".var/app/com.google.Chrome"),
        )
        .unwrap();
        // A plain non-browser flatpak is left alone.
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
        // Neither NSS folder exists yet: a sandbox gets the XDG one.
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
        // H-A: the row a lost trust signature leaves, and a CA trusted
        // only as "valid", are not trusted for TLS.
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
        // The snap's `nssdb` is a link to a store outside its sandbox,
        // which holds a database of its own.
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
        // The same, in a snap Firefox profile.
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
            // The import reached both of the sandbox's database files
            // through the copy (H-A: the trust signature is in key4.db)…
            assert_eq!(std::fs::read(store.join("cert9.db")).unwrap(), b"certs+ca");
            assert_eq!(std::fs::read(store.join("key4.db")).unwrap(), b"keys+sig");
            // …and nothing else of the sandbox's changed or moved.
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

        // Three copies under one name (an older CA, a reissued one…): all go.
        let fake = Fake::new(3);
        assert!(store.remove(&fake, &scratch).unwrap());
        assert_eq!(fake.copies.get(), 0);
        // An import clears first, so it never leaves a second copy.
        let fake = Fake::new(2);
        assert!(
            store
                .import(&fake, &scratch, &ca, BROWSER_TRUST, true)
                .unwrap()
        );
        assert_eq!(fake.copies.get(), 1);

        // L3: a database `certutil` cannot read is unknown, never "not
        // installed".
        let mut broken = Fake::new(1);
        broken.unreadable = true;
        assert_eq!(store.status(&broken, &scratch, &ca), StoreStatus::Unknown);

        // H-A: our CA listed without TLS trust is not current.
        let mut untrusted = Fake::new(1);
        untrusted.untrusted = true;
        assert_eq!(
            store.status(&untrusted, &scratch, &ca),
            StoreStatus::NeedsSync
        );
    }

    #[test]
    fn the_nss_database_is_created_imported_and_cleared() {
        // No other test may fork while a version's lock is open: the child
        // would keep it held after the drop, and the install lifecycle
        // tests would see their supervisor lock as busy.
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
        assert_eq!(
            trust_flags(&db).as_deref(),
            Some("C,,"),
            "the CA is trusted"
        );
        assert_eq!(
            store.status(&Certutil::system(), &scratch, &ca),
            StoreStatus::Current
        );

        // A second import is the same state, not an error.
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
        // A browser home's own file must survive both halves.
        let foreign = snap.join(".pki/nssdb/foreign.txt");
        std::fs::write(&foreign, b"not ours").unwrap();
        // Ubuntu's Firefox is a snap: its profiles live under `common`.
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
        // A sandbox database CK Dev created carries no module list of ours.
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

    /// Leaves `db` as round 24 did: the CA imported into a copy whose
    /// `cert9.db` alone went back, so its trust signature in `key4.db` is
    /// missing (H-A).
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

        // The status names the lost trust, and reading writes nothing:
        // neither the user's own store nor a sandbox's.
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
        // The real files, read directly, now trust the CA.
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
        // Nothing of ours is left beside the sandbox's database.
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

        // The app swaps a folder of the path for a link to another store.
        std::fs::rename(sandbox.join("a"), sandbox.join("a-moved")).unwrap();
        let planted = base.join("planted");
        std::fs::create_dir_all(planted.join("b")).unwrap();
        std::fs::write(planted.join("b/cert9.db"), b"planted").unwrap();
        symlink(&planted, sandbox.join("a")).unwrap();

        // The held folder is still the one that was checked…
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
        // …and a fresh walk refuses the link.
        let error = Anchor::open(&sandbox, &store, false)
            .unwrap_err()
            .to_string();
        assert!(error.contains("symbolic link"), "{error}");

        // A database file swapped for a link is refused, not followed, and
        // the message names the store, not the descriptor.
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
        // L-F: the tool sees an empty environment.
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
        // The snap's profile root is a link out of its sandbox.
        let outside = paths.home.join("outside-firefox");
        std::fs::create_dir_all(outside.join("zzzz.default")).unwrap();
        std::fs::write(outside.join("zzzz.default/cert9.db"), b"outside").unwrap();
        let mozilla = paths.home.join("snap/firefox/common/.mozilla");
        std::fs::create_dir_all(&mozilla).unwrap();
        symlink(&outside, mozilla.join("firefox")).unwrap();
        // A flatpak profile whose name carries a terminal escape.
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
        // L-C: the sandbox-chosen name reaches no output unescaped.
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

    /// A browser that writes its own `cert9.db` while CK Dev imports into
    /// the copy.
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

        // The browser writes while the copy is worked on: nothing goes back.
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

        // A write the browser left unfinished: refused before certutil runs.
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

    /// Another process holding the POSIX write lock on a file, the way a
    /// running Firefox holds its profile's `.parentlock` (a lock this test
    /// process took would not show to its own query). Python's `lockf` is
    /// an `fcntl` record lock, which `flock(1)` and std's `File::lock` are
    /// not. `None` when `python3` is not installed: the test then skips.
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

    /// A snap Firefox profile folder with a database and a `.parentlock`.
    fn snap_firefox_profile(paths: &Paths, name: &str) -> PathBuf {
        let profile = paths
            .home
            .join("snap/firefox/common/.mozilla/firefox")
            .join(name);
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(profile.join("cert9.db"), b"certs").unwrap();
        std::fs::write(profile.join("key4.db"), b"keys").unwrap();
        // Every profile keeps its `.parentlock`, running or not.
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

        // Reading stays allowed.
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

        // Once Firefox is closed, the profile syncs.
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
        // Snap Firefox leaves its `lock` link even after a normal quit,
        // pointing at a pid that is gone.
        let stale = snap_firefox_profile(&paths, "aaaa.default");
        symlink("127.0.1.1:+31213", stale.join("lock")).unwrap();
        // A profile Firefox never opened has no `.parentlock` at all.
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
        // A planted link, even to a plain unlocked file.
        let linked = snap_firefox_profile(&paths, "aaaa.linked");
        std::fs::remove_file(linked.join(".parentlock")).unwrap();
        std::fs::write(linked.join("elsewhere"), b"").unwrap();
        symlink("elsewhere", linked.join(".parentlock")).unwrap();
        // Not a file.
        let folder = snap_firefox_profile(&paths, "bbbb.folder");
        std::fs::remove_file(folder.join(".parentlock")).unwrap();
        std::fs::create_dir(folder.join(".parentlock")).unwrap();
        // A file that cannot be opened: the query cannot run, so it fails
        // closed (root reads it anyway, so that case only runs as a user).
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
        // The user's own home with only the XDG folder; a snap with both; a
        // flatpak with only the XDG folder.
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
        // No legacy folder was created beside an XDG one.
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

        // A spent budget: the sandbox store is unknown, the user's own runs.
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

    /// A hostile store's `certutil`: every run takes a while, our CA is
    /// always listed and never goes away, so a removal loop never ends on
    /// its own. Only runs on private copies are slow and stuck.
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
        // The budget plus one run, with room for a slow machine — far below
        // the 16 removal rounds (32 runs, 1.6 s) the loop would take.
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
        // A "browser" holding the database open.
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
        // A second certificate under our name is not this CA alone.
        let twice = format!("{FIXTURE_CA}{FIXTURE_CA}");
        assert!(!super::same_pem(twice.as_bytes(), &ca));
        // An END before its BEGIN neither panics nor matches.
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
        // No pid this high runs: the kernel's pid limit is far below it.
        let gone = scratch.join(format!("{}.0", i32::MAX));
        std::fs::create_dir(&gone).unwrap();
        std::fs::write(gone.join("cert9.db"), b"left behind").unwrap();
        let ours = scratch.join(format!("{}.999999", std::process::id()));
        std::fs::create_dir(&ours).unwrap();
        let other = scratch.join("not-a-copy");
        std::fs::create_dir(&other).unwrap();

        // A copy of a live pid (ours) that is over an hour old is stale.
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

    /// The shape `update-ca-certificates` really leaves: the name link
    /// points at the installed file, and the hash link `openssl rehash`
    /// adds points at the name link, by its bare name.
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

    /// The bundle is refreshed even when the file was already gone, and
    /// even when a link could not be removed; the first error comes back.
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

        // The links folder cannot be listed: its error comes back, after
        // the file went and the bundle was refreshed.
        std::fs::write(&installed, "the CA").unwrap();
        let not_a_dir = dir.path().join("certs");
        std::fs::write(&not_a_dir, "").unwrap();
        let error = super::remove_in(&not_a_dir, &installed, refresh).unwrap_err();
        assert!(error.to_string().contains("cannot list"), "{error}");
        assert!(!installed.exists());
        assert_eq!(refreshed.get(), 2);
    }

    /// An earlier removal took the name link but left the hash link
    /// dangling: a second run still takes it. A name link that points at
    /// another file is not ours, and neither are its hash links.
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
