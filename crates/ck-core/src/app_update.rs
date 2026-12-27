//! The app's own update offer, read from the signed catalog's `app` entry
//! (see `catalog::schema::App`), so it shares the catalog's keys, sequence
//! floor and expiry. No other source is asked: the offer comes from the
//! catalog refresh every app start already makes.
//!
//! [`offer`] is the one rule: the entry's version is newer than this build,
//! it has a package of this platform's kind (a `deb` on Linux; macOS and
//! Windows have no package kind yet, so they are never offered one), and the
//! catalog has not expired. The release page is rebuilt from the parsed
//! version, never taken from the catalog's URL.
//!
//! Installing it takes two halves:
//!
//! - **The user's side** ([`download`]) fetches the package into
//!   `downloads/` (a 0600 file in the 0700 folder), checked against the
//!   catalog's size and SHA-256 pins, and keeps it while the window
//!   elevates once: `app-update-apply --catalog <file> --deb <file>`
//!   ([`APPLY_WORD`], [`parse_apply_args`]).
//! - **The root side** ([`apply`], Linux only) trusts nothing the caller
//!   says. It reads the catalog file once and checks it under the built-in
//!   keys, floor and expiry ([`plan_install`]); the version must be newer
//!   than the helper's own. Root keeps no sequence state, so this rule
//!   refuses a downgrade and any replayed catalog that offers nothing newer,
//!   but an older, unexpired signed catalog at or above the floor whose
//!   entry is still newer than the installed app is accepted. It then
//!   copies the package, without following a link and hashing as it copies,
//!   into a fresh root-owned folder under `/run` (`stage`), installs only
//!   that copy with apt, checks that dpkg reports the new version
//!   (`install_with`), and removes the folder either way. On macOS and
//!   Windows [`apply`] answers "Linux only": no installer exists there yet.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::catalog::Catalog;
use crate::catalog::envelope;
use crate::catalog::schema::{
    self, App, AppArtifact, AppVersion, Arch, Os, Platform, Sha256Digest, parse_app_version,
};
use crate::catalog::trust::Trust;
use crate::download::fetch::{self, PinnedFile};
use crate::download::policy::TransportPolicy;
use crate::download::transport::Transport;
use crate::error::{Error, Result};
use crate::layout;
use crate::paths::Paths;

/// What a release page's address starts with; the tag follows.
pub const RELEASE_TAG_URL: &str = "https://github.com/ckm-php/ckm-dev/releases/tag/";

/// The package kind of a Linux build: what the deb installs from.
pub const DEB: &str = "deb";

/// The Debian package the app ships as (D29): what apt installs and what
/// dpkg is asked about afterwards.
pub const PACKAGE: &str = "ck-dev";

/// The word that runs the root side: `ck-desktop app-update-apply
/// --catalog <file> --deb <file>`.
pub const APPLY_WORD: &str = "app-update-apply";

/// The one accepted argument form, for the usage message.
pub const APPLY_USAGE: &str = "the arguments must be --catalog <path> --deb <path>";

/// A newer release of the app that this computer can install.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AppUpdate {
    /// `X.Y.Z`, without the `v`.
    pub version: String,
    /// The release page, rebuilt from `version`.
    pub url: String,
    /// What changed, as signed; shown before the update.
    pub notes: String,
    /// The package's exact size in bytes.
    pub size: u64,
}

/// The package kind this app installs on `os`; `None` where no installer
/// exists yet.
pub const fn package_kind(os: Os) -> Option<&'static str> {
    match os {
        Os::Linux => Some(DEB),
        Os::Macos | Os::Windows => None,
    }
}

/// The entry's package for `platform`: same OS and CPU, and the kind this
/// app installs there. Any other kind is skipped, never an error.
pub fn package_for(app: &App, platform: Platform) -> Option<&AppArtifact> {
    let kind = package_kind(platform.os)?;
    app.artifacts.iter().find(|artifact| {
        artifact.os == platform.os && artifact.arch == platform.arch && artifact.kind == kind
    })
}

/// Whether `version` is strictly newer than `current`; `false` when either
/// is not exactly `X.Y.Z`, so a build with another version shape is never
/// offered anything.
pub fn is_newer(version: &str, current: &str) -> bool {
    match (parse_app_version(version), parse_app_version(current)) {
        (Some(version), Some(current)) => version > current,
        _ => false,
    }
}

/// The offer for an app at version `current` on `platform` (`None` off the
/// v1 computers): `None` unless the catalog's `app` entry is newer, has a
/// package for this platform, and the catalog is not `expired`.
pub fn offer(
    app: Option<&App>,
    current: &str,
    platform: Option<Platform>,
    expired: bool,
) -> Option<AppUpdate> {
    if expired {
        return None;
    }
    let app = app?;
    let package = newer_package(app, current, platform?)?;
    let version = parse_app_version(&app.version)?;
    Some(AppUpdate {
        url: page(version),
        version: app.version.clone(),
        notes: app.notes.clone(),
        size: package.size,
    })
}

/// The entry's package for `platform` when the entry is newer than
/// `current`: the rule [`offer`], [`download`] and [`plan_install`] share.
fn newer_package<'a>(app: &'a App, current: &str, platform: Platform) -> Option<&'a AppArtifact> {
    if !is_newer(&app.version, current) {
        return None;
    }
    package_for(app, platform)
}

/// Whether the catalog has expired at `now`: the same rule as the
/// catalog's own, nothing at or after `expires`, and a clock set before
/// 1970 reads as 1970.
fn expired(expires: u64, now: SystemTime) -> bool {
    let now = now
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    now >= expires
}

/// The app's package, downloaded and checked against the catalog's pins.
/// It is removed when this drops, so hold it until the elevated install has
/// returned: root reads it by [`Self::path`], then copies and checks it
/// again.
#[derive(Debug)]
pub struct DownloadedPackage {
    file: PinnedFile,
    version: String,
}

impl DownloadedPackage {
    /// The package in `downloads/`: the `--deb` argument.
    pub fn path(&self) -> &Path {
        self.file.path()
    }

    /// The version it installs, `X.Y.Z`.
    pub fn version(&self) -> &str {
        &self.version
    }
}

/// Downloads the package [`offer`] offers to an app at version `current`:
/// the catalog must not have expired at `now`, and its entry must be newer
/// with a package for this computer. The file is a new 0600 file in the
/// private `downloads/` folder, kept only once its size and SHA-256 match
/// the catalog's pins; any failure removes it. App packages that an earlier
/// window left behind are removed first: only the one window downloads them.
pub fn download(
    paths: &Paths,
    transport: &dyn Transport,
    catalog: &Catalog,
    current: &str,
    now: SystemTime,
) -> Result<DownloadedPackage> {
    if expired(catalog.expires(), now) {
        return Err(Error::CatalogExpired {
            expires: catalog.expires(),
        });
    }
    let nothing =
        || Error::Internal("the catalog offers no newer CK Dev for this computer".to_owned());
    let app = catalog.app().ok_or_else(nothing)?;
    let platform = Platform::current().ok_or_else(nothing)?;
    let package = newer_package(app, current, platform).ok_or_else(nothing)?;
    let version = parse_app_version(&app.version).ok_or_else(nothing)?;

    remove_leftover_packages(paths)?;
    let policy = TransportPolicy::current(paths.profile);
    let file = fetch::fetch_pinned(
        transport,
        &policy,
        paths,
        &package.url,
        &package.sha256,
        package.size,
        paths.new_app_package_file(version),
    )?;
    Ok(DownloadedPackage {
        file,
        version: app.version.clone(),
    })
}

/// Removes every app package left in `downloads/` by a window that ended
/// before its install returned. Only files (or links) are removed: a folder
/// with such a name was never a download, and refusing on it would stop
/// every later one.
fn remove_leftover_packages(paths: &Paths) -> Result<()> {
    let dir = paths.downloads_dir();
    let entries = fs::read_dir(&dir).map_err(|e| Error::io("read", &dir, e))?;
    for entry in entries {
        let entry = entry.map_err(|e| Error::io("read", &dir, e))?;
        let not_a_folder = entry.file_type().is_ok_and(|kind| !kind.is_dir());
        if not_a_folder && layout::is_app_package_leftover(&entry.file_name()) {
            let path = entry.path();
            fs::remove_file(&path).map_err(|e| Error::io("remove", &path, e))?;
        }
    }
    Ok(())
}

/// The two files the root side reads, named on its command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyArgs {
    /// The user's cached catalog, checked again by root.
    pub catalog: PathBuf,
    /// The downloaded package, copied and checked again by root.
    pub deb: PathBuf,
}

/// Parses the arguments after [`APPLY_WORD`]: each of the two flags exactly
/// once, in any order, each followed by its absolute path. These name the
/// files root will read, so anything else (a duplicate, an unknown or
/// trailing argument, a missing flag or value, a non-Unicode or relative
/// path) is refused rather than guessed at. The caller exits 2 on any error
/// here.
pub fn parse_apply_args(args: &[OsString]) -> Result<ApplyArgs> {
    let mut catalog = None;
    let mut deb = None;
    let mut rest = args.iter();
    while let Some(flag) = rest.next() {
        let slot = match flag.to_str() {
            Some("--catalog") => &mut catalog,
            Some("--deb") => &mut deb,
            _ => return Err(usage(format!("{flag:?} is not an accepted argument"))),
        };
        if slot.is_some() {
            return Err(usage(format!("{flag:?} is given more than once")));
        }
        let value = rest
            .next()
            .ok_or_else(|| usage(format!("{flag:?} has no path after it")))?;
        let value = value
            .to_str()
            .ok_or_else(|| usage(format!("the path after {flag:?} is not Unicode")))?;
        let path = PathBuf::from(value);
        if !path.is_absolute() {
            return Err(usage(format!("the path after {flag:?} is not absolute")));
        }
        *slot = Some(path);
    }
    match (catalog, deb) {
        (Some(catalog), Some(deb)) => Ok(ApplyArgs { catalog, deb }),
        _ => Err(usage("an argument is missing".to_owned())),
    }
}

fn usage(reason: String) -> Error {
    Error::Internal(format!("{reason}; {APPLY_USAGE}"))
}

/// What root installs, read from a catalog it checked itself. Only
/// [`plan_install`] makes one, so checked values are the only way into a
/// copy or an install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallPlan {
    current: String,
    version: String,
    arch: Arch,
    sha256: Sha256Digest,
    size: u64,
}

impl InstallPlan {
    /// The version installed now: the helper's own.
    pub fn current(&self) -> &str {
        &self.current
    }

    /// The version it installs, `X.Y.Z`.
    pub fn version(&self) -> &str {
        &self.version
    }

    /// The package's signed size in bytes.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// The package's signed SHA-256.
    pub fn sha256(&self) -> &Sha256Digest {
        &self.sha256
    }

    /// The name of root's copy, `ck-dev_<version>_<arch>.deb`, as Debian
    /// names a package file.
    pub fn package_file_name(&self) -> String {
        let arch = match self.arch {
            Arch::X86_64 => "amd64",
            Arch::Aarch64 => "arm64",
        };
        format!("{PACKAGE}_{}_{arch}.deb", self.version)
    }
}

/// Checks `catalog` (a whole envelope, as read once) and picks what to
/// install, trusting nothing else: the signature under `trust`'s keys, the
/// payload, a sequence no lower than `trust.min_sequence()`, and `now`
/// before its expiry. Its `app` entry must be strictly newer than `own`, the
/// running helper's version, with a package for `platform`.
///
/// Root keeps no sequence state. The newer rule refuses a downgrade and a
/// replayed catalog that offers nothing newer; an older catalog that still
/// verifies, is unexpired, is at or above the floor and offers a version
/// newer than `own` is accepted (the floor and the expiry bound it). The
/// root side
/// passes [`Trust::release`], its own version and the real clock; tests
/// pass throwaway keys.
pub fn plan_install(
    catalog: &[u8],
    trust: &Trust,
    own: &str,
    platform: Option<Platform>,
    now: SystemTime,
) -> Result<InstallPlan> {
    let payload_bytes = envelope::verify(catalog, trust.keys())?;
    let payload = schema::parse(&payload_bytes)?;
    if payload.sequence < trust.min_sequence() {
        return Err(Error::CatalogOutdated {
            offered: payload.sequence,
            current: trust.min_sequence(),
        });
    }
    if expired(payload.expires, now) {
        return Err(Error::CatalogExpired {
            expires: payload.expires,
        });
    }
    let app = payload
        .app
        .as_ref()
        .ok_or_else(|| Error::Internal("the catalog has no CK Dev release".to_owned()))?;
    if !is_newer(&app.version, own) {
        return Err(Error::Internal(format!(
            "the catalog's CK Dev {} is not newer than the installed {own}, so nothing was \
             changed",
            app.version
        )));
    }
    let platform = platform
        .ok_or_else(|| Error::Internal("CK Dev has no package for this computer".to_owned()))?;
    let package = newer_package(app, own, platform).ok_or_else(|| Error::NotInCatalog {
        name: "CK Dev".to_owned(),
        version: app.version.clone(),
        platform: platform.to_string(),
    })?;
    Ok(InstallPlan {
        current: own.to_owned(),
        version: app.version.clone(),
        arch: package.arch,
        sha256: package.sha256,
        size: package.size,
    })
}

/// What the root side installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    /// The version that was installed before.
    pub from: String,
    /// The version dpkg now reports.
    pub version: String,
}

#[cfg(target_os = "linux")]
pub use self::linux::{
    APT_GET, DPKG_QUERY, Ran, Staged, apply, apt_arguments, install_with, stage,
};

/// The root side: Linux only, like the deb it installs.
#[cfg(not(target_os = "linux"))]
pub fn apply(_args: &ApplyArgs) -> Result<Installed> {
    Err(Error::Internal(
        "updating CK Dev from inside the app works on Linux only".to_owned(),
    ))
}

/// The root side on Linux: the copy, the install and its check.
#[cfg(target_os = "linux")]
mod linux {
    use std::ffi::OsString;
    use std::fs::{self, DirBuilder, File, OpenOptions};
    use std::io::{ErrorKind, Read, Write};
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::time::SystemTime;

    use sha2::{Digest, Sha256};

    use super::{ApplyArgs, InstallPlan, Installed, PACKAGE, plan_install};
    use crate::catalog::schema::{Platform, Sha256Digest};
    use crate::catalog::trust::Trust;
    use crate::error::{Error, Result};
    use crate::hosts;
    use crate::layout;

    /// apt, by absolute path: root's environment is cleared.
    pub const APT_GET: &str = "/usr/bin/apt-get";

    /// dpkg's query tool, by absolute path, for the check after the install.
    pub const DPKG_QUERY: &str = "/usr/bin/dpkg-query";

    /// The folder root's copy goes in: root-only, and cleared at boot.
    const RUN_DIR: &str = "/run";

    /// The only `PATH` apt and dpkg see. A stripped root environment (pkexec)
    /// has none, and the maintainer scripts dpkg runs need the system tools.
    const ROOT_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

    /// Bytes copied at a time.
    const CHUNK_BYTES: usize = 64 * 1024;

    /// The longest error message the root side gives: the window shows only
    /// the first [`hosts::HELPER_OUTPUT_LIMIT`] characters of the helper's
    /// error output, which starts `ck <APPLY_WORD>: `.
    const MESSAGE_LIMIT: usize = hosts::HELPER_OUTPUT_LIMIT - super::APPLY_WORD.len() - 5;

    /// How one program run ended: whether it succeeded, its exit code, and
    /// its standard and error output, kept apart.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Ran {
        pub success: bool,
        pub code: Option<i32>,
        pub stdout: Vec<u8>,
        pub stderr: Vec<u8>,
    }

    impl Ran {
        /// Both outputs, standard first, so apt's closing `E:` line comes
        /// last.
        fn output(&self) -> Vec<u8> {
            let mut text = self.stdout.clone();
            text.extend_from_slice(&self.stderr);
            text
        }
    }

    /// Root's copy of the package in its own fresh folder. Only [`stage`]
    /// makes one, after the copy matched the plan; the folder and everything
    /// in it are removed when this drops.
    #[derive(Debug)]
    pub struct Staged {
        dir: PathBuf,
        deb: PathBuf,
    }

    impl Staged {
        /// The folder, `<parent>/ck-dev-update.<random>`.
        pub fn dir(&self) -> &Path {
            &self.dir
        }

        /// The copy apt installs.
        pub fn deb(&self) -> &Path {
            &self.deb
        }
    }

    impl Drop for Staged {
        fn drop(&mut self) {
            // Best effort: under `/run` a folder left behind is gone at the
            // next boot.
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    /// Runs the root side: refuses unless it runs as root, reads the catalog
    /// once and plans under the built-in trust, this build's version and
    /// the real clock, stages the package under `/run`, then installs it.
    pub fn apply(args: &ApplyArgs) -> Result<Installed> {
        if ck_sys::unix::effective_uid() != 0 {
            return Err(Error::Internal(
                "the CK Dev update must run as root, from the app's password prompt".to_owned(),
            ));
        }
        let catalog = hosts::read_helper_input(&args.catalog)?;
        let plan = plan_install(
            &catalog,
            &Trust::release()?,
            env!("CARGO_PKG_VERSION"),
            Platform::current(),
            SystemTime::now(),
        )?;
        let staged = stage(&plan, &args.deb, Path::new(RUN_DIR))?;
        install_with(staged, &plan, &run)
    }

    /// Copies the package at `deb` into a new folder under `parent`,
    /// hashing as it copies, and keeps the copy only when it is exactly the
    /// plan's size and SHA-256.
    ///
    /// `deb` is opened once, without following a link as its last component
    /// and without waiting on a FIFO; anything but a regular file of the
    /// signed length is refused before a folder is made. The folder (0700)
    /// and the copy (0600) are created new, never reused, so under `/run`
    /// they belong to root and nobody else can change the copy between the
    /// check and the install. Any failure removes the folder.
    pub fn stage(plan: &InstallPlan, deb: &Path, parent: &Path) -> Result<Staged> {
        let refuse = |why: String| Error::Internal(format!("{} is refused: {why}", deb.display()));
        if !deb.is_absolute() {
            return Err(refuse("it is not an absolute path".to_owned()));
        }
        let Some((source, len)) = layout::open_regular_no_follow(deb)? else {
            return Err(Error::io("open", deb, ErrorKind::NotFound.into()));
        };
        if len != plan.size {
            return Err(refuse(format!(
                "it is {len} bytes, not the {} the catalog signs",
                plan.size
            )));
        }

        let dir = parent.join(format!("{PACKAGE}-update.{}", random_hex()?));
        DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .map_err(|e| Error::io("create", &dir, e))?;
        // From here on, dropping it removes the folder.
        let staged = Staged {
            deb: dir.join(plan.package_file_name()),
            dir,
        };
        let copy = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&staged.deb)
            .map_err(|e| Error::io("create", &staged.deb, e))?;
        copy_checked(source, copy, plan, deb, &staged.deb)?;
        Ok(staged)
    }

    /// Streams at most one byte more than the plan's size from `source`
    /// into `copy`, hashing what is written, then checks the size and the
    /// digest and flushes the copy to disk.
    fn copy_checked(
        source: File,
        mut copy: File,
        plan: &InstallPlan,
        deb: &Path,
        target: &Path,
    ) -> Result<()> {
        let shown = deb.display().to_string();
        let mut source = source.take(plan.size.saturating_add(1));
        let mut hasher = Sha256::new();
        let mut chunk = vec![0; CHUNK_BYTES];
        let mut copied: u64 = 0;
        loop {
            let read = match source.read(&mut chunk) {
                Ok(0) => break,
                Ok(read) => read,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(Error::io("read", deb, e)),
            };
            copied += read as u64;
            if copied > plan.size {
                break;
            }
            let bytes = &chunk[..read];
            hasher.update(bytes);
            copy.write_all(bytes)
                .map_err(|e| Error::io("write", target, e))?;
        }
        if copied != plan.size {
            return Err(Error::SizeMismatch {
                url: shown,
                expected: plan.size,
                detail: "it changed while it was copied".to_owned(),
            });
        }
        // Both digests are public, so a plain comparison is enough.
        let actual: [u8; 32] = hasher.finalize().into();
        if actual != *plan.sha256().as_bytes() {
            return Err(Error::ChecksumMismatch {
                url: shown,
                expected: plan.sha256().to_string(),
                actual: Sha256Digest::from_bytes(actual).to_string(),
            });
        }
        copy.sync_all().map_err(|e| Error::io("flush", target, e))
    }

    /// 16 hex characters of OS randomness, for the folder's name.
    fn random_hex() -> Result<String> {
        let mut bytes = [0; 8];
        getrandom::fill(&mut bytes)
            .map_err(|e| Error::Internal(format!("no OS randomness for the update folder: {e}")))?;
        Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
    }

    /// apt's arguments for installing `deb`, a local file, and nothing else:
    /// no recommended package is added, no installed package is removed (a
    /// conflict fails instead), and another apt holding the lock is waited
    /// for once, up to 60 seconds. A new `Depends` is fetched from the
    /// system's own sources.
    pub fn apt_arguments(deb: &Path) -> Vec<OsString> {
        let mut args: Vec<OsString> = [
            "install",
            "--yes",
            "--no-install-recommends",
            "--no-remove",
            "-o",
            "DPkg::Lock::Timeout=60",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        args.push(deb.as_os_str().to_owned());
        args
    }

    /// The query whose output must read `install ok installed`, a tab, then
    /// the new version.
    fn dpkg_query_arguments() -> Vec<OsString> {
        ["--show", "--showformat=${Status}\t${Version}", PACKAGE]
            .into_iter()
            .map(OsString::from)
            .collect()
    }

    /// Installs `staged` with apt, then asks dpkg which version is
    /// installed: it must be the plan's, fully installed. `run` runs one
    /// program by absolute path with its arguments; the root side passes
    /// the real runner, tests a fake. The folder is removed either way.
    pub fn install_with(
        staged: Staged,
        plan: &InstallPlan,
        run: &dyn Fn(&str, &[OsString]) -> Result<Ran>,
    ) -> Result<Installed> {
        let installed = run(APT_GET, &apt_arguments(staged.deb()))?;
        if !installed.success {
            // apt may have unpacked part of it, so the old version is only
            // expected, not checked.
            let head = format!(
                "CK Dev {} should still be installed: apt-get could not install CK Dev {} ({}): ",
                plan.current(),
                plan.version(),
                exit(installed.code),
            );
            return Err(with_tail(head, &installed.output()));
        }
        drop(staged);

        let queried = run(DPKG_QUERY, &dpkg_query_arguments())?;
        // Only the answer itself: a warning on the error output is not one.
        let reported = String::from_utf8_lossy(&queried.stdout);
        let expected = format!("install ok installed\t{}", plan.version());
        if !queried.success || reported.trim() != expected {
            let head = format!(
                "apt-get finished, but dpkg does not report CK Dev {} as installed ({}): ",
                plan.version(),
                exit(queried.code),
            );
            return Err(with_tail(head, &queried.output()));
        }
        Ok(Installed {
            from: plan.current().to_owned(),
            version: plan.version().to_owned(),
        })
    }

    fn exit(code: Option<i32>) -> String {
        code.map_or_else(|| "a signal".to_owned(), |code| format!("exit {code}"))
    }

    /// `head` followed by as much of the end of `output`, on one line, as
    /// keeps the whole within [`MESSAGE_LIMIT`] characters.
    fn with_tail(head: String, output: &[u8]) -> Error {
        let text = String::from_utf8_lossy(output);
        let line: String = text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .filter(|c| !c.is_control())
            .collect();
        let room = MESSAGE_LIMIT.saturating_sub(head.chars().count());
        let count = line.chars().count();
        let tail: String = line.chars().skip(count.saturating_sub(room)).collect();
        Error::Internal(format!("{head}{tail}"))
    }

    /// Runs `program` with `args`, a cleared environment and a fixed `PATH`,
    /// no input, and its output captured. The front end is non-interactive,
    /// so no package question can wait for an answer nobody can give.
    fn run(program: &str, args: &[OsString]) -> Result<Ran> {
        let output = Command::new(program)
            .args(args)
            .env_clear()
            .env("PATH", ROOT_PATH)
            .env("DEBIAN_FRONTEND", "noninteractive")
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .output()
            .map_err(|e| Error::Internal(format!("{program} could not be run: {e}")))?;
        Ok(Ran {
            success: output.status.success(),
            code: output.status.code(),
            stdout: output.stdout,
            stderr: output.stderr,
        })
    }
}

/// The release page of `version` (`X.Y.Z`), rebuilt from its parsed
/// numbers; `None` when `version` is not exactly that form. What the
/// window and the tray open.
pub fn release_url(version: &str) -> Option<String> {
    parse_app_version(version).map(page)
}

fn page((major, minor, patch): AppVersion) -> String {
    format!("{RELEASE_TAG_URL}v{major}.{minor}.{patch}")
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::{Value, json};

    use super::*;
    use crate::catalog::trust::SIGNING_CONTEXT;
    use crate::catalog::trust::test_signing::{self, TestKey};

    const CURRENT: &str = "1.2.3";

    /// The time every catalog check runs at; catalogs expire 90 days later.
    const NOW: u64 = 1_800_000_000;
    const EXPIRES: u64 = NOW + 90 * 24 * 60 * 60;

    /// What the signed entry's package pins.
    const DEB_BYTES: &[u8] = b"a package, never installed";

    fn at(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(seconds)
    }

    /// An `app` entry at `version` with one Linux x86_64 deb pinning `bytes`.
    fn app_entry(version: &str, bytes: &[u8]) -> Value {
        json!({
            "version": version,
            "notes": "Updates from inside the app.",
            "artifacts": [{
                "os": "linux",
                "arch": "x86_64",
                "url": format!("https://github.com/example/app/releases/download/v{version}/ck-dev.deb"),
                "sha256": test_signing::sha256_hex(bytes),
                "size": bytes.len(),
                "kind": DEB,
            }],
        })
    }

    /// A catalog at `sequence` with no runtimes and `app` as its entry,
    /// signed by `key`.
    fn app_catalog(key: &TestKey, sequence: u64, app: Option<Value>) -> Vec<u8> {
        let mut payload: Value =
            serde_json::from_slice(&test_signing::payload(sequence, EXPIRES, json!([]))).unwrap();
        if let Some(app) = app {
            payload["app"] = app;
        }
        let payload = serde_json::to_vec(&payload).unwrap();
        key.sign(SIGNING_CONTEXT, &payload).to_bytes()
    }

    #[test]
    fn root_plans_only_a_newer_package_from_a_catalog_it_checked_itself() {
        let key = TestKey::generate();
        let trust = Trust::new(vec![key.verifying_key()], 5).unwrap();
        let newer = || Some(app_entry("1.3.0", DEB_BYTES));

        let plan = plan_install(
            &app_catalog(&key, 5, newer()),
            &trust,
            CURRENT,
            Some(LINUX),
            at(NOW),
        )
        .unwrap();
        assert_eq!(
            (plan.current(), plan.version(), plan.size()),
            (CURRENT, "1.3.0", DEB_BYTES.len() as u64)
        );
        assert_eq!(*plan.sha256(), Sha256Digest::of(DEB_BYTES));
        assert_eq!(plan.package_file_name(), "ck-dev_1.3.0_amd64.deb");

        let other = TestKey::generate();
        let arm = Platform {
            os: Os::Linux,
            arch: Arch::Aarch64,
        };
        let cases = [
            (
                "another key",
                app_catalog(&other, 5, newer()),
                Some(LINUX),
                NOW,
                "untrusted",
            ),
            (
                "expired",
                app_catalog(&key, 5, newer()),
                Some(LINUX),
                EXPIRES,
                "expired",
            ),
            (
                "below the floor",
                app_catalog(&key, 4, newer()),
                Some(LINUX),
                NOW,
                "outdated",
            ),
            (
                "the same version",
                app_catalog(&key, 5, Some(app_entry(CURRENT, DEB_BYTES))),
                Some(LINUX),
                NOW,
                "not newer",
            ),
            (
                "an older version",
                app_catalog(&key, 5, Some(app_entry("1.2.2", DEB_BYTES))),
                Some(LINUX),
                NOW,
                "not newer",
            ),
            (
                "no entry",
                app_catalog(&key, 5, None),
                Some(LINUX),
                NOW,
                "no entry",
            ),
            (
                "another CPU",
                app_catalog(&key, 5, newer()),
                Some(arm),
                NOW,
                "no package",
            ),
            (
                "not a v1 computer",
                app_catalog(&key, 5, newer()),
                None,
                NOW,
                "no package",
            ),
        ];
        for (case, catalog, platform, now, expected) in cases {
            let error = plan_install(&catalog, &trust, CURRENT, platform, at(now)).unwrap_err();
            let actual = match &error {
                Error::CatalogUntrusted { .. } => "untrusted",
                Error::CatalogExpired { .. } => "expired",
                Error::CatalogOutdated { .. } => "outdated",
                Error::NotInCatalog { .. } => "no package",
                Error::Internal(message) if message.contains("not newer") => "not newer",
                Error::Internal(message) if message.contains("no CK Dev release") => "no entry",
                Error::Internal(message) if message.contains("no package") => "no package",
                _ => "other",
            };
            assert_eq!(actual, expected, "{case}: {error}");
        }
    }

    /// Only files are leftovers: a folder with a leftover's name must not
    /// make every later download fail.
    #[test]
    fn only_leftover_package_files_are_removed_before_a_download() {
        let root = crate::test_support::TempDir::new("app-leftover");
        let paths = Paths {
            home: root.path().to_path_buf(),
            data: root.path().join("data"),
            profile: crate::paths::Profile::Isolated,
        };
        layout::ensure(&paths).unwrap();
        let leftover = paths.new_app_package_file((1, 3, 0));
        fs::write(&leftover, b"partial").unwrap();
        let folder = paths.new_app_package_file((1, 3, 0));
        fs::create_dir(&folder).unwrap();
        let other = paths.downloads_dir().join("keep.txt");
        fs::write(&other, b"other").unwrap();

        remove_leftover_packages(&paths).unwrap();
        assert!(!leftover.exists());
        assert!(folder.is_dir());
        assert!(other.is_file());
    }

    #[test]
    fn the_apply_arguments_are_exactly_two_absolute_paths() {
        let catalog = std::env::temp_dir().join("data").join("catalog.json");
        let deb = std::env::temp_dir().join("data").join("app_1.3.0.1.0.part");
        let (c, d) = (catalog.to_str().unwrap(), deb.to_str().unwrap());
        let args = |list: &[&str]| list.iter().map(OsString::from).collect::<Vec<_>>();
        let expected = ApplyArgs {
            catalog: catalog.clone(),
            deb: deb.clone(),
        };
        for order in [["--catalog", c, "--deb", d], ["--deb", d, "--catalog", c]] {
            assert_eq!(parse_apply_args(&args(&order)).unwrap(), expected);
        }
        let refused: [(&str, Vec<&str>); 7] = [
            ("nothing", vec![]),
            (
                "a duplicate",
                vec!["--catalog", c, "--catalog", c, "--deb", d],
            ),
            (
                "an unknown argument",
                vec!["--catalog", c, "--deb", d, "--yes"],
            ),
            ("a flag with no path", vec!["--catalog", c, "--deb"]),
            ("a missing flag", vec!["--catalog", c]),
            (
                "a relative path",
                vec!["--catalog", "catalog.json", "--deb", d],
            ),
            ("a flag as the path", vec!["--catalog", "--deb", d]),
        ];
        for (case, list) in refused {
            let error = parse_apply_args(&args(&list)).unwrap_err();
            assert!(error.to_string().contains(APPLY_USAGE), "{case}: {error}");
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;

            let mut list = args(&["--catalog", c, "--deb"]);
            list.push(OsString::from_vec(b"/tmp/\xff.deb".to_vec()));
            assert!(parse_apply_args(&list).is_err());
        }
    }

    /// `stage` and `install_with` in a temporary folder that stands in for
    /// `/run`, with a fake apt and dpkg: nothing here runs as root.
    #[cfg(target_os = "linux")]
    mod root_side {
        use std::cell::RefCell;
        use std::fs::{self, DirBuilder};
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        use std::process::Command;

        use super::*;
        use crate::test_support::{TempDir, spawn_guard};

        /// A user's downloaded package and an empty stand-in for `/run`.
        struct Fixture {
            _root: TempDir,
            deb: PathBuf,
            run: PathBuf,
        }

        fn fixture(bytes: &[u8]) -> Fixture {
            let root = TempDir::new("app-update");
            let deb = root.path().join("app_1.3.0.1.0.part");
            fs::write(&deb, bytes).unwrap();
            let run = root.path().join("run");
            DirBuilder::new().mode(0o700).create(&run).unwrap();
            Fixture {
                _root: root,
                deb,
                run,
            }
        }

        fn plan() -> InstallPlan {
            let key = TestKey::generate();
            let trust = Trust::new(vec![key.verifying_key()], 0).unwrap();
            let catalog = app_catalog(&key, 1, Some(app_entry("1.3.0", DEB_BYTES)));
            plan_install(&catalog, &trust, CURRENT, Some(LINUX), at(NOW)).unwrap()
        }

        fn entries(dir: &Path) -> Vec<PathBuf> {
            fs::read_dir(dir)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect()
        }

        fn mode(path: &Path) -> u32 {
            fs::metadata(path).unwrap().permissions().mode() & 0o7777
        }

        #[test]
        fn a_matching_package_is_copied_into_a_new_private_folder_removed_on_drop() {
            let fixture = fixture(DEB_BYTES);
            let staged = stage(&plan(), &fixture.deb, &fixture.run).unwrap();

            assert_eq!(entries(&fixture.run), [staged.dir().to_path_buf()]);
            let name = staged.dir().file_name().unwrap().to_str().unwrap();
            assert!(name.starts_with("ck-dev-update."), "{name}");
            assert_eq!(
                staged.deb(),
                staged.dir().join("ck-dev_1.3.0_amd64.deb").as_path()
            );
            assert_eq!(fs::read(staged.deb()).unwrap(), DEB_BYTES);
            assert_eq!((mode(staged.dir()), mode(staged.deb())), (0o700, 0o600));

            drop(staged);
            assert_eq!(entries(&fixture.run), Vec::<PathBuf>::new());
        }

        #[test]
        fn a_package_off_its_pins_or_not_a_regular_file_is_refused_leaving_nothing() {
            let mut longer = DEB_BYTES.to_vec();
            longer.push(b'!');
            let mut flipped = DEB_BYTES.to_vec();
            flipped[0] ^= 1;
            for (case, bytes, expected) in [
                ("shorter", &DEB_BYTES[1..], "bytes, not the"),
                ("longer", &longer[..], "bytes, not the"),
                ("another digest", &flipped[..], "SHA-256"),
            ] {
                let fixture = fixture(bytes);
                let error = stage(&plan(), &fixture.deb, &fixture.run).unwrap_err();
                assert!(error.to_string().contains(expected), "{case}: {error}");
                assert_eq!(entries(&fixture.run), Vec::<PathBuf>::new(), "{case}");
            }

            let fixture = fixture(DEB_BYTES);
            let link = fixture.run.with_file_name("link.deb");
            std::os::unix::fs::symlink(&fixture.deb, &link).unwrap();
            let fifo = fixture.run.with_file_name("fifo.deb");
            let made = {
                let _spawns = spawn_guard();
                Command::new("mkfifo").arg(&fifo).status().unwrap()
            };
            assert!(made.success());
            for (case, path, expected) in [
                ("a link", link, "symbolic link"),
                ("a FIFO", fifo, "regular file"),
                ("a folder", fixture.run.clone(), "regular file"),
                ("a relative path", PathBuf::from("app.deb"), "absolute"),
            ] {
                let error = stage(&plan(), &path, &fixture.run).unwrap_err();
                assert!(error.to_string().contains(expected), "{case}: {error}");
                assert_eq!(entries(&fixture.run), Vec::<PathBuf>::new(), "{case}");
            }
        }

        type Calls = RefCell<Vec<(String, Vec<OsString>)>>;

        /// A fake runner: apt answers `apt`, dpkg-query answers `dpkg`. Each
        /// call is recorded; apt's also records whether the copy it was
        /// handed held the package's bytes at that moment.
        fn fake<'a>(
            calls: &'a Calls,
            copy_seen: &'a RefCell<bool>,
            apt: Ran,
            dpkg: &'a str,
        ) -> impl Fn(&str, &[OsString]) -> Result<Ran> + 'a {
            move |program: &str, args: &[OsString]| {
                calls.borrow_mut().push((program.to_owned(), args.to_vec()));
                if program == APT_GET {
                    let copy = args.last().map(PathBuf::from).unwrap();
                    *copy_seen.borrow_mut() = fs::read(copy).is_ok_and(|bytes| bytes == DEB_BYTES);
                    return Ok(apt.clone());
                }
                Ok(Ran {
                    success: true,
                    code: Some(0),
                    stdout: dpkg.as_bytes().to_vec(),
                    // A warning on the error output never decides the check.
                    stderr: b"dpkg-query: warning: files list file for package 'x' missing\n"
                        .to_vec(),
                })
            }
        }

        fn ok() -> Ran {
            Ran {
                success: true,
                code: Some(0),
                stdout: Vec::new(),
                stderr: Vec::new(),
            }
        }

        #[test]
        fn apt_installs_only_the_staged_copy_and_dpkg_must_report_the_new_version() {
            let fixture = fixture(DEB_BYTES);
            let plan = plan();
            let staged = stage(&plan, &fixture.deb, &fixture.run).unwrap();
            let copy = staged.deb().to_path_buf();
            let (calls, seen) = (Calls::default(), RefCell::new(false));

            let installed = install_with(
                staged,
                &plan,
                &fake(&calls, &seen, ok(), "install ok installed\t1.3.0\n"),
            )
            .unwrap();
            assert_eq!(
                installed,
                Installed {
                    from: CURRENT.to_owned(),
                    version: "1.3.0".to_owned(),
                }
            );
            let calls = calls.into_inner();
            assert_eq!(calls.len(), 2);
            assert_eq!(calls[0], (APT_GET.to_owned(), apt_arguments(&copy)));
            assert_eq!(
                calls[0].1,
                [
                    "install",
                    "--yes",
                    "--no-install-recommends",
                    "--no-remove",
                    "-o",
                    "DPkg::Lock::Timeout=60",
                    copy.to_str().unwrap(),
                ]
                .map(OsString::from)
            );
            // The copy under the stand-in for `/run`, never the user's file.
            assert!(copy.starts_with(&fixture.run) && copy != fixture.deb);
            assert!(seen.into_inner(), "apt was handed the checked copy");
            assert_eq!(calls[1].0, DPKG_QUERY);
            assert_eq!(entries(&fixture.run), Vec::<PathBuf>::new());
        }

        #[test]
        fn a_failed_install_or_another_reported_version_is_an_error_and_cleans_up() {
            let plan = plan();
            let failed = Ran {
                success: false,
                code: Some(100),
                stdout: b"Reading package lists...\n".to_vec(),
                stderr: b"E: Unable to locate package\n".to_vec(),
            };
            let cases = [
                (
                    failed,
                    "install ok installed\t1.3.0",
                    1,
                    "E: Unable to locate package",
                ),
                (ok(), "install ok installed\t1.2.3", 2, "does not report"),
                (
                    ok(),
                    "deinstall ok config-files\t1.3.0",
                    2,
                    "does not report",
                ),
            ];
            for (apt, dpkg, runs, expected) in cases {
                let fixture = fixture(DEB_BYTES);
                let staged = stage(&plan, &fixture.deb, &fixture.run).unwrap();
                let (calls, seen) = (Calls::default(), RefCell::new(false));
                let error =
                    install_with(staged, &plan, &fake(&calls, &seen, apt, dpkg)).unwrap_err();
                let message = error.to_string();
                assert!(message.contains(expected), "{dpkg}: {message}");
                let stderr = format!("ck {APPLY_WORD}: {message}\n");
                let shown = crate::hosts::helper_failure(
                    crate::hosts::ElevateTool::Pkexec,
                    Some(1),
                    "the CK Dev update",
                    stderr.as_bytes(),
                )
                .to_string();
                assert!(!shown.ends_with('…'), "the window shows all of it: {shown}");
                if runs == 1 {
                    assert!(
                        message.contains("CK Dev 1.2.3 should still be installed"),
                        "{message}"
                    );
                }
                assert_eq!(calls.into_inner().len(), runs, "{dpkg}");
                assert_eq!(entries(&fixture.run), Vec::<PathBuf>::new(), "{dpkg}");
            }
        }

        /// The window shows only the first part of the helper's error output,
        /// so a long apt failure still names the installed version and ends
        /// with apt's last line once the caller has cut it.
        #[test]
        fn a_long_apt_failure_fits_the_window_and_ends_with_apts_last_line() {
            let plan = plan();
            let last = "E: Sub-process /usr/bin/dpkg returned an error code (1)";
            let output = "Unpacking ck-dev (1.3.0) over (1.2.3) ...\n".repeat(40);
            let failed = Ran {
                success: false,
                code: Some(100),
                stdout: output.into_bytes(),
                stderr: last.as_bytes().to_vec(),
            };
            let fixture = fixture(DEB_BYTES);
            let staged = stage(&plan, &fixture.deb, &fixture.run).unwrap();
            let (calls, seen) = (Calls::default(), RefCell::new(false));
            let message = install_with(staged, &plan, &fake(&calls, &seen, failed, ""))
                .unwrap_err()
                .to_string();
            assert!(message.starts_with("CK Dev 1.2.3 should still be installed"));

            let stderr = format!("ck {APPLY_WORD}: {message}\n");
            let shown = crate::hosts::helper_failure(
                crate::hosts::ElevateTool::Pkexec,
                Some(1),
                "the CK Dev update",
                stderr.as_bytes(),
            )
            .to_string();
            assert!(shown.ends_with(last), "{shown}");
            assert!(shown.contains("CK Dev 1.2.3 should still be installed"));
        }
    }

    const LINUX: Platform = Platform {
        os: Os::Linux,
        arch: Arch::X86_64,
    };

    fn package(os: Os, arch: Arch, kind: &str, size: u64) -> AppArtifact {
        AppArtifact {
            os,
            arch,
            url: "https://github.com/example/app/releases/download/v1/ck-dev.deb".to_owned(),
            sha256: Sha256Digest::of(b"deb"),
            size,
            kind: kind.to_owned(),
        }
    }

    fn app(version: &str, artifacts: Vec<AppArtifact>) -> App {
        App {
            version: version.to_owned(),
            notes: "Updates from inside the app.".to_owned(),
            artifacts,
        }
    }

    fn linux_deb(version: &str) -> App {
        app(version, vec![package(Os::Linux, Arch::X86_64, DEB, 42)])
    }

    #[test]
    fn a_newer_deb_for_this_platform_is_offered_with_a_rebuilt_page() {
        for version in ["1.2.4", "1.3.0", "2.0.0", "1.10.0"] {
            assert_eq!(
                offer(Some(&linux_deb(version)), CURRENT, Some(LINUX), false),
                Some(AppUpdate {
                    version: version.to_owned(),
                    url: format!("{RELEASE_TAG_URL}v{version}"),
                    notes: "Updates from inside the app.".to_owned(),
                    size: 42,
                }),
                "{version}"
            );
        }
        // The deb is picked among packages for other platforms and kinds.
        let mixed = app(
            "2.0.0",
            vec![
                package(Os::Windows, Arch::X86_64, "msi", 1),
                package(Os::Linux, Arch::X86_64, "appimage", 2),
                package(Os::Linux, Arch::X86_64, DEB, 3),
            ],
        );
        assert_eq!(
            offer(Some(&mixed), CURRENT, Some(LINUX), false).map(|offer| offer.size),
            Some(3)
        );
        assert_eq!(
            release_url("1.2.4").as_deref(),
            Some(format!("{RELEASE_TAG_URL}v1.2.4").as_str())
        );
        assert_eq!(release_url("1.2.4/../../evil"), None);
    }

    #[test]
    fn nothing_is_offered_unless_newer_for_this_platform_and_unexpired() {
        // Not newer: the same version, older ones.
        for version in ["1.2.3", "1.2.2", "0.9.9"] {
            assert_eq!(
                offer(Some(&linux_deb(version)), CURRENT, Some(LINUX), false),
                None,
                "{version}"
            );
        }
        // An expired catalog, or no entry at all.
        assert_eq!(
            offer(Some(&linux_deb("9.0.0")), CURRENT, Some(LINUX), true),
            None
        );
        assert_eq!(offer(None, CURRENT, Some(LINUX), false), None);
        // A computer that is not a v1 one.
        assert_eq!(offer(Some(&linux_deb("9.0.0")), CURRENT, None, false), None);
        // A build whose own version is not plain `X.Y.Z`.
        assert_eq!(
            offer(Some(&linux_deb("9.0.0")), "1.2.3-dev", Some(LINUX), false),
            None
        );

        // Linux on another CPU, or only another kind for this one.
        let arm = Platform {
            os: Os::Linux,
            arch: Arch::Aarch64,
        };
        assert_eq!(
            offer(Some(&linux_deb("9.0.0")), CURRENT, Some(arm), false),
            None
        );
        let appimage = app(
            "9.0.0",
            vec![package(Os::Linux, Arch::X86_64, "appimage", 1)],
        );
        assert_eq!(offer(Some(&appimage), CURRENT, Some(LINUX), false), None);

        // macOS and Windows have no package kind, whatever the entry holds.
        let others = app(
            "9.0.0",
            vec![
                package(Os::Macos, Arch::Aarch64, "dmg", 1),
                package(Os::Macos, Arch::Aarch64, DEB, 1),
                package(Os::Windows, Arch::X86_64, "msi", 1),
                package(Os::Windows, Arch::X86_64, DEB, 1),
            ],
        );
        for platform in [
            Platform {
                os: Os::Macos,
                arch: Arch::Aarch64,
            },
            Platform {
                os: Os::Windows,
                arch: Arch::X86_64,
            },
        ] {
            assert_eq!(
                offer(Some(&others), CURRENT, Some(platform), false),
                None,
                "{platform}"
            );
        }
    }
}
