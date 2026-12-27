//! The catalog payload, schema 1 (D3, D6).
//!
//! ```json
//! {"schema": 1, "sequence": 7, "expires": 1790000000,
//!  "runtimes": [{"name": "php", "version": "8.4.3", "license": "PHP-3.01",
//!    "notes": "Security fixes.",
//!    "artifacts": [{"os": "linux", "arch": "x86_64",
//!      "url": "https://github.com/…/php-8.4.3-linux-x86_64.tar.gz",
//!      "sha256": "<64 lower-case hex>", "size": 31457280, "format": "tar.gz"}]}]}
//! ```
//!
//! `notes` is optional; a runtime without notes is written with no `notes`
//! key.
//!
//! An optional top-level `app` entry pins this app's own newest release:
//!
//! ```json
//! "app": {"version": "0.3.1", "notes": "…",
//!   "artifacts": [{"os": "linux", "arch": "x86_64",
//!     "url": "https://github.com/…/v0.3.1/ck-dev_0.3.1_amd64.deb",
//!     "sha256": "<64 lower-case hex>", "size": 11450168, "kind": "deb"}]}
//! ```
//!
//! It is kept out of `runtimes`, whose unknown formats refuse the catalog,
//! and is serialized last and only when present, so a payload without it
//! keeps exactly the bytes it had before the entry existed. `kind` is plain
//! text that only the app's own platform pick reads, so a package kind
//! added later for another OS never refuses the catalog.
//!
//! Unknown fields inside the payload are ignored, so a later catalog can add
//! a field without breaking apps already installed. That is safe because the
//! payload is read only after its signature passes; the envelope around it
//! still refuses unknown fields, and a breaking change raises `schema`, which
//! this app refuses. The newtypes and enums check their own value when they
//! are built or deserialized, so a name or version that reaches a path is
//! always valid; [`parse`] adds the rules that span fields.

use std::collections::HashSet;
use std::fmt;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::download::fetch::parse_strict_url;
use crate::error::{Error, Result, escape_untrusted};
use crate::extract::names::is_reserved_component;
use crate::service::spec::ServiceId;

/// The payload schema this app reads.
pub const SCHEMA: u32 = 1;

/// The largest artifact a catalog may pin.
pub const MAX_ARTIFACT_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// The longest version, in bytes.
const MAX_VERSION_BYTES: usize = 64;

/// The longest licence expression, in bytes.
const MAX_LICENSE_BYTES: usize = 128;

/// The longest artifact URL, in bytes.
const MAX_URL_BYTES: usize = 2048;

/// The most characters a runtime's notes may hold.
pub const MAX_NOTES_CHARS: usize = 500;

/// The most bytes a runtime's notes may hold.
pub const MAX_NOTES_BYTES: usize = 2048;

/// The most lines a runtime's notes may hold.
pub const MAX_NOTES_LINES: usize = 8;

/// The largest app package a catalog may pin.
pub const MAX_APP_ARTIFACT_BYTES: u64 = 256 * 1024 * 1024;

/// The most digits one part of an app version may have, so every accepted
/// part fits a `u64` and no comparison can overflow.
const MAX_APP_VERSION_DIGITS: usize = 9;

/// A whole payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Payload {
    pub schema: u32,
    /// Higher in every catalog published after this one.
    pub sequence: u64,
    /// Unix seconds. Nothing installs from the catalog at or after this time.
    pub expires: u64,
    pub runtimes: Vec<Runtime>,
    /// This app's newest release. Last, and left out when `None`: the
    /// field order is the canonical byte order `ck-release` signs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<App>,
}

/// One version of one runtime.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Runtime {
    pub name: RuntimeName,
    pub version: RuntimeVersion,
    /// The SPDX licence expression, shown to the user.
    pub license: String,
    /// What changed in this build, written by the owner and shown as plain
    /// text before an update; see [`check_notes`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    pub artifacts: Vec<Artifact>,
}

/// The file to download for one OS and CPU.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    pub os: Os,
    pub arch: Arch,
    /// Checked by the transport policy before each request.
    pub url: String,
    pub sha256: Sha256Digest,
    /// Exact size in bytes: 1 to [`MAX_ARTIFACT_BYTES`].
    pub size: u64,
    pub format: ArchiveFormat,
}

/// A release of this app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct App {
    /// Exactly `X.Y.Z`; see [`parse_app_version`].
    pub version: String,
    /// What changed, shown as plain text before the update; required, and
    /// checked by [`check_notes`].
    pub notes: String,
    pub artifacts: Vec<AppArtifact>,
}

/// The app's package for one OS and CPU.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppArtifact {
    pub os: Os,
    pub arch: Arch,
    /// Checked by the transport policy before each request.
    pub url: String,
    pub sha256: Sha256Digest,
    /// Exact size in bytes: 1 to [`MAX_APP_ARTIFACT_BYTES`].
    pub size: u64,
    /// The package kind (`deb`). Never checked against a list here: only
    /// the app's own platform pick compares it.
    pub kind: String,
}

/// An app version as numbers, compared part by part.
pub type AppVersion = (u64, u64, u64);

/// Parses an app version: exactly three dot-separated parts of ASCII
/// digits, nothing before or after, no sign, no leading zero and no
/// pre-release or build suffix. `None` for anything else.
pub fn parse_app_version(text: &str) -> Option<AppVersion> {
    let mut parts = text.split('.');
    let version = (
        parse_version_part(parts.next()?)?,
        parse_version_part(parts.next()?)?,
        parse_version_part(parts.next()?)?,
    );
    parts.next().is_none().then_some(version)
}

fn parse_version_part(text: &str) -> Option<u64> {
    let digits = !text.is_empty()
        && text.len() <= MAX_APP_VERSION_DIGITS
        && text.bytes().all(|byte| byte.is_ascii_digit())
        && (text == "0" || !text.starts_with('0'));
    if !digits {
        return None;
    }
    text.parse().ok()
}

/// Parses a payload whose signature has passed, then checks the rules that
/// span fields:
///
/// - `schema` is [`SCHEMA`];
/// - every `license` is 1 to 128 bytes with no control characters;
/// - every `notes` passes [`check_notes`];
/// - every `url` is at most 2048 bytes and parses as strictly as the
///   downloader parses it;
/// - every `size` is 1 byte to [`MAX_ARTIFACT_BYTES`];
/// - no two artifacts share a name, version, OS and CPU. Versions compare
///   ignoring case, because on macOS and Windows `1.0A` and `1.0a` would
///   share one folder;
/// - an `app` entry, when present, has a [`parse_app_version`] version,
///   notes that pass [`check_notes`], artifact URLs checked as above, sizes
///   of 1 byte to [`MAX_APP_ARTIFACT_BYTES`], and at most one artifact per
///   OS, CPU and kind (a deb and an AppImage may share a platform).
///
/// JSON that does not fit the types, or a broken rule, gives
/// [`Error::CatalogInvalid`].
pub fn parse(payload: &[u8]) -> Result<Payload> {
    let payload: Payload = serde_json::from_slice(payload).map_err(|error| {
        invalid(format!(
            "the payload: {}",
            escape_untrusted(&error.to_string())
        ))
    })?;
    if payload.schema != SCHEMA {
        return Err(invalid(format!(
            "payload schema {} is not supported; this app reads schema {SCHEMA}",
            payload.schema
        )));
    }
    check_runtimes(&payload.runtimes)?;
    if let Some(app) = &payload.app {
        check_app(app)?;
    }
    Ok(payload)
}

/// Checks a runtime's release notes, for the app's parser and for
/// `ck-release`, which checks the notes files before it builds a payload:
///
/// - 1 to [`MAX_NOTES_CHARS`] characters and at most [`MAX_NOTES_BYTES`]
///   bytes of UTF-8;
/// - at most [`MAX_NOTES_LINES`] lines, separated by LF only (no CR);
/// - no control character other than LF (tab included), no bidirectional
///   mark, embedding, override or isolate character (U+061C, U+200E,
///   U+200F, U+202A to U+202E, U+2066 to U+2069), and no line or paragraph
///   separator (U+2028, U+2029) or invisible character (U+2060, U+FEFF,
///   the tags U+E0000 to U+E007F), any of which could make the text read
///   differently from what was signed. The zero-width space and joiners
///   (U+200B to U+200D) stay allowed: Burmese and other scripts need them;
/// - the first and last lines are not blank, so the text neither starts nor
///   ends with a newline.
///
/// The error never quotes the notes. A broken rule gives
/// [`Error::CatalogInvalid`].
pub fn check_notes(notes: &str) -> Result<()> {
    match notes_problem(notes) {
        None => Ok(()),
        Some(problem) => Err(invalid(format!("the notes {problem}"))),
    }
}

/// The first rule `notes` breaks, worded to follow "the notes".
fn notes_problem(notes: &str) -> Option<String> {
    // First, so oversized input is refused before it is walked.
    if notes.len() > MAX_NOTES_BYTES {
        return Some(format!("are over {MAX_NOTES_BYTES} bytes"));
    }
    let chars = notes.chars().count();
    if chars == 0 {
        return Some("are empty".to_owned());
    }
    if chars > MAX_NOTES_CHARS {
        return Some(format!("are over {MAX_NOTES_CHARS} characters"));
    }
    if notes.contains('\r') {
        return Some("contain a carriage return; lines end with LF only".to_owned());
    }
    if notes.chars().any(|c| c != '\n' && c.is_control()) {
        return Some("contain a control character".to_owned());
    }
    if notes.chars().any(is_bidi_control) {
        return Some("contain a bidirectional control character".to_owned());
    }
    if notes.chars().any(is_separator_or_invisible) {
        return Some("contain a line separator or an invisible character".to_owned());
    }
    let lines: Vec<&str> = notes.split('\n').collect();
    if lines.len() > MAX_NOTES_LINES {
        return Some(format!("have more than {MAX_NOTES_LINES} lines"));
    }
    let blank = |line: &&str| line.trim().is_empty();
    if lines.first().is_some_and(blank) || lines.last().is_some_and(blank) {
        return Some("start or end with a blank line".to_owned());
    }
    None
}

/// A bidirectional mark, embedding, override or isolate.
fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{061C}' | '\u{200E}' | '\u{200F}')
        || matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// A line or paragraph separator, or a character that shows nothing: the
/// word joiner, the byte-order mark and the tags.
fn is_separator_or_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{2028}' | '\u{2029}' | '\u{2060}' | '\u{FEFF}' | '\u{E0000}'..='\u{E007F}'
    )
}

/// Each licence and set of notes, the URL and size of each artifact, and no
/// two artifacts for one name, version and platform.
fn check_runtimes(runtimes: &[Runtime]) -> Result<()> {
    let mut seen = HashSet::new();
    for runtime in runtimes {
        let license = &runtime.license;
        if license.is_empty()
            || license.len() > MAX_LICENSE_BYTES
            || license.chars().any(char::is_control)
        {
            return Err(invalid(format!(
                "{} {} has a licence that is not 1 to {MAX_LICENSE_BYTES} bytes without \
                 control characters",
                runtime.name, runtime.version
            )));
        }
        if let Some(problem) = runtime.notes.as_deref().and_then(notes_problem) {
            return Err(invalid(format!(
                "{} {} has notes that {problem}",
                runtime.name, runtime.version
            )));
        }
        for artifact in &runtime.artifacts {
            let platform = Platform {
                os: artifact.os,
                arch: artifact.arch,
            };
            // The URL is never echoed: it may carry a token.
            if artifact.url.len() > MAX_URL_BYTES {
                return Err(invalid(format!(
                    "{} {} for {platform} has a URL over {MAX_URL_BYTES} bytes",
                    runtime.name, runtime.version
                )));
            }
            if let Err(error) = parse_strict_url(&artifact.url) {
                return Err(invalid(format!(
                    "{} {} for {platform} has a URL the downloader refuses: {error}",
                    runtime.name, runtime.version
                )));
            }
            if !(1..=MAX_ARTIFACT_BYTES).contains(&artifact.size) {
                return Err(invalid(format!(
                    "{} {} for {platform} has size {}, not 1 to {MAX_ARTIFACT_BYTES} bytes",
                    runtime.name, runtime.version, artifact.size
                )));
            }
            // Versions are ASCII, so ASCII lower case folds every case.
            let key = (
                runtime.name.as_str(),
                runtime.version.as_str().to_ascii_lowercase(),
                platform,
            );
            if !seen.insert(key) {
                return Err(invalid(format!(
                    "{} {} has more than one artifact for {platform} (versions compare \
                     ignoring case)",
                    runtime.name, runtime.version
                )));
            }
        }
    }
    Ok(())
}

/// The app entry's version, notes, and each artifact's URL, size and
/// platform. The version is named in an error only once it has passed, and
/// URLs never are.
fn check_app(app: &App) -> Result<()> {
    if parse_app_version(&app.version).is_none() {
        return Err(invalid(
            "the app entry's version is not X.Y.Z (three numbers of at most \
             9 digits, no leading zero)"
                .to_owned(),
        ));
    }
    let version = &app.version;
    if let Some(problem) = notes_problem(&app.notes) {
        return Err(invalid(format!(
            "the app entry {version} has notes that {problem}"
        )));
    }
    let mut seen = HashSet::new();
    for artifact in &app.artifacts {
        let platform = Platform {
            os: artifact.os,
            arch: artifact.arch,
        };
        // The URL is never echoed: it may carry a token.
        if artifact.url.len() > MAX_URL_BYTES {
            return Err(invalid(format!(
                "the app entry {version} for {platform} has a URL over {MAX_URL_BYTES} bytes"
            )));
        }
        if let Err(error) = parse_strict_url(&artifact.url) {
            return Err(invalid(format!(
                "the app entry {version} for {platform} has a URL the downloader refuses: \
                 {error}"
            )));
        }
        if !(1..=MAX_APP_ARTIFACT_BYTES).contains(&artifact.size) {
            return Err(invalid(format!(
                "the app entry {version} for {platform} has size {}, not 1 to \
                 {MAX_APP_ARTIFACT_BYTES} bytes",
                artifact.size
            )));
        }
        if !seen.insert((platform, artifact.kind.as_str())) {
            return Err(invalid(format!(
                "the app entry {version} has more than one artifact of one kind for {platform}"
            )));
        }
    }
    Ok(())
}

fn invalid(reason: String) -> Error {
    Error::CatalogInvalid { reason }
}

/// A runtime name: `[a-z0-9][a-z0-9-]{0,31}` and not a Windows device name,
/// the same rule as a [`ServiceId`]. It becomes a folder name.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RuntimeName(String);

impl RuntimeName {
    /// Checks `name`; [`Error::CatalogInvalid`] when it breaks the rule.
    pub fn new(name: impl Into<String>) -> Result<Self> {
        let name = name.into();
        match ServiceId::new(name.clone()) {
            Ok(_) => Ok(Self(name)),
            Err(_) => Err(Error::CatalogInvalid {
                reason: format!(
                    "{name:?} is not a runtime name (1 to 32 of a-z, 0-9 and '-', not starting \
                     with '-', and not a Windows device name)"
                ),
            }),
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A runtime version: `[0-9A-Za-z][0-9A-Za-z.+_-]{0,63}`, with no `..`, no
/// trailing dot, and no Windows reserved name as its stem (`CON`, `nul.1`).
/// It becomes a folder name.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RuntimeVersion(String);

impl RuntimeVersion {
    /// Checks `version`; [`Error::CatalogInvalid`] when it breaks the rule.
    pub fn new(version: impl Into<String>) -> Result<Self> {
        let version = version.into();
        if is_valid_version(&version) {
            Ok(Self(version))
        } else {
            Err(Error::CatalogInvalid {
                reason: format!(
                    "{version:?} is not a runtime version (1 to 64 of A-Z, a-z, 0-9 and \
                     '.+_-', starting with a letter or digit, with no '..', no trailing '.', \
                     and not a Windows device name)"
                ),
            })
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Every allowed byte is ASCII, so any other character fails the byte checks.
fn is_valid_version(version: &str) -> bool {
    let Some((first, rest)) = version.as_bytes().split_first() else {
        return false;
    };
    version.len() <= MAX_VERSION_BYTES
        && first.is_ascii_alphanumeric()
        && rest
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'+' | b'_' | b'-'))
        && !version.contains("..")
        && !version.ends_with('.')
        && !is_reserved_component(version)
}

/// A SHA-256 digest. In JSON it is 64 lower-case hex characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Sha256Digest([u8; 32]);

impl Sha256Digest {
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// The digest of `data`.
    pub fn of(data: &[u8]) -> Self {
        Self(Sha256::digest(data).into())
    }

    /// Reads 64 lower-case hex characters; [`Error::CatalogInvalid`] for
    /// anything else, upper case included.
    pub fn from_hex(hex: &str) -> Result<Self> {
        let invalid = || Error::CatalogInvalid {
            reason: format!("{hex:?} is not a SHA-256 digest (64 lower-case hex characters)"),
        };
        let (pairs, []) = hex.as_bytes().as_chunks::<2>() else {
            return Err(invalid());
        };
        if pairs.len() != 32 {
            return Err(invalid());
        }
        let mut bytes = [0; 32];
        for (byte, [high, low]) in bytes.iter_mut().zip(pairs) {
            let (Some(high), Some(low)) = (hex_value(*high), hex_value(*low)) else {
                return Err(invalid());
            };
            *byte = high << 4 | low;
        }
        Ok(Self(bytes))
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

fn hex_value(digit: u8) -> Option<u8> {
    match digit {
        b'0'..=b'9' => Some(digit - b'0'),
        b'a'..=b'f' => Some(digit - b'a' + 10),
        _ => None,
    }
}

impl fmt::Display for Sha256Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

/// The operating systems of the v1 computers (D17).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Os {
    Linux,
    Macos,
    Windows,
}

impl Os {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Linux => "linux",
            Self::Macos => "macos",
            Self::Windows => "windows",
        }
    }
}

/// The CPUs of the v1 computers, and Linux and Windows on ARM later (D17).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Arch {
    #[serde(rename = "x86_64")]
    X86_64,
    #[serde(rename = "aarch64")]
    Aarch64,
}

impl Arch {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::X86_64 => "x86_64",
            Self::Aarch64 => "aarch64",
        }
    }
}

/// An OS and CPU: what an artifact is built for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Platform {
    pub os: Os,
    pub arch: Arch,
}

impl Platform {
    /// The computer this binary was built for; `None` on any other OS or CPU.
    pub const fn current() -> Option<Self> {
        let os = if cfg!(target_os = "linux") {
            Os::Linux
        } else if cfg!(target_os = "macos") {
            Os::Macos
        } else if cfg!(windows) {
            Os::Windows
        } else {
            return None;
        };
        let arch = if cfg!(target_arch = "x86_64") {
            Arch::X86_64
        } else if cfg!(target_arch = "aarch64") {
            Arch::Aarch64
        } else {
            return None;
        };
        Some(Self { os, arch })
    }
}

impl fmt::Display for Platform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.os.as_str(), self.arch.as_str())
    }
}

/// How an artifact is packed. Every other format refuses the catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ArchiveFormat {
    #[serde(rename = "tar.gz")]
    TarGz,
    #[serde(rename = "zip")]
    Zip,
}

impl fmt::Display for RuntimeName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl fmt::Display for RuntimeVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl TryFrom<String> for RuntimeName {
    type Error = Error;

    fn try_from(name: String) -> Result<Self> {
        Self::new(name)
    }
}

impl TryFrom<String> for RuntimeVersion {
    type Error = Error;

    fn try_from(version: String) -> Result<Self> {
        Self::new(version)
    }
}

impl TryFrom<String> for Sha256Digest {
    type Error = Error;

    fn try_from(hex: String) -> Result<Self> {
        Self::from_hex(&hex)
    }
}

impl From<RuntimeName> for String {
    fn from(name: RuntimeName) -> Self {
        name.0
    }
}

impl From<RuntimeVersion> for String {
    fn from(version: RuntimeVersion) -> Self {
        version.0
    }
}

impl From<Sha256Digest> for String {
    fn from(digest: Sha256Digest) -> Self {
        digest.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_are_checked_rule_by_rule() {
        let eight_lines = ["line"; MAX_NOTES_LINES].join("\n");
        // 500 characters in 1000 bytes.
        let longest = "é".repeat(MAX_NOTES_CHARS);
        for notes in [
            "Security fixes.",
            "Fixes CVE-2026-0001.\n\nRebuilt against zlib 1.3.2.",
            eight_lines.as_str(),
            longest.as_str(),
            // Burmese needs the zero-width space and joiners.
            "မြန်\u{200B}မာ\u{200C}စာ\u{200D}",
        ] {
            check_notes(notes).unwrap_or_else(|error| panic!("{notes:?}: {error}"));
        }

        let nine_lines = ["line"; MAX_NOTES_LINES + 1].join("\n");
        let cases = [
            (String::new(), "are empty"),
            ("a".repeat(MAX_NOTES_CHARS + 1), "500 characters"),
            ("a".repeat(MAX_NOTES_BYTES + 1), "2048 bytes"),
            ("one\r\ntwo".to_owned(), "carriage return"),
            ("one\rtwo".to_owned(), "carriage return"),
            ("one\ttwo".to_owned(), "control character"),
            ("bell\u{7}".to_owned(), "control character"),
            ("next line\u{85}".to_owned(), "control character"),
            ("delete\u{7f}".to_owned(), "control character"),
            ("a\u{202A}b".to_owned(), "bidirectional"),
            ("a\u{202E}b".to_owned(), "bidirectional"),
            ("a\u{2066}b".to_owned(), "bidirectional"),
            ("a\u{2069}b".to_owned(), "bidirectional"),
            ("a\u{200E}b".to_owned(), "bidirectional"),
            ("a\u{200F}b".to_owned(), "bidirectional"),
            ("a\u{061C}b".to_owned(), "bidirectional"),
            ("a\u{2028}b".to_owned(), "invisible"),
            ("a\u{2029}b".to_owned(), "invisible"),
            ("\u{FEFF}Fixes.".to_owned(), "invisible"),
            ("a\u{2060}b".to_owned(), "invisible"),
            ("a\u{E0000}b".to_owned(), "invisible"),
            ("a\u{E0041}b".to_owned(), "invisible"),
            ("a\u{E007F}b".to_owned(), "invisible"),
            (nine_lines, "8 lines"),
            ("\nFixes.".to_owned(), "blank line"),
            ("Fixes.\n".to_owned(), "blank line"),
            ("  \nFixes.".to_owned(), "blank line"),
            ("Fixes.\n  ".to_owned(), "blank line"),
            ("   ".to_owned(), "blank line"),
        ];
        for (notes, expected) in cases {
            match check_notes(&notes) {
                Err(Error::CatalogInvalid { reason }) => {
                    assert!(reason.contains(expected), "{notes:?}: {reason}");
                }
                other => panic!("{notes:?}: {other:?}"),
            }
        }
    }

    #[test]
    fn app_versions_are_exactly_three_plain_numbers() {
        assert_eq!(parse_app_version("0.3.0"), Some((0, 3, 0)));
        assert_eq!(parse_app_version("1.10.0"), Some((1, 10, 0)));
        assert_eq!(
            parse_app_version("999999999.0.0"),
            Some((999_999_999, 0, 0))
        );
        for text in [
            "",
            "0.3",
            "0.3.0.0",
            "v0.3.0",
            "V0.3.0",
            "0.3.0-rc1",
            "0.3.0+build",
            "+0.3.0",
            "00.3.0",
            "0.03.0",
            "0..3",
            "0.3.",
            ".0.3",
            "0.3.0/",
            "0.3.0\n",
            " 0.3.0",
            "0.3.0000000000",
            "１.0.0",
        ] {
            assert_eq!(parse_app_version(text), None, "{text:?}");
        }
    }

    /// The committed payload reads back to exactly its own bytes in the
    /// form `ck-release` writes (two-space JSON and a newline), so the
    /// optional `app` key changes nothing for a payload that leaves it out.
    #[test]
    fn the_committed_payload_keeps_its_exact_bytes() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("catalog")
            .join("payload-v1.json");
        let bytes = std::fs::read(&path).unwrap();
        let payload = parse(&bytes).unwrap();
        let mut written = serde_json::to_vec_pretty(&payload).unwrap();
        written.push(b'\n');
        assert!(
            written == bytes,
            "{} changed when read back",
            path.display()
        );
    }

    #[test]
    fn the_app_entry_is_written_last_and_only_when_present() {
        let digest = Sha256Digest::of(b"deb");
        let mut payload = Payload {
            schema: SCHEMA,
            sequence: 11,
            expires: 1_806_019_200,
            runtimes: Vec::new(),
            app: None,
        };
        assert_eq!(
            serde_json::to_string(&payload).unwrap(),
            "{\"schema\":1,\"sequence\":11,\"expires\":1806019200,\"runtimes\":[]}"
        );

        payload.app = Some(App {
            version: "0.3.0".to_owned(),
            notes: "Updates from inside the app.".to_owned(),
            artifacts: vec![AppArtifact {
                os: Os::Linux,
                arch: Arch::X86_64,
                url: "https://github.com/example/ck-dev_0.3.0_amd64.deb".to_owned(),
                sha256: digest,
                size: 3,
                kind: "deb".to_owned(),
            }],
        });
        let json = serde_json::to_string(&payload).unwrap();
        assert_eq!(
            json,
            format!(
                "{{\"schema\":1,\"sequence\":11,\"expires\":1806019200,\"runtimes\":[],\
                 \"app\":{{\"version\":\"0.3.0\",\"notes\":\"Updates from inside the app.\",\
                 \"artifacts\":[{{\"os\":\"linux\",\"arch\":\"x86_64\",\
                 \"url\":\"https://github.com/example/ck-dev_0.3.0_amd64.deb\",\
                 \"sha256\":\"{digest}\",\"size\":3,\"kind\":\"deb\"}}]}}}}"
            )
        );
        assert_eq!(parse(json.as_bytes()).unwrap(), payload);
    }

    #[test]
    fn a_runtime_without_notes_has_no_notes_key() {
        let digest = Sha256Digest::of(b"php");
        let mut runtime = Runtime {
            name: RuntimeName::new("php").unwrap(),
            version: RuntimeVersion::new("8.5.13-ck1").unwrap(),
            license: "PHP-3.01".to_owned(),
            notes: None,
            artifacts: vec![Artifact {
                os: Os::Linux,
                arch: Arch::X86_64,
                url: "https://github.com/example/php.tar.gz".to_owned(),
                sha256: digest,
                size: 1,
                format: ArchiveFormat::TarGz,
            }],
        };
        let artifacts = format!(
            "[{{\"os\":\"linux\",\"arch\":\"x86_64\",\
             \"url\":\"https://github.com/example/php.tar.gz\",\
             \"sha256\":\"{digest}\",\"size\":1,\"format\":\"tar.gz\"}}]"
        );
        assert_eq!(
            serde_json::to_string(&runtime).unwrap(),
            format!(
                "{{\"name\":\"php\",\"version\":\"8.5.13-ck1\",\"license\":\"PHP-3.01\",\
                 \"artifacts\":{artifacts}}}"
            )
        );

        runtime.notes = Some("Security fixes.\nRebuilt.".to_owned());
        let json = serde_json::to_string(&runtime).unwrap();
        assert_eq!(
            json,
            format!(
                "{{\"name\":\"php\",\"version\":\"8.5.13-ck1\",\"license\":\"PHP-3.01\",\
                 \"notes\":\"Security fixes.\\nRebuilt.\",\"artifacts\":{artifacts}}}"
            )
        );
        assert_eq!(serde_json::from_str::<Runtime>(&json).unwrap(), runtime);
    }
}
