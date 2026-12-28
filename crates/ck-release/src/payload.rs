//! The unsigned catalog payload (`ck-core`'s schema 1): built from the
//! downloaded release files, and read back for signing.
//!
//! `--releases <dir>` holds one folder per runtime release, named by its tag
//! `<name>-<version>` (D25), as `gh release download <tag> -D <dir>/<tag>`
//! writes it: the archives, their descriptors and `SHA256SUMS`. [`build`]
//! measures each archive's SHA256 and size, which must equal its descriptor
//! and `SHA256SUMS`, then [`assemble`]s the payload.
//!
//! [`assemble`] groups descriptors by name and version into one runtime each,
//! with one artifact per OS and CPU. Each artifact URL is [`artifact_url`]:
//! `<prefix><name>-<version>/<file>`, where the prefix ends in
//! `/releases/download/`. Before it returns, [`assemble`] parses its own
//! output again with `ck_core::catalog::schema::parse` and checks every URL
//! with the given transport policy; the CLI always passes the release rules
//! (`TransportPolicy::current(Profile::Standard)`) and
//! [`release_prefix`](crate::release_prefix).
//!
//! With [`PayloadSpec::notes`], each runtime whose notes file
//! `<name>-<version>.txt` is in that folder carries its note
//! ([`crate::notes`]). Without it, no runtime carries notes.
//!
//! `--app <dir>` adds the signed `app` entry: the app's own release folder,
//! named by its tag `v<X.Y.Z>` as `gh release download v<X.Y.Z> -D <dir>`
//! writes it, outside `--releases` ([`read_app`]). Its URL is
//! [`app_artifact_url`], `<prefix>v<X.Y.Z>/ck-dev_<X.Y.Z>_amd64.deb`, and its
//! notes file `ck-dev-<X.Y.Z>.txt` is required. The entry depends only on
//! that folder and that notes file, so every later build that passes the
//! same `--app` carries the entry unchanged, and a build without it drops
//! the entry.
//!
//! [`build_on`] is the incremental build: it starts from a verified
//! [`Base`] (the served catalog) at its sequence + 1, measures only the new
//! releases, and carries every other base entry, notes included, exactly as
//! it was signed.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use ck_core::app_update::DEB;
use ck_core::catalog::schema::{
    self, App, AppArtifact, ArchiveFormat, Artifact, Payload, Platform, Runtime, RuntimeName,
    RuntimeVersion, Sha256Digest, parse_app_version,
};
use ck_core::download::policy::TransportPolicy;
use serde::de::IgnoredAny;
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use url::Url;

use crate::base::Base;
use crate::{
    APP_PLATFORM, Descriptor, Error, Result, app_file_name, app_tag, archive_suffix,
    asset_file_name, check_archive_format, lock, notes, parse_app_tag, to_pretty_json, version,
};

/// What every artifact URL prefix ends with.
const RELEASE_DOWNLOAD: &str = "/releases/download/";

/// The inputs besides the release files.
#[derive(Debug, Clone)]
pub struct PayloadSpec<'a> {
    /// The release download folder, ending in `/releases/download/`, for
    /// example `https://github.com/ckm-php/ckm-dev/releases/download/`.
    pub prefix: &'a str,
    /// Higher than every catalog published before.
    pub sequence: u64,
    /// Unix seconds.
    pub expires: u64,
    /// The notes folder (`--notes`), or `None` for no notes.
    pub notes: Option<&'a Path>,
}

/// Measures the release files under `releases` and, with `app`, the app's
/// release folder (see the module notes), and assembles the payload from
/// what was measured.
///
/// Refuses, besides what [`assemble`] and [`read_app`] refuse: a folder
/// whose name is not the tag of its descriptors, an app release folder
/// inside `releases`, an archive whose SHA256 or size differs from its
/// descriptor or from `SHA256SUMS`, and any file or folder that is not an
/// archive, a descriptor or `SHA256SUMS`. `SHA256SUMS` lists every archive
/// once and nothing else, in `sha256sum`'s text form with LF line ends.
pub fn build(
    releases: &Path,
    app: Option<&Path>,
    spec: &PayloadSpec<'_>,
    policy: &TransportPolicy,
) -> Result<Payload> {
    let descriptors = read_releases(releases)?;
    let app = app.map(read_app).transpose()?;
    assemble_with_app(&descriptors, app.as_ref(), spec, policy)
}

/// What happens to the base catalog's app entry in [`build_on`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppChange<'a> {
    /// Carry the base's entry, or none when it has none.
    Keep,
    /// `--drop-app`: leave the base's entry out; the base must have one.
    Drop,
    /// `--app <dir>`: the entry of this app release, newer than the base's.
    New(&'a Path),
}

/// What an incremental build changes on top of its base.
#[derive(Debug, Clone, Copy)]
pub struct Change<'a> {
    /// The new releases, one folder per tag, as for [`build`].
    pub releases: Option<&'a Path>,
    /// Base releases to leave out, by tag `<name>-<version>`.
    pub drop: &'a [String],
    pub app: AppChange<'a>,
}

/// The payload at `base.sequence + 1`: the base's runtimes minus
/// `change.drop`, carried whole (notes included), plus the releases under
/// `change.releases`, measured as [`build`] measures them; and the app
/// entry `change.app` gives.
///
/// Refuses a `spec.sequence` that is not the base's + 1; a `--drop` tag the
/// base does not list once, or named twice; a new release whose name and
/// version (ignoring case) the base lists, dropped ones included, since a
/// carried entry is never measured again; `--drop-app` without a base
/// entry; a new app release that is not newer than the base's; a payload
/// with no runtime; and what [`build`] and `sign`'s dated-build guard
/// refuse, against the base as the previous catalog.
pub fn build_on(
    base: &Base,
    change: &Change<'_>,
    spec: &PayloadSpec<'_>,
    policy: &TransportPolicy,
) -> Result<Payload> {
    let sequence = base.sequence;
    if base.sequence.checked_add(1) != Some(spec.sequence) {
        return Err(Error::Invalid(format!(
            "the payload's sequence {} is not the base catalog's {sequence} + 1",
            spec.sequence
        )));
    }
    let mut dropped = BTreeSet::new();
    for tag in change.drop {
        let listed = base
            .payload
            .runtimes
            .iter()
            .filter(|runtime| release_tag(runtime) == *tag)
            .count();
        if listed != 1 {
            return Err(Error::Invalid(format!(
                "`--drop {tag}`: the base catalog (sequence {sequence}) lists no such release"
            )));
        }
        if !dropped.insert(tag.as_str()) {
            return Err(Error::Invalid(format!("`--drop {tag}` is named twice")));
        }
    }
    let descriptors = change
        .releases
        .map(read_releases)
        .transpose()?
        .unwrap_or_default();
    for descriptor in &descriptors {
        let listed = base.payload.runtimes.iter().any(|runtime| {
            runtime.name == descriptor.name
                && runtime
                    .version
                    .as_str()
                    .eq_ignore_ascii_case(descriptor.version.as_str())
        });
        if listed {
            return Err(Error::Invalid(format!(
                "{} {} is in the base catalog (sequence {sequence}) already: a carried entry is \
                 never rebuilt; run a full build to measure it again",
                descriptor.name, descriptor.version
            )));
        }
    }

    let mut runtimes = if descriptors.is_empty() {
        Vec::new()
    } else {
        runtimes_from(&descriptors, spec, policy)?
    };
    runtimes.extend(
        base.payload
            .runtimes
            .iter()
            .filter(|runtime| !dropped.contains(release_tag(runtime).as_str()))
            .cloned(),
    );

    let app = match change.app {
        AppChange::Keep => base.payload.app.clone(),
        AppChange::Drop => {
            if base.payload.app.is_none() {
                return Err(Error::Invalid(
                    "`--drop-app`: the base catalog has no app entry".to_owned(),
                ));
            }
            None
        }
        AppChange::New(dir) => {
            let release = read_app(dir)?;
            if let Some(current) = &base.payload.app {
                let newer = matches!(
                    (
                        parse_app_version(&release.version),
                        parse_app_version(&current.version),
                    ),
                    (Some(new), Some(old)) if new > old
                );
                if !newer {
                    return Err(Error::Invalid(format!(
                        "the app release {} is not newer than the base catalog's {}",
                        release.version, current.version
                    )));
                }
            }
            Some(app_entry(&release, spec, policy)?)
        }
    };

    if runtimes.is_empty() {
        return Err(Error::Invalid(
            "the payload would list no runtime".to_owned(),
        ));
    }
    let payload = finish(runtimes, app, spec)?;
    version::check_dated_guard(&payload, Some(&base.payload))?;
    Ok(payload)
}

/// `<name>-<version>`: the tag of a runtime's release (D25).
fn release_tag(runtime: &Runtime) -> String {
    format!("{}-{}", runtime.name, runtime.version)
}

/// The app's own release, measured from its folder by [`read_app`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppRelease {
    /// `X.Y.Z`, from the folder's tag `v<X.Y.Z>`.
    pub version: String,
    pub platform: Platform,
    pub sha256: Sha256Digest,
    pub size: u64,
}

/// Reads the app's release folder `dir`, as `gh release download v<X.Y.Z>
/// -D <dir>` writes it: named by its tag `v<X.Y.Z>`, and holding exactly the
/// deb ([`app_file_name`]) and a `SHA256SUMS` that lists that deb once and
/// nothing else. The deb's measured SHA256 must equal `SHA256SUMS`. Links
/// are refused, the folder's included.
pub fn read_app(dir: &Path) -> Result<AppRelease> {
    let metadata = fs::symlink_metadata(dir).map_err(|e| Error::io("read", dir, e))?;
    if !metadata.is_dir() {
        return Err(Error::Invalid(format!(
            "{} is not a folder (a link to one is refused)",
            dir.display()
        )));
    }
    let Some(version) = dir
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(parse_app_tag)
    else {
        return Err(Error::Invalid(format!(
            "{}: the app's release folder must be named by its tag, v<X.Y.Z>",
            dir.display()
        )));
    };
    let platform = APP_PLATFORM;
    let Some(file) = app_file_name(version, platform) else {
        return Err(Error::Invalid(format!(
            "the app has no package for {platform}"
        )));
    };
    let (mut has_deb, mut has_sums) = (false, false);
    for (name, path, metadata) in entries(dir)? {
        if !metadata.is_file() {
            return Err(Error::Invalid(format!(
                "{} is not a regular file (folders and links are refused)",
                path.display()
            )));
        }
        if name == SUMS {
            has_sums = true;
        } else if name == file {
            has_deb = true;
        } else {
            return Err(Error::Invalid(format!(
                "{} is not {file} or {SUMS}, the only files of the app's release",
                path.display()
            )));
        }
    }
    let deb = dir.join(&file);
    let sums_path = dir.join(SUMS);
    for (present, path) in [(has_deb, &deb), (has_sums, &sums_path)] {
        if !present {
            return Err(Error::Invalid(format!("{} is missing", path.display())));
        }
    }
    let mut summed = None;
    for (line, name, digest) in read_sums(&sums_path)? {
        if name != file {
            return Err(Error::Invalid(format!(
                "{}: line {line} lists a file that is not {file}",
                sums_path.display()
            )));
        }
        if summed.replace(digest).is_some() {
            return Err(Error::Invalid(format!(
                "{}: line {line} lists {file} a second time",
                sums_path.display()
            )));
        }
    }
    let Some(summed) = summed else {
        return Err(Error::Invalid(format!(
            "{} does not list {file}",
            sums_path.display()
        )));
    };
    let (sha256, size) = measure(&deb)?;
    if sha256 != summed {
        return Err(Error::Invalid(format!(
            "{}: its SHA256 is {sha256}, but {SUMS} says {summed}",
            deb.display()
        )));
    }
    Ok(AppRelease {
        version: version.to_owned(),
        platform,
        sha256,
        size,
    })
}

/// The descriptors found under `releases`, each with the SHA256 and size
/// measured from its archive, sorted by name, version, OS and CPU.
fn read_releases(releases: &Path) -> Result<Vec<Descriptor>> {
    let metadata = fs::symlink_metadata(releases).map_err(|e| Error::io("read", releases, e))?;
    if !metadata.is_dir() {
        return Err(Error::Invalid(format!(
            "{} is not a folder (a link to one is refused)",
            releases.display()
        )));
    }
    let mut descriptors = Vec::new();
    for (tag, folder, metadata) in entries(releases)? {
        if parse_app_tag(&tag).is_some() {
            return Err(Error::Invalid(format!(
                "{} is the app's release: pass it with `--app`, outside `--releases`",
                folder.display()
            )));
        }
        if !metadata.is_dir() {
            return Err(Error::Invalid(format!(
                "{} is not a release folder: `--releases` holds only one folder per tag \
                 (links are refused)",
                folder.display()
            )));
        }
        descriptors.extend(read_release(&tag, &folder)?);
    }
    if descriptors.is_empty() {
        return Err(Error::Invalid(format!(
            "{} holds no release folder",
            releases.display()
        )));
    }
    descriptors.sort_by(|a, b| {
        (
            a.name.as_str(),
            a.version.as_str(),
            a.os.as_str(),
            a.cpu.as_str(),
        )
            .cmp(&(
                b.name.as_str(),
                b.version.as_str(),
                b.os.as_str(),
                b.cpu.as_str(),
            ))
    });
    Ok(descriptors)
}

/// The release file names besides the archives and their descriptors.
const SUMS: &str = "SHA256SUMS";
const TAR_GZ_SUFFIX: &str = archive_suffix(ArchiveFormat::TarGz);
const ZIP_SUFFIX: &str = archive_suffix(ArchiveFormat::Zip);
const DESCRIPTOR_SUFFIX: &str = ".json";
/// `SHA256SUMS` lists a few archives; a larger file is not one.
const MAX_SUMS_BYTES: u64 = 64 * 1024;

fn archive_stem(name: &str) -> Option<&str> {
    name.strip_suffix(TAR_GZ_SUFFIX)
        .or_else(|| name.strip_suffix(ZIP_SUFFIX))
}

/// One release folder, named by its tag: the archives, a descriptor
/// `<stem>.json` for each `<stem>.tar.gz` or `<stem>.zip`, and `SHA256SUMS`.
fn read_release(tag: &str, folder: &Path) -> Result<Vec<Descriptor>> {
    // Strip the complete suffix, including both extensions of `.tar.gz`.
    let mut archives = BTreeMap::new();
    let mut described = BTreeSet::new();
    let mut has_sums = false;
    for (name, path, metadata) in entries(folder)? {
        if !metadata.is_file() {
            return Err(Error::Invalid(format!(
                "{} is not a regular file (folders and links are refused)",
                path.display()
            )));
        }
        if name == SUMS {
            has_sums = true;
        } else if let Some(stem) = archive_stem(&name) {
            if let Some(other) = archives.get(stem) {
                return Err(Error::Invalid(format!(
                    "{}: {other:?} and {name:?} share descriptor {stem}{DESCRIPTOR_SUFFIX}",
                    folder.display()
                )));
            }
            archives.insert(stem.to_owned(), name);
        } else if let Some(stem) = name.strip_suffix(DESCRIPTOR_SUFFIX) {
            described.insert(stem.to_owned());
        } else {
            return Err(Error::Invalid(format!(
                "{} is not an archive (`{TAR_GZ_SUFFIX}` or `{ZIP_SUFFIX}`), a descriptor \
                 (`{DESCRIPTOR_SUFFIX}`) or {SUMS}",
                path.display()
            )));
        }
    }
    if archives.is_empty() {
        return Err(Error::Invalid(format!(
            "{} holds no archive",
            folder.display()
        )));
    }
    if let Some((stem, file)) = archives.iter().find(|(stem, _)| !described.contains(*stem)) {
        return Err(Error::Invalid(format!(
            "{} has no descriptor {stem}{DESCRIPTOR_SUFFIX}",
            folder.join(file).display()
        )));
    }
    if let Some(stem) = described.iter().find(|stem| !archives.contains_key(*stem)) {
        return Err(Error::Invalid(format!(
            "{} has no archive {stem}{TAR_GZ_SUFFIX} or {stem}{ZIP_SUFFIX}",
            folder.join(format!("{stem}{DESCRIPTOR_SUFFIX}")).display()
        )));
    }
    let sums_path = folder.join(SUMS);
    if !has_sums {
        return Err(Error::Invalid(format!(
            "{} is missing",
            sums_path.display()
        )));
    }

    let mut listed = BTreeMap::new();
    for (line, name, digest) in read_sums(&sums_path)? {
        let known = archive_stem(&name).and_then(|stem| archives.get(stem)) == Some(&name);
        if !known {
            return Err(Error::Invalid(format!(
                "{}: line {line} lists a file that is not an archive in this folder",
                sums_path.display()
            )));
        }
        if listed.insert(name, digest).is_some() {
            return Err(Error::Invalid(format!(
                "{}: line {line} lists an archive a second time",
                sums_path.display()
            )));
        }
    }

    let mut descriptors = Vec::new();
    for (stem, file) in archives {
        let archive = folder.join(&file);
        let descriptor_path = folder.join(format!("{stem}{DESCRIPTOR_SUFFIX}"));
        let mut descriptor = Descriptor::read(&descriptor_path)?;
        if descriptor.file != file {
            return Err(Error::Invalid(format!(
                "{}: it describes {:?}, not {file:?}",
                descriptor_path.display(),
                descriptor.file
            )));
        }
        let expected_tag = format!("{}-{}", descriptor.name, descriptor.version);
        if tag != expected_tag {
            return Err(Error::Invalid(format!(
                "{}: {} {} belongs in a folder named {expected_tag:?}, not {tag:?}",
                descriptor_path.display(),
                descriptor.name,
                descriptor.version
            )));
        }
        let Some(&summed) = listed.get(&file) else {
            return Err(Error::Invalid(format!(
                "{} does not list {file}",
                sums_path.display()
            )));
        };

        let (sha256, size) = measure(&archive)?;
        if size != descriptor.size {
            return Err(Error::Invalid(format!(
                "{}: it has {size} bytes, but its descriptor says {}",
                archive.display(),
                descriptor.size
            )));
        }
        if sha256 != descriptor.sha256 {
            return Err(Error::Invalid(format!(
                "{}: its SHA256 is {sha256}, but its descriptor says {}",
                archive.display(),
                descriptor.sha256
            )));
        }
        if sha256 != summed {
            return Err(Error::Invalid(format!(
                "{}: its SHA256 is {sha256}, but {SUMS} says {summed}",
                archive.display()
            )));
        }
        descriptor.sha256 = sha256;
        descriptor.size = size;
        descriptors.push(descriptor);
    }
    Ok(descriptors)
}

/// The lines of a `SHA256SUMS` file as `sha256sum` writes them in text mode:
/// `<64 lower-case hex>  <file>`, each ending in LF. Returns each line's
/// number, file name and digest. Errors give the line number only, never the
/// line.
fn read_sums(path: &Path) -> Result<Vec<(usize, String, Sha256Digest)>> {
    let invalid = |reason: String| Error::Invalid(format!("{}: {reason}", path.display()));
    let size = fs::symlink_metadata(path)
        .map_err(|e| Error::io("read", path, e))?
        .len();
    if size > MAX_SUMS_BYTES {
        return Err(invalid(format!("it is larger than {MAX_SUMS_BYTES} bytes")));
    }
    let bytes = fs::read(path).map_err(|e| Error::io("read", path, e))?;
    let text = String::from_utf8(bytes).map_err(|_| invalid("it is not UTF-8".to_owned()))?;
    let Some(body) = text.strip_suffix('\n') else {
        return Err(invalid("it must end in a line feed".to_owned()));
    };
    let mut lines = Vec::new();
    for (index, line) in body.split('\n').enumerate() {
        let number = index + 1;
        let malformed = || {
            invalid(format!(
                "line {number} is not `<64 lower-case hex>  <file>`"
            ))
        };
        if line.contains('\r') {
            return Err(invalid(format!(
                "line {number} holds a carriage return (lines end in LF only)"
            )));
        }
        let Some((hex, name)) = line.split_once("  ") else {
            return Err(malformed());
        };
        let digest = Sha256Digest::from_hex(hex).map_err(|_| malformed())?;
        if name.is_empty() {
            return Err(malformed());
        }
        lines.push((number, name.to_owned(), digest));
    }
    Ok(lines)
}

/// The entries of `folder` with their own metadata (links are not
/// followed), sorted by name. Refuses a name that is not UTF-8.
pub(crate) fn entries(folder: &Path) -> Result<Vec<(String, PathBuf, fs::Metadata)>> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(folder).map_err(|e| Error::io("list", folder, e))? {
        let entry = entry.map_err(|e| Error::io("list", folder, e))?;
        let path = entry.path();
        let Ok(name) = entry.file_name().into_string() else {
            return Err(Error::Invalid(format!(
                "{}: the name is not UTF-8",
                path.display()
            )));
        };
        let metadata = fs::symlink_metadata(&path).map_err(|e| Error::io("read", &path, e))?;
        entries.push((name, path, metadata));
    }
    entries.sort_by(|(a, ..), (b, ..)| a.cmp(b));
    Ok(entries)
}

/// The SHA256 and size of the file at `path`, measured by streaming it.
pub(crate) fn measure(path: &Path) -> Result<(Sha256Digest, u64)> {
    let mut file = File::open(path).map_err(|e| Error::io("open", path, e))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    let mut size: u64 = 0;
    loop {
        let read = match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(Error::io("read", path, error)),
        };
        hasher.update(&buffer[..read]);
        size += read as u64;
    }
    Ok((Sha256Digest::from_bytes(hasher.finalize().into()), size))
}

/// Builds and checks the payload from descriptors whose hashes and sizes are
/// trusted.
///
/// Refuses no descriptors, an expiry that is not in the future, two
/// descriptors for one name, version (ignoring case, as `ck-core` compares
/// them), OS and CPU, one name and version with two licences, any URL
/// [`artifact_url`] refuses, and a bad notes file for one of its runtimes.
/// Runtimes are sorted by name and version, and artifacts by OS and CPU.
/// The payload has no `app` entry.
pub fn assemble(
    descriptors: &[Descriptor],
    spec: &PayloadSpec<'_>,
    policy: &TransportPolicy,
) -> Result<Payload> {
    assemble_with_app(descriptors, None, spec, policy)
}

/// [`assemble`], plus the `app` entry of `app` when given: its one package
/// at [`app_artifact_url`] with kind `deb`, and the note of
/// `ck-dev-<version>.txt` in [`PayloadSpec::notes`], which must exist. A
/// runtime version the app cannot order is refused.
pub fn assemble_with_app(
    descriptors: &[Descriptor],
    app: Option<&AppRelease>,
    spec: &PayloadSpec<'_>,
    policy: &TransportPolicy,
) -> Result<Payload> {
    if descriptors.is_empty() {
        return Err(Error::Invalid("there are no descriptors".to_owned()));
    }
    let runtimes = runtimes_from(descriptors, spec, policy)?;
    let app = app.map(|app| app_entry(app, spec, policy)).transpose()?;
    finish(runtimes, app, spec)
}

/// One runtime per name and version of `descriptors`, with one artifact per
/// OS and CPU sorted by OS and CPU, and its note from [`PayloadSpec::notes`].
fn runtimes_from(
    descriptors: &[Descriptor],
    spec: &PayloadSpec<'_>,
    policy: &TransportPolicy,
) -> Result<Vec<Runtime>> {
    let notes = match spec.notes {
        Some(dir) => {
            let wanted = descriptors
                .iter()
                .map(|descriptor| (descriptor.name.clone(), descriptor.version.clone()))
                .collect();
            notes::read_for(dir, &wanted)?
        }
        None => BTreeMap::new(),
    };

    let mut runtimes: BTreeMap<(RuntimeName, RuntimeVersion), Runtime> = BTreeMap::new();
    let mut seen = HashSet::new();
    for descriptor in descriptors {
        descriptor.validate()?;
        let platform = descriptor.platform();
        let what = format!("{} {} for {platform}", descriptor.name, descriptor.version);
        // Versions are ASCII, so ASCII lower case folds every case.
        let key = (
            descriptor.name.clone(),
            descriptor.version.as_str().to_ascii_lowercase(),
            platform,
        );
        if !seen.insert(key) {
            return Err(Error::Invalid(format!(
                "{what} has more than one descriptor (versions compare ignoring case)"
            )));
        }
        let url = artifact_url(
            spec.prefix,
            &descriptor.name,
            &descriptor.version,
            descriptor.platform(),
            policy,
        )?;
        let tag = (descriptor.name.clone(), descriptor.version.clone());
        let note = notes.get(&tag).cloned();
        let runtime = runtimes.entry(tag).or_insert_with(|| Runtime {
            name: descriptor.name.clone(),
            version: descriptor.version.clone(),
            license: descriptor.license.clone(),
            notes: note,
            artifacts: Vec::new(),
        });
        if runtime.license != descriptor.license {
            return Err(Error::Invalid(format!(
                "{what} has the licence {:?}, but another descriptor of it has {:?}",
                descriptor.license, runtime.license
            )));
        }
        runtime.artifacts.push(Artifact {
            os: descriptor.os,
            arch: descriptor.cpu,
            url,
            sha256: descriptor.sha256,
            size: descriptor.size,
            format: descriptor.format,
        });
    }
    Ok(runtimes
        .into_values()
        .map(|mut runtime| {
            runtime
                .artifacts
                .sort_by_key(|artifact| (artifact.os.as_str(), artifact.arch.as_str()));
            runtime
        })
        .collect())
}

/// The payload of `runtimes` and `app`: refuses an expiry that is not in
/// the future, sorts the runtimes by name and version (their artifacts are
/// left as they are), parses the result again as the app does, and refuses
/// a version the app cannot order.
fn finish(mut runtimes: Vec<Runtime>, app: Option<App>, spec: &PayloadSpec<'_>) -> Result<Payload> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    if spec.expires <= now {
        return Err(Error::Invalid(format!(
            "the expiry {} is not in the future",
            spec.expires
        )));
    }
    runtimes.sort_by(|a, b| (&a.name, &a.version).cmp(&(&b.name, &b.version)));
    let payload = Payload {
        schema: schema::SCHEMA,
        sequence: spec.sequence,
        expires: spec.expires,
        runtimes,
        app,
    };

    // What the app will read is what was built.
    let parsed = schema::parse(&to_pretty_json(&payload)?)?;
    if parsed != payload {
        return Err(Error::Invalid(
            "the payload reads back differently from how it was built".to_owned(),
        ));
    }
    version::check_orderable(&payload)?;
    Ok(payload)
}

/// The `app` entry for `app`: its one package at [`app_artifact_url`],
/// with kind `deb`, and the note of `ck-dev-<version>.txt` in
/// [`PayloadSpec::notes`]. The notes are required: an app update is never
/// offered without them. The rest of the entry's rules are the app's own,
/// applied when the payload is parsed again.
fn app_entry(app: &AppRelease, spec: &PayloadSpec<'_>, policy: &TransportPolicy) -> Result<App> {
    if parse_app_version(&app.version).is_none() {
        return Err(Error::Invalid(format!(
            "the app version {:?} is not X.Y.Z",
            app.version
        )));
    }
    let Some(dir) = spec.notes else {
        return Err(Error::Invalid(format!(
            "the app release {} needs its notes: pass `--notes` with the folder that holds {}",
            app.version,
            notes::app_file_name(&app.version)
        )));
    };
    let note = notes::read_app(dir, &app.version)?;
    let url = app_artifact_url(spec.prefix, &app.version, app.platform, policy)?;
    Ok(App {
        version: app.version.clone(),
        notes: note,
        artifacts: vec![AppArtifact {
            os: app.platform.os,
            arch: app.platform.arch,
            url,
            sha256: app.sha256,
            size: app.size,
            kind: DEB.to_owned(),
        }],
    })
}

/// `<prefix><name>-<version>/<file>`, where `<file>` is
/// [`asset_file_name`]: the URL of one archive on its runtime release.
///
/// Refuses a prefix that does not end in `/releases/download/`, and a URL
/// that is not in normal form, has a query or fragment, or that `policy`
/// refuses as a first hop.
pub fn artifact_url(
    prefix: &str,
    name: &RuntimeName,
    version: &RuntimeVersion,
    platform: Platform,
    policy: &TransportPolicy,
) -> Result<String> {
    let file = asset_file_name(name, version, platform);
    release_url(prefix, &format!("{name}-{version}/{file}"), policy)
}

/// `<prefix>v<version>/<file>`, where `<file>` is [`app_file_name`]: the URL
/// of the app's package on the app's own release. Refuses a version that is
/// not `X.Y.Z`, a platform the app has no package for, and what
/// [`artifact_url`] refuses.
pub fn app_artifact_url(
    prefix: &str,
    version: &str,
    platform: Platform,
    policy: &TransportPolicy,
) -> Result<String> {
    if parse_app_version(version).is_none() {
        return Err(Error::Invalid(format!(
            "the app version {version:?} is not X.Y.Z"
        )));
    }
    let Some(file) = app_file_name(version, platform) else {
        return Err(Error::Invalid(format!(
            "the app has no package for {platform}"
        )));
    };
    release_url(prefix, &format!("{}/{file}", app_tag(version)), policy)
}

/// `<prefix><path>`, with the rules of [`artifact_url`].
fn release_url(prefix: &str, path: &str, policy: &TransportPolicy) -> Result<String> {
    if !prefix.ends_with(RELEASE_DOWNLOAD) {
        return Err(Error::Invalid(format!(
            "the release prefix {prefix:?} must end in {RELEASE_DOWNLOAD:?}"
        )));
    }
    let text = format!("{prefix}{path}");
    let url = Url::parse(&text)
        .map_err(|error| Error::Invalid(format!("the URL {text:?} does not parse: {error}")))?;
    if url.as_str() != text {
        return Err(Error::Invalid(format!(
            "the URL {text:?} must be written in its normal form, {:?}",
            url.as_str()
        )));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(Error::Invalid(format!(
            "the URL {text:?} must have no query or fragment"
        )));
    }
    policy.check_first(&url)?;
    Ok(text)
}

/// Checks every artifact's release format and that its URL in `payload`
/// is exactly the [`artifact_url`] of its runtime and platform under `prefix`.
///
/// An `app` entry must have at least one package, each of kind `deb`, and
/// each URL exactly the [`app_artifact_url`] of the entry's version and the
/// package's platform: so only the app's own `v<X.Y.Z>` release under
/// `prefix`, and only a platform the app is released for. The app's parser
/// stays lenient about other kinds; this tool never signs one.
pub fn check_urls(payload: &Payload, prefix: &str, policy: &TransportPolicy) -> Result<()> {
    for runtime in &payload.runtimes {
        for artifact in &runtime.artifacts {
            let platform = Platform {
                os: artifact.os,
                arch: artifact.arch,
            };
            check_archive_format(platform, artifact.format).map_err(|reason| {
                Error::Invalid(format!(
                    "{} {} for {platform}: {reason}",
                    runtime.name, runtime.version
                ))
            })?;
            let expected = artifact_url(prefix, &runtime.name, &runtime.version, platform, policy)?;
            if artifact.url != expected {
                return Err(Error::Invalid(format!(
                    "{} {} for {platform}: the URL {:?} is not {expected:?}",
                    runtime.name, runtime.version, artifact.url
                )));
            }
        }
    }
    if let Some(app) = &payload.app {
        if app.artifacts.is_empty() {
            return Err(Error::Invalid(format!(
                "the app entry {} has no package",
                app.version
            )));
        }
        for artifact in &app.artifacts {
            let platform = Platform {
                os: artifact.os,
                arch: artifact.arch,
            };
            let what = format!("the app entry {} for {platform}", app.version);
            if artifact.kind != DEB {
                return Err(Error::Invalid(format!(
                    "{what}: the kind {:?} is not {DEB:?}, the only package this tool releases",
                    artifact.kind
                )));
            }
            let expected = app_artifact_url(prefix, &app.version, platform, policy)
                .map_err(|error| Error::Invalid(format!("{what}: {error}")))?;
            if artifact.url != expected {
                return Err(Error::Invalid(format!(
                    "{what}: the URL {:?} is not {expected:?}",
                    artifact.url
                )));
            }
        }
    }
    Ok(())
}

/// Reads an RFC 3339 time, such as `2027-01-31T00:00:00Z`, as Unix seconds.
pub fn parse_expires(text: &str) -> Result<u64> {
    let time = OffsetDateTime::parse(text, &Rfc3339).map_err(|error| {
        Error::Invalid(format!(
            "the expiry {text:?} is not an RFC 3339 time: {error}"
        ))
    })?;
    u64::try_from(time.unix_timestamp())
        .map_err(|_| Error::Invalid(format!("the expiry {text:?} is before 1970")))
}

/// Writes `payload` to `out` as two-space JSON with a trailing newline, the
/// form the owner reviews as a diff and the bytes that get signed.
pub fn write(payload: &Payload, out: &Path) -> Result<()> {
    lock::write_atomic(out, &to_pretty_json(payload)?)
}

/// Reads a payload file for `sign` and `assets verify`, and returns its exact
/// bytes and what they parse to.
///
/// The bytes must parse with `ck_core::catalog::schema::parse`, hold no field
/// this tool does not write ([`check_known_fields`]), and be in canonical
/// form: byte for byte what [`write`] writes for them, with one entry per
/// name and version, runtimes sorted by name and version, and the artifacts
/// of each runtime and of the `app` entry by OS and CPU, as
/// [`assemble_with_app`] orders them.
pub fn read(path: &Path) -> Result<(Vec<u8>, Payload)> {
    let bytes = fs::read(path).map_err(|e| Error::io("read", path, e))?;
    let payload = schema::parse(&bytes)
        .map_err(|error| Error::Invalid(format!("{}: {error}", path.display())))?;
    check_known_fields(&bytes)
        .map_err(|error| Error::Invalid(format!("{}: {error}", path.display())))?;
    let canonical = to_pretty_json(&payload)?;
    let sorted = payload
        .runtimes
        .windows(2)
        .all(|pair| (&pair[0].name, &pair[0].version) < (&pair[1].name, &pair[1].version))
        && payload.runtimes.iter().all(|runtime| {
            runtime
                .artifacts
                .is_sorted_by_key(|artifact| (artifact.os.as_str(), artifact.arch.as_str()))
        })
        && payload.app.as_ref().is_none_or(|app| {
            app.artifacts
                .is_sorted_by_key(|artifact| (artifact.os.as_str(), artifact.arch.as_str()))
        });
    if bytes != canonical || !sorted {
        return Err(Error::Invalid(format!(
            "{} is not in the canonical form `payload build` writes",
            path.display()
        )));
    }
    Ok((bytes, payload))
}

/// Refuses a payload that holds a field this tool does not write.
///
/// The app ignores unknown payload fields, so a field added later can reach
/// old apps; `sign` must still never sign a field that nobody reviewed. This
/// mirror of `ck_core::catalog::schema::Payload` lists every field
/// [`assemble`] writes and refuses the rest at every level, whatever the
/// app's parser does.
pub(crate) fn check_known_fields(bytes: &[u8]) -> Result<()> {
    serde_json::from_slice::<KnownPayload>(bytes)
        .map(|_| ())
        .map_err(|error| {
            Error::Invalid(format!(
                "the payload holds a field `payload build` never writes: {error}"
            ))
        })
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct KnownPayload {
    #[serde(rename = "schema")]
    _schema: IgnoredAny,
    #[serde(rename = "sequence")]
    _sequence: IgnoredAny,
    #[serde(rename = "expires")]
    _expires: IgnoredAny,
    #[serde(rename = "runtimes")]
    _runtimes: Vec<KnownRuntime>,
    #[serde(rename = "app", default)]
    _app: Option<KnownApp>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct KnownApp {
    #[serde(rename = "version")]
    _version: IgnoredAny,
    #[serde(rename = "notes")]
    _notes: IgnoredAny,
    #[serde(rename = "artifacts")]
    _artifacts: Vec<KnownAppArtifact>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct KnownAppArtifact {
    #[serde(rename = "os")]
    _os: IgnoredAny,
    #[serde(rename = "arch")]
    _arch: IgnoredAny,
    #[serde(rename = "url")]
    _url: IgnoredAny,
    #[serde(rename = "sha256")]
    _sha256: IgnoredAny,
    #[serde(rename = "size")]
    _size: IgnoredAny,
    #[serde(rename = "kind")]
    _kind: IgnoredAny,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct KnownRuntime {
    #[serde(rename = "name")]
    _name: IgnoredAny,
    #[serde(rename = "version")]
    _version: IgnoredAny,
    #[serde(rename = "license")]
    _license: IgnoredAny,
    #[serde(rename = "notes", default)]
    _notes: Option<IgnoredAny>,
    #[serde(rename = "artifacts")]
    _artifacts: Vec<KnownArtifact>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct KnownArtifact {
    #[serde(rename = "os")]
    _os: IgnoredAny,
    #[serde(rename = "arch")]
    _arch: IgnoredAny,
    #[serde(rename = "url")]
    _url: IgnoredAny,
    #[serde(rename = "sha256")]
    _sha256: IgnoredAny,
    #[serde(rename = "size")]
    _size: IgnoredAny,
    #[serde(rename = "format")]
    _format: IgnoredAny,
}

/// Shared with `assets`' tests, which read the same release folders.
#[cfg(test)]
pub(crate) mod tests {
    use ck_core::catalog::schema::{Arch, Os};
    use ck_core::paths::Profile;

    use super::*;
    use crate::test_support::TempDir;
    use crate::{DESCRIPTOR_SCHEMA, platform_archive_format};

    pub(crate) const PREFIX: &str = "https://github.com/owner/repo/releases/download/";

    /// 2100-01-01T00:00:00Z.
    const EXPIRES: u64 = 4_102_444_800;

    fn descriptor(version: &str, os: Os, cpu: Arch) -> Descriptor {
        let name = RuntimeName::new("php").unwrap();
        let version = RuntimeVersion::new(version).unwrap();
        let file = asset_file_name(&name, &version, Platform { os, arch: cpu });
        Descriptor {
            schema: DESCRIPTOR_SCHEMA,
            sha256: Sha256Digest::of(file.as_bytes()),
            name,
            version,
            license: "PHP-3.01".to_owned(),
            os,
            cpu,
            file,
            size: 31_457_280,
            format: platform_archive_format(Platform { os, arch: cpu }),
        }
    }

    pub(crate) fn spec(prefix: &str) -> PayloadSpec<'_> {
        PayloadSpec {
            prefix,
            sequence: 3,
            expires: EXPIRES,
            notes: None,
        }
    }

    /// The release rules, which a debug build also applies outside a test
    /// profile.
    pub(crate) fn release() -> TransportPolicy {
        TransportPolicy::current(Profile::Standard)
    }

    // T2
    #[test]
    fn the_payload_parses_with_ck_core_and_its_urls_pass_the_release_policy() {
        let descriptors = [
            descriptor("8.5.12-ck1", Os::Macos, Arch::Aarch64),
            descriptor("7.4.33-ck1", Os::Linux, Arch::X86_64),
            descriptor("8.5.12-ck1", Os::Linux, Arch::X86_64),
        ];
        let payload = assemble(&descriptors, &spec(PREFIX), &release()).unwrap();
        assert_eq!(
            (payload.schema, payload.sequence, payload.expires),
            (schema::SCHEMA, 3, EXPIRES)
        );
        let listed: Vec<(&str, &str, &str)> = payload
            .runtimes
            .iter()
            .flat_map(|runtime| {
                runtime.artifacts.iter().map(|artifact| {
                    (
                        runtime.version.as_str(),
                        runtime.license.as_str(),
                        artifact.url.as_str(),
                    )
                })
            })
            .collect();
        let url = |tag: &str, platform: &str| format!("{PREFIX}{tag}/{tag}-{platform}.tar.gz");
        assert_eq!(
            listed,
            [
                (
                    "7.4.33-ck1",
                    "PHP-3.01",
                    url("php-7.4.33-ck1", "linux-x86_64").as_str()
                ),
                (
                    "8.5.12-ck1",
                    "PHP-3.01",
                    url("php-8.5.12-ck1", "linux-x86_64").as_str()
                ),
                (
                    "8.5.12-ck1",
                    "PHP-3.01",
                    url("php-8.5.12-ck1", "macos-aarch64").as_str()
                ),
            ]
        );
        assert_eq!(
            schema::parse(&to_pretty_json(&payload).unwrap()).unwrap(),
            payload
        );

        check_urls(&payload, PREFIX, &release()).unwrap();

        let result = assemble(
            &descriptors,
            &spec("https://example.com/owner/repo/releases/download/"),
            &release(),
        );
        assert!(
            matches!(result, Err(Error::Core(ck_core::Error::UrlRefused { .. }))),
            "{result:?}"
        );
        for prefix in [
            "http://github.com/owner/repo/releases/download/",
            "https://github.com.evil.com/owner/repo/releases/download/",
            "http://127.0.0.1:8080/releases/download/",
            "https://github.com/owner/repo/releases/download",
            "https://github.com/owner/repo/releases/",
            "https://github.com/owner/repo/releases/download/?x=1/releases/download/",
            "https://GitHub.com/owner/repo/releases/download/",
            "https://github.com/owner/repo/../releases/download/",
        ] {
            let result = assemble(&descriptors, &spec(prefix), &release());
            assert!(result.is_err(), "{prefix}: {result:?}");
        }

        // A URL that is not exactly where `assemble` puts it.
        let mut moved = payload.clone();
        moved.runtimes[0].artifacts[0].url =
            format!("{PREFIX}php-8.5.12-ck1/php-7.4.33-ck1-linux-x86_64.tar.gz");
        assert!(check_urls(&moved, PREFIX, &release()).is_err());
        assert!(
            check_urls(
                &payload,
                "https://github.com/other/repo/releases/download/",
                &release()
            )
            .is_err()
        );

        assert_eq!(
            parse_expires("2027-01-31T00:00:00Z").unwrap(),
            1_801_353_600
        );
        assert!(parse_expires("2027-01-31").is_err());
    }

    #[test]
    fn duplicates_mixed_licences_and_a_past_expiry_are_refused() {
        let linux = descriptor("8.5.12-ck1", Os::Linux, Arch::X86_64);
        let mut mit = descriptor("8.5.12-ck1", Os::Macos, Arch::Aarch64);
        mit.license = "MIT".to_owned();
        let cases = [
            (
                "the same descriptor twice",
                vec![linux.clone(), linux.clone()],
            ),
            (
                "versions that differ only in case",
                vec![
                    linux.clone(),
                    descriptor("8.5.12-CK1", Os::Linux, Arch::X86_64),
                ],
            ),
            ("two licences", vec![linux.clone(), mit]),
            ("no descriptors", Vec::new()),
        ];
        for (case, descriptors) in cases {
            let result = assemble(&descriptors, &spec(PREFIX), &release());
            assert!(result.is_err(), "{case}: {result:?}");
        }

        let past = PayloadSpec {
            expires: 1_000_000_000,
            ..spec(PREFIX)
        };
        assert!(assemble(&[linux], &past, &release()).is_err());
    }

    #[test]
    fn only_a_payload_in_canonical_form_reads_back() {
        let temp = TempDir::new();
        let descriptors = [
            descriptor("8.5.12-ck1", Os::Linux, Arch::X86_64),
            descriptor("8.5.12-ck1", Os::Macos, Arch::Aarch64),
            descriptor("7.4.33-ck1", Os::Linux, Arch::X86_64),
        ];
        let payload = assemble(&descriptors, &spec(PREFIX), &release()).unwrap();
        let path = temp.0.join("payload-v1.json");
        write(&payload, &path).unwrap();
        let (bytes, read_back) = read(&path).unwrap();
        assert_eq!(bytes, fs::read(&path).unwrap());
        assert_eq!(read_back, payload);

        let compact = serde_json::to_vec(&payload).unwrap();
        let mut swapped = payload.clone();
        swapped.runtimes.swap(0, 1);
        let mut artifacts_swapped = payload.clone();
        artifacts_swapped.runtimes[1].artifacts.swap(0, 1);
        let mut no_newline = to_pretty_json(&payload).unwrap();
        no_newline.pop();
        for (case, bytes) in [
            ("compact JSON", compact),
            ("runtimes out of order", to_pretty_json(&swapped).unwrap()),
            (
                "artifacts out of order",
                to_pretty_json(&artifacts_swapped).unwrap(),
            ),
            ("no trailing newline", no_newline),
        ] {
            fs::write(&path, bytes).unwrap();
            let result = read(&path);
            assert!(result.is_err(), "{case}: {result:?}");
        }
    }

    pub(crate) const LINUX_8_5: &[u8] = b"php 8.5 for linux x86_64";
    pub(crate) const MACOS_8_5: &[u8] = b"php 8.5 for macos aarch64";
    const WINDOWS_8_5: &[u8] = b"php 8.5 for windows x86_64";
    pub(crate) const LINUX_7_4: &[u8] = b"php 7.4 for linux x86_64";

    /// Writes the folder `<root>/php-<version>` as `gh release download`
    /// leaves it: each archive, its descriptor and `SHA256SUMS`.
    fn write_release(root: &Path, version: &str, archives: &[(Os, Arch, &[u8])]) -> PathBuf {
        let folder = root.join(format!("php-{version}"));
        fs::create_dir_all(&folder).unwrap();
        let mut sums = String::new();
        for &(os, cpu, bytes) in archives {
            let mut descriptor = descriptor(version, os, cpu);
            let file = &descriptor.file;
            fs::write(folder.join(file), bytes).unwrap();
            descriptor.sha256 = Sha256Digest::of(bytes);
            descriptor.size = bytes.len() as u64;
            let stem = archive_stem(file).unwrap();
            descriptor
                .write(&folder.join(format!("{stem}.json")))
                .unwrap();
            sums.push_str(&format!("{}  {file}\n", descriptor.sha256));
        }
        fs::write(folder.join("SHA256SUMS"), sums).unwrap();
        folder
    }

    /// `<root>/releases` with two releases, 8.5.12-ck1 for three platforms and
    /// 7.4.33-ck1 for one.
    pub(crate) fn good_releases(root: &Path) -> PathBuf {
        let releases = root.join("releases");
        write_release(
            &releases,
            "8.5.12-ck1",
            &[
                (Os::Linux, Arch::X86_64, LINUX_8_5),
                (Os::Macos, Arch::Aarch64, MACOS_8_5),
                (Os::Windows, Arch::X86_64, WINDOWS_8_5),
            ],
        );
        write_release(
            &releases,
            "7.4.33-ck1",
            &[(Os::Linux, Arch::X86_64, LINUX_7_4)],
        );
        releases
    }

    /// Changes one byte of the file and keeps its length.
    pub(crate) fn flip_first_byte(path: &Path) {
        let mut bytes = fs::read(path).unwrap();
        bytes[0] ^= 1;
        fs::write(path, bytes).unwrap();
    }

    // T3
    #[test]
    fn the_payload_holds_the_sizes_and_hashes_measured_from_the_release_files() {
        let temp = TempDir::new();
        let releases = good_releases(&temp.0);
        let payload = build(&releases, None, &spec(PREFIX), &release()).unwrap();
        let listed: Vec<(&str, &str, Sha256Digest, u64)> = payload
            .runtimes
            .iter()
            .flat_map(|runtime| {
                runtime.artifacts.iter().map(|artifact| {
                    (
                        runtime.version.as_str(),
                        artifact.os.as_str(),
                        artifact.sha256,
                        artifact.size,
                    )
                })
            })
            .collect();
        let measured = |bytes: &[u8]| (Sha256Digest::of(bytes), bytes.len() as u64);
        let expected: Vec<(&str, &str, Sha256Digest, u64)> = [
            ("7.4.33-ck1", "linux", LINUX_7_4),
            ("8.5.12-ck1", "linux", LINUX_8_5),
            ("8.5.12-ck1", "macos", MACOS_8_5),
            ("8.5.12-ck1", "windows", WINDOWS_8_5),
        ]
        .into_iter()
        .map(|(version, os, bytes)| {
            let (sha256, size) = measured(bytes);
            (version, os, sha256, size)
        })
        .collect();
        assert_eq!(listed, expected);
        let windows = &payload.runtimes[1].artifacts[2];
        assert_eq!(windows.format, ArchiveFormat::Zip);
        assert_eq!(
            windows.url,
            format!("{PREFIX}php-8.5.12-ck1/php-8.5.12-ck1-windows-x86_64.zip")
        );
        check_urls(&payload, PREFIX, &release()).unwrap();
    }

    // T3
    #[test]
    fn payload_build_refuses_a_mismatch_a_stray_file_and_a_wrong_folder() {
        let tag = "php-8.5.12-ck1";
        let linux = "php-8.5.12-ck1-linux-x86_64";
        refuses(
            "a one-byte change in an archive",
            "but its descriptor says",
            |releases| flip_first_byte(&releases.join(tag).join(format!("{linux}.tar.gz"))),
        );
        refuses(
            "a stray file in a release folder",
            "is not an archive",
            |releases| fs::write(releases.join(tag).join("notes.txt"), b"x").unwrap(),
        );
        refuses(
            "a folder not named by its descriptors' tag",
            "belongs in a folder named",
            |releases| fs::rename(releases.join(tag), releases.join("php-8.5.13-ck1")).unwrap(),
        );
        refuses(
            "a SHA256SUMS that omits an archive",
            "does not list",
            |releases| {
                let macos = "php-8.5.12-ck1-macos-aarch64.tar.gz";
                let kept = format!("{}  {macos}\n", Sha256Digest::of(MACOS_8_5));
                fs::write(releases.join(tag).join("SHA256SUMS"), kept).unwrap();
            },
        );
        refuses(
            "a SHA256SUMS that disagrees with the descriptors",
            "but SHA256SUMS says",
            |releases| {
                let sums = releases.join(tag).join("SHA256SUMS");
                let text = fs::read_to_string(&sums).unwrap();
                let right = Sha256Digest::of(LINUX_8_5).to_string();
                let wrong = Sha256Digest::of(b"another archive").to_string();
                fs::write(&sums, text.replace(&right, &wrong)).unwrap();
            },
        );
        refuses(
            "an archive without its descriptor",
            "has no descriptor",
            |releases| fs::remove_file(releases.join(tag).join(format!("{linux}.json"))).unwrap(),
        );
    }

    #[test]
    fn notes_land_on_their_own_runtime_and_a_bad_notes_file_refuses() {
        let temp = TempDir::new();
        let releases = good_releases(&temp.0);
        let notes = temp.0.join("notes");
        fs::create_dir(&notes).unwrap();
        fs::write(notes.join("README.md"), "# Notes\n").unwrap();
        fs::write(notes.join("php-8.5.12-ck1.txt"), "Fixes.\n").unwrap();
        // Not in the payload, so never read: its bad body does not matter.
        fs::write(notes.join("php-9.9.9-ck1.txt"), b"Bell \x07.\r\n").unwrap();
        let with_notes = PayloadSpec {
            notes: Some(&notes),
            ..spec(PREFIX)
        };
        let payload = build(&releases, None, &with_notes, &release()).unwrap();
        let listed: Vec<(&str, Option<&str>)> = payload
            .runtimes
            .iter()
            .map(|runtime| (runtime.version.as_str(), runtime.notes.as_deref()))
            .collect();
        assert_eq!(
            listed,
            [("7.4.33-ck1", None), ("8.5.12-ck1", Some("Fixes."))]
        );

        // Without `--notes`, no runtime carries notes and the bytes hold no
        // `notes` key.
        let plain = build(&releases, None, &spec(PREFIX), &release()).unwrap();
        assert!(plain.runtimes.iter().all(|runtime| runtime.notes.is_none()));
        let bytes = String::from_utf8(to_pretty_json(&plain).unwrap()).unwrap();
        assert!(!bytes.contains("\"notes\""), "{bytes}");

        fs::write(notes.join("php-7.4.33-ck1.txt"), "One.\r\nTwo.\n").unwrap();
        let result = build(&releases, None, &with_notes, &release());
        assert!(
            matches!(&result, Err(Error::Invalid(message)) if message.contains("php-7.4.33-ck1.txt")),
            "{result:?}"
        );
        fs::remove_file(notes.join("php-7.4.33-ck1.txt")).unwrap();

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(
                notes.join("php-8.5.12-ck1.txt"),
                notes.join("php-7.4.33-ck1.txt"),
            )
            .unwrap();
            let result = build(&releases, None, &with_notes, &release());
            assert!(
                matches!(&result, Err(Error::Invalid(message)) if message.contains("not a regular file")),
                "{result:?}"
            );
        }

        let missing = temp.0.join("no-notes");
        let result = build(
            &releases,
            None,
            &PayloadSpec {
                notes: Some(&missing),
                ..spec(PREFIX)
            },
            &release(),
        );
        assert!(matches!(result, Err(Error::Io { .. })), "{result:?}");
    }

    #[test]
    fn payload_build_refuses_wrong_archive_suffixes_and_shared_descriptor_stems() {
        let tag = "php-8.5.12-ck1";
        let windows = "php-8.5.12-ck1-windows-x86_64";
        refuses(
            "a ZIP and tar.gz with the same descriptor stem",
            "share descriptor",
            |releases| {
                fs::write(releases.join(tag).join(format!("{windows}.tar.gz")), b"x").unwrap()
            },
        );
        refuses(
            "a Windows archive renamed to tar.gz (also in SHA256SUMS)",
            "not \"php-8.5.12-ck1-windows-x86_64.tar.gz\"",
            |releases| {
                let folder = releases.join(tag);
                let zip = format!("{windows}.zip");
                let tar_gz = format!("{windows}.tar.gz");
                fs::rename(folder.join(&zip), folder.join(&tar_gz)).unwrap();
                let sums = folder.join(SUMS);
                let text = fs::read_to_string(&sums).unwrap();
                fs::write(&sums, text.replace(&zip, &tar_gz)).unwrap();
            },
        );
    }

    #[test]
    fn descriptors_require_the_platforms_release_format_and_name() {
        let linux = descriptor("8.5.12-ck1", Os::Linux, Arch::X86_64);
        let windows = descriptor("8.5.12-ck1", Os::Windows, Arch::X86_64);
        for invalid in [
            Descriptor {
                format: ArchiveFormat::Zip,
                ..linux
            },
            Descriptor {
                format: ArchiveFormat::TarGz,
                ..windows.clone()
            },
            descriptor("8.5.12-ck1", Os::Windows, Arch::Aarch64),
            Descriptor {
                file: windows.file.replace(".zip", ".tar.gz"),
                ..windows
            },
        ] {
            assert!(Descriptor::parse(&to_pretty_json(&invalid).unwrap()).is_err());
        }
    }

    const APP_DEB: &[u8] = b"ck-dev 0.3.0 for linux x86_64";
    const APP_NOTE: &str = "Updates from inside the app.";

    /// Writes the app's release folder `<root>/v0.3.0` as `gh release
    /// download` leaves it, the deb and `SHA256SUMS`, and returns it.
    pub(crate) fn write_app_release(root: &Path) -> PathBuf {
        write_app_version(root, "0.3.0", APP_DEB)
    }

    /// [`write_app_release`] for release `version` with the deb `deb`.
    pub(crate) fn write_app_version(root: &Path, version: &str, deb: &[u8]) -> PathBuf {
        let folder = root.join(format!("v{version}"));
        fs::create_dir_all(&folder).unwrap();
        let file = format!("ck-dev_{version}_amd64.deb");
        fs::write(folder.join(&file), deb).unwrap();
        let sums = format!("{}  {file}\n", Sha256Digest::of(deb));
        fs::write(folder.join(SUMS), sums).unwrap();
        folder
    }

    /// `<root>/notes`, holding the app release's notes file.
    pub(crate) fn app_notes(root: &Path) -> PathBuf {
        let notes = root.join("notes");
        fs::create_dir_all(&notes).unwrap();
        fs::write(notes.join("ck-dev-0.3.0.txt"), format!("{APP_NOTE}\n")).unwrap();
        notes
    }

    #[test]
    fn the_app_release_becomes_the_last_entry_and_reads_back_canonically() {
        let temp = TempDir::new();
        let releases = good_releases(&temp.0);
        let app = write_app_release(&temp.0.join("app"));
        let notes = app_notes(&temp.0);
        let with_notes = PayloadSpec {
            notes: Some(&notes),
            ..spec(PREFIX)
        };
        let payload = build(&releases, Some(&app), &with_notes, &release()).unwrap();
        assert_eq!(
            payload.app,
            Some(App {
                version: "0.3.0".to_owned(),
                notes: APP_NOTE.to_owned(),
                artifacts: vec![AppArtifact {
                    os: Os::Linux,
                    arch: Arch::X86_64,
                    url: format!("{PREFIX}v0.3.0/ck-dev_0.3.0_amd64.deb"),
                    sha256: Sha256Digest::of(APP_DEB),
                    size: APP_DEB.len() as u64,
                    kind: "deb".to_owned(),
                }],
            })
        );
        check_urls(&payload, PREFIX, &release()).unwrap();

        let path = temp.0.join("payload-v1.json");
        write(&payload, &path).unwrap();
        let (bytes, read_back) = read(&path).unwrap();
        assert_eq!(read_back, payload);

        // Without `--app` there is no entry and no `app` key; with it, the
        // runtimes keep those bytes and the entry follows them.
        let plain =
            to_pretty_json(&build(&releases, None, &with_notes, &release()).unwrap()).unwrap();
        assert!(
            !String::from_utf8(plain.clone())
                .unwrap()
                .contains("\"app\"")
        );
        let runtimes = plain.len() - "\n}\n".len();
        assert_eq!(bytes[..runtimes], plain[..runtimes]);

        // A later build with the same `--app` carries the entry unchanged.
        let later = PayloadSpec {
            sequence: 4,
            ..with_notes
        };
        let carried = build(&releases, Some(&app), &later, &release()).unwrap();
        assert_eq!(carried.app, payload.app);
    }

    #[test]
    fn the_app_release_needs_its_notes_its_own_folder_and_matching_files() {
        let deb = "ck-dev_0.3.0_amd64.deb";
        app_refuses(
            "a flipped byte in the deb",
            "but SHA256SUMS says",
            |app, _| flip_first_byte(&app.join(deb)),
        );
        app_refuses(
            "a stray file",
            "the only files of the app's release",
            |app, _| fs::write(app.join("notes.txt"), b"x").unwrap(),
        );
        app_refuses("no SHA256SUMS", "is missing", |app, _| {
            fs::remove_file(app.join(SUMS)).unwrap()
        });
        app_refuses(
            "a SHA256SUMS of another file",
            "lists a file that is not",
            |app, _| {
                let sums = format!("{}  ck-dev_0.2.0_amd64.deb\n", Sha256Digest::of(APP_DEB));
                fs::write(app.join(SUMS), sums).unwrap();
            },
        );
        app_refuses("no notes file", "needs its notes", |_, notes| {
            fs::remove_file(notes.join("ck-dev-0.3.0.txt")).unwrap()
        });
        app_refuses("a bad notes file", "ck-dev-0.3.0.txt", |_, notes| {
            fs::write(notes.join("ck-dev-0.3.0.txt"), "One.\r\nTwo.\n").unwrap()
        });

        let temp = TempDir::new();
        let releases = good_releases(&temp.0);
        let app = write_app_release(&temp.0.join("app"));
        let notes = app_notes(&temp.0);
        let with_notes = PayloadSpec {
            notes: Some(&notes),
            ..spec(PREFIX)
        };
        let expect = |result: Result<Payload>, reason: &str, case: &str| {
            assert!(
                matches!(&result, Err(Error::Invalid(message)) if message.contains(reason)),
                "{case}: {result:?}"
            );
        };
        expect(
            build(&releases, Some(&app), &spec(PREFIX), &release()),
            "needs its notes",
            "no `--notes`",
        );
        let untagged = temp.0.join("app").join("0.3.0");
        fs::rename(&app, &untagged).unwrap();
        expect(
            build(&releases, Some(&untagged), &with_notes, &release()),
            "named by its tag",
            "a folder not named v<X.Y.Z>",
        );
        write_app_release(&releases);
        expect(
            build(&releases, None, &with_notes, &release()),
            "`--app`",
            "the app's release inside `--releases`",
        );
    }

    #[test]
    fn check_urls_allows_only_a_deb_on_the_apps_own_release() {
        let temp = TempDir::new();
        let releases = good_releases(&temp.0);
        let app = write_app_release(&temp.0.join("app"));
        let notes = app_notes(&temp.0);
        let with_notes = PayloadSpec {
            notes: Some(&notes),
            ..spec(PREFIX)
        };
        let payload = build(&releases, Some(&app), &with_notes, &release()).unwrap();
        check_urls(&payload, PREFIX, &release()).unwrap();
        assert!(
            check_urls(
                &payload,
                "https://github.com/other/repo/releases/download/",
                &release()
            )
            .is_err()
        );

        let changed = |change: &dyn Fn(&mut App)| {
            let mut payload = payload.clone();
            change(payload.app.as_mut().unwrap());
            payload
        };
        let cases: [(&str, Payload); 6] = [
            (
                "another repository",
                changed(&|app| {
                    app.artifacts[0].url = "https://github.com/someone/else/releases/download/\
                                            v0.3.0/ck-dev_0.3.0_amd64.deb"
                        .to_owned()
                }),
            ),
            (
                "a runtime's release",
                changed(&|app| {
                    app.artifacts[0].url = format!("{PREFIX}php-8.5.12-ck1/ck-dev_0.3.0_amd64.deb")
                }),
            ),
            (
                "another app release",
                changed(&|app| {
                    app.artifacts[0].url = format!("{PREFIX}v0.2.0/ck-dev_0.3.0_amd64.deb")
                }),
            ),
            (
                "another package kind",
                changed(&|app| app.artifacts[0].kind = "msi".to_owned()),
            ),
            (
                "a platform the app is not released for",
                changed(&|app| app.artifacts[0].os = Os::Macos),
            ),
            ("no package", changed(&|app| app.artifacts.clear())),
        ];
        for (case, payload) in cases {
            let result = check_urls(&payload, PREFIX, &release());
            assert!(result.is_err(), "{case}: {result:?}");
        }
    }

    pub(crate) const LINUX_8_5_13: &[u8] = b"php 8.5.13 for linux x86_64";

    /// A new release folder `<root>/new-<version>/php-<version>` for Linux
    /// only, and the `--releases` folder that holds it.
    pub(crate) fn new_release(root: &Path, version: &str) -> PathBuf {
        let releases = root.join(format!("new-{version}"));
        write_release(
            &releases,
            version,
            &[(Os::Linux, Arch::X86_64, LINUX_8_5_13)],
        );
        releases
    }

    /// The base of [`good_releases`] at sequence 3, with the note
    /// "Fixes." on 8.5.12-ck1 and, with `app`, the app entry 0.3.0.
    pub(crate) fn good_base(root: &Path, app: bool) -> Base {
        let releases = good_releases(root);
        let notes = app_notes(root);
        fs::write(notes.join("php-8.5.12-ck1.txt"), "Fixes.\n").unwrap();
        let app = app.then(|| write_app_release(&root.join("app")));
        let spec = PayloadSpec {
            notes: Some(&notes),
            ..spec(PREFIX)
        };
        Base {
            sequence: 3,
            payload: build(&releases, app.as_deref(), &spec, &release()).unwrap(),
        }
    }

    fn next_spec(notes: &Path) -> PayloadSpec<'_> {
        PayloadSpec {
            sequence: 4,
            notes: Some(notes),
            ..spec(PREFIX)
        }
    }

    fn change<'a>(
        releases: Option<&'a Path>,
        drop: &'a [String],
        app: AppChange<'a>,
    ) -> Change<'a> {
        Change {
            releases,
            drop,
            app,
        }
    }

    fn expect_refusal(result: Result<Payload>, reason: &str, case: &str) {
        assert!(
            matches!(&result, Err(Error::Invalid(message)) if message.contains(reason)),
            "{case}: {result:?}"
        );
    }

    #[test]
    fn an_incremental_payload_carries_the_base_as_signed_and_adds_only_new_releases() {
        let temp = TempDir::new();
        let base = good_base(&temp.0, false);
        let notes = temp.0.join("notes");
        // A note fixed after signing reaches a carried entry only through a
        // full build.
        fs::write(notes.join("php-8.5.12-ck1.txt"), "Fixed later.\n").unwrap();
        fs::write(notes.join("php-8.5.13-ck1.txt"), "Newer.\n").unwrap();
        let new = new_release(&temp.0, "8.5.13-ck1");

        let payload = build_on(
            &base,
            &change(Some(new.as_path()), &[], AppChange::Keep),
            &next_spec(&notes),
            &release(),
        )
        .unwrap();
        assert_eq!(payload.sequence, 4);
        let listed: Vec<(&str, Option<&str>)> = payload
            .runtimes
            .iter()
            .map(|runtime| (runtime.version.as_str(), runtime.notes.as_deref()))
            .collect();
        assert_eq!(
            listed,
            [
                ("7.4.33-ck1", None),
                ("8.5.12-ck1", Some("Fixes.")),
                ("8.5.13-ck1", Some("Newer.")),
            ]
        );
        for carried in &base.payload.runtimes {
            assert!(payload.runtimes.contains(carried), "{}", carried.version);
        }
        assert_eq!(payload.app, None);
        let path = temp.0.join("payload-v1.json");
        write(&payload, &path).unwrap();
        assert_eq!(read(&path).unwrap().1, payload);

        let wrong = PayloadSpec {
            sequence: 5,
            ..next_spec(&notes)
        };
        expect_refusal(
            build_on(
                &base,
                &change(Some(new.as_path()), &[], AppChange::Keep),
                &wrong,
                &release(),
            ),
            "the payload's sequence 5 is not the base catalog's 3 + 1",
            "a sequence other than the base's + 1",
        );

        // A release the base lists is never measured again, whatever its
        // case, and even when it is dropped in the same build.
        let listed = good_releases(&temp.0.join("again"));
        let cased = new_release(&temp.0, "8.5.12-CK1");
        let drop_7_4 = ["php-7.4.33-ck1".to_owned()];
        for (case, releases, drop) in [
            ("a base release", &listed, &[][..]),
            ("a base release in another case", &cased, &[][..]),
            ("a dropped base release", &listed, &drop_7_4[..]),
        ] {
            expect_refusal(
                build_on(
                    &base,
                    &change(Some(releases.as_path()), drop, AppChange::Keep),
                    &next_spec(&notes),
                    &release(),
                ),
                "is in the base catalog (sequence 3) already: a carried entry is never rebuilt",
                case,
            );
        }
    }

    #[test]
    fn an_incremental_payload_drops_releases_and_changes_the_app_entry() {
        let temp = TempDir::new();
        let base = good_base(&temp.0, true);
        let notes = temp.0.join("notes");
        let spec = next_spec(&notes);
        let versions = |payload: &Payload| -> Vec<String> {
            payload
                .runtimes
                .iter()
                .map(|runtime| runtime.version.as_str().to_owned())
                .collect()
        };

        let drop_7_4 = ["php-7.4.33-ck1".to_owned()];
        let dropped = build_on(
            &base,
            &change(None, &drop_7_4, AppChange::Keep),
            &spec,
            &release(),
        )
        .unwrap();
        assert_eq!(versions(&dropped), ["8.5.12-ck1"]);
        assert_eq!(dropped.app, base.payload.app);

        let no_app = build_on(
            &base,
            &change(None, &[], AppChange::Drop),
            &spec,
            &release(),
        )
        .unwrap();
        assert_eq!(
            (&no_app.runtimes, &no_app.app),
            (&base.payload.runtimes, &None)
        );

        // The app-only case: a newer app release and nothing else.
        fs::write(notes.join("ck-dev-1.0.0.txt"), "Reads dated builds.\n").unwrap();
        let v1 = write_app_version(&temp.0.join("app"), "1.0.0", b"ck-dev 1.0.0");
        let updated = build_on(
            &base,
            &change(None, &[], AppChange::New(&v1)),
            &spec,
            &release(),
        )
        .unwrap();
        assert_eq!(updated.runtimes, base.payload.runtimes);
        assert_eq!(
            updated.app.as_ref().map(|app| app.version.as_str()),
            Some("1.0.0")
        );

        let v0_3 = temp.0.join("app").join("v0.3.0");
        let unknown = ["php-9.9.9-ck1".to_owned()];
        let twice = ["php-7.4.33-ck1".to_owned(), "php-7.4.33-ck1".to_owned()];
        let both = ["php-7.4.33-ck1".to_owned(), "php-8.5.12-ck1".to_owned()];
        let plain_base = Base {
            sequence: 3,
            payload: Payload {
                app: None,
                ..base.payload.clone()
            },
        };
        let dated = new_release(&temp.0, "8.5.13-20261227-01");
        let cases = [
            (
                "an unknown release",
                &base,
                change(None, &unknown, AppChange::Keep),
                "`--drop php-9.9.9-ck1`: the base catalog (sequence 3) lists no such release",
            ),
            (
                "a release dropped twice",
                &base,
                change(None, &twice, AppChange::Keep),
                "`--drop php-7.4.33-ck1` is named twice",
            ),
            (
                "every release dropped",
                &base,
                change(None, &both, AppChange::Keep),
                "the payload would list no runtime",
            ),
            (
                "no app entry to drop",
                &plain_base,
                change(None, &[], AppChange::Drop),
                "`--drop-app`: the base catalog has no app entry",
            ),
            (
                "the same app release again",
                &base,
                change(None, &[], AppChange::New(&v0_3)),
                "the app release 0.3.0 is not newer than the base catalog's 0.3.0",
            ),
            (
                "the first dated build beside app 0.3.0",
                &base,
                change(Some(dated.as_path()), &[], AppChange::Keep),
                "would be the first dated build in the catalog",
            ),
        ];
        for (case, base, change, reason) in cases {
            expect_refusal(build_on(base, &change, &spec, &release()), reason, case);
        }

        // Beside the app update that reads it, the first dated build passes.
        let opener = build_on(
            &base,
            &change(Some(dated.as_path()), &[], AppChange::New(&v1)),
            &spec,
            &release(),
        )
        .unwrap();
        assert!(versions(&opener).contains(&"8.5.13-20261227-01".to_owned()));
    }

    /// Builds from [`good_releases`] and [`write_app_release`] with the
    /// notes of [`app_notes`], after `change(app, notes)`, and expects a
    /// refusal whose message holds `reason`.
    fn app_refuses(case: &str, reason: &str, change: impl Fn(&Path, &Path)) {
        let temp = TempDir::new();
        let releases = good_releases(&temp.0);
        let app = write_app_release(&temp.0.join("app"));
        let notes = app_notes(&temp.0);
        change(&app, &notes);
        let with_notes = PayloadSpec {
            notes: Some(&notes),
            ..spec(PREFIX)
        };
        let result = build(&releases, Some(&app), &with_notes, &release());
        assert!(
            matches!(&result, Err(Error::Invalid(message)) if message.contains(reason)),
            "{case}: {result:?}"
        );
    }

    /// Builds from [`good_releases`] after `change`, and expects a refusal
    /// whose message holds `reason`.
    fn refuses(case: &str, reason: &str, change: impl Fn(&Path)) {
        let temp = TempDir::new();
        let releases = good_releases(&temp.0);
        change(&releases);
        let result = build(&releases, None, &spec(PREFIX), &release());
        assert!(
            matches!(&result, Err(Error::Invalid(message)) if message.contains(reason)),
            "{case}: {result:?}"
        );
    }
}
