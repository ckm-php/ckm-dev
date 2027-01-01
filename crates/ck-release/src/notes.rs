//! Release notes files: `catalog/notes/<name>-<version>.txt`, `ck-dev-<X.Y.Z>.txt` for the app.
//!
//! UTF-8 ending in exactly one LF; the rest must pass the app's `check_notes`. Any other file
//! in the folder is refused, so a typo cannot silently drop a note.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use ck_core::catalog::schema::{self, RuntimeName, RuntimeVersion, parse_app_version};

use crate::{APP_PACKAGE, Error, Result, lock, payload};

const DIR_NAME: &str = "notes";

const README: &str = "README.md";

const SUFFIX: &str = ".txt";

const MAX_FILE_BYTES: u64 = schema::MAX_NOTES_BYTES as u64 + 1;

/// `catalog/notes` in this repository; `--notes` overrides it.
pub fn default_dir() -> PathBuf {
    lock::default_lock_path().with_file_name(DIR_NAME)
}

/// `<name>-<version>.txt`.
pub fn file_name(name: &RuntimeName, version: &RuntimeVersion) -> String {
    format!("{name}-{version}{SUFFIX}")
}

/// `ck-dev-<version>.txt`: an app release's notes file.
pub fn app_file_name(version: &str) -> String {
    format!("{APP_PACKAGE}-{version}{SUFFIX}")
}

/// Required, unlike a runtime's.
pub fn read_app(dir: &Path, version: &str) -> Result<String> {
    let name = app_file_name(version);
    let Some((_, path, _)) = list(dir)?.into_iter().find(|(entry, ..)| *entry == name) else {
        return Err(Error::Invalid(format!(
            "{} is missing: the app release {version} needs its notes",
            dir.join(&name).display()
        )));
    };
    read_file(&path)
}

/// Matched by exact file name; others are ignored.
pub fn read_for(
    dir: &Path,
    wanted: &BTreeSet<(RuntimeName, RuntimeVersion)>,
) -> Result<BTreeMap<(RuntimeName, RuntimeVersion), String>> {
    let entries: BTreeMap<String, PathBuf> = list(dir)?
        .into_iter()
        .map(|(name, path, _)| (name, path))
        .collect();
    let mut notes = BTreeMap::new();
    for key in wanted {
        let (name, version) = key;
        if let Some(path) = entries.get(&file_name(name, version)) {
            notes.insert(key.clone(), read_file(path)?);
        }
    }
    Ok(notes)
}

/// A `ck-dev-` name is always the app's, so a misspelt version is refused.
pub fn check_dir(dir: &Path) -> Result<usize> {
    let mut count = 0;
    for (name, path, metadata) in list(dir)? {
        if name == README && metadata.is_file() {
            continue;
        }
        let Some(stem) = name.strip_suffix(SUFFIX) else {
            return Err(Error::Invalid(format!(
                "{} is not a notes file `<name>-<version>{SUFFIX}` or {README}",
                path.display()
            )));
        };
        if let Some(version) = app_version(stem) {
            if parse_app_version(version).is_none() {
                return Err(Error::Invalid(format!(
                    "{}: an app notes file is `{}`, with the version as three plain numbers",
                    path.display(),
                    app_file_name("<X.Y.Z>")
                )));
            }
        } else if !is_runtime_tag(stem) {
            return Err(Error::Invalid(format!(
                "{}: the name is not `<name>-<version>{SUFFIX}` with a valid runtime name \
                 and version",
                path.display()
            )));
        }
        read_file(&path)?;
        count += 1;
    }
    Ok(count)
}

fn app_version(stem: &str) -> Option<&str> {
    stem.strip_prefix(APP_PACKAGE)?.strip_prefix('-')
}

/// Names and versions may hold `-`, so every split is tried.
fn is_runtime_tag(stem: &str) -> bool {
    stem.match_indices('-').any(|(at, _)| {
        RuntimeName::new(&stem[..at]).is_ok() && RuntimeVersion::new(&stem[at + 1..]).is_ok()
    })
}

/// Errors never echo the text.
fn read_file(path: &Path) -> Result<String> {
    let invalid = |reason: String| Error::Invalid(format!("{}: {reason}", path.display()));
    let metadata = std::fs::symlink_metadata(path).map_err(|e| Error::io("read", path, e))?;
    if !metadata.is_file() {
        return Err(invalid(
            "it is not a regular file (folders and links are refused)".to_owned(),
        ));
    }
    let file = File::open(path).map_err(|e| Error::io("open", path, e))?;
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| Error::io("read", path, e))?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(invalid(format!("it is larger than {MAX_FILE_BYTES} bytes")));
    }
    let text = String::from_utf8(bytes).map_err(|_| invalid("it is not UTF-8".to_owned()))?;
    let Some(note) = text.strip_suffix('\n') else {
        return Err(invalid("it must end in a line feed".to_owned()));
    };
    schema::check_notes(note).map_err(|error| invalid(error.to_string()))?;
    Ok(note.to_owned())
}

fn list(dir: &Path) -> Result<Vec<(String, PathBuf, std::fs::Metadata)>> {
    let metadata = std::fs::symlink_metadata(dir).map_err(|e| Error::io("read", dir, e))?;
    if !metadata.is_dir() {
        return Err(Error::Invalid(format!(
            "{} is not a folder (a link to one is refused)",
            dir.display()
        )));
    }
    payload::entries(dir)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::test_support::TempDir;

    fn key(name: &str, version: &str) -> (RuntimeName, RuntimeVersion) {
        (
            RuntimeName::new(name).unwrap(),
            RuntimeVersion::new(version).unwrap(),
        )
    }

    #[test]
    fn notes_check_accepts_valid_files_and_the_readme_only() {
        let temp = TempDir::new();
        let dir = &temp.0;
        fs::write(dir.join(README), "# Notes\n").unwrap();
        fs::write(
            dir.join("php-8.5.13-ck1.txt"),
            "Security fixes.\nCurl 8.18.\n",
        )
        .unwrap();
        fs::write(dir.join("php-fpm-8.5.13-ck2.txt"), "Rebuilt.\n").unwrap();
        assert_eq!(check_dir(dir).unwrap(), 2);
        assert_eq!(
            read_for(dir, &BTreeSet::from([key("php", "8.5.13-ck1")])).unwrap(),
            BTreeMap::from([(
                key("php", "8.5.13-ck1"),
                "Security fixes.\nCurl 8.18.".to_owned()
            )])
        );

        let cases: [(&str, &str, &[u8]); 10] = [
            ("another extension", "php-8.5.13-ck1.md", b"Fixes.\n"),
            ("no version", "php.txt", b"Fixes.\n"),
            ("an upper-case name", "PHP-8.5.13-ck1.txt", b"Fixes.\n"),
            ("an empty version", "php-.txt", b"Fixes.\n"),
            ("an empty note", "php-8.5.14-ck1.txt", b"\n"),
            ("no final line feed", "php-8.5.14-ck1.txt", b"Fixes."),
            ("CRLF line ends", "php-8.5.14-ck1.txt", b"One.\r\nTwo.\n"),
            ("a control character", "php-8.5.14-ck1.txt", b"Bell \x07.\n"),
            ("not UTF-8", "php-8.5.14-ck1.txt", b"\xff\xfe\n"),
            (
                "nine lines",
                "php-8.5.14-ck1.txt",
                b"1\n2\n3\n4\n5\n6\n7\n8\n9\n",
            ),
        ];
        for (case, name, body) in cases {
            let temp = TempDir::new();
            fs::write(temp.0.join(name), body).unwrap();
            let result = check_dir(&temp.0);
            assert!(
                matches!(&result, Err(Error::Invalid(message)) if message.contains(name)),
                "{case}: {result:?}"
            );
        }

        let oversized = TempDir::new();
        let long = "a".repeat(usize::try_from(MAX_FILE_BYTES).unwrap() + 1);
        fs::write(oversized.0.join("php-8.5.14-ck1.txt"), long).unwrap();
        let error = check_dir(&oversized.0).unwrap_err().to_string();
        assert!(error.contains("larger than"), "{error}");

        let folder = TempDir::new();
        fs::create_dir(folder.0.join("php-8.5.14-ck1.txt")).unwrap();
        let error = check_dir(&folder.0).unwrap_err().to_string();
        assert!(error.contains("not a regular file"), "{error}");
    }

    #[test]
    fn an_app_release_needs_its_notes_file_and_the_name_holds_its_exact_version() {
        let temp = TempDir::new();
        let dir = &temp.0;
        fs::write(
            dir.join("ck-dev-0.3.0.txt"),
            "Updates from inside the app.\n",
        )
        .unwrap();
        fs::write(dir.join("php-8.5.13-ck1.txt"), "Fixes.\n").unwrap();
        assert_eq!(check_dir(dir).unwrap(), 2);
        assert_eq!(
            read_app(dir, "0.3.0").unwrap(),
            "Updates from inside the app."
        );
        let error = read_app(dir, "0.3.1").unwrap_err().to_string();
        assert!(error.contains("ck-dev-0.3.1.txt is missing"), "{error}");

        // `ck-dev` prefixed names are the app's.
        for name in [
            "ck-dev-0.3.txt",
            "ck-dev-v0.3.0.txt",
            "ck-dev-0.3.0-ck1.txt",
        ] {
            let temp = TempDir::new();
            fs::write(temp.0.join(name), "Fixes.\n").unwrap();
            let result = check_dir(&temp.0);
            assert!(
                matches!(&result, Err(Error::Invalid(message)) if message.contains("app notes file")),
                "{name}: {result:?}"
            );
        }

        let bad = TempDir::new();
        fs::write(bad.0.join("ck-dev-0.3.0.txt"), "One.\r\nTwo.\n").unwrap();
        assert!(read_app(&bad.0, "0.3.0").is_err());
    }
}
