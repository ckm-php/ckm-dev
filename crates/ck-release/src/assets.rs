//! Checks a payload against the downloaded release files before it is
//! signed: every artifact must match a real file, byte for byte.

use std::fs;
use std::path::Path;

use ck_core::app_update::DEB;
use ck_core::catalog::schema::{App, Platform, Sha256Digest};

use crate::payload::{self, measure};
use crate::{Error, Result, app_file_name, app_tag, asset_file_name, check_archive_format};

/// Checks every artifact in the payload file `payload` (read with
/// [`payload::read`]) against `<releases>/<name>-<version>/<file>`, the
/// layout `payload build` reads: the file must exist and have the artifact's
/// size and SHA256. Returns how many artifacts matched.
///
/// `<file>` is the last segment of the artifact's URL, which must be the
/// archive name `payload build` gives it ([`asset_file_name`]) for the
/// artifact's platform and format. A URL can never point the check outside
/// its release folder.
///
/// The `app` entry is checked the same way against `app`, the app's release
/// folder that `payload build --app` read, which must be named by the
/// entry's tag `v<X.Y.Z>`: each package must be the deb [`app_file_name`]
/// names, of kind `deb`, with the entry's size and SHA256. A payload with an
/// entry needs `app`, and `app` needs a payload with an entry, so an entry is
/// never signed unchecked or dropped unnoticed.
pub fn verify(payload: &Path, releases: &Path, app: Option<&Path>) -> Result<usize> {
    let (_, payload) = payload::read(payload)?;
    let mut count = match (&payload.app, app) {
        (Some(entry), Some(dir)) => verify_app(entry, dir)?,
        (Some(entry), None) => {
            return Err(Error::Invalid(format!(
                "the payload has the app entry {}: pass its release folder with `--app`",
                entry.version
            )));
        }
        (None, Some(dir)) => {
            return Err(Error::Invalid(format!(
                "{} was passed with `--app`, but the payload has no app entry",
                dir.display()
            )));
        }
        (None, None) => 0,
    };
    for runtime in &payload.runtimes {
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
            count += 1;
        }
    }
    Ok(count)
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
    use crate::payload::PayloadSpec;
    use crate::payload::tests::{
        PREFIX, app_notes, flip_first_byte, good_releases, release, spec, write_app_release,
    };
    use crate::test_support::TempDir;

    // T3
    #[test]
    fn every_artifact_must_match_its_release_file_byte_for_byte() {
        let temp = TempDir::new();
        let releases = good_releases(&temp.0);
        let built = payload::build(&releases, None, &spec(PREFIX), &release()).unwrap();
        let path = temp.0.join("payload-v1.json");
        payload::write(&built, &path).unwrap();
        assert_eq!(verify(&path, &releases, None).unwrap(), 4);

        let archive = releases
            .join("php-8.5.12-ck1")
            .join("php-8.5.12-ck1-macos-aarch64.tar.gz");
        flip_first_byte(&archive);
        let result = verify(&path, &releases, None);
        let reason = "but the payload says";
        assert!(
            matches!(&result, Err(Error::Invalid(message)) if message.contains(reason)),
            "{result:?}"
        );

        fs::remove_file(&archive).unwrap();
        let result = verify(&path, &releases, None);
        assert!(matches!(result, Err(Error::Io { .. })), "{result:?}");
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
        assert_eq!(verify(&path, &releases, Some(&app)).unwrap(), 5);

        let result = verify(&path, &releases, None);
        assert!(
            matches!(&result, Err(Error::Invalid(message)) if message.contains("`--app`")),
            "{result:?}"
        );
        let plain = temp.0.join("plain.json");
        payload::write(
            &payload::build(&releases, None, &with_notes, &release()).unwrap(),
            &plain,
        )
        .unwrap();
        let result = verify(&plain, &releases, Some(&app));
        assert!(
            matches!(&result, Err(Error::Invalid(message)) if message.contains("no app entry")),
            "{result:?}"
        );

        flip_first_byte(&app.join("ck-dev_0.3.0_amd64.deb"));
        let result = verify(&path, &releases, Some(&app));
        assert!(
            matches!(&result, Err(Error::Invalid(message)) if message.contains("but the payload says")),
            "{result:?}"
        );
    }
}
