//! The tracked build inputs.
//!
//! - **`catalog/sources.lock.json`**, the [`Lock`]: one pinned upstream file
//!   per entry. Only `ck-release lock set` and `lock remove` write it, in its canonical form
//!   ([`Lock::to_canonical_bytes`]); [`Lock::load`] refuses any other bytes.
//! - **`catalog/php-lines.json`**, the [`Manifest`]: the PHP lines we build,
//!   the library stack of each, when php.net's security support ends, where
//!   an end-of-life line's security backports come from, and which extensions
//!   are built in, shared and on, or shared and off. It holds no pins: a
//!   line's exact PHP version is its `php` entry in the lock, its backport
//!   commit is its `php-patches` entry, each single fix no upstream branch
//!   carries is a `php-backport` entry, and a stack names a version *series*
//!   for a library whose two stacks need different versions.
//!
//! [`Inputs`] holds both and checks the rules that span them. A lock that
//! does not yet pin everything passes: the rule that a pin exists lives in
//! [`Inputs::php_entry`] and [`Inputs::stack_entries`], which the build calls.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use ck_core::catalog::schema::{MAX_ARTIFACT_BYTES, RuntimeName, RuntimeVersion, Sha256Digest};
use ck_core::extract::names::is_reserved_component;
use ck_core::version::{Build, PatchVersion};
use serde::{Deserialize, Serialize};
use time::{Date, Month};
use url::{Host, Url};

use crate::{Error, Result, to_pretty_json};

/// The lock schema this tool reads and writes.
pub const LOCK_SCHEMA: u32 = 1;

/// The manifest schema this tool reads.
pub const MANIFEST_SCHEMA: u32 = 1;

/// The only hosts a pinned URL may name. Hosts compare exactly, never by
/// suffix. GitHub's redirect to its asset host is the fetcher's concern; the
/// lock records only the first URL. The five sources added 2026-11-28,
/// phpMyAdmin's download host (2026-12-25), and Node's and PostgreSQL's
/// (2026-12-30) are approved for CI and pin refresh only: the app continues
/// to download runtime assets solely from verified GitHub Releases.
pub const APPROVED_HOSTS: &[&str] = &[
    "www.php.net",
    "github.com",
    "download.gnome.org",
    "www.sqlite.org",
    "curl.se",
    "downloads.php.net",
    "git.almalinux.org",
    "repo.almalinux.org",
    "security.ubuntu.com",
    "archive.ubuntu.com",
    "nginx.org",
    "cdn.mysql.com",
    "dev.mysql.com",
    "repo.mysql.com",
    "deb.debian.org",
    "files.phpmyadmin.net",
    "nodejs.org",
    "ftp.postgresql.org",
];

/// The lock entry name of the PHP source itself.
pub const PHP: &str = "php";

/// The lock entry name of an end-of-life line's security backports: the
/// commit archive of [`PHP_PATCHES_REPO`] that `refresh-pins.sh php-patches`
/// derived `build/php/patches/<line>/` from. Its version is
/// `<php version>+<commit>`, such as `8.1.34+<40 hex>`, and it is only ever
/// for the php version its line pins. The build applies the tracked patch,
/// never this archive, so no stack lists it; the pin's `patch_sha256` binds
/// the tracked patch's bytes, which the build checks before applying it.
pub const PHP_PATCHES: &str = "php-patches";

/// The one repository a `php-patches` pin may come from: Remi Collet's
/// security backports of php-src (D49).
pub const PHP_PATCHES_REPO: &str = "https://github.com/remicollet/php-src-security";

/// The lock entry name of one security fix that no upstream branch of the
/// line carries: AlmaLinux's patch for one CVE or GHSA id, which
/// `refresh-pins.sh php-backport` tracks as
/// `build/php/patches/<line>/0001-<id>.patch`. Its version is
/// `<php version>+<id in lower case>`, such as `8.4.29+cve-2026-129474`, and
/// it is only ever for the php version its line pins. Its SHA256 and size are
/// the patch file's own, which the build checks before applying it; no stack
/// lists it.
pub const PHP_BACKPORT: &str = "php-backport";

/// Every `php-backport` URL starts with this, then `<40 lower-case hex
/// commit>/SOURCES/<file>.patch`: one file of AlmaLinux's PHP package at one
/// commit, never a branch.
pub const PHP_BACKPORT_URL_PREFIX: &str = "https://git.almalinux.org/rpms/php/raw/commit/";

/// The lock entry name of Node's official Linux x86_64 binary tarball. Each
/// major we ship ("16", "22") has at most one pin, the version `X.Y.Z` that
/// its URL names ([`node_url`]); a refresh replaces the major's pin. No
/// stack lists it: each major's repack reads its own.
pub const NODE: &str = "node";

/// File names inside `catalog/`.
pub const LOCK_FILE: &str = "sources.lock.json";
pub const MANIFEST_FILE: &str = "php-lines.json";

const MAX_LICENSE_BYTES: usize = 128;
const MAX_URL_BYTES: usize = 2048;
const MAX_FILE_NAME_BYTES: usize = 128;
const MAX_NUMBER_DIGITS: usize = 4;
const MAX_EXTENSION_BYTES: usize = 32;

/// `catalog/sources.lock.json` in the repository this tool was built from.
/// The tool never ships, so a compile-time path is safe; `--lock` overrides it.
pub fn default_lock_path() -> PathBuf {
    catalog_dir().join(LOCK_FILE)
}

/// `catalog/php-lines.json`; `--manifest` overrides it.
pub fn default_manifest_path() -> PathBuf {
    catalog_dir().join(MANIFEST_FILE)
}

fn catalog_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("catalog")
}

/// What `refresh-pins.sh` checked upstream besides the SHA256 pin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum SignatureKind {
    /// A detached OpenPGP signature, checked with `gpgv` against the pinned
    /// keyring and fingerprint allow-list.
    Gpg,
    /// A minisign signature against a pinned public key.
    Minisig,
    /// Only a checksum file published upstream next to the download.
    Sha256File,
    /// Nothing upstream to check: the pin is the only check.
    None,
}

impl SignatureKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Gpg => "gpg",
            Self::Minisig => "minisig",
            Self::Sha256File => "sha256-file",
            Self::None => "none",
        }
    }
}

/// `catalog/sources.lock.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lock {
    pub schema: u32,
    pub entries: Vec<LockEntry>,
}

/// One pinned upstream file. Fields serialize in this order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LockEntry {
    pub name: RuntimeName,
    pub version: RuntimeVersion,
    pub url: String,
    pub sha256: Sha256Digest,
    pub size: u64,
    /// SPDX licence expression of the component.
    pub license: String,
    pub signature: SignatureKind,
    /// The SHA256 of `build/php/patches/<line>/0000-security.patch`, which
    /// `refresh-pins.sh php-patches` derived from this archive and the build
    /// checks before applying it. Present exactly on a [`PHP_PATCHES`] pin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch_sha256: Option<Sha256Digest>,
}

impl LockEntry {
    /// The URL's last path segment: the name the fetcher saves the file as.
    /// A safe file name once [`LockEntry::validate`] has passed, which every
    /// entry of a parsed [`Lock`] has.
    pub fn file_name(&self) -> &str {
        last_segment(&self.url)
    }

    /// The URL, size and licence rules of one entry, and a `patch_sha256`
    /// on a [`PHP_PATCHES`] pin and on no other.
    pub fn validate(&self) -> Result<()> {
        let what = self.label();
        let wrap = |reason: String| Error::Invalid(format!("{what}: {reason}"));
        check_url(&self.url).map_err(wrap)?;
        check_size(self.size).map_err(wrap)?;
        check_license(&self.license).map_err(wrap)?;
        match (
            self.name.as_str() == PHP_PATCHES,
            self.patch_sha256.is_some(),
        ) {
            (true, false) => Err(wrap(
                "a php-patches pin records the SHA256 of its security patch (patch_sha256)"
                    .to_owned(),
            )),
            (false, true) => Err(wrap("only a php-patches pin has a patch_sha256".to_owned())),
            _ => Ok(()),
        }
    }

    /// One line of `lock export`: eight fields separated by one tab, ending
    /// in a newline. No field is empty or holds a tab or newline.
    ///
    /// `name  version  url  sha256  size  license  signature  file`
    pub fn export_line(&self) -> String {
        format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            self.name,
            self.version,
            self.url,
            self.sha256,
            self.size,
            self.license,
            self.signature.as_str(),
            self.file_name()
        )
    }

    fn label(&self) -> String {
        format!("lock entry {} {}", self.name, self.version)
    }

    fn same_pin(&self, other: &Self) -> bool {
        self.name == other.name
            && self
                .version
                .as_str()
                .eq_ignore_ascii_case(other.version.as_str())
    }
}

impl Lock {
    /// An empty lock.
    pub fn new() -> Self {
        Self {
            schema: LOCK_SCHEMA,
            entries: Vec::new(),
        }
    }

    /// Parses and checks a lock: the schema, each entry, and no two entries
    /// for one name and version (versions compare ignoring case).
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let lock: Self = serde_json::from_slice(bytes)
            .map_err(|error| Error::Invalid(format!("the lock: {error}")))?;
        lock.validate()?;
        Ok(lock)
    }

    pub fn validate(&self) -> Result<()> {
        if self.schema != LOCK_SCHEMA {
            return Err(Error::Invalid(format!(
                "lock schema {} is not {LOCK_SCHEMA}",
                self.schema
            )));
        }
        let mut seen = HashSet::new();
        for entry in &self.entries {
            entry.validate()?;
            if !seen.insert((
                entry.name.as_str(),
                entry.version.as_str().to_ascii_lowercase(),
            )) {
                return Err(Error::Invalid(format!(
                    "{} is pinned more than once (versions compare ignoring case)",
                    entry.label()
                )));
            }
        }
        Ok(())
    }

    /// Reads a lock file. Its bytes must be exactly
    /// [`Lock::to_canonical_bytes`], so every change goes through `lock set` or
    /// `lock remove`.
    pub fn load(path: &Path) -> Result<Self> {
        let bytes = fs::read(path).map_err(|e| Error::io("read", path, e))?;
        let lock = Self::parse(&bytes)
            .map_err(|error| Error::Invalid(format!("{}: {error}", path.display())))?;
        if bytes != lock.to_canonical_bytes()? {
            return Err(Error::Invalid(format!(
                "{} is not in the form `ck-release lock set` writes (sorted entries, \
                 two-space JSON, one trailing newline)",
                path.display()
            )));
        }
        Ok(lock)
    }

    /// Entries sorted by name, then version; two-space JSON; a trailing
    /// newline.
    pub fn to_canonical_bytes(&self) -> Result<Vec<u8>> {
        let mut sorted = self.clone();
        sorted.sort();
        to_pretty_json(&sorted)
    }

    /// Adds `entry`, or replaces the entry with its name and version.
    pub fn set(&mut self, entry: LockEntry) {
        self.entries.retain(|old| !old.same_pin(&entry));
        self.entries.push(entry);
        self.sort();
    }

    /// Checks the lock, then replaces `path` atomically with its canonical
    /// bytes.
    pub fn save(&self, path: &Path) -> Result<()> {
        self.validate()?;
        write_atomic(path, &self.to_canonical_bytes()?)
    }

    fn sort(&mut self) {
        self.entries.sort_by(|a, b| {
            (a.name.as_str(), a.version.as_str()).cmp(&(b.name.as_str(), b.version.as_str()))
        });
    }
}

impl Default for Lock {
    fn default() -> Self {
        Self::new()
    }
}

/// A library stack: every library a group of PHP lines links, built once
/// per OS. Everything that links libssl must use the same libssl.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    clap::ValueEnum,
)]
#[serde(rename_all = "lowercase")]
pub enum Stack {
    /// OpenSSL 1.1.1, for PHP 7.4 and 8.0.
    Legacy,
    /// OpenSSL 3, for PHP 8.1 and later.
    Current,
}

impl Stack {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Legacy => "legacy",
            Self::Current => "current",
        }
    }
}

/// `catalog/php-lines.json`. Hand-edited; formatted by prettier.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub schema: u32,
    /// For each stack, the version series of each library that differs
    /// between stacks. A library not named here has one pin, shared by every
    /// stack.
    pub stacks: BTreeMap<Stack, BTreeMap<RuntimeName, String>>,
    pub lines: Vec<Line>,
}

/// One PHP line we build.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Line {
    /// The minor line, such as `8.5`.
    pub line: String,
    pub stack: Stack,
    /// Platform IDs with build coverage for this line.
    pub platforms: Vec<String>,
    /// When true, the build planner allows smoke runs but not clean candidates.
    pub ci_only: bool,
    /// The build part of the release version (D24, D43): `ck<N>` or a dated
    /// `YYYYMMDD-NN`, as in `8.5.12-ck3` or `8.5.12-20261227-01`. A rebuild
    /// of the same PHP patch gets a newer one.
    pub build: String,
    /// The catalog licence: PHP's own. Library licences ship in the archive.
    pub license: String,
    /// The last day of php.net's security support, `YYYY-MM-DD`. A line
    /// that is not CI-only needs `patches` before a release once this day
    /// has passed ([`Line::validate_on`]).
    pub security_until: String,
    /// Where the line's security backports come from once php.net stops
    /// (D49). The commit is never here: it is the line's `php-patches` pin.
    #[serde(default)]
    pub patches: Option<Patches>,
    pub extensions: Extensions,
}

/// An end-of-life line's security backports.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Patches {
    pub source: PatchSource,
    /// The branch of [`PHP_PATCHES_REPO`] the line's `php-patches` pin is
    /// taken from, `PHP-<line>-security-backports` (the name
    /// `refresh-pins.sh php-patches` reads). `null` while the repository has
    /// no branch for the line: the line then has no pin and no patch.
    pub branch: Option<String>,
}

/// The one patch source a line may name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PatchSource {
    /// Remi Collet's `php-src-security`, [`PHP_PATCHES_REPO`].
    RemiPhpSrcSecurity,
}

impl PatchSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RemiPhpSrcSecurity => "remi-php-src-security",
        }
    }
}

impl Line {
    /// The security branch the line's backports are pinned from, if any.
    pub fn backports_branch(&self) -> Option<&str> {
        self.patches.as_ref()?.branch.as_deref()
    }

    /// The release rule of D49: a line that is not CI-only and whose
    /// php.net security support ended before `today` names its security
    /// patches. Only a release asks it, with its own day; parsing a manifest
    /// never reads the clock, so `lock check` and the build give the same
    /// answer on any day.
    pub fn validate_on(&self, today: Date) -> Result<()> {
        let until = parse_day(&self.security_until).ok_or_else(|| {
            Error::Invalid(format!(
                "PHP line {:?}: security_until {:?} is not a day YYYY-MM-DD",
                self.line, self.security_until
            ))
        })?;
        if !self.ci_only && until < today && self.patches.is_none() {
            return Err(Error::Invalid(format!(
                "PHP line {:?}: php.net's security support ended on {}: a line that is not \
                 CI-only needs its security patches (\"patches\", D49) before a release",
                self.line, self.security_until
            )));
        }
        Ok(())
    }
}

/// The extension classes of one line, by the lower-case names configure
/// and the `.so` files use.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Extensions {
    /// Compiled into the binary.
    pub builtin: Vec<String>,
    /// Shared, and on in the generated ini.
    pub default: Vec<String>,
    /// Shared, and off until the user turns it on.
    pub optional: Vec<String>,
}

impl Manifest {
    /// Parses and checks a manifest.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let manifest: Self = serde_json::from_slice(bytes)
            .map_err(|error| Error::Invalid(format!("the manifest: {error}")))?;
        manifest.validate()?;
        Ok(manifest)
    }

    pub fn load(path: &Path) -> Result<Self> {
        let bytes = fs::read(path).map_err(|e| Error::io("read", path, e))?;
        Self::parse(&bytes).map_err(|error| Error::Invalid(format!("{}: {error}", path.display())))
    }

    /// The schema; each series; and for each line its syntax, its stack, a
    /// build part the app can read, its licence, its security end date, its
    /// patch source, and extension names that are valid and in one class
    /// only. It reads no clock: the date rule is [`Line::validate_on`].
    pub fn validate(&self) -> Result<()> {
        if self.schema != MANIFEST_SCHEMA {
            return Err(Error::Invalid(format!(
                "manifest schema {} is not {MANIFEST_SCHEMA}",
                self.schema
            )));
        }
        for (stack, series) in &self.stacks {
            for (name, prefix) in series {
                if is_stackless(name.as_str()) {
                    return Err(Error::Invalid(format!(
                        "stack {}: {name} is chosen by line, not by stack",
                        stack.as_str()
                    )));
                }
                if RuntimeVersion::new(prefix.clone()).is_err() {
                    return Err(Error::Invalid(format!(
                        "stack {}: {prefix:?} is not a version series for {name}",
                        stack.as_str()
                    )));
                }
            }
        }
        let mut lines = HashSet::new();
        for line in &self.lines {
            let what = format!("PHP line {:?}", line.line);
            let wrap = |reason: String| Error::Invalid(format!("{what}: {reason}"));
            if !is_php_line(&line.line) {
                return Err(wrap("is not a minor line such as 8.5".to_owned()));
            }
            if !lines.insert(line.line.as_str()) {
                return Err(wrap("is listed more than once".to_owned()));
            }
            if !self.stacks.contains_key(&line.stack) {
                return Err(wrap(format!(
                    "stack {} is not in \"stacks\"",
                    line.stack.as_str()
                )));
            }
            if line.platforms.is_empty()
                || line.platforms.iter().collect::<HashSet<_>>().len() != line.platforms.len()
            {
                return Err(wrap("platforms must be nonempty and unique".to_owned()));
            }
            if Build::parse_suffix(&line.build).is_none() {
                return Err(wrap(format!(
                    "build {:?} is not ck<N> or YYYYMMDD-NN, such as \"20261227-01\"",
                    line.build
                )));
            }
            check_license(&line.license).map_err(wrap)?;
            if parse_day(&line.security_until).is_none() {
                return Err(wrap(format!(
                    "security_until {:?} is not a day YYYY-MM-DD, such as \"2026-12-31\"",
                    line.security_until
                )));
            }
            if let Some(branch) = line.backports_branch() {
                let want = format!("PHP-{}-security-backports", line.line);
                if branch != want {
                    return Err(wrap(format!(
                        "the security branch is {branch:?}; the line's branch is {want:?}"
                    )));
                }
            }
            let mut names = HashSet::new();
            let all = line
                .extensions
                .builtin
                .iter()
                .chain(&line.extensions.default)
                .chain(&line.extensions.optional);
            for name in all {
                if !is_extension_name(name) {
                    return Err(wrap(format!(
                        "{name:?} is not an extension name (1 to {MAX_EXTENSION_BYTES} of a-z, \
                         0-9 and '_', starting with a letter)"
                    )));
                }
                if !names.insert(name.as_str()) {
                    return Err(wrap(format!("extension {name} is listed more than once")));
                }
            }
        }
        Ok(())
    }

    pub fn line(&self, line: &str) -> Option<&Line> {
        self.lines.iter().find(|candidate| candidate.line == line)
    }

    /// The release rule for the php release `version` (`X.Y.Z-<build>`): its
    /// line is in the manifest and passes [`Line::validate_on`] on `today`.
    pub fn check_release_on(&self, version: &str, today: Date) -> Result<()> {
        let upstream = version
            .split_once('-')
            .map_or(version, |(upstream, _)| upstream);
        let line = php_line_of(upstream)
            .and_then(|line| self.line(line))
            .ok_or_else(|| {
                Error::Invalid(format!(
                    "php {version} is not a release of a line in {MANIFEST_FILE}"
                ))
            })?;
        line.validate_on(today)
    }

    /// The release rule for a publish of `lines` (minor lines, such as
    /// 8.5): each is in the manifest and passes [`Line::validate_on`] on
    /// `today`. `lock check --release` asks it.
    pub fn check_lines_on<S: AsRef<str>>(&self, lines: &[S], today: Date) -> Result<()> {
        for name in lines {
            let name = name.as_ref();
            self.line(name)
                .ok_or_else(|| {
                    Error::Invalid(format!("PHP line {name:?} is not in {MANIFEST_FILE}"))
                })?
                .validate_on(today)?;
        }
        Ok(())
    }

    /// What `lock check` warns about on `today`: each line that
    /// [`Line::validate_on`] would refuse to release.
    pub fn security_warnings(&self, today: Date) -> Vec<String> {
        self.lines
            .iter()
            .filter_map(|line| line.validate_on(today).err())
            .map(|error| error.to_string())
            .collect()
    }
}

/// The lock and the manifest, checked together.
#[derive(Debug, Clone)]
pub struct Inputs {
    pub lock: Lock,
    pub manifest: Manifest,
}

impl Inputs {
    /// Checks the rules that span both files:
    ///
    /// - each `php` entry is a version `X.Y.Z` whose line `X.Y` is in the
    ///   manifest, and each line has at most one;
    /// - each `php-patches` entry is `<X.Y.Z>+<commit>` for exactly the php
    ///   version its line pins, from [`PHP_PATCHES_REPO`]'s archive of that
    ///   commit, for a line whose manifest names a security branch, and each
    ///   line has at most one;
    /// - each `php-backport` entry is `<X.Y.Z>+<id>` for exactly the php
    ///   version its line pins, from one file of AlmaLinux's package at one
    ///   commit ([`PHP_BACKPORT_URL_PREFIX`]), and each line has at most one
    ///   per id;
    /// - each `node` entry is a version `X.Y.Z` from exactly [`node_url`],
    ///   and each major has at most one;
    /// - for each stack, each library has at most one entry it could use:
    ///   in the stack's series when the stack names one, otherwise any.
    pub fn new(lock: Lock, manifest: Manifest) -> Result<Self> {
        let inputs = Self { lock, manifest };
        inputs.check()?;
        Ok(inputs)
    }

    /// [`Lock::load`] and [`Manifest::load`], then [`Inputs::new`].
    pub fn load(lock: &Path, manifest: &Path) -> Result<Self> {
        Self::new(Lock::load(lock)?, Manifest::load(manifest)?)
    }

    /// Sets a pin and checks the cross-file rules. PHP has one source pin
    /// and at most one `php-patches` pin per minor line, and Node one pin
    /// per major; a refresh replaces that line's previous pin of the same
    /// name. Other pins still use [`Lock::set`]'s exact-version rule.
    ///
    /// A line's php pin cannot move to another patch while its
    /// `php-patches` or a `php-backport` pin is for the old one: those
    /// patches were derived from, or checked against, the old tarball. A
    /// `php-backport` pin replaces only the pin of its own line and id.
    pub fn set(&mut self, entry: LockEntry) -> Result<()> {
        entry.validate()?;
        let mut lock = self.lock.clone();
        let name = entry.name.as_str();
        if is_one_per_line(name)
            && let Some(line) = line_pin_line(name, entry.version.as_str())
        {
            lock.entries.retain(|old| {
                old.name.as_str() != name || line_pin_line(name, old.version.as_str()) != Some(line)
            });
        }
        lock.set(entry);
        lock.validate()?;
        let candidate = Self {
            lock,
            manifest: self.manifest.clone(),
        };
        candidate.check()?;
        *self = candidate;
        Ok(())
    }

    /// Removes the pin of `name` and `version` (versions compare ignoring
    /// case), then checks the cross-file rules again. An error, changing
    /// nothing, when no such pin exists or the rest no longer passes.
    pub fn remove(&mut self, name: &RuntimeName, version: &RuntimeVersion) -> Result<()> {
        let mut lock = self.lock.clone();
        let count = lock.entries.len();
        lock.entries.retain(|entry| {
            entry.name != *name
                || !entry
                    .version
                    .as_str()
                    .eq_ignore_ascii_case(version.as_str())
        });
        if lock.entries.len() == count {
            return Err(Error::Invalid(format!(
                "{LOCK_FILE} has no pin {name} {version}"
            )));
        }
        lock.validate()?;
        let candidate = Self {
            lock,
            manifest: self.manifest.clone(),
        };
        candidate.check()?;
        *self = candidate;
        Ok(())
    }

    fn check(&self) -> Result<()> {
        let mut php_lines = HashSet::new();
        for entry in self.php_entries() {
            let Some(line) = php_line_of(entry.version.as_str()) else {
                return Err(Error::Invalid(format!(
                    "{}: a PHP pin is a version X.Y.Z",
                    entry.label()
                )));
            };
            if self.manifest.line(line).is_none() {
                return Err(Error::Invalid(format!(
                    "{}: line {line} is not in {MANIFEST_FILE}",
                    entry.label()
                )));
            }
            if !php_lines.insert(line) {
                return Err(Error::Invalid(format!(
                    "line {line} has more than one php pin"
                )));
            }
        }
        let mut patched_lines = HashSet::new();
        for entry in self.entries_named(PHP_PATCHES) {
            let Some((php, commit)) = split_patches_version(entry.version.as_str()) else {
                return Err(Error::Invalid(format!(
                    "{}: a php-patches pin is <php version X.Y.Z>+<40 lower-case hex commit>",
                    entry.label()
                )));
            };
            let url = format!("{PHP_PATCHES_REPO}/archive/{commit}.tar.gz");
            if entry.url != url {
                return Err(Error::Invalid(format!(
                    "{}: the URL must be {url}",
                    entry.label()
                )));
            }
            let line = php_line_of(php).unwrap_or_default();
            match self
                .php_entries()
                .find(|pin| php_line_of(pin.version.as_str()) == Some(line))
            {
                Some(pin) if pin.version.as_str() == php => {}
                Some(pin) => {
                    return Err(Error::Invalid(format!(
                        "{}: line {line} pins php {}, but the patches were derived from php \
                         {php}'s tarball; a patched line's php pin cannot move to another \
                         patch",
                        entry.label(),
                        pin.version
                    )));
                }
                None => {
                    return Err(Error::Invalid(format!(
                        "{}: line {line} has no php pin",
                        entry.label()
                    )));
                }
            }
            if self
                .manifest
                .line(line)
                .and_then(Line::backports_branch)
                .is_none()
            {
                return Err(Error::Invalid(format!(
                    "{}: {MANIFEST_FILE} names no security branch for line {line} \
                     (\"patches\": {{\"branch\": ...}})",
                    entry.label()
                )));
            }
            if !patched_lines.insert(line) {
                return Err(Error::Invalid(format!(
                    "line {line} has more than one php-patches pin"
                )));
            }
        }
        let mut backports = HashSet::new();
        for entry in self.entries_named(PHP_BACKPORT) {
            let Some((php, id)) = split_backport_version(entry.version.as_str()) else {
                return Err(Error::Invalid(format!(
                    "{}: a php-backport pin is <php version X.Y.Z>+<id>, where the id is \
                     cve-YYYY-NNNN or ghsa-xxxx-xxxx-xxxx in lower case",
                    entry.label()
                )));
            };
            if !is_backport_url(&entry.url) {
                return Err(Error::Invalid(format!(
                    "{}: the URL must be {PHP_BACKPORT_URL_PREFIX}<40 lower-case hex \
                     commit>/SOURCES/<file>.patch",
                    entry.label()
                )));
            }
            let line = php_line_of(php).unwrap_or_default();
            if !backports.insert((line, id)) {
                return Err(Error::Invalid(format!(
                    "line {line} has more than one php-backport pin for {id}"
                )));
            }
            match self
                .php_entries()
                .find(|pin| php_line_of(pin.version.as_str()) == Some(line))
            {
                Some(pin) if pin.version.as_str() == php => {}
                Some(pin) => {
                    return Err(Error::Invalid(format!(
                        "{}: line {line} pins php {}, but the backport {id} was checked against \
                         php {php}'s tarball; run refresh-pins.sh php-backport {line} --remove \
                         {id} before the php pin moves",
                        entry.label(),
                        pin.version
                    )));
                }
                None => {
                    return Err(Error::Invalid(format!(
                        "{}: line {line} has no php pin",
                        entry.label()
                    )));
                }
            }
        }
        let mut node_majors = HashSet::new();
        for entry in self.entries_named(NODE) {
            let version = entry.version.as_str();
            let Some(major) = node_major(version) else {
                return Err(Error::Invalid(format!(
                    "{}: a node pin is a version X.Y.Z",
                    entry.label()
                )));
            };
            let url = node_url(version);
            if entry.url != url {
                return Err(Error::Invalid(format!(
                    "{}: the URL must be {url}",
                    entry.label()
                )));
            }
            if !node_majors.insert(major) {
                return Err(Error::Invalid(format!(
                    "node {major} has more than one pin; a refresh replaces the major's pin"
                )));
            }
        }
        for stack in self.manifest.stacks.keys() {
            self.resolve_stack(*stack, false)?;
        }
        Ok(())
    }

    /// The `php` entry of `line`; an error when the line is unknown or not
    /// pinned yet.
    pub fn php_entry(&self, line: &str) -> Result<&LockEntry> {
        if self.manifest.line(line).is_none() {
            return Err(Error::Invalid(format!(
                "line {line:?} is not in {MANIFEST_FILE}"
            )));
        }
        self.php_entries()
            .find(|entry| php_line_of(entry.version.as_str()) == Some(line))
            .ok_or_else(|| Error::Invalid(format!("line {line} has no php pin in {LOCK_FILE}")))
    }

    /// Every library entry `stack` builds, one per name, sorted by name.
    /// An error when a library the stack names a series for has no pin in
    /// that series.
    pub fn stack_entries(&self, stack: Stack) -> Result<Vec<&LockEntry>> {
        self.resolve_stack(stack, true)
    }

    /// What the build needs to know about `line`. A line whose manifest
    /// names a security branch needs its `php-patches` pin: without it the
    /// line would build from the bare php.net source.
    pub fn line_info(&self, line: &str) -> Result<LineInfo<'_>> {
        self.line_info_with(line, true)
    }

    /// [`Inputs::line_info`], except that a line whose manifest names a
    /// security branch may lack its `php-patches` pin: its commit and patch
    /// SHA256 then read `none`. For `refresh-pins.sh php-backport`, which
    /// the owner may run before that pin exists; never for a build.
    pub fn line_info_without_patches_pin(&self, line: &str) -> Result<LineInfo<'_>> {
        self.line_info_with(line, false)
    }

    fn line_info_with(&self, line: &str, require_patches: bool) -> Result<LineInfo<'_>> {
        let php = self.php_entry(line)?;
        let line = self
            .manifest
            .line(line)
            .ok_or_else(|| Error::Invalid(format!("line {line:?} is not in {MANIFEST_FILE}")))?;
        let version = format!("{}-{}", php.version, line.build);
        if PatchVersion::parse(&version).is_none() {
            return Err(Error::Invalid(format!(
                "PHP line {:?}: {version} is not a release version the app can order",
                line.line
            )));
        }
        let version = RuntimeVersion::new(version)?;
        let backports = self.entries_named(PHP_PATCHES).find_map(|entry| {
            let (pinned, commit) = split_patches_version(entry.version.as_str())?;
            (php_line_of(pinned) == Some(line.line.as_str())).then_some((commit, entry))
        });
        if let (true, Some(branch), None) = (require_patches, line.backports_branch(), backports) {
            return Err(Error::Invalid(format!(
                "PHP line {:?} takes its security backports from {PHP_PATCHES_REPO} {branch}, and \
                 {LOCK_FILE} has no php-patches pin for it: run refresh-pins.sh php-patches {}",
                line.line, line.line
            )));
        }
        let backport_pins = self
            .entries_named(PHP_BACKPORT)
            .filter(|entry| {
                split_backport_version(entry.version.as_str())
                    .is_some_and(|(pinned, _)| pinned == php.version.as_str())
            })
            .collect();
        Ok(LineInfo {
            line,
            php,
            version,
            backports: backports.map(|(commit, _)| commit),
            security_patch_sha256: backports.and_then(|(_, entry)| entry.patch_sha256.as_ref()),
            backport_pins,
        })
    }

    fn php_entries(&self) -> impl Iterator<Item = &LockEntry> {
        self.entries_named(PHP)
    }

    fn entries_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a LockEntry> {
        self.lock
            .entries
            .iter()
            .filter(move |entry| entry.name.as_str() == name)
    }

    /// With `require_all` false, a library with no entry in its series is
    /// skipped, so a lock can be pinned one entry at a time.
    fn resolve_stack(&self, stack: Stack, require_all: bool) -> Result<Vec<&LockEntry>> {
        let empty = BTreeMap::new();
        let series = self.manifest.stacks.get(&stack).unwrap_or(&empty);
        let names: BTreeSet<&RuntimeName> = self
            .lock
            .entries
            .iter()
            .filter(|entry| !is_stackless(entry.name.as_str()))
            .map(|entry| &entry.name)
            .collect();
        let mut chosen = Vec::new();
        for name in &names {
            let prefix = series.get(*name);
            let candidates: Vec<&LockEntry> = self
                .lock
                .entries
                .iter()
                .filter(|entry| &entry.name == *name)
                .filter(|entry| {
                    prefix.is_none_or(|prefix| in_series(entry.version.as_str(), prefix))
                })
                .collect();
            match candidates.as_slice() {
                [entry] => chosen.push(*entry),
                [] if !require_all => {}
                [] => {
                    return Err(Error::Invalid(format!(
                        "stack {}: no pin of {name} in series {:?}",
                        stack.as_str(),
                        prefix.map_or("", String::as_str)
                    )));
                }
                _ => {
                    return Err(Error::Invalid(format!(
                        "stack {}: more than one pin of {name} fits; name a series for it in \
                         {MANIFEST_FILE}",
                        stack.as_str()
                    )));
                }
            }
        }
        if require_all && let Some(name) = series.keys().find(|name| !names.contains(name)) {
            return Err(Error::Invalid(format!(
                "stack {}: {name} has no pin in {LOCK_FILE}",
                stack.as_str()
            )));
        }
        Ok(chosen)
    }
}

/// One PHP line resolved against the lock: the output of `lock line`.
#[derive(Debug, Clone)]
pub struct LineInfo<'a> {
    pub line: &'a Line,
    pub php: &'a LockEntry,
    /// The release version, `<php version>-<build>`.
    pub version: RuntimeVersion,
    /// The commit of the line's `php-patches` pin, when it has one.
    pub backports: Option<&'a str>,
    /// That pin's `patch_sha256`: the security patch the build may apply.
    pub security_patch_sha256: Option<&'a Sha256Digest>,
    /// The line's `php-backport` pins, sorted by id.
    pub backport_pins: Vec<&'a LockEntry>,
}

impl LineInfo<'_> {
    /// `key<TAB>value` lines in a fixed order; lists are separated by one
    /// space and may be empty, and a missing patch source, branch or commit
    /// reads `none`:
    ///
    /// ```text
    /// line              8.1
    /// php               8.1.34
    /// version           8.1.34-20261228-01
    /// build             20261228-01
    /// stack             current
    /// license           PHP-3.01
    /// builtin           ctype date ...
    /// default           curl fileinfo ...
    /// optional          ftp shmop ...
    /// security_until    2025-12-31
    /// patch_source      remi-php-src-security
    /// backports_repo    https://github.com/remicollet/php-src-security
    /// backports_branch  PHP-8.1-security-backports
    /// backports_commit  <40 hex>
    /// security_patch_sha256  <64 hex>
    /// backport          cve-2026-129474 <64 hex>
    /// ```
    ///
    /// The last key repeats, once per `php-backport` pin (`<id> <the
    /// patch's SHA256>`), and is absent when the line has none.
    pub fn export(&self) -> String {
        const NONE: &str = "none";
        let extensions = &self.line.extensions;
        let mut text = String::new();
        let mut field = |key: &str, value: &str| {
            let _ = writeln!(text, "{key}\t{value}");
        };
        field("line", &self.line.line);
        field("php", self.php.version.as_str());
        field("version", self.version.as_str());
        field("build", &self.line.build);
        field("stack", self.line.stack.as_str());
        field("license", &self.line.license);
        field("builtin", &extensions.builtin.join(" "));
        field("default", &extensions.default.join(" "));
        field("optional", &extensions.optional.join(" "));
        field("security_until", &self.line.security_until);
        let source = self.line.patches.as_ref().map(|patches| patches.source);
        field("patch_source", source.map_or(NONE, PatchSource::as_str));
        field(
            "backports_repo",
            if source.is_some() {
                PHP_PATCHES_REPO
            } else {
                NONE
            },
        );
        field(
            "backports_branch",
            self.line.backports_branch().unwrap_or(NONE),
        );
        field("backports_commit", self.backports.unwrap_or(NONE));
        let patch_sha256 = self.security_patch_sha256.map(ToString::to_string);
        field(
            "security_patch_sha256",
            patch_sha256.as_deref().unwrap_or(NONE),
        );
        for entry in &self.backport_pins {
            if let Some((_, id)) = split_backport_version(entry.version.as_str()) {
                field("backport", &format!("{id} {}", entry.sha256));
            }
        }
        text
    }
}

/// 1 to 128 bytes with no control characters: `ck-core`'s catalog rule.
pub(crate) fn check_license(license: &str) -> Result<(), String> {
    if license.is_empty()
        || license.len() > MAX_LICENSE_BYTES
        || license.chars().any(char::is_control)
    {
        return Err(format!(
            "the licence is not 1 to {MAX_LICENSE_BYTES} bytes without control characters"
        ));
    }
    Ok(())
}

/// 1 byte to `ck-core`'s artifact limit.
pub(crate) fn check_size(size: u64) -> Result<(), String> {
    if !(1..=MAX_ARTIFACT_BYTES).contains(&size) {
        return Err(format!(
            "size {size} is not 1 to {MAX_ARTIFACT_BYTES} bytes"
        ));
    }
    Ok(())
}

/// HTTPS to an approved host with no userinfo, port, query or fragment,
/// written exactly as the URL parser writes it, ending in a safe file name.
fn check_url(text: &str) -> Result<(), String> {
    if text.len() > MAX_URL_BYTES {
        return Err(format!("the URL is over {MAX_URL_BYTES} bytes"));
    }
    let url = Url::parse(text).map_err(|error| format!("the URL does not parse: {error}"))?;
    if url.as_str() != text {
        return Err(format!(
            "the URL must be written in its normal form, {:?}",
            url.as_str()
        ));
    }
    if url.scheme() != "https" {
        return Err("the URL must use https".to_owned());
    }
    if !url.username().is_empty() || url.password().is_some() || url.port().is_some() {
        return Err("the URL must have no user, password or port".to_owned());
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("the URL must have no query or fragment".to_owned());
    }
    match url.host() {
        Some(Host::Domain(host)) if APPROVED_HOSTS.contains(&host) => {}
        _ => {
            return Err(format!(
                "the URL's host is not one of {}",
                APPROVED_HOSTS.join(", ")
            ));
        }
    }
    check_file_name(last_segment(text))
}

/// The text after the URL's last `/`.
fn last_segment(url: &str) -> &str {
    url.rsplit('/').next().unwrap_or_default()
}

/// `[A-Za-z0-9][A-Za-z0-9._+-]*`, at most 128 bytes, with no `..` and no
/// Windows device name: safe as a file name on every OS and in a shell.
pub(crate) fn check_file_name(name: &str) -> Result<(), String> {
    let Some((first, rest)) = name.as_bytes().split_first() else {
        return Err("the file name is empty".to_owned());
    };
    let valid = name.len() <= MAX_FILE_NAME_BYTES
        && first.is_ascii_alphanumeric()
        && rest
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'+' | b'-'))
        && !name.contains("..")
        && !is_reserved_component(name);
    if valid {
        Ok(())
    } else {
        Err(format!(
            "{name:?} is not a safe file name (1 to {MAX_FILE_NAME_BYTES} of A-Z, a-z, 0-9 and \
             '._+-', starting with a letter or digit, with no '..')"
        ))
    }
}

/// `version` is `series`, or starts with it followed by anything but a
/// digit: `3.5.9` and `3.5` fit `3.5`, `1.1.1w` fits `1.1.1`, `3.50.1` does
/// not fit `3.5`.
fn in_series(version: &str, series: &str) -> bool {
    match version.strip_prefix(series) {
        Some(rest) => !rest.as_bytes().first().is_some_and(u8::is_ascii_digit),
        None => false,
    }
}

/// A number with 1 to 4 digits and no leading zero.
fn is_number(text: &str) -> bool {
    (1..=MAX_NUMBER_DIGITS).contains(&text.len())
        && text.bytes().all(|byte| byte.is_ascii_digit())
        && (text == "0" || !text.starts_with('0'))
}

/// `X.Y`, such as `8.5`.
fn is_php_line(text: &str) -> bool {
    text.split_once('.')
        .is_some_and(|(major, minor)| is_number(major) && is_number(minor))
}

/// A day written `YYYY-MM-DD`, with exactly those digits, that exists.
fn parse_day(text: &str) -> Option<Date> {
    fn digits(text: &str) -> Option<u16> {
        if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        text.parse().ok()
    }
    let mut parts = text.split('-');
    let (year, month, day) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || year.len() != 4 || month.len() != 2 || day.len() != 2 {
        return None;
    }
    let month = Month::try_from(u8::try_from(digits(month)?).ok()?).ok()?;
    let day = u8::try_from(digits(day)?).ok()?;
    Date::from_calendar_date(i32::from(digits(year)?), month, day).ok()
}

/// The line `X.Y` of a PHP version `X.Y.Z`.
fn php_line_of(version: &str) -> Option<&str> {
    let (line, patch) = version.rsplit_once('.')?;
    (is_php_line(line) && is_number(patch)).then_some(line)
}

/// Pins chosen by PHP line or Node major, never by a stack.
fn is_stackless(name: &str) -> bool {
    name == PHP || name == PHP_PATCHES || name == PHP_BACKPORT || name == NODE
}

/// Pins a line has at most one of, which a refresh replaces whatever their
/// version: [`PHP`] and [`PHP_PATCHES`] per PHP line, [`NODE`] per major.
fn is_one_per_line(name: &str) -> bool {
    name == PHP || name == PHP_PATCHES || name == NODE
}

/// The line of a [`PHP`], [`PHP_PATCHES`] or [`NODE`] pin's version.
fn line_pin_line<'a>(name: &str, version: &'a str) -> Option<&'a str> {
    match name {
        PHP_PATCHES => split_patches_version(version).and_then(|(php, _)| php_line_of(php)),
        NODE => node_major(version),
        _ => php_line_of(version),
    }
}

/// The major `X` of a Node version `X.Y.Z`.
fn node_major(version: &str) -> Option<&str> {
    let mut parts = version.split('.');
    let major = parts.next()?;
    let (minor, patch) = (parts.next()?, parts.next()?);
    (parts.next().is_none() && is_number(major) && is_number(minor) && is_number(patch))
        .then_some(major)
}

/// The one URL a `node` pin of `version` may have: nodejs.org's Linux
/// x86_64 tarball of exactly that release.
pub fn node_url(version: &str) -> String {
    format!("https://nodejs.org/dist/v{version}/node-v{version}-linux-x64.tar.gz")
}

/// `<X.Y.Z>+<id>` split into the php version and the id, where the id is
/// `cve-YYYY-NNNN` (four or more digits) or `ghsa-xxxx-xxxx-xxxx` in GHSA's
/// alphabet, in lower case: the rules of `refresh-pins.sh`'s
/// `ck_id_canonical`.
fn split_backport_version(version: &str) -> Option<(&str, &str)> {
    let (php, id) = version.split_once('+')?;
    (php_line_of(php).is_some() && is_backport_id(id)).then_some((php, id))
}

fn is_backport_id(id: &str) -> bool {
    if let Some(rest) = id.strip_prefix("cve-") {
        let Some((year, number)) = rest.split_once('-') else {
            return false;
        };
        return year.len() == 4
            && year.bytes().all(|byte| byte.is_ascii_digit())
            && number.len() >= 4
            && number.bytes().all(|byte| byte.is_ascii_digit());
    }
    if let Some(rest) = id.strip_prefix("ghsa-") {
        let groups: Vec<&str> = rest.split('-').collect();
        return groups.len() == 3
            && groups.iter().all(|group| {
                group.len() == 4
                    && group
                        .bytes()
                        .all(|byte| b"23456789cfghjmpqrvwx".contains(&byte))
            });
    }
    false
}

/// A `php-backport` URL: [`PHP_BACKPORT_URL_PREFIX`], a 40 lower-case hex
/// commit, `/SOURCES/`, then a safe file name ending in `.patch`.
fn is_backport_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix(PHP_BACKPORT_URL_PREFIX) else {
        return false;
    };
    let Some((commit, path)) = rest.split_once('/') else {
        return false;
    };
    let Some(file) = path.strip_prefix("SOURCES/") else {
        return false;
    };
    is_commit(commit)
        && file.len() > ".patch".len()
        && file.ends_with(".patch")
        && check_file_name(file).is_ok()
}

/// 40 lower-case hex digits.
fn is_commit(text: &str) -> bool {
    text.len() == 40
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// `<X.Y.Z>+<40 lower-case hex>` split into the php version and the commit.
fn split_patches_version(version: &str) -> Option<(&str, &str)> {
    let (php, commit) = version.split_once('+')?;
    (php_line_of(php).is_some() && is_commit(commit)).then_some((php, commit))
}

fn is_extension_name(name: &str) -> bool {
    let Some((first, rest)) = name.as_bytes().split_first() else {
        return false;
    };
    name.len() <= MAX_EXTENSION_BYTES
        && first.is_ascii_lowercase()
        && rest
            .iter()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'_')
}

/// Replaces `path`: writes `.<name>.<pid>.tmp` in the same folder, syncs
/// it, then renames it over `path`.
pub(crate) fn write_atomic(path: &Path, contents: &[u8]) -> Result<()> {
    let name = path
        .file_name()
        .ok_or_else(|| Error::Invalid(format!("{} has no file name", path.display())))?;
    let mut temp_name = std::ffi::OsString::from(".");
    temp_name.push(name);
    temp_name.push(format!(".{}.tmp", std::process::id()));
    let temp = path.with_file_name(temp_name);
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(|e| Error::io("create", &temp, e))?;
        file.write_all(contents)
            .and_then(|()| file.sync_all())
            .map_err(|e| Error::io("write", &temp, e))?;
        drop(file);
        fs::rename(&temp, path).map_err(|e| Error::io("replace", path, e))
    })();
    if result.is_err() {
        // Best effort: the first error is the one worth reporting.
        let _ = fs::remove_file(&temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    const OPENSSL_URL: &str =
        "https://github.com/openssl/openssl/releases/download/openssl-3.5.9/openssl-3.5.9.tar.gz";

    fn entry(name: &str, version: &str, url: &str) -> Value {
        json!({
            "name": name,
            "version": version,
            "url": url,
            "sha256": "a".repeat(64),
            "size": 1,
            "license": "Apache-2.0",
            "signature": "gpg",
        })
    }

    /// A `php-patches` pin as `refresh-pins.sh` writes it, for php 8.1.34.
    fn php_patches_entry() -> Value {
        let commit = "1".repeat(40);
        let mut value = entry(
            PHP_PATCHES,
            &format!("8.1.34+{commit}"),
            &format!("{PHP_PATCHES_REPO}/archive/{commit}.tar.gz"),
        );
        value["patch_sha256"] = json!("b".repeat(64));
        value
    }

    #[test]
    fn lock_rules() {
        type Mutate = fn(&mut Value);
        let cases: &[(&str, Mutate, bool)] = &[
            ("valid", |_| {}, true),
            (
                "every signature kind",
                |l| l["entries"][0]["signature"] = json!("sha256-file"),
                true,
            ),
            (
                "http",
                |l| l["entries"][0]["url"] = json!(OPENSSL_URL.replacen("https", "http", 1)),
                false,
            ),
            (
                "host not approved",
                |l| l["entries"][0]["url"] = json!("https://example.com/a.tar.gz"),
                false,
            ),
            (
                "host suffix",
                |l| l["entries"][0]["url"] = json!("https://github.com.evil.com/a.tar.gz"),
                false,
            ),
            (
                "phpMyAdmin's download host",
                |l| {
                    l["entries"][0]["url"] =
                        json!("https://files.phpmyadmin.net/phpMyAdmin/5.2.3/a.tar.xz")
                },
                true,
            ),
            (
                "a phpMyAdmin host that is not its download host",
                |l| l["entries"][0]["url"] = json!("https://www.phpmyadmin.net/a.tar.xz"),
                false,
            ),
            (
                "port",
                |l| l["entries"][0]["url"] = json!("https://github.com:8443/a.tar.gz"),
                false,
            ),
            (
                "userinfo",
                |l| l["entries"][0]["url"] = json!("https://u@github.com/a.tar.gz"),
                false,
            ),
            (
                "query",
                |l| l["entries"][0]["url"] = json!("https://github.com/a.tar.gz?x=1"),
                false,
            ),
            (
                "not normal form",
                |l| l["entries"][0]["url"] = json!("https://GitHub.com/a.tar.gz"),
                false,
            ),
            (
                "no file name",
                |l| l["entries"][0]["url"] = json!("https://github.com/a/"),
                false,
            ),
            (
                "encoded file name",
                |l| l["entries"][0]["url"] = json!("https://github.com/a%20b.tar.gz"),
                false,
            ),
            (
                "hash upper case",
                |l| l["entries"][0]["sha256"] = json!("A".repeat(64)),
                false,
            ),
            (
                "hash short",
                |l| l["entries"][0]["sha256"] = json!("a".repeat(63)),
                false,
            ),
            ("size zero", |l| l["entries"][0]["size"] = json!(0), false),
            (
                "licence empty",
                |l| l["entries"][0]["license"] = json!(""),
                false,
            ),
            (
                "licence too long",
                |l| l["entries"][0]["license"] = json!("x".repeat(129)),
                false,
            ),
            (
                "licence control",
                |l| l["entries"][0]["license"] = json!("MIT\tX"),
                false,
            ),
            (
                "bad name",
                |l| l["entries"][0]["name"] = json!("OpenSSL"),
                false,
            ),
            (
                "unknown signature",
                |l| l["entries"][0]["signature"] = json!("pgp"),
                false,
            ),
            (
                "unknown field",
                |l| l["entries"][0]["mirror"] = json!("x"),
                false,
            ),
            ("unknown top field", |l| l["extra"] = json!(1), false),
            (
                "a patch SHA256 on a pin that is not php-patches",
                |l| l["entries"][0]["patch_sha256"] = json!("b".repeat(64)),
                false,
            ),
            (
                "a php-patches pin with its patch SHA256",
                |l| {
                    l["entries"][0] = php_patches_entry();
                },
                true,
            ),
            (
                "a php-patches pin without its patch SHA256",
                |l| {
                    l["entries"][0] = php_patches_entry();
                    l["entries"][0]
                        .as_object_mut()
                        .unwrap()
                        .remove("patch_sha256");
                },
                false,
            ),
            (
                "a php-patches pin with an upper-case patch SHA256",
                |l| {
                    l["entries"][0] = php_patches_entry();
                    l["entries"][0]["patch_sha256"] = json!("B".repeat(64));
                },
                false,
            ),
            (
                "a php-patches pin with a short patch SHA256",
                |l| {
                    l["entries"][0] = php_patches_entry();
                    l["entries"][0]["patch_sha256"] = json!("b".repeat(63));
                },
                false,
            ),
            ("schema", |l| l["schema"] = json!(2), false),
            (
                "duplicate",
                |l| {
                    let copy = l["entries"][0].clone();
                    l["entries"].as_array_mut().unwrap().push(copy);
                },
                false,
            ),
            (
                "duplicate ignoring case",
                |l| {
                    let mut copy = l["entries"][0].clone();
                    copy["version"] = json!("3.5.9A");
                    l["entries"][0]["version"] = json!("3.5.9a");
                    l["entries"].as_array_mut().unwrap().push(copy);
                },
                false,
            ),
        ];
        for (label, mutate, ok) in cases {
            let mut lock =
                json!({"schema": 1, "entries": [entry("openssl", "3.5.9", OPENSSL_URL)]});
            mutate(&mut lock);
            let result = Lock::parse(lock.to_string().as_bytes());
            assert_eq!(result.is_ok(), *ok, "{label}: {result:?}");
        }
    }

    #[test]
    fn every_approved_host_is_accepted_exactly() {
        for host in APPROVED_HOSTS {
            let url = format!("https://{host}/a.tar.gz");
            let lock = json!({"schema": 1, "entries": [entry("openssl", "3.5.9", &url)]});
            assert!(
                Lock::parse(lock.to_string().as_bytes()).is_ok(),
                "{host} must be accepted"
            );
            let suffix = format!("https://{host}.example.com/a.tar.gz");
            let lock = json!({"schema": 1, "entries": [entry("openssl", "3.5.9", &suffix)]});
            assert!(
                Lock::parse(lock.to_string().as_bytes()).is_err(),
                "a host suffix must still be refused: {suffix}"
            );
        }
    }

    /// Stacks pick their own series, an ambiguous library is refused, a
    /// line finds its php pin, and the export formats stay as frozen.
    #[test]
    fn stacks_lines_and_export() {
        let manifest = Manifest::parse(
            json!({
                "schema": 1,
                "stacks": {"legacy": {"openssl": "1.1.1"}, "current": {"openssl": "3.5"}},
                "lines": [{
                    "line": "8.5", "stack": "current", "build": "ck2", "license": "PHP-3.01",
                    "platforms": ["linux-x86_64", "macos-aarch64"], "ci_only": false,
                    "security_until": "2099-12-31",
                    "extensions": {"builtin": ["ctype"], "default": ["curl", "intl"], "optional": []}
                }]
            })
            .to_string()
            .as_bytes(),
        )
        .unwrap();
        let legacy_url = "https://github.com/openssl/openssl/releases/download/OpenSSL_1_1_1w/openssl-1.1.1w.tar.gz";
        let lock = |extra: Vec<Value>| {
            let mut entries = vec![
                entry("openssl", "3.5.9", OPENSSL_URL),
                entry("openssl", "1.1.1w", legacy_url),
                entry(
                    "php",
                    "8.5.12",
                    "https://www.php.net/distributions/php-8.5.12.tar.xz",
                ),
            ];
            entries.extend(extra);
            Lock::parse(
                json!({"schema": 1, "entries": entries})
                    .to_string()
                    .as_bytes(),
            )
            .unwrap()
        };

        let inputs = Inputs::new(lock(vec![]), manifest.clone()).unwrap();
        let legacy = inputs.stack_entries(Stack::Legacy).unwrap();
        assert_eq!(legacy.len(), 1);
        assert_eq!(legacy[0].version.as_str(), "1.1.1w");
        assert_eq!(
            inputs.stack_entries(Stack::Current).unwrap()[0].export_line(),
            format!(
                "openssl\t3.5.9\t{OPENSSL_URL}\t{}\t1\tApache-2.0\tgpg\topenssl-3.5.9.tar.gz\n",
                "a".repeat(64)
            )
        );
        assert_eq!(
            inputs.line_info("8.5").unwrap().export(),
            "line\t8.5\nphp\t8.5.12\nversion\t8.5.12-ck2\nbuild\tck2\nstack\tcurrent\n\
             license\tPHP-3.01\nbuiltin\tctype\ndefault\tcurl intl\noptional\t\n\
             security_until\t2099-12-31\npatch_source\tnone\nbackports_repo\tnone\n\
             backports_branch\tnone\nbackports_commit\tnone\nsecurity_patch_sha256\tnone\n"
        );
        assert!(inputs.line_info("7.4").is_err(), "unknown line");

        let two_libxml2 = vec![
            entry(
                "libxml2",
                "2.11.9",
                "https://download.gnome.org/sources/libxml2/2.11/libxml2-2.11.9.tar.xz",
            ),
            entry(
                "libxml2",
                "2.15.4",
                "https://download.gnome.org/sources/libxml2/2.15/libxml2-2.15.4.tar.xz",
            ),
        ];
        assert!(
            Inputs::new(lock(two_libxml2), manifest.clone()).is_err(),
            "ambiguous"
        );
        let php_without_line = vec![entry(
            "php",
            "7.4.33",
            "https://www.php.net/distributions/php-7.4.33.tar.xz",
        )];
        assert!(
            Inputs::new(lock(php_without_line), manifest).is_err(),
            "php line not in manifest"
        );
    }

    /// A line's `build` is `ck<N>` or `YYYYMMDD-NN`, exactly what the app's
    /// parser reads, and the release version joins it to the php pin.
    #[test]
    fn line_build_values() {
        let lock = Lock::parse(
            json!({"schema": 1, "entries": [
                entry("openssl", "3.5.9", OPENSSL_URL),
                entry(
                    "php",
                    "8.5.12",
                    "https://www.php.net/distributions/php-8.5.12.tar.xz",
                ),
            ]})
            .to_string()
            .as_bytes(),
        )
        .unwrap();
        let cases = [
            ("ck1", Some("8.5.12-ck1")),
            ("ck12", Some("8.5.12-ck12")),
            ("20261227-01", Some("8.5.12-20261227-01")),
            ("20261231-99", Some("8.5.12-20261231-99")),
            ("", None),
            ("1", None),
            ("ck", None),
            ("ck0", None),
            ("ck01", None),
            ("CK1", None),
            ("20261327-01", None),
            ("20261200-01", None),
            ("20261232-01", None),
            ("20261227-00", None),
            ("20261227-1", None),
            ("20261227-100", None),
            ("2026127-01", None),
            ("20261227", None),
            ("20261227-01-ck1", None),
            ("ck1-20261227-01", None),
        ];
        for (build, version) in cases {
            let manifest = json!({
                "schema": 1,
                "stacks": {"current": {"openssl": "3.5"}},
                "lines": [{
                    "line": "8.5", "stack": "current", "build": build, "license": "PHP-3.01",
                    "platforms": ["linux-x86_64"], "ci_only": false,
                    "security_until": "2099-12-31",
                    "extensions": {"builtin": ["ctype"], "default": [], "optional": []}
                }]
            });
            let parsed = Manifest::parse(manifest.to_string().as_bytes());
            match version {
                Some(version) => {
                    let inputs = Inputs::new(lock.clone(), parsed.unwrap()).unwrap();
                    let info = inputs.line_info("8.5").unwrap();
                    assert_eq!(info.version.as_str(), version, "{build}");
                    assert!(
                        info.export().contains(&format!("\nbuild\t{build}\n")),
                        "{build}"
                    );
                }
                None => {
                    let error = parsed.expect_err(build).to_string();
                    assert!(
                        error.contains("is not ck<N> or YYYYMMDD-NN"),
                        "{build}: {error}"
                    );
                }
            }
        }
    }

    #[test]
    fn setting_a_php_patch_replaces_only_its_minor_line() {
        let mut inputs = Inputs::load(&default_lock_path(), &default_manifest_path()).unwrap();
        let other = inputs.php_entry("7.4").unwrap().clone();
        let count = inputs.lock.entries.len();
        let new: LockEntry = serde_json::from_value(entry(
            "php",
            "8.5.99",
            "https://www.php.net/distributions/php-8.5.99.tar.xz",
        ))
        .unwrap();
        inputs.set(new).unwrap();
        assert_eq!(inputs.php_entry("8.5").unwrap().version.as_str(), "8.5.99");
        assert_eq!(inputs.php_entry("7.4").unwrap(), &other);
        assert_eq!(inputs.lock.entries.len(), count);
    }

    /// Node is pinned once per major from nodejs.org, beside the stacks but
    /// in none of them; PostgreSQL's one pin on its own host stays in every
    /// stack, where the PHP build's libpq reads it.
    #[test]
    fn node_pins_are_one_per_major_outside_the_stacks() {
        const MAJORS: [&str; 6] = [
            "16.20.2", "18.20.8", "20.20.2", "22.24.0", "24.24.0", "26.15.1",
        ];
        let manifest = Manifest::parse(
            json!({
                "schema": 1,
                "stacks": {"legacy": {"openssl": "1.1.1"}, "current": {"openssl": "3.5"}},
                "lines": []
            })
            .to_string()
            .as_bytes(),
        )
        .unwrap();
        let node = |version: &str| entry(NODE, version, &node_url(version));
        let lock = |extra: Vec<Value>| {
            let mut entries = vec![
                entry("openssl", "3.5.9", OPENSSL_URL),
                entry(
                    "openssl",
                    "1.1.1w",
                    "https://github.com/openssl/openssl/releases/download/OpenSSL_1_1_1w/openssl-1.1.1w.tar.gz",
                ),
                entry(
                    "postgresql",
                    "18.7",
                    "https://ftp.postgresql.org/pub/source/v18.7/postgresql-18.7.tar.bz2",
                ),
            ];
            entries.extend(MAJORS.map(node));
            entries.extend(extra);
            Lock::parse(
                json!({"schema": 1, "entries": entries})
                    .to_string()
                    .as_bytes(),
            )
        };

        let mut inputs = Inputs::new(lock(vec![]).unwrap(), manifest.clone()).unwrap();
        for stack in [Stack::Legacy, Stack::Current] {
            let names: Vec<&str> = inputs
                .stack_entries(stack)
                .unwrap()
                .iter()
                .map(|entry| entry.name.as_str())
                .collect();
            assert_eq!(names, ["openssl", "postgresql"], "stack {}", stack.as_str());
        }

        let refused = |extra: Vec<Value>, want: &str| {
            let error = Inputs::new(lock(extra).unwrap(), manifest.clone())
                .expect_err(want)
                .to_string();
            assert!(error.contains(want), "{want}: {error}");
        };
        refused(vec![node("22.23.0")], "node 22 has more than one pin");
        let mut moved = node("20.20.1");
        moved["url"] = json!(node_url("20.20.2"));
        refused(vec![moved], "the URL must be");
        let mut darwin = node("12.22.12");
        darwin["url"] =
            json!("https://nodejs.org/dist/v12.22.12/node-v12.22.12-darwin-arm64.tar.gz");
        refused(vec![darwin], "the URL must be");
        refused(vec![node("28.1")], "a node pin is a version X.Y.Z");
        refused(vec![node("28.01.0")], "a node pin is a version X.Y.Z");

        // A refresh moves one major's pin and keeps the other majors.
        let count = inputs.lock.entries.len();
        inputs
            .set(serde_json::from_value(node("22.25.0")).unwrap())
            .unwrap();
        let mut pinned: Vec<&str> = inputs
            .lock
            .entries
            .iter()
            .filter(|entry| entry.name.as_str() == NODE)
            .map(|entry| entry.version.as_str())
            .collect();
        pinned.sort_unstable();
        assert_eq!(
            pinned,
            [
                "16.20.2", "18.20.8", "20.20.2", "22.25.0", "24.24.0", "26.15.1"
            ]
        );
        assert_eq!(inputs.lock.entries.len(), count);

        let named = Manifest::parse(
            json!({"schema": 1, "stacks": {"current": {"node": "22"}}, "lines": []})
                .to_string()
                .as_bytes(),
        );
        assert!(named.is_err(), "a stack cannot name a node series");
    }

    /// A `php-patches` pin is one per line, for exactly the line's php pin,
    /// from Remi's repository at the commit its version names, and no stack
    /// lists it.
    #[test]
    fn php_patches_pins() {
        const C1: &str = "1111111111111111111111111111111111111111";
        const C2: &str = "2222222222222222222222222222222222222222";
        // 8.0 and 8.1 take backports from their branch; 8.5 is supported.
        let line = |line: &str| {
            let mut value = json!({
                "line": line, "stack": "current", "build": "20261228-01", "license": "PHP-3.01",
                "platforms": ["linux-x86_64"], "ci_only": false, "security_until": "2099-12-31",
                "extensions": {"builtin": ["ctype"], "default": [], "optional": []}
            });
            if line != "8.5" {
                value["security_until"] = json!("2023-11-26");
                value["patches"] = json!({
                    "source": "remi-php-src-security",
                    "branch": format!("PHP-{line}-security-backports"),
                });
            }
            value
        };
        let manifest = Manifest::parse(
            json!({
                "schema": 1,
                "stacks": {"current": {"openssl": "3.5"}},
                "lines": [line("8.0"), line("8.1"), line("8.5")]
            })
            .to_string()
            .as_bytes(),
        )
        .unwrap();
        let php = |version: &str| {
            entry(
                "php",
                version,
                &format!("https://www.php.net/distributions/php-{version}.tar.xz"),
            )
        };
        let patches = |php: &str, commit: &str| {
            let mut value = entry(
                PHP_PATCHES,
                &format!("{php}+{commit}"),
                &format!("{PHP_PATCHES_REPO}/archive/{commit}.tar.gz"),
            );
            value["patch_sha256"] = json!("b".repeat(64));
            value
        };
        let inputs = |extra: Vec<Value>| -> crate::Result<Inputs> {
            let mut entries = vec![
                entry("openssl", "3.5.9", OPENSSL_URL),
                php("8.0.30"),
                php("8.1.34"),
                php("8.5.14"),
            ];
            entries.extend(extra);
            let lock = Lock::parse(
                json!({"schema": 1, "entries": entries})
                    .to_string()
                    .as_bytes(),
            )?;
            Inputs::new(lock, manifest.clone())
        };

        let two = inputs(vec![patches("8.0.30", C1), patches("8.1.34", C2)]).unwrap();
        let stack = two.stack_entries(Stack::Current).unwrap();
        assert_eq!(stack.len(), 1, "only openssl: {stack:?}");
        assert_eq!(stack[0].name.as_str(), "openssl");
        let export = two.line_info("8.1").unwrap().export();
        for field in [
            "security_until\t2023-11-26\n".to_owned(),
            "patch_source\tremi-php-src-security\n".to_owned(),
            format!("backports_repo\t{PHP_PATCHES_REPO}\n"),
            "backports_branch\tPHP-8.1-security-backports\n".to_owned(),
            format!("backports_commit\t{C2}\n"),
            format!("security_patch_sha256\t{}\n", "b".repeat(64)),
        ] {
            assert!(export.contains(&field), "{field:?} in {export}");
        }
        // A line that names its branch never builds without its pin.
        let message = inputs(vec![patches("8.1.34", C2)])
            .unwrap()
            .line_info("8.0")
            .expect_err("8.0 has no pin")
            .to_string();
        assert!(
            message.contains("has no php-patches pin for it"),
            "{message}"
        );

        let mut wrong_repo = patches("8.1.34", C1);
        wrong_repo["url"] = json!(format!(
            "https://github.com/php/php-src/archive/{C1}.tar.gz"
        ));
        let mut other_commit = patches("8.1.34", C1);
        other_commit["url"] = json!(format!("{PHP_PATCHES_REPO}/archive/{C2}.tar.gz"));
        let refused = [
            ("another repository", wrong_repo, "the URL must be"),
            (
                "the URL names another commit",
                other_commit,
                "the URL must be",
            ),
            (
                "a short commit",
                patches("8.1.34", &C1[..12]),
                "a php-patches pin is",
            ),
            (
                "an upper-case commit",
                patches("8.1.34", &"A".repeat(40)),
                "a php-patches pin is",
            ),
            (
                "a line, not a version",
                patches("8.1", C1),
                "a php-patches pin is",
            ),
            (
                "another php patch",
                patches("8.1.33", C1),
                "pins php 8.1.34",
            ),
            ("no php pin", patches("8.4.29", C1), "has no php pin"),
            (
                "no patch SHA256",
                {
                    let mut pin = patches("8.1.34", C1);
                    pin.as_object_mut().unwrap().remove("patch_sha256");
                    pin
                },
                "records the SHA256 of its security patch",
            ),
            (
                "a line with no security branch",
                patches("8.5.14", C1),
                "names no security branch for line 8.5",
            ),
        ];
        for (label, pin, error) in refused {
            let result = inputs(vec![pin]);
            let message = result.expect_err(label).to_string();
            assert!(message.contains(error), "{label}: {message}");
        }
        let message = inputs(vec![patches("8.1.34", C1), patches("8.1.34", C2)])
            .expect_err("two for one line")
            .to_string();
        assert!(
            message.contains("more than one php-patches pin"),
            "{message}"
        );

        // A refresh replaces the line's previous pin; the other line's stays.
        let mut inputs = two;
        let count = inputs.lock.entries.len();
        let new: LockEntry = serde_json::from_value(patches("8.1.34", C1)).unwrap();
        inputs.set(new.clone()).unwrap();
        assert_eq!(inputs.lock.entries.len(), count);
        assert!(inputs.lock.entries.contains(&new));
        let line_8_0: LockEntry = serde_json::from_value(patches("8.0.30", C1)).unwrap();
        assert!(inputs.lock.entries.contains(&line_8_0));
        // The patched line's php pin cannot move under its patches.
        let moved: LockEntry = serde_json::from_value(php("8.1.35")).unwrap();
        let before = inputs.lock.clone();
        assert!(inputs.set(moved).is_err());
        assert_eq!(inputs.lock, before, "a refused set changes nothing");

        let stack_names_it = json!({
            "schema": 1,
            "stacks": {"current": {"php-patches": "8.1"}},
            "lines": [line("8.1")]
        });
        assert!(Manifest::parse(stack_names_it.to_string().as_bytes()).is_err());
    }

    /// A `php-backport` pin is one per line and id, for exactly the line's
    /// php pin, from one AlmaLinux file at one commit; no stack lists it,
    /// `lock line` lists it, and `remove` takes a pin out.
    #[test]
    fn php_backport_pins() {
        const COMMIT: &str = "ba744c7d3989a5b15589d4ec421d113d507d8ee8";
        const CVE: &str = "cve-2026-129474";
        const GHSA: &str = "ghsa-8mjj-2r7p-4hg2";
        let file_url = |commit: &str| {
            format!("{PHP_BACKPORT_URL_PREFIX}{commit}/SOURCES/php-cve-2026-129474.patch")
        };
        // 8.1 takes Remi's branch; 8.4 is supported by php.net.
        let line = |line: &str| {
            let mut value = json!({
                "line": line, "stack": "current", "build": "20261228-01", "license": "PHP-3.01",
                "platforms": ["linux-x86_64"], "ci_only": false, "security_until": "2099-12-31",
                "extensions": {"builtin": ["ctype"], "default": [], "optional": []}
            });
            if line == "8.1" {
                value["patches"] = json!({
                    "source": "remi-php-src-security",
                    "branch": "PHP-8.1-security-backports",
                });
            }
            value
        };
        let manifest = Manifest::parse(
            json!({
                "schema": 1,
                "stacks": {"current": {"openssl": "3.5"}},
                "lines": [line("8.1"), line("8.4")]
            })
            .to_string()
            .as_bytes(),
        )
        .unwrap();
        let php = |version: &str| {
            entry(
                "php",
                version,
                &format!("https://www.php.net/distributions/php-{version}.tar.xz"),
            )
        };
        let backport = |version: &str, url: &str| {
            let mut value = entry(PHP_BACKPORT, version, url);
            value["license"] = json!("PHP-3.01");
            value["signature"] = json!("none");
            value
        };
        let good = |id: &str| backport(&format!("8.4.29+{id}"), &file_url(COMMIT));
        let inputs = |extra: Vec<Value>| -> crate::Result<Inputs> {
            let mut entries = vec![
                entry("openssl", "3.5.9", OPENSSL_URL),
                php("8.1.34"),
                php("8.4.29"),
            ];
            entries.extend(extra);
            let lock = Lock::parse(
                json!({"schema": 1, "entries": entries})
                    .to_string()
                    .as_bytes(),
            )?;
            Inputs::new(lock, manifest.clone())
        };

        let two = inputs(vec![good(CVE), good(GHSA)]).unwrap();
        let stack = two.stack_entries(Stack::Current).unwrap();
        assert_eq!(stack.len(), 1, "only openssl: {stack:?}");
        let export = two.line_info("8.4").unwrap().export();
        assert!(
            export.ends_with(&format!(
                "security_patch_sha256\tnone\nbackport\t{CVE} {a}\nbackport\t{GHSA} {a}\n",
                a = "a".repeat(64)
            )),
            "{export}"
        );

        let refused = [
            (
                "another host",
                backport(
                    &format!("8.4.29+{CVE}"),
                    &format!("https://github.com/almalinux/php/raw/{COMMIT}/x.patch"),
                ),
                "the URL must be",
            ),
            (
                "a branch, not a commit",
                backport(
                    &format!("8.4.29+{CVE}"),
                    "https://git.almalinux.org/rpms/php/raw/branch/a9-stream-8.4/SOURCES/php-cve-2026-129474.patch",
                ),
                "the URL must be",
            ),
            (
                "a short commit",
                backport(&format!("8.4.29+{CVE}"), &file_url(&COMMIT[..12])),
                "the URL must be",
            ),
            (
                "not under SOURCES",
                backport(
                    &format!("8.4.29+{CVE}"),
                    &format!("{PHP_BACKPORT_URL_PREFIX}{COMMIT}/SPECS/php.spec"),
                ),
                "the URL must be",
            ),
            (
                "not a .patch",
                backport(
                    &format!("8.4.29+{CVE}"),
                    &format!("{PHP_BACKPORT_URL_PREFIX}{COMMIT}/SOURCES/php.tar.gz"),
                ),
                "the URL must be",
            ),
            (
                "an upper-case id",
                good("CVE-2026-129474"),
                "a php-backport pin is",
            ),
            (
                "a short CVE number",
                good("cve-2026-129"),
                "a php-backport pin is",
            ),
            (
                "a GHSA letter outside its alphabet",
                good("ghsa-8mja-2r7p-4hg2"),
                "a php-backport pin is",
            ),
            (
                "no id",
                backport("8.4.29", &file_url(COMMIT)),
                "a php-backport pin is",
            ),
            (
                "another php patch",
                backport(&format!("8.4.28+{CVE}"), &file_url(COMMIT)),
                "run refresh-pins.sh php-backport 8.4 --remove cve-2026-129474",
            ),
            (
                "no php pin",
                backport(&format!("8.3.38+{CVE}"), &file_url(COMMIT)),
                "has no php pin",
            ),
            (
                "a patch SHA256",
                {
                    let mut pin = good(CVE);
                    pin["patch_sha256"] = json!("b".repeat(64));
                    pin
                },
                "only a php-patches pin has a patch_sha256",
            ),
        ];
        for (label, pin, error) in refused {
            let message = inputs(vec![pin]).expect_err(label).to_string();
            assert!(message.contains(error), "{label}: {message}");
        }
        let message = inputs(vec![
            good(CVE),
            backport(&format!("8.4.28+{CVE}"), &file_url(COMMIT)),
        ])
        .expect_err("two for one line and id")
        .to_string();
        assert!(
            message.contains("more than one php-backport pin for cve-2026-129474"),
            "{message}"
        );

        // A refresh of one id keeps the line's other backports.
        let mut pinned = two;
        let count = pinned.lock.entries.len();
        let mut again: LockEntry = serde_json::from_value(good(CVE)).unwrap();
        again.sha256 = Sha256Digest::from_hex(&"c".repeat(64)).unwrap();
        pinned.set(again.clone()).unwrap();
        assert_eq!(pinned.lock.entries.len(), count);
        assert!(pinned.lock.entries.contains(&again));
        // The line's php pin cannot move under its backports.
        let before = pinned.lock.clone();
        let moved: LockEntry = serde_json::from_value(php("8.4.30")).unwrap();
        let message = pinned.set(moved).expect_err("moved").to_string();
        assert!(
            message.contains("--remove cve-2026-129474 before the php pin moves"),
            "{message}"
        );
        assert_eq!(pinned.lock, before, "a refused set changes nothing");

        // Remove takes one pin out, and refuses one that is not there.
        let name = RuntimeName::new(PHP_BACKPORT).unwrap();
        let ghsa = RuntimeVersion::new(format!("8.4.29+{GHSA}")).unwrap();
        pinned.remove(&name, &ghsa).unwrap();
        assert_eq!(pinned.lock.entries.len(), count - 1);
        let message = pinned.remove(&name, &ghsa).expect_err("absent").to_string();
        assert!(
            message.contains("has no pin php-backport 8.4.29+ghsa-"),
            "{message}"
        );
        // Removing the php pin under a backport leaves a lock that fails.
        let php_name = RuntimeName::new(PHP).unwrap();
        let php_version = RuntimeVersion::new("8.4.29").unwrap();
        let before = pinned.lock.clone();
        assert!(pinned.remove(&php_name, &php_version).is_err());
        assert_eq!(pinned.lock, before, "a refused remove changes nothing");

        // Before its php-patches pin exists, a branch line still reads.
        let unpinned = inputs(vec![]).unwrap();
        assert!(unpinned.line_info("8.1").is_err());
        let export = unpinned
            .line_info_without_patches_pin("8.1")
            .unwrap()
            .export();
        assert!(
            export.contains(
                "backports_branch\tPHP-8.1-security-backports\nbackports_commit\tnone\n\
                 security_patch_sha256\tnone\n"
            ),
            "{export}"
        );
    }

    /// `security_until` is a real day and the branch follows the refresh's
    /// name, on any day; past that day, a release of a line that is not
    /// CI-only needs its patch source, which `lock check` only warns about.
    #[test]
    fn line_security_fields() {
        type Mutate = fn(&mut Value);
        let cases: &[(&str, &str, Mutate, bool)] = &[
            ("supported", "2026-12-31", |_| {}, true),
            ("support ended, unpatched", "2027-01-01", |_| {}, false),
            (
                "support ended, CI-only",
                "2027-01-01",
                |l| l["ci_only"] = json!(true),
                true,
            ),
            (
                "support ended, patched with no branch yet",
                "2027-01-01",
                |l| l["patches"] = json!({"source": "remi-php-src-security", "branch": null}),
                true,
            ),
            (
                "support ended, patched from the line's branch",
                "2027-01-01",
                |l| {
                    l["patches"] = json!({
                        "source": "remi-php-src-security",
                        "branch": "PHP-8.2-security-backports",
                    })
                },
                true,
            ),
            (
                "another line's branch",
                "2026-12-28",
                |l| {
                    l["patches"] = json!({
                        "source": "remi-php-src-security",
                        "branch": "PHP-8.1-security-backports",
                    })
                },
                false,
            ),
            (
                "another source",
                "2026-12-28",
                |l| l["patches"] = json!({"source": "sury", "branch": null}),
                false,
            ),
            (
                "a commit in the manifest",
                "2026-12-28",
                |l| {
                    l["patches"] = json!({
                        "source": "remi-php-src-security", "branch": null, "commit": "1"
                    })
                },
                false,
            ),
            (
                "no security_until",
                "2026-12-28",
                |l| {
                    l.as_object_mut().unwrap().remove("security_until");
                },
                false,
            ),
            (
                "not a day",
                "2026-12-28",
                |l| l["security_until"] = json!("2026-02-30"),
                false,
            ),
            (
                "one-digit month",
                "2026-12-28",
                |l| l["security_until"] = json!("2026-1-31"),
                false,
            ),
            (
                "short year",
                "2026-12-28",
                |l| l["security_until"] = json!("26-12-31"),
                false,
            ),
            (
                "slashes",
                "2026-12-28",
                |l| l["security_until"] = json!("2026/12/31"),
                false,
            ),
            (
                "a time",
                "2026-12-28",
                |l| l["security_until"] = json!("2026-12-31T00"),
                false,
            ),
        ];
        let manifest = |mutate: Mutate| {
            let mut line = json!({
                "line": "8.2", "stack": "current", "build": "20261228-01", "license": "PHP-3.01",
                "platforms": ["linux-x86_64"], "ci_only": false, "security_until": "2026-12-31",
                "extensions": {"builtin": ["ctype"], "default": [], "optional": []}
            });
            mutate(&mut line);
            json!({"schema": 1, "stacks": {"current": {"openssl": "3.5"}}, "lines": [line]})
        };
        for (label, today, mutate, ok) in cases {
            let result = serde_json::from_value::<Manifest>(manifest(*mutate))
                .map_err(|error| Error::Invalid(error.to_string()))
                .and_then(|manifest| {
                    manifest.validate()?;
                    manifest.lines[0].validate_on(parse_day(today).unwrap())
                });
            assert_eq!(result.is_ok(), *ok, "{label}: {result:?}");
        }

        // Parsing never reads the clock: an unpatched line past its day
        // still loads, and `lock check` names it as a warning.
        let unpatched = Manifest::parse(manifest(|_| {}).to_string().as_bytes()).unwrap();
        assert!(
            unpatched
                .security_warnings(parse_day("2026-12-31").unwrap())
                .is_empty()
        );
        let warnings = unpatched.security_warnings(parse_day("2027-01-01").unwrap());
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0].contains("security support ended on 2026-12-31"),
            "{warnings:?}"
        );
        // A release asks the rule for its own line only.
        let release = |version: &str, today: &str| {
            unpatched.check_release_on(version, parse_day(today).unwrap())
        };
        assert!(release("8.2.37-20261228-01", "2026-12-31").is_ok());
        let message = release("8.2.37-20261228-01", "2027-01-01")
            .expect_err("unpatched past its day")
            .to_string();
        assert!(message.contains("before a release"), "{message}");
        for version in ["8.3.1-20261228-01", "8.2", "8.2.37.1-ck1"] {
            let message = release(version, "2026-12-28")
                .expect_err(version)
                .to_string();
            assert!(message.contains("is not a release of a line"), "{message}");
        }
        // A publish names its lines: each must be known and pass the rule.
        let publish = |lines: &[&str], today: &str| {
            unpatched.check_lines_on(lines, parse_day(today).unwrap())
        };
        assert!(publish(&["8.2"], "2026-12-31").is_ok());
        let message = publish(&["8.2"], "2027-01-01")
            .expect_err("unpatched past its day")
            .to_string();
        assert!(message.contains("before a release"), "{message}");
        let message = publish(&["8.2", "8.3"], "2026-12-28")
            .expect_err("an unknown line")
            .to_string();
        assert!(message.contains("\"8.3\" is not in"), "{message}");
    }

    #[test]
    fn tracked_files_load() {
        let inputs = Inputs::load(&default_lock_path(), &default_manifest_path()).unwrap();
        let lines: Vec<&str> = inputs
            .manifest
            .lines
            .iter()
            .map(|line| line.line.as_str())
            .collect();
        assert_eq!(lines, ["7.4", "8.0", "8.1", "8.2", "8.3", "8.4", "8.5"]);
        // The end-of-life lines take Remi's branches; 8.2 has none yet.
        let branches: Vec<Option<&str>> = ["8.0", "8.1", "8.2"]
            .iter()
            .map(|line| inputs.manifest.line(line).unwrap().backports_branch())
            .collect();
        assert_eq!(
            branches,
            [
                Some("PHP-8.0-security-backports"),
                Some("PHP-8.1-security-backports"),
                None
            ]
        );
        // Every line that is not CI-only may be released after 8.2's
        // support ends too: the end-of-life lines all name their patches.
        let after_8_2 = parse_day("2027-01-01").unwrap();
        assert_eq!(
            inputs.manifest.security_warnings(after_8_2),
            Vec::<String>::new()
        );
        // build/php/pecl.sh reads the phpredis source from the stack's pins,
        // and libpq the postgresql source; no stack lists a node pin.
        for stack in inputs.manifest.stacks.keys() {
            let entries = inputs.stack_entries(*stack).unwrap();
            let count = |name: &str| {
                entries
                    .iter()
                    .filter(|entry| entry.name.as_str() == name)
                    .count()
            };
            assert_eq!(count("phpredis"), 1, "stack {}", stack.as_str());
            assert_eq!(count("postgresql"), 1, "stack {}", stack.as_str());
            assert_eq!(count(NODE), 0, "stack {}", stack.as_str());
        }
        // One Node pin for each major we ship, beside the stacks.
        let mut majors: Vec<&str> = inputs
            .lock
            .entries
            .iter()
            .filter(|entry| entry.name.as_str() == NODE)
            .filter_map(|entry| node_major(entry.version.as_str()))
            .collect();
        majors.sort_unstable_by_key(|major| major.parse::<u32>().unwrap_or(u32::MAX));
        assert_eq!(majors, ["16", "18", "20", "22", "24", "26"]);
    }
}
