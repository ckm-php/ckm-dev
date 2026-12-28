//! Checks a payload against the downloaded release files before it is
//! signed: every artifact must match a real file, byte for byte.

use std::fs;
use std::path::Path;

use ck_core::app_update::DEB;
use ck_core::catalog::schema::{App, Platform, Runtime, Sha256Digest};

use crate::base::Base;
use crate::payload::{self, measure};
use crate::{Error, Result, app_file_name, app_tag, asset_file_name, check_archive_format};

/// The files and the base a payload is checked against.
#[derive(Debug, Clone, Copy)]
pub struct Files<'a> {
    /// One folder per release tag, as `payload build` reads them. Required
    /// without a base.
    pub releases: Option<&'a Path>,
    /// The app's release folder that `payload build --app` read.
    pub app: Option<&'a Path>,
    /// The verified catalog an incremental payload was built on.
    pub base: Option<&'a Base>,
}

/// How many artifacts matched a file, and how many were carried unchanged
/// from the base (app packages included in both).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Report {
    pub matched: usize,
    pub carried: usize,
}

/// Checks every artifact in the payload file `payload` (read with
/// [`payload::read`]) against `<releases>/<name>-<version>/<file>`, the
/// layout `payload build` reads: the file must exist and have the artifact's
/// size and SHA256.
///
/// `<file>` is the last segment of the artifact's URL, which must be the
/// archive name `payload build` gives it ([`asset_file_name`]) for the
/// artifact's platform and format. A URL can never point the check outside
/// its release folder.
///
/// The `app` entry is checked the same way against `files.app`, the app's
/// release folder that `payload build --app` read, which must be named by
/// the entry's tag `v<X.Y.Z>`: each package must be the deb
/// [`app_file_name`] names, of kind `deb`, with the entry's size and SHA256.
/// A payload with an entry needs `files.app`, and `files.app` needs a
/// payload with an entry, so an entry is never signed unchecked or dropped
/// unnoticed.
///
/// With `files.base`, the payload's sequence must be the base's + 1. A
/// runtime equal in every field to a base runtime is carried and needs no
/// file; one with a base runtime's name and version (ignoring case) but any
/// other difference is refused. Every other runtime needs its release files
/// under `files.releases`. An app entry equal to the base's is carried, and
/// `files.app` must then be absent.
pub fn verify(payload: &Path, files: &Files<'_>) -> Result<Report> {
    let (_, payload) = payload::read(payload)?;
    let mut report = Report {
        matched: 0,
        carried: 0,
    };
    match files.base {
        Some(base) => {
            if base.sequence.checked_add(1) != Some(payload.sequence) {
                return Err(Error::Invalid(format!(
                    "the payload's sequence {} is not the base catalog's {} + 1",
                    payload.sequence, base.sequence
                )));
            }
        }
        None if files.releases.is_none() => {
            return Err(Error::Invalid(
                "pass the release folders with --releases (only a payload built on a base \
                 catalog can do without)"
                    .to_owned(),
            ));
        }
        None => {}
    }

    let base_app = files.base.and_then(|base| base.payload.app.as_ref());
    match (&payload.app, base_app) {
        (Some(entry), Some(carried)) if entry == carried => {
            if let Some(dir) = files.app {
                return Err(Error::Invalid(format!(
                    "{} was passed with --app, but the payload's app entry is the base \
                     catalog's",
                    dir.display()
                )));
            }
            report.carried += entry.artifacts.len();
        }
        (Some(entry), _) => match files.app {
            Some(dir) => report.matched += verify_app(entry, dir)?,
            None => {
                return Err(Error::Invalid(format!(
                    "the payload has the app entry {}: pass its release folder with `--app`",
                    entry.version
                )));
            }
        },
        (None, _) => {
            if let Some(dir) = files.app {
                return Err(Error::Invalid(format!(
                    "{} was passed with `--app`, but the payload has no app entry",
                    dir.display()
                )));
            }
        }
    }

    for runtime in &payload.runtimes {
        if let Some(base) = files.base
            && let Some(listed) = base.payload.runtimes.iter().find(|listed| {
                listed.name == runtime.name
                    && listed
                        .version
                        .as_str()
                        .eq_ignore_ascii_case(runtime.version.as_str())
            })
        {
            if listed != runtime {
                return Err(Error::Invalid(format!(
                    "{} {} differs from the base catalog's entry (licence, notes or an \
                     artifact); a carried entry is byte-identical, and only a full build \
                     changes one",
                    runtime.name, runtime.version
                )));
            }
            report.carried += runtime.artifacts.len();
            continue;
        }
        let Some(releases) = files.releases else {
            return Err(Error::Invalid(format!(
                "{} {} is not in the base catalog: pass its release folder with --releases",
                runtime.name, runtime.version
            )));
        };
        report.matched += verify_runtime(runtime, releases)?;
    }
    Ok(report)
}

/// A runtime's artifacts against `<releases>/<name>-<version>/<file>`;
/// returns how many matched.
fn verify_runtime(runtime: &Runtime, releases: &Path) -> Result<usize> {
    let folder = releases.join(format!("{}-{}", runtime.name, runtime.version));
    for artifact in &runtime.artifacts {
        let platform = Platform {
            os: artifact.os,
            arch: artifact.arch,
        };
        let what = format!("{} {} for {platform}", runtime.name, runtime.version);
        check_archive_format(platform, artifact.format)
            .map_err(|reason| Error::Invalid(format!("{what}: {reason}")))?;
        let file = asset_file_name(&runtime.name, &runtime.version, platform);
        if artifact.url.rsplit('/').next() != Some(file.as_str()) {
            return Err(Error::Invalid(format!(
                "{what}: the URL {:?} does not end in /{file}",
                artifact.url
            )));
        }
        check_file(&folder.join(&file), artifact.size, artifact.sha256, &what)?;
    }
    Ok(runtime.artifacts.len())
}

/// The app entry's packages against the release folder `dir`.
fn verify_app(app: &App, dir: &Path) -> Result<usize> {
    let tag = app_tag(&app.version);
    if dir.file_name().and_then(|name| name.to_str()) != Some(tag.as_str()) {
        return Err(Error::Invalid(format!(
            "{}: the release folder of the app entry {} must be named {tag}",
            dir.display(),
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
                "{what}: the kind {:?} is not {DEB:?}",
                artifact.kind
            )));
        }
        let Some(file) = app_file_name(&app.version, platform) else {
            return Err(Error::Invalid(format!(
                "{what}: the app is not released for {platform}"
            )));
        };
        if artifact.url.rsplit('/').next() != Some(file.as_str()) {
            return Err(Error::Invalid(format!(
                "{what}: the URL {:?} does not end in /{file}",
                artifact.url
            )));
        }
        check_file(&dir.join(&file), artifact.size, artifact.sha256, &what)?;
    }
    Ok(app.artifacts.len())
}

/// `path` must be a regular file (not a link) of `size` bytes and SHA256
/// `sha256`.
fn check_file(path: &Path, size: u64, sha256: Sha256Digest, what: &str) -> Result<()> {
    let metadata = fs::symlink_metadata(path).map_err(|e| Error::io("read", path, e))?;
    if !metadata.is_file() {
        return Err(Error::Invalid(format!(
            "{} is not a regular file (folders and links are refused)",
            path.display()
        )));
    }
    let (measured, measured_size) = measure(path)?;
    if measured_size != size || measured != sha256 {
        return Err(Error::Invalid(format!(
            "{what}: {} has {measured_size} bytes and SHA256 {measured}, but the payload says \
             {size} bytes and SHA256 {sha256}",
            path.display()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::payload::tests::{
        PREFIX, app_notes, flip_first_byte, good_base, good_releases, new_release, release, spec,
        write_app_release,
    };
    use crate::payload::{AppChange, Change, PayloadSpec};
    use crate::test_support::TempDir;

    /// Today's files: release folders and the app's folder, no base.
    fn full<'a>(releases: &'a Path, app: Option<&'a Path>) -> Files<'a> {
        Files {
            releases: Some(releases),
            app,
            base: None,
        }
    }

    fn refused(result: Result<Report>, reason: &str, case: &str) {
        assert!(
            matches!(&result, Err(Error::Invalid(message)) if message.contains(reason)),
            "{case}: {result:?}"
        );
    }

    // T3
    #[test]
    fn every_artifact_must_match_its_release_file_byte_for_byte() {
        let temp = TempDir::new();
        let releases = good_releases(&temp.0);
        let built = payload::build(&releases, None, &spec(PREFIX), &release()).unwrap();
        let path = temp.0.join("payload-v1.json");
        payload::write(&built, &path).unwrap();
        assert_eq!(
            verify(&path, &full(&releases, None)).unwrap(),
            Report {
                matched: 4,
                carried: 0
            }
        );

        let archive = releases
            .join("php-8.5.12-ck1")
            .join("php-8.5.12-ck1-macos-aarch64.tar.gz");
        flip_first_byte(&archive);
        refused(
            verify(&path, &full(&releases, None)),
            "but the payload says",
            "a flipped byte",
        );

        fs::remove_file(&archive).unwrap();
        let result = verify(&path, &full(&releases, None));
        assert!(matches!(result, Err(Error::Io { .. })), "{result:?}");

        let none = Files {
            releases: None,
            app: None,
            base: None,
        };
        refused(
            verify(&path, &none),
            "--releases",
            "no release folders and no base",
        );
    }

    #[test]
    fn the_app_entry_must_match_its_deb_byte_for_byte_and_needs_its_folder() {
        let temp = TempDir::new();
        let releases = good_releases(&temp.0);
        let app = write_app_release(&temp.0.join("app"));
        let notes = app_notes(&temp.0);
        let with_notes = PayloadSpec {
            notes: Some(&notes),
            ..spec(PREFIX)
        };
        let built = payload::build(&releases, Some(&app), &with_notes, &release()).unwrap();
        let path = temp.0.join("payload-v1.json");
        payload::write(&built, &path).unwrap();
        assert_eq!(
            verify(&path, &full(&releases, Some(&app))).unwrap().matched,
            5
        );

        refused(
            verify(&path, &full(&releases, None)),
            "`--app`",
            "an entry without its folder",
        );
        let plain = temp.0.join("plain.json");
        payload::write(
            &payload::build(&releases, None, &with_notes, &release()).unwrap(),
            &plain,
        )
        .unwrap();
        refused(
            verify(&plain, &full(&releases, Some(&app))),
            "no app entry",
            "a folder without an entry",
        );

        flip_first_byte(&app.join("ck-dev_0.3.0_amd64.deb"));
        refused(
            verify(&path, &full(&releases, Some(&app))),
            "but the payload says",
            "a flipped byte in the deb",
        );
    }

    #[test]
    fn carried_entries_need_no_file_but_must_equal_the_base() {
        let temp = TempDir::new();
        let base = good_base(&temp.0, true);
        let notes = temp.0.join("notes");
        let new = new_release(&temp.0, "8.5.13-ck1");
        let spec = PayloadSpec {
            sequence: 4,
            notes: Some(&notes),
            ..spec(PREFIX)
        };
        let change = Change {
            releases: Some(new.as_path()),
            drop: &[],
            app: AppChange::Keep,
        };
        let built = payload::build_on(&base, &change, &spec, &release()).unwrap();
        let path = temp.0.join("payload-v1.json");
        payload::write(&built, &path).unwrap();
        let with_base = Files {
            releases: Some(new.as_path()),
            app: None,
            base: Some(&base),
        };
        // Four runtime artifacts and the app's deb carried, the new one
        // measured; `new` holds only the new release's files.
        assert_eq!(
            verify(&path, &with_base).unwrap(),
            Report {
                matched: 1,
                carried: 5
            }
        );

        refused(
            verify(
                &path,
                &Files {
                    releases: None,
                    ..with_base
                },
            ),
            "php 8.5.13-ck1 is not in the base catalog: pass its release folder with --releases",
            "a new entry without --releases",
        );
        let app = temp.0.join("app").join("v0.3.0");
        refused(
            verify(
                &path,
                &Files {
                    app: Some(app.as_path()),
                    ..with_base
                },
            ),
            "was passed with --app, but the payload's app entry is the base catalog's",
            "--app beside a carried app entry",
        );
        let older = Base {
            sequence: 2,
            payload: base.payload.clone(),
        };
        refused(
            verify(
                &path,
                &Files {
                    base: Some(&older),
                    ..with_base
                },
            ),
            "the payload's sequence 4 is not the base catalog's 2 + 1",
            "a base two sequences back",
        );

        // A carried entry with another hash, signed or not, is refused.
        let mut changed = built.clone();
        let carried = changed
            .runtimes
            .iter_mut()
            .find(|runtime| runtime.version.as_str() == "7.4.33-ck1")
            .unwrap();
        carried.artifacts[0].sha256 = Sha256Digest::of(b"another archive");
        payload::write(&changed, &path).unwrap();
        refused(
            verify(&path, &with_base),
            "php 7.4.33-ck1 differs from the base catalog's entry (licence, notes or an artifact)",
            "a changed hash",
        );
    }
}
