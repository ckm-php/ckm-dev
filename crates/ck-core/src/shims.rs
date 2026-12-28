//! `php` and `composer` without typing `ck` (Linux): two small POSIX `sh`
//! files that run `ck exec php` and `ck composer`.
//!
//! - **Where:** the opt-in folder [`status`]`.dir`, `<home>/.local/bin`
//!   (written by [`enable`], removed by [`disable`]), and the session
//!   folder `<data>/shims` that `ck site shell` puts first on PATH
//!   ([`session_dir`]). Profiles and PATH are never edited.
//! - **Ours only:** a shim starts with `#!/bin/sh` and a marker line. Only a
//!   regular file whose first two lines are exactly these is rewritten or
//!   removed; anything else at the path (another file, a link, a folder) is
//!   left byte for byte and reported as [`ShimState::Foreign`], and the
//!   other tool is still written. The rest of the file is not compared, so
//!   shims from older versions are still recognised; a script of the
//!   user's that kept those two lines is rewritten by `ck shims on` and
//!   removed by `off`, as the marker line itself says. Just before a
//!   rewrite or removal the file must still be the one inspected (same
//!   device and inode). A linked `~/.local` or `~/.local/bin` is refused.
//! - **The `ck` it calls:** `/usr/bin/ck` in a release build; in a debug
//!   build the `ck` beside the running program, else refused. A debug build
//!   in the standard profile never writes or removes `~/.local/bin` (its
//!   [`remove_all`] still removes the session folder); a test
//!   profile (`CK_DEV_HOME`) uses `<CK_DEV_HOME>/.local/bin`.
//! - **When `ck` is gone** (the app was removed; `apt remove` cannot reach
//!   user homes), a shim runs the next `php` or `composer` on PATH that is
//!   not a shim of ours, or exits 127.
//! - **macOS and Windows** answer "not supported yet".

use std::path::PathBuf;

use serde::Serialize;

use crate::error::Result;
use crate::paths::Paths;

/// The tools a shim is written for, in the order they are reported.
pub const TOOLS: [&str; 2] = ["php", "composer"];

/// What is at a shim's path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ShimState {
    Missing,
    Ours,
    /// A file, link or folder that is not one of our shims.
    Foreign,
}

/// One tool's shim.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ToolShim {
    /// `"php"` or `"composer"`.
    pub tool: &'static str,
    pub state: ShimState,
}

/// The opt-in shims, as the Settings page and `ck shims status` show them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ShimStatus {
    /// `<home>/.local/bin`, without a trailing slash.
    pub dir: PathBuf,
    /// Whether this process's PATH lists `dir`.
    pub dir_on_path: bool,
    /// The first executable `php` on this process's PATH: the PATH entry
    /// joined with `php`, as found, not resolved through links.
    pub first_php: Option<PathBuf>,
    /// One entry per [`TOOLS`] item, in that order.
    pub tools: Vec<ToolShim>,
}

/// The opt-in shims' state. Odd entries read as [`ShimState::Foreign`],
/// never as an error.
pub fn status(paths: &Paths) -> Result<ShimStatus> {
    imp::status(paths)
}

/// Writes the missing shims and refreshes ours in `<home>/.local/bin`
/// (created when missing); a foreign entry is left as it is. Returns the
/// status afterwards.
pub fn enable(paths: &Paths) -> Result<ShimStatus> {
    imp::enable(paths)
}

/// Removes our shims from `<home>/.local/bin`; anything else stays.
/// Returns the status afterwards.
pub fn disable(paths: &Paths) -> Result<ShimStatus> {
    imp::disable(paths)
}

/// Writes or refreshes both shims in `<data>/shims` and returns that
/// folder, for a terminal that puts it first on PATH.
pub fn session_dir(paths: &Paths) -> Result<PathBuf> {
    imp::session_dir(paths)
}

/// `ck uninstall --all`: removes our shims from `<home>/.local/bin` (not in
/// a debug build's standard profile) and always the session folder.
/// Returns whether anything was removed.
pub fn remove_all(paths: &Paths) -> Result<bool> {
    imp::remove_all(paths)
}

#[cfg(target_os = "linux")]
mod imp {
    use std::ffi::OsStr;
    use std::fs::{self, DirBuilder, OpenOptions, Permissions};
    use std::io::{self, Read, Write};
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{ShimState, ShimStatus, TOOLS, ToolShim};
    use crate::branding::{COMMAND, DISPLAY_NAME};
    use crate::error::{Error, Result};
    use crate::layout;
    use crate::paths::{BuildKind, Paths, Profile};
    use crate::uninstall::PACKAGED_CK;

    /// A shim larger than this is not one we wrote.
    const MAX_SHIM_BYTES: u64 = 16 * 1024;

    /// Every shim is executable by everyone, like any program in a bin
    /// folder; it holds no secret.
    const SHIM_MODE: u32 = 0o755;

    /// The mode of a `~/.local` this module creates.
    const LOCAL_MODE: u32 = 0o700;

    /// The session folder's name under the data folder.
    const SESSION_DIR: &str = "shims";

    const SHEBANG: &str = "#!/bin/sh";

    /// The second line of every shim, and how a shim is told from any other
    /// file (here and in the scripts' own PATH walk). Only the first two
    /// lines are compared, so shims written by older versions stay ours;
    /// a user's script that kept these two lines from a shim is rewritten
    /// by `ck shims on` and removed by `off`, as the line itself says.
    pub(super) fn marker() -> String {
        format!("# {DISPLAY_NAME} shim ({COMMAND} shims off removes it)")
    }

    pub(super) fn bin_dir(home: &Path) -> PathBuf {
        home.join(".local").join("bin")
    }

    pub(super) fn status(paths: &Paths) -> Result<ShimStatus> {
        let dir = bin_dir(&paths.home);
        let path = std::env::var_os("PATH");
        Ok(ShimStatus {
            dir_on_path: dir_on_path(path.as_deref(), &dir),
            first_php: first_on_path(path.as_deref(), "php"),
            tools: tools_in(&dir)?,
            dir,
        })
    }

    pub(super) fn enable(paths: &Paths) -> Result<ShimStatus> {
        may_change(BuildKind::current(), paths.profile)?;
        let ck = ck_program(BuildKind::current())?;
        enable_in(&paths.home, &ck)?;
        status(paths)
    }

    pub(super) fn disable(paths: &Paths) -> Result<ShimStatus> {
        may_change(BuildKind::current(), paths.profile)?;
        disable_in(&paths.home)?;
        status(paths)
    }

    pub(super) fn session_dir(paths: &Paths) -> Result<PathBuf> {
        let ck = ck_program(BuildKind::current())?;
        layout::ensure(paths)?;
        let dir = paths.data.join(SESSION_DIR);
        layout::ensure_private_dir(&dir)?;
        write_session(&dir, &ck)?;
        Ok(dir)
    }

    pub(super) fn remove_all(paths: &Paths) -> Result<bool> {
        remove_all_in(
            BuildKind::current(),
            paths.profile,
            &paths.home,
            &paths.data,
        )
    }

    /// [`remove_all`] for the given build, profile and folders. A build
    /// that may not change `~/.local/bin` skips that step (nothing removed
    /// there) and still removes the session folder, its own.
    pub(super) fn remove_all_in(
        build: BuildKind,
        profile: Profile,
        home: &Path,
        data: &Path,
    ) -> Result<bool> {
        let removed = if may_change(build, profile).is_err() {
            Ok(false)
        } else {
            // `enable` never writes through a linked folder, so nothing
            // behind one is ours: it counts as nothing removed, not as a
            // failure.
            match disable_in(home) {
                Ok(removed) => Ok(removed > 0),
                Err(_) if linked_bin_dir(home) => Ok(false),
                Err(error) => Err(error),
            }
        };
        // The session folder goes even when the first step failed.
        let session = remove_session(&data.join(SESSION_DIR));
        let (removed, session) = (removed?, session?);
        Ok(removed || session)
    }

    /// Whether `~/.local` or `~/.local/bin` is a symbolic link.
    fn linked_bin_dir(home: &Path) -> bool {
        [home.join(".local"), bin_dir(home)]
            .iter()
            .any(|dir| fs::symlink_metadata(dir).is_ok_and(|meta| meta.file_type().is_symlink()))
    }

    /// A debug build in the standard profile never touches the real
    /// `~/.local/bin`; a test profile and a release build may.
    pub(super) fn may_change(build: BuildKind, profile: Profile) -> Result<()> {
        if build == BuildKind::Debug && profile == Profile::Standard {
            return Err(Error::Internal(
                "a development build does not change the php and composer commands; \
                 use a test profile (CK_DEV_HOME) or the installed app"
                    .to_owned(),
            ));
        }
        Ok(())
    }

    /// The `ck` a shim calls: the packaged one in a release build, the one
    /// built beside this program in a debug build.
    fn ck_program(build: BuildKind) -> Result<PathBuf> {
        match build {
            BuildKind::Release => Ok(PathBuf::from(PACKAGED_CK)),
            BuildKind::Debug => {
                let exe = std::env::current_exe()
                    .map_err(|e| Error::os("find the running program", e))?;
                let ck = exe.with_file_name(COMMAND);
                if ck.is_file() {
                    Ok(ck)
                } else {
                    Err(Error::Internal(format!(
                        "a development build needs {} built first (cargo build -p ck-cli)",
                        ck.display()
                    )))
                }
            }
        }
    }

    /// Each tool's state in `dir`.
    pub(super) fn tools_in(dir: &Path) -> Result<Vec<ToolShim>> {
        TOOLS
            .iter()
            .map(|&tool| {
                Ok(ToolShim {
                    tool,
                    state: inspect(&dir.join(tool))?,
                })
            })
            .collect()
    }

    /// Writes the missing shims and refreshes ours under `home`; returns
    /// each tool's state afterwards.
    pub(super) fn enable_in(home: &Path, ck: &Path) -> Result<Vec<ToolShim>> {
        let dir = ensure_bin_dir(home)?;
        for tool in TOOLS {
            let file = dir.join(tool);
            let text = script(tool, ck, &dir)?;
            match find(&file)? {
                Found::Foreign => {}
                Found::Missing => write_new(&file, &text)?,
                Found::Ours(id) => {
                    if fs::read(&file).ok().as_deref() != Some(text.as_bytes())
                        && still_same(&file, id)
                    {
                        replace(&file, &text)?;
                    }
                }
            }
        }
        tools_in(&dir)
    }

    /// Removes our shims under `home`; returns how many were removed. A
    /// missing folder holds none.
    pub(super) fn disable_in(home: &Path) -> Result<usize> {
        let Some(dir) = existing_bin_dir(home)? else {
            return Ok(0);
        };
        let mut removed = 0;
        for tool in TOOLS {
            let file = dir.join(tool);
            if let Found::Ours(id) = find(&file)?
                && still_same(&file, id)
            {
                match fs::remove_file(&file) {
                    Ok(()) => removed += 1,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(Error::io("remove", file, e)),
                }
            }
        }
        Ok(removed)
    }

    /// Writes both shims into the session folder, replacing whatever is
    /// there: the folder is CK Dev's own private one.
    pub(super) fn write_session(dir: &Path, ck: &Path) -> Result<()> {
        for tool in TOOLS {
            replace(&dir.join(tool), &script(tool, ck, dir)?)?;
        }
        Ok(())
    }

    /// Removes the session folder when it is a real folder; a link is
    /// removed as a link, never followed.
    fn remove_session(dir: &Path) -> Result<bool> {
        match fs::symlink_metadata(dir) {
            Ok(meta) if meta.is_dir() => fs::remove_dir_all(dir)
                .map(|()| true)
                .map_err(|e| Error::io("remove", dir, e)),
            Ok(_) => fs::remove_file(dir)
                .map(|()| true)
                .map_err(|e| Error::io("remove", dir, e)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(Error::io("inspect", dir, e)),
        }
    }

    /// Whether `PATH` lists `dir`: the same path (a trailing slash does not
    /// count) or the same folder through a link.
    pub(super) fn dir_on_path(path: Option<&OsStr>, dir: &Path) -> bool {
        let Some(path) = path else {
            return false;
        };
        let canonical = fs::canonicalize(dir).ok();
        std::env::split_paths(path)
            .filter(|entry| entry.is_absolute())
            .any(|entry| {
                entry == dir
                    || canonical.as_ref().is_some_and(|canonical| {
                        fs::canonicalize(&entry).ok().as_ref() == Some(canonical)
                    })
            })
    }

    /// The first executable `tool` on `PATH`, as the PATH entry joined with
    /// `tool`. Relative and empty entries are skipped, as the shims skip
    /// them.
    pub(super) fn first_on_path(path: Option<&OsStr>, tool: &str) -> Option<PathBuf> {
        std::env::split_paths(path?)
            .filter(|entry| entry.is_absolute())
            .map(|entry| entry.join(tool))
            .find(|candidate| {
                fs::metadata(candidate).is_ok_and(|meta| meta.is_file() && meta.mode() & 0o111 != 0)
            })
    }

    /// What is at `file`, without following a link there. A file counts as
    /// ours when its first two lines are ours (see [`marker`]).
    pub(super) fn inspect(file: &Path) -> Result<ShimState> {
        Ok(match find(file)? {
            Found::Missing => ShimState::Missing,
            Found::Ours(_) => ShimState::Ours,
            Found::Foreign => ShimState::Foreign,
        })
    }

    /// A file's device and inode.
    pub(super) type FileId = (u64, u64);

    /// [`inspect`]'s answer, with the identity of the file judged ours.
    pub(super) enum Found {
        Missing,
        Ours(FileId),
        Foreign,
    }

    /// Whether `file` is still the regular file `id` names, read just
    /// before it is replaced or removed. This narrows the window after
    /// [`find`]; without an exchanging rename it cannot close it.
    pub(super) fn still_same(file: &Path, id: FileId) -> bool {
        fs::symlink_metadata(file)
            .is_ok_and(|meta| meta.is_file() && (meta.dev(), meta.ino()) == id)
    }

    pub(super) fn find(file: &Path) -> Result<Found> {
        let opened = match ck_sys::unix::open_no_follow(file) {
            Ok(opened) => opened,
            // A link (`O_NOFOLLOW` fails on it) or a file we cannot read is
            // never one we wrote.
            Err(e) => {
                return match fs::symlink_metadata(file) {
                    Ok(_) => Ok(Found::Foreign),
                    // A file where the folder should be holds no shim.
                    Err(_)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                        ) =>
                    {
                        Ok(Found::Missing)
                    }
                    Err(_) => Err(Error::io("open", file, e)),
                };
            }
        };
        let meta = opened
            .metadata()
            .map_err(|e| Error::io("inspect", file, e))?;
        if !meta.is_file() || meta.len() > MAX_SHIM_BYTES {
            return Ok(Found::Foreign);
        }
        let mut bytes = Vec::new();
        opened
            .take(MAX_SHIM_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| Error::io("read", file, e))?;
        let mut lines = bytes.split(|&byte| byte == b'\n');
        let ours =
            lines.next() == Some(SHEBANG.as_bytes()) && lines.next() == Some(marker().as_bytes());
        Ok(if ours {
            Found::Ours((meta.dev(), meta.ino()))
        } else {
            Found::Foreign
        })
    }

    /// The shim for `tool`, calling `ck`, written into `own_dir`.
    ///
    /// With `ck` present it hands over and never falls through, so "no PHP
    /// line installed" stays an error. Without it, the PATH walk skips
    /// relative entries, its own folder and any file carrying the marker,
    /// so two shim folders on PATH cannot call each other.
    pub(super) fn script(tool: &str, ck: &Path, own_dir: &Path) -> Result<String> {
        let command = match tool {
            "php" => "exec php",
            "composer" => "composer",
            other => {
                return Err(Error::Internal(format!("no shim is written for {other}")));
            }
        };
        let ck = sh_quote(ck)?;
        let own_dir = sh_quote(own_dir)?;
        let marker = marker();
        Ok(format!(
            "{SHEBANG}\n\
             {marker}\n\
             # Runs {tool} through {DISPLAY_NAME}; without it, the next {tool} on PATH.\n\
             ck={ck}\n\
             if [ -x \"$ck\" ]; then\n\
             \texec \"$ck\" {command} -- \"$@\"\n\
             fi\n\
             marker='{marker}'\n\
             self={own_dir}\n\
             set -f\n\
             IFS=:\n\
             for dir in $PATH; do\n\
             \tcase $dir in /*) ;; *) continue ;; esac\n\
             \t[ \"$dir\" = \"$self\" ] && continue\n\
             \tcandidate=$dir/{tool}\n\
             \t{{ [ -f \"$candidate\" ] && [ -x \"$candidate\" ]; }} || continue\n\
             \tline2=\n\
             \t{{ IFS= read -r line1 && IFS= read -r line2; }} 2>/dev/null <\"$candidate\"\n\
             \t[ \"$line2\" = \"$marker\" ] && continue\n\
             \texec \"$candidate\" \"$@\"\n\
             done\n\
             printf '%s\\n' '{tool}: {DISPLAY_NAME} is not installed and no other {tool} is on PATH' >&2\n\
             exit 127\n"
        ))
    }

    /// `path` in single quotes for `sh`. A path that is not UTF-8 or holds
    /// a control character is refused.
    pub(super) fn sh_quote(path: &Path) -> Result<String> {
        let Some(text) = path.to_str() else {
            return Err(Error::Internal(format!(
                "{} is not UTF-8, so no shim is written for it",
                path.display()
            )));
        };
        if !path.is_absolute() || text.chars().any(char::is_control) {
            return Err(Error::Internal(format!(
                "{} is not a plain absolute path, so no shim is written for it",
                path.display()
            )));
        }
        Ok(format!("'{}'", text.replace('\'', r"'\''")))
    }

    /// `<home>/.local/bin`, creating `.local` (0700) and `bin` (0755) when
    /// missing; an existing folder keeps its mode. A link or a file in
    /// either place is refused.
    fn ensure_bin_dir(home: &Path) -> Result<PathBuf> {
        if !fs::metadata(home).is_ok_and(|meta| meta.is_dir()) {
            return Err(Error::Internal(format!(
                "the home folder {} does not exist",
                home.display()
            )));
        }
        let local = home.join(".local");
        let bin = bin_dir(home);
        // `.local` also holds other programs' private data.
        for (dir, mode) in [(&local, LOCAL_MODE), (&bin, SHIM_MODE)] {
            if !real_dir(dir)? {
                match DirBuilder::new().mode(mode).create(dir) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(Error::io("create", dir, e)),
                }
                if !real_dir(dir)? {
                    return Err(Error::Internal(format!(
                        "{} is not a folder",
                        dir.display()
                    )));
                }
            }
        }
        Ok(bin)
    }

    /// `<home>/.local/bin` when it exists; a link or a file in either
    /// place is refused.
    fn existing_bin_dir(home: &Path) -> Result<Option<PathBuf>> {
        let bin = bin_dir(home);
        for dir in [&home.join(".local"), &bin] {
            if !real_dir(dir)? {
                return Ok(None);
            }
        }
        Ok(Some(bin))
    }

    /// `Ok(true)` for a real folder, `Ok(false)` when nothing is there, and
    /// an error for a link or anything else.
    fn real_dir(dir: &Path) -> Result<bool> {
        match fs::symlink_metadata(dir) {
            Ok(meta) if meta.is_dir() => Ok(true),
            Ok(meta) => {
                let what = if meta.file_type().is_symlink() {
                    "a symbolic link"
                } else {
                    "not a folder"
                };
                Err(Error::Internal(format!(
                    "{} is {what}; the php and composer commands are not written through it",
                    dir.display()
                )))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(Error::io("inspect", dir, e)),
        }
    }

    /// Creates `file` only if nothing is there: a full temporary file is
    /// hard-linked into place, which fails rather than replace something
    /// that appeared in the meantime.
    fn write_new(file: &Path, text: &str) -> Result<()> {
        let temp = write_temp(file, text)?;
        let result = match fs::hard_link(&temp, file) {
            Ok(()) => Ok(()),
            // Something appeared since the inspection: it is left alone.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            // A folder without hard links: write in place, which also never
            // replaces anything.
            Err(_) => match create_new_file(file, text) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
                Err(e) => Err(Error::io("create", file, e)),
            },
        };
        let _ = fs::remove_file(&temp);
        result
    }

    /// Replaces `file` atomically; a link at the path is replaced as a
    /// link, never followed.
    fn replace(file: &Path, text: &str) -> Result<()> {
        let temp = write_temp(file, text)?;
        let result = fs::rename(&temp, file).map_err(|e| Error::io("replace", file, e));
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result
    }

    /// A new executable file beside `file` holding `text`, flushed.
    fn write_temp(file: &Path, text: &str) -> Result<PathBuf> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = file
            .file_name()
            .ok_or_else(|| Error::Internal(format!("{} has no file name", file.display())))?;
        let mut temp_name = std::ffi::OsString::from(".");
        temp_name.push(name);
        temp_name.push(format!(
            ".{}.{}.tmp",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let temp = file.with_file_name(temp_name);
        create_new_file(&temp, text).map_err(|e| Error::io("create", &temp, e))?;
        Ok(temp)
    }

    /// Creates `file` (never replacing anything) as an executable holding
    /// `text`, flushed. A file this call created and could not finish is
    /// removed; one that was already there is untouched.
    fn create_new_file(file: &Path, text: &str) -> io::Result<()> {
        let mut opened = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(SHIM_MODE)
            .open(file)?;
        // The umask may have taken bits off `mode`.
        let written = opened
            .set_permissions(Permissions::from_mode(SHIM_MODE))
            .and_then(|()| opened.write_all(text.as_bytes()))
            .and_then(|()| opened.sync_all());
        if written.is_err() {
            let _ = fs::remove_file(file);
        }
        written
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use std::path::PathBuf;

    use super::ShimStatus;
    use crate::error::{Error, Result};
    use crate::paths::Paths;

    pub(super) fn status(paths: &Paths) -> Result<ShimStatus> {
        let _ = paths;
        Err(not_supported())
    }

    pub(super) fn enable(paths: &Paths) -> Result<ShimStatus> {
        let _ = paths;
        Err(not_supported())
    }

    pub(super) fn disable(paths: &Paths) -> Result<ShimStatus> {
        let _ = paths;
        Err(not_supported())
    }

    pub(super) fn session_dir(paths: &Paths) -> Result<PathBuf> {
        let _ = paths;
        Err(not_supported())
    }

    pub(super) fn remove_all(paths: &Paths) -> Result<bool> {
        let _ = paths;
        Err(not_supported())
    }

    fn not_supported() -> Error {
        Error::Internal(
            "the php and composer commands without ck are not supported on this OS yet".to_owned(),
        )
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::ffi::OsStr;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::Path;
    use std::process::{Command, Output};

    use super::imp::{
        Found, bin_dir, dir_on_path, disable_in, enable_in, find, first_on_path, inspect,
        may_change, remove_all_in, script, still_same, tools_in, write_session,
    };
    use super::*;
    use crate::paths::{BuildKind, Profile};
    use crate::test_support::{TempDir, spawn_guard};

    const CK: &str = "/usr/bin/ck";

    fn states(tools: &[ToolShim]) -> Vec<(&'static str, ShimState)> {
        tools.iter().map(|shim| (shim.tool, shim.state)).collect()
    }

    fn executable(path: &Path, text: &str) {
        fs::write(path, text).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Writes both, refreshes ours, leaves a foreign file and a link byte
    /// for byte while the other tool is still written, removes only ours,
    /// and refuses a linked `~/.local` or `~/.local/bin`.
    #[test]
    fn shims_are_written_and_removed_only_when_ours() {
        let root = TempDir::new("shims-write");
        let home = root.path().join("home");
        fs::create_dir(&home).unwrap();
        let dir = bin_dir(&home);
        assert!(dir.starts_with(&home));

        // Nothing there yet: both written, executable, ours; a new
        // `.local` is private, `bin` is not.
        let tools = enable_in(&home, Path::new(CK)).unwrap();
        assert_eq!(
            states(&tools),
            [("php", ShimState::Ours), ("composer", ShimState::Ours)]
        );
        let mode_of = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode_of(&home.join(".local")), 0o700);
        assert_eq!(mode_of(&dir), 0o755);
        let php = dir.join("php");
        let mode = fs::metadata(&php).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755);
        assert!(fs::read_to_string(&php).unwrap().contains("'/usr/bin/ck'"));
        // A refresh rewrites ours for a new `ck` path.
        enable_in(&home, Path::new("/opt/ck dev/ck")).unwrap();
        assert!(
            fs::read_to_string(&php)
                .unwrap()
                .contains("'/opt/ck dev/ck'")
        );

        // A foreign php and a linked composer stay as they are.
        fs::remove_file(&php).unwrap();
        fs::remove_file(dir.join("composer")).unwrap();
        let foreign = "#!/bin/sh\nexec /usr/bin/php8.3 \"$@\"\n";
        executable(&php, foreign);
        let target = root.path().join("composer.phar");
        fs::write(&target, script("composer", Path::new(CK), &dir).unwrap()).unwrap();
        symlink(&target, dir.join("composer")).unwrap();
        let tools = enable_in(&home, Path::new(CK)).unwrap();
        assert_eq!(
            states(&tools),
            [
                ("php", ShimState::Foreign),
                ("composer", ShimState::Foreign)
            ]
        );
        assert_eq!(disable_in(&home).unwrap(), 0);
        assert_eq!(fs::read_to_string(&php).unwrap(), foreign);
        assert!(
            fs::symlink_metadata(dir.join("composer"))
                .unwrap()
                .file_type()
                .is_symlink()
        );

        // A foreign php does not stop composer; off removes only composer.
        fs::remove_file(dir.join("composer")).unwrap();
        let tools = enable_in(&home, Path::new(CK)).unwrap();
        assert_eq!(
            states(&tools),
            [("php", ShimState::Foreign), ("composer", ShimState::Ours)]
        );
        assert_eq!(disable_in(&home).unwrap(), 1);
        assert_eq!(
            states(&tools_in(&dir).unwrap()),
            [
                ("php", ShimState::Foreign),
                ("composer", ShimState::Missing)
            ]
        );
        assert_eq!(fs::read_to_string(&php).unwrap(), foreign);
        // Our marker under a different first line is not ours either.
        fs::write(&php, format!("#!/bin/bash\n{}\n", super::imp::marker())).unwrap();
        assert_eq!(inspect(&php).unwrap(), ShimState::Foreign);

        // A linked `~/.local/bin`, then a linked `~/.local`, is refused and
        // nothing is written through it.
        for linked in [dir.clone(), home.join(".local")] {
            let elsewhere = root.path().join(format!(
                "elsewhere-{}",
                linked.file_name().unwrap().to_string_lossy()
            ));
            fs::create_dir(&elsewhere).unwrap();
            if linked.exists() {
                let moved = format!("moved-{}", linked.file_name().unwrap().to_string_lossy());
                fs::rename(&linked, root.path().join(moved)).unwrap();
            }
            symlink(&elsewhere, &linked).unwrap();
            assert!(enable_in(&home, Path::new(CK)).is_err());
            assert!(disable_in(&home).is_err());
            assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
            fs::remove_file(&linked).unwrap();
        }
    }

    #[test]
    fn a_debug_build_in_the_standard_profile_refuses_to_change_the_shims() {
        assert!(may_change(BuildKind::Debug, Profile::Standard).is_err());
        assert!(may_change(BuildKind::Debug, Profile::Isolated).is_ok());
        assert!(may_change(BuildKind::Release, Profile::Standard).is_ok());
    }

    /// A debug build in the standard profile leaves `~/.local/bin` alone
    /// but still removes the session folder; a test profile removes both.
    #[test]
    fn remove_all_always_removes_the_session_folder() {
        let root = TempDir::new("shims-remove-all");
        let home = root.path().join("home");
        let data = root.path().join("data");
        fs::create_dir(&home).unwrap();
        fs::create_dir(&data).unwrap();
        let session = data.join("shims");
        let write_both = || {
            enable_in(&home, Path::new(CK)).unwrap();
            fs::create_dir_all(&session).unwrap();
            write_session(&session, Path::new(CK)).unwrap();
        };
        let ours = [("php", ShimState::Ours), ("composer", ShimState::Ours)];

        write_both();
        assert!(remove_all_in(BuildKind::Debug, Profile::Standard, &home, &data).unwrap());
        assert!(!session.exists());
        assert_eq!(states(&tools_in(&bin_dir(&home)).unwrap()), ours);
        // Nothing left that it may remove.
        assert!(!remove_all_in(BuildKind::Debug, Profile::Standard, &home, &data).unwrap());

        write_both();
        assert!(remove_all_in(BuildKind::Debug, Profile::Isolated, &home, &data).unwrap());
        assert!(!session.exists());
        assert_eq!(
            states(&tools_in(&bin_dir(&home)).unwrap()),
            [
                ("php", ShimState::Missing),
                ("composer", ShimState::Missing)
            ]
        );
    }

    /// A shim swapped for another file after the inspection is no longer
    /// the file judged ours, even with the same bytes.
    #[test]
    fn a_shim_replaced_after_inspection_is_not_the_one_judged_ours() {
        let root = TempDir::new("shims-identity");
        let home = root.path().join("home");
        fs::create_dir(&home).unwrap();
        enable_in(&home, Path::new(CK)).unwrap();
        let php = bin_dir(&home).join("php");
        let Found::Ours(id) = find(&php).unwrap() else {
            panic!("the new shim is not ours");
        };
        assert!(still_same(&php, id));

        let copy = root.path().join("copy");
        fs::copy(&php, &copy).unwrap();
        fs::rename(&copy, &php).unwrap();
        assert!(!still_same(&php, id));
        fs::remove_file(&php).unwrap();
        symlink(root.path().join("elsewhere"), &php).unwrap();
        assert!(!still_same(&php, id));
    }

    /// PATH is read as given: the folder with or without a trailing slash,
    /// and the first executable `php` as the entry joined with `php`.
    #[test]
    fn the_path_value_says_whether_the_folder_is_listed_and_which_php_comes_first() {
        let root = TempDir::new("shims-path");
        let first = root.path().join("first");
        let second = root.path().join("second");
        fs::create_dir(&first).unwrap();
        fs::create_dir(&second).unwrap();
        fs::write(first.join("php"), "not executable").unwrap();
        executable(&second.join("php"), "#!/bin/sh\n");
        let path = std::env::join_paths([Path::new("relative"), first.as_path(), second.as_path()])
            .unwrap();
        let path = path.as_os_str();

        assert!(dir_on_path(Some(path), &second));
        let slashed = format!("/nowhere:{}/", second.display());
        assert!(dir_on_path(Some(OsStr::new(&slashed)), &second));
        assert!(!dir_on_path(Some(path), &root.path().join("other")));
        assert!(!dir_on_path(None, &second));
        assert_eq!(first_on_path(Some(path), "php"), Some(second.join("php")));
        assert_eq!(
            first_on_path(Some(OsStr::new(&slashed)), "php"),
            Some(second.join("php"))
        );
        assert_eq!(first_on_path(None, "php"), None);
    }

    fn run(shim: &Path, path: &str) -> Output {
        Command::new(shim)
            .args(["a b", "--", "-v", "it's"])
            .env_clear()
            .env("PATH", path)
            .output()
            .unwrap()
    }

    /// With `ck` there, the shim hands every argument over intact. Without
    /// it, the walk skips its own folder (also spelled with a trailing
    /// slash), relative entries and another shim folder, and runs the next
    /// real `php`; with none, it exits 127. Two shim folders on PATH do not
    /// call each other.
    #[test]
    fn the_shim_runs_ck_or_falls_through_to_the_next_real_tool() {
        let _guard = spawn_guard();
        let root = TempDir::new("shims-run");
        let ck = root.path().join("fake ck");
        executable(
            &ck,
            "#!/bin/sh\nfor arg; do printf '<%s>\\n' \"$arg\"; done\n",
        );
        let own = root.path().join("own");
        let other = root.path().join("other");
        let real = root.path().join("real");
        for dir in [&own, &other, &real] {
            fs::create_dir(dir).unwrap();
        }
        write_session(&own, &ck).unwrap();
        write_session(&other, &ck).unwrap();
        let shim = own.join("php");

        let out = run(&shim, "/usr/bin:/bin");
        assert!(out.status.success(), "{out:?}");
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            "<exec>\n<php>\n<-->\n<a b>\n<-->\n<-v>\n<it's>\n"
        );
        let out = run(&own.join("composer"), "/usr/bin:/bin");
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            "<composer>\n<-->\n<a b>\n<-->\n<-v>\n<it's>\n"
        );

        fs::remove_file(&ck).unwrap();
        let shims_only = format!("{}:{}/:.:{}", own.display(), own.display(), other.display());
        let out = run(&shim, &shims_only);
        assert_eq!(out.status.code(), Some(127), "{out:?}");
        assert!(out.stdout.is_empty());

        executable(
            &real.join("php"),
            "#!/bin/sh\nprintf 'real\\n'\nfor arg; do printf '<%s>\\n' \"$arg\"; done\n",
        );
        let out = run(&shim, &format!("{shims_only}:{}", real.display()));
        assert!(out.status.success(), "{out:?}");
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            "real\n<a b>\n<-->\n<-v>\n<it's>\n"
        );
        // The other folder's shim, run first, skips this one too.
        let out = run(
            &other.join("php"),
            &format!("{shims_only}:{}", real.display()),
        );
        assert!(String::from_utf8(out.stdout).unwrap().starts_with("real\n"));
    }
}
