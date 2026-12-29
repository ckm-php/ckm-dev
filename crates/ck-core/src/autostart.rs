//! Start at login (Linux): the user's own XDG autostart entry,
//! [`Paths::autostart_file`], which runs the app with [`BACKGROUND_ARG`].
//!
//! - **Ours only:** the entry carries the [`MARKER_KEY`] key, and only a
//!   file with it is ever rewritten or removed.
//! - **Enabled** is false when the file is missing, not ours, or the
//!   desktop turned it off (`Hidden=true` or
//!   `X-GNOME-Autostart-enabled=false`).
//! - **Writes** are atomic and never through a link: a link at the entry
//!   or as the `autostart` folder is refused. A debug build in the
//!   standard profile refuses to write or remove, so a development build
//!   never registers itself or removes the installed app's entry.
//! - **macOS and Windows** are not supported yet (D26) and answer so.

use std::path::Path;

use crate::error::Result;
use crate::paths::Paths;

/// The argument a login launch carries: the window starts hidden.
pub const BACKGROUND_ARG: &str = "--background";

/// The key that marks the entry as CK Dev's own.
pub const MARKER_KEY: &str = "X-CK-Dev";

/// Whether the entry exists, is ours and is not turned off. Anything odd
/// at the path (a link, a foreign or oversized file) reads as off, never
/// as an error, so the Settings page always loads.
pub fn is_enabled(paths: &Paths) -> Result<bool> {
    imp::is_enabled(paths)
}

/// Writes the entry so that `program` (the app's own executable) starts at
/// login with [`BACKGROUND_ARG`]. A foreign file or a link at the path is
/// refused and left as it is.
pub fn enable(paths: &Paths, program: &Path) -> Result<()> {
    imp::enable(paths, program)
}

/// Removes the entry when it is ours; a missing or foreign entry is left
/// alone and is not an error. Returns whether a file was removed.
pub fn disable(paths: &Paths) -> Result<bool> {
    imp::disable(paths)
}

#[cfg(target_os = "linux")]
mod imp {
    use std::fs;
    use std::io::{self, Read};
    use std::path::Path;

    use super::{BACKGROUND_ARG, MARKER_KEY};
    use crate::branding::DISPLAY_NAME;
    use crate::error::{Error, Result};
    use crate::layout;
    use crate::paths::{BuildKind, Paths, Profile};

    /// An entry larger than this is not one we wrote.
    const MAX_ENTRY_BYTES: u64 = 64 * 1024;

    /// The icon name the package installs (`hicolor/<size>/apps/`).
    const ICON: &str = "ck-desktop";

    pub(super) fn is_enabled(paths: &Paths) -> Result<bool> {
        let file = paths.autostart_file()?;
        Ok(match inspect(&file)? {
            Found::Ours(entry) => entry.enabled(),
            Found::Missing | Found::Foreign => false,
        })
    }

    pub(super) fn enable(paths: &Paths, program: &Path) -> Result<()> {
        may_change(BuildKind::current(), paths.profile)?;
        let text = entry_text(program)?;
        let file = paths.autostart_file()?;
        if let Found::Foreign = inspect(&file)? {
            return Err(Error::Internal(format!(
                "{} exists and is not CK Dev's; it is left as it is",
                file.display()
            )));
        }
        let folder = file
            .parent()
            .ok_or_else(|| Error::Internal(format!("{} has no folder", file.display())))?;
        ensure_real_folder(folder)?;
        layout::write_atomic(&file, text.as_bytes())
    }

    pub(super) fn disable(paths: &Paths) -> Result<bool> {
        may_change(BuildKind::current(), paths.profile)?;
        let file = paths.autostart_file()?;
        match inspect(&file)? {
            Found::Ours(_) => match fs::remove_file(&file) {
                Ok(()) => Ok(true),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
                Err(e) => Err(Error::io("remove", file, e)),
            },
            Found::Missing | Found::Foreign => Ok(false),
        }
    }

    /// A debug build in the standard profile never writes or removes the
    /// real entry; a test profile (`CK_DEV_HOME`) and a release build may.
    pub(super) fn may_change(build: BuildKind, profile: Profile) -> Result<()> {
        if build == BuildKind::Debug && profile == Profile::Standard {
            return Err(Error::Internal(
                "a development build does not change start at login; \
                 use a test profile (CK_DEV_HOME) or the installed app"
                    .to_owned(),
            ));
        }
        Ok(())
    }

    /// What is at the entry's path.
    #[derive(Debug)]
    pub(super) enum Found {
        Missing,
        /// A link, a folder, an oversized or unreadable-as-text file, or an
        /// entry without our key.
        Foreign,
        Ours(Entry),
    }

    /// The keys of our entry that decide whether it runs.
    #[derive(Debug, Default, PartialEq, Eq)]
    pub(super) struct Entry {
        ours: bool,
        hidden: bool,
        gnome_disabled: bool,
    }

    impl Entry {
        pub(super) fn enabled(&self) -> bool {
            self.ours && !self.hidden && !self.gnome_disabled
        }
    }

    /// Reads the entry without following a link at its path.
    pub(super) fn inspect(file: &Path) -> Result<Found> {
        let opened = match ck_sys::unix::open_no_follow(file) {
            Ok(opened) => opened,
            Err(e) => {
                // `O_NOFOLLOW` fails on a link (dangling or not); a link is
                // never ours, so it is foreign rather than an error.
                return match fs::symlink_metadata(file) {
                    Ok(meta) if meta.file_type().is_symlink() => Ok(Found::Foreign),
                    Err(_) if e.kind() == io::ErrorKind::NotFound => Ok(Found::Missing),
                    _ => Err(Error::io("open", file, e)),
                };
            }
        };
        let meta = opened
            .metadata()
            .map_err(|e| Error::io("inspect", file, e))?;
        if !meta.is_file() || meta.len() > MAX_ENTRY_BYTES {
            return Ok(Found::Foreign);
        }
        let mut bytes = Vec::new();
        opened
            .take(MAX_ENTRY_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| Error::io("read", file, e))?;
        if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_ENTRY_BYTES {
            return Ok(Found::Foreign);
        }
        let Ok(text) = String::from_utf8(bytes) else {
            return Ok(Found::Foreign);
        };
        let entry = parse(&text);
        Ok(if entry.ours {
            Found::Ours(entry)
        } else {
            Found::Foreign
        })
    }

    /// The keys that matter, read from the `[Desktop Entry]` group only.
    pub(super) fn parse(text: &str) -> Entry {
        let mut entry = Entry::default();
        let mut in_main_group = false;
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if line.starts_with('[') {
                in_main_group = line == "[Desktop Entry]";
                continue;
            }
            if !in_main_group {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            match (key.trim(), value.trim()) {
                (MARKER_KEY, _) => entry.ours = true,
                ("Hidden", value) => entry.hidden = value == "true",
                ("X-GNOME-Autostart-enabled", value) => entry.gnome_disabled = value == "false",
                _ => {}
            }
        }
        entry
    }

    /// The entry we write for `program`.
    pub(super) fn entry_text(program: &Path) -> Result<String> {
        let exec = exec_program(program)?;
        Ok(format!(
            "[Desktop Entry]\n\
             Type=Application\n\
             Version=1.0\n\
             Name={DISPLAY_NAME}\n\
             Comment=Starts {DISPLAY_NAME} in the tray at login\n\
             Exec={exec} {BACKGROUND_ARG}\n\
             Icon={ICON}\n\
             Terminal=false\n\
             X-GNOME-Autostart-enabled=true\n\
             {MARKER_KEY}=true\n"
        ))
    }

    /// `program` as the first `Exec` argument, always quoted. The Desktop
    /// Entry spec's quoting rule puts a backslash before `"`, `` ` ``, `$`
    /// and `\` inside the quotes; the string-value rule, applied to the
    /// file first, then needs every backslash doubled; and a literal `%`
    /// is `%%`. A path that is relative, not UTF-8 or holds a control
    /// character (a newline would add a key to a login-time launcher) is
    /// refused.
    pub(super) fn exec_program(program: &Path) -> Result<String> {
        let refuse = |reason: &str| {
            Err(Error::Internal(format!(
                "the program path {} {reason}, so it cannot start at login",
                program.display()
            )))
        };
        if !program.is_absolute() {
            return refuse("is not absolute");
        }
        let Some(text) = program.to_str() else {
            return refuse("is not UTF-8");
        };
        if text.chars().any(char::is_control) {
            return refuse("holds a control character");
        }
        let mut quoted = String::with_capacity(text.len() + 2);
        for c in text.chars() {
            if matches!(c, '"' | '`' | '$' | '\\') {
                quoted.push('\\');
            }
            quoted.push(c);
        }
        let mut exec = String::with_capacity(quoted.len() + 4);
        exec.push('"');
        for c in quoted.chars() {
            match c {
                '\\' => exec.push_str("\\\\"),
                '%' => exec.push_str("%%"),
                c => exec.push(c),
            }
        }
        exec.push('"');
        Ok(exec)
    }

    /// Creates the `autostart` folder when missing (with its parents) and
    /// refuses a link or a file in its place.
    fn ensure_real_folder(folder: &Path) -> Result<()> {
        match fs::symlink_metadata(folder) {
            Ok(meta) if meta.is_dir() => return Ok(()),
            Ok(meta) => {
                let what = if meta.file_type().is_symlink() {
                    "a symbolic link"
                } else {
                    "not a folder"
                };
                return Err(Error::Internal(format!(
                    "{} is {what}; start at login is not written through it",
                    folder.display()
                )));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(Error::io("inspect", folder, e)),
        }
        fs::create_dir_all(folder).map_err(|e| Error::io("create", folder, e))?;
        match fs::symlink_metadata(folder) {
            Ok(meta) if meta.is_dir() => Ok(()),
            Ok(_) => Err(Error::Internal(format!(
                "{} is not a folder",
                folder.display()
            ))),
            Err(e) => Err(Error::io("inspect", folder, e)),
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use std::path::Path;

    use crate::error::{Error, Result};
    use crate::paths::Paths;

    pub(super) fn is_enabled(paths: &Paths) -> Result<bool> {
        let _ = paths;
        Err(linux_only())
    }

    pub(super) fn enable(paths: &Paths, program: &Path) -> Result<()> {
        let _ = (paths, program);
        Err(linux_only())
    }

    pub(super) fn disable(paths: &Paths) -> Result<bool> {
        let _ = paths;
        Err(linux_only())
    }

    fn linux_only() -> Error {
        Error::Internal("start at login is not supported on this OS yet (D26)".to_owned())
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};

    use super::imp::{Found, entry_text, exec_program, inspect, may_change, parse};
    use super::*;
    use crate::error::Error;
    use crate::paths::{BuildKind, Profile};
    use crate::test_support::TempDir;

    fn isolated(root: &TempDir) -> Paths {
        Paths {
            home: root.path().to_path_buf(),
            data: root.path().join("data"),
            profile: Profile::Isolated,
        }
    }

    fn entry_path(paths: &Paths) -> PathBuf {
        let file = paths.autostart_file().unwrap();
        // The test profile's entry, never the real `~/.config`.
        assert!(file.starts_with(&paths.home), "{}", file.display());
        file
    }

    #[test]
    fn the_entry_runs_the_quoted_program_in_the_background_and_carries_our_key() {
        let text = entry_text(Path::new("/usr/bin/ck-desktop")).unwrap();
        assert!(text.starts_with("[Desktop Entry]\n"), "{text}");
        assert!(
            text.contains("\nExec=\"/usr/bin/ck-desktop\" --background\n"),
            "{text}"
        );
        assert!(text.contains("\nX-CK-Dev=true\n"), "{text}");
        assert!(text.contains("\nType=Application\n"), "{text}");
        assert!(parse(&text).enabled());

        // Spaces stay inside the quotes; `"`, `` ` ``, `$` and `\` get the
        // quoting backslash, every backslash is doubled for the string
        // level, and `%` is `%%`.
        assert_eq!(
            exec_program(Path::new("/opt/my apps/ck")).unwrap(),
            r#""/opt/my apps/ck""#
        );
        assert_eq!(
            exec_program(Path::new(r#"/opt/a"b`c$d\e%f"#)).unwrap(),
            r#""/opt/a\\"b\\`c\\$d\\\\e%%f""#
        );

        // A newline would add keys to a login-time launcher; a relative path
        // depends on the session's folder.
        for bad in ["/opt/ck\nHidden=true", "/opt/ck\tx", "ck-desktop"] {
            assert!(
                exec_program(Path::new(bad)).is_err(),
                "{bad:?} was accepted"
            );
        }
    }

    #[test]
    fn enabled_is_false_for_a_missing_foreign_or_turned_off_entry() {
        let root = TempDir::new("autostart-enabled");
        let paths = isolated(&root);
        let file = entry_path(&paths);
        assert!(!is_enabled(&paths).unwrap(), "missing");

        enable(&paths, Path::new("/usr/bin/ck-desktop")).unwrap();
        assert!(is_enabled(&paths).unwrap(), "written by us");

        let ours = fs::read_to_string(&file).unwrap();
        for turned_off in [
            ours.replace(
                "X-GNOME-Autostart-enabled=true",
                "X-GNOME-Autostart-enabled=false",
            ),
            format!("{ours}Hidden=true\n"),
        ] {
            fs::write(&file, turned_off).unwrap();
            assert!(!is_enabled(&paths).unwrap(), "turned off by the desktop");
        }

        // Our key in another group does not make a foreign entry ours.
        let foreign = "[Desktop Entry]\nType=Application\nExec=other\n[Extra]\nX-CK-Dev=true\n";
        fs::write(&file, foreign).unwrap();
        assert!(!is_enabled(&paths).unwrap(), "foreign");
        assert!(matches!(inspect(&file).unwrap(), Found::Foreign));

        // An enable after the desktop turned ours off writes it back on.
        fs::write(&file, format!("{ours}Hidden=true\n")).unwrap();
        enable(&paths, Path::new("/usr/bin/ck-desktop")).unwrap();
        assert!(is_enabled(&paths).unwrap());

        assert!(disable(&paths).unwrap(), "ours is removed");
        assert!(!file.exists());
        assert!(!disable(&paths).unwrap(), "missing is not an error");
    }

    #[test]
    fn a_foreign_file_is_never_rewritten_or_removed() {
        let root = TempDir::new("autostart-foreign");
        let paths = isolated(&root);
        let file = entry_path(&paths);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let foreign = "[Desktop Entry]\nType=Application\nExec=/usr/bin/other\n";
        fs::write(&file, foreign).unwrap();

        assert!(enable(&paths, Path::new("/usr/bin/ck-desktop")).is_err());
        assert!(!disable(&paths).unwrap());
        assert_eq!(fs::read_to_string(&file).unwrap(), foreign);
    }

    #[test]
    fn a_link_at_the_entry_or_as_the_folder_is_refused() {
        let root = TempDir::new("autostart-link");
        let paths = isolated(&root);
        let file = entry_path(&paths);
        let folder = file.parent().unwrap().to_path_buf();
        fs::create_dir_all(&folder).unwrap();

        // A link to a file that holds our key is still not ours to rewrite.
        let target = root.path().join("target.desktop");
        let ours = entry_text(Path::new("/usr/bin/ck-desktop")).unwrap();
        fs::write(&target, &ours).unwrap();
        symlink(&target, &file).unwrap();
        assert!(!is_enabled(&paths).unwrap());
        assert!(enable(&paths, Path::new("/opt/elsewhere")).is_err());
        assert!(!disable(&paths).unwrap());
        assert!(
            fs::symlink_metadata(&file)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_to_string(&target).unwrap(), ours);

        // A dangling link is refused too, not taken as missing.
        fs::remove_file(&file).unwrap();
        symlink(root.path().join("nowhere"), &file).unwrap();
        assert!(enable(&paths, Path::new("/usr/bin/ck-desktop")).is_err());
        assert!(!root.path().join("nowhere").exists());

        // A linked `autostart` folder is refused.
        fs::remove_file(&file).unwrap();
        fs::remove_dir(&folder).unwrap();
        let elsewhere = root.path().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        symlink(&elsewhere, &folder).unwrap();
        assert!(enable(&paths, Path::new("/usr/bin/ck-desktop")).is_err());
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
    }

    #[test]
    fn a_debug_build_in_the_standard_profile_refuses_to_change_the_entry() {
        assert!(matches!(
            may_change(BuildKind::Debug, Profile::Standard),
            Err(Error::Internal(_))
        ));
        assert!(may_change(BuildKind::Debug, Profile::Isolated).is_ok());
        assert!(may_change(BuildKind::Release, Profile::Standard).is_ok());
    }
}
