//! Safe tar.gz and zip extraction. Entries are written one by one under [`names`]' rules, never
//! with the crates' unpack helpers; any broken rule (links escaping the top, hard links, devices,
//! size caps, duplicate names) refuses the whole archive.

pub mod names;
mod tar_gz;
mod zip;

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use self::names::EntryPath;
use crate::catalog::schema::ArchiveFormat;
use crate::download::verified::VerifiedFile;
use crate::error::{Error, Result, escape_untrusted};

/// The most entries one archive may hold.
pub const MAX_ENTRIES: u64 = 100_000;

/// The most bytes one archive may unpack to.
pub const MAX_UNPACKED_BYTES: u64 = 4 * 1024 * 1024 * 1024;

const COPY_BUFFER_BYTES: usize = 64 * 1024;

/// Unpacks into `dest`, which must not exist, writing nothing outside it. On failure `dest` is
/// removed; `archive` is dropped either way.
pub(crate) fn unpack(archive: VerifiedFile, dest: &Path) -> Result<()> {
    unpack_with(archive, dest, Limits::DEFAULT)
}

/// The caps for one unpack: the public constants, or small ones in tests.
#[derive(Debug, Clone, Copy)]
struct Limits {
    entries: u64,
    bytes: u64,
}

impl Limits {
    const DEFAULT: Self = Self {
        entries: MAX_ENTRIES,
        bytes: MAX_UNPACKED_BYTES,
    };
}

fn unpack_with(mut archive: VerifiedFile, dest: &Path, limits: Limits) -> Result<()> {
    // A failure here must leave an existing folder alone.
    sys::create_dir(dest).map_err(|e| Error::io("create", dest, e))?;
    let format = archive.format();
    let result = archive.reader().and_then(|file| {
        let mut tree = Tree::new(dest, limits);
        match format {
            ArchiveFormat::TarGz => self::tar_gz::read(file, &mut tree)?,
            ArchiveFormat::Zip => self::zip::read(file, &mut tree)?,
        }
        tree.finish()
    });
    if result.is_err() {
        // Best effort: the unpack error matters more.
        let _ = fs::remove_dir_all(dest);
    }
    result
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Folder,
    File,
    Link,
}

impl Kind {
    fn noun(self) -> &'static str {
        match self {
            Self::Folder => "folder",
            Self::File => "file",
            Self::Link => "link",
        }
    }
}

struct Name {
    path: String,
    kind: Kind,
    listed: bool,
}

struct Link {
    path: EntryPath,
    /// The target as it is written to disk: the leading `..` run, then the
    /// rest of the target as [`EntryPath::parse`] left it.
    target: String,
    resolved: String,
}

impl Link {
    /// Link rules 1 and 2: relative, `..` only leading, and resolved it stays inside the archive,
    /// below its top.
    fn new(path: EntryPath, raw: &[u8]) -> Result<Self> {
        let refuse = |why: &str| {
            refused(
                path.as_str().as_bytes(),
                format!(
                    "is a link to {:?}, which {why}",
                    String::from_utf8_lossy(raw)
                ),
            )
        };
        if raw.is_empty() {
            return Err(refuse("is empty"));
        }
        if raw.len() > names::MAX_PATH_BYTES {
            return Err(refuse("is too long"));
        }
        let mut rest = raw;
        let mut ups = 0;
        while let Some(after) = rest.strip_prefix(b"../") {
            ups += 1;
            rest = after;
        }
        if rest == b".." {
            ups += 1;
            rest = b"";
        }
        let tail = if rest.is_empty() {
            None
        } else {
            match EntryPath::parse(rest) {
                Ok(tail) => tail,
                Err(Error::ArchiveEntryRefused { reason, .. }) => {
                    return Err(refuse(format!("breaks a name rule: it {reason}").as_str()));
                }
                Err(other) => return Err(other),
            }
        };
        let tail_components = || tail.iter().flat_map(|part| part.components());
        let resolved = {
            let folders: Vec<&str> = path.components().collect();
            let depth = folders.len().saturating_sub(1);
            let Some(kept) = depth.checked_sub(ups) else {
                return Err(refuse("leads out of the archive"));
            };
            folders
                .iter()
                .take(kept)
                .copied()
                .chain(tail_components())
                .collect::<Vec<_>>()
                .join("/")
        };
        if resolved.is_empty() {
            return Err(refuse("is the top of the archive"));
        }
        let target = std::iter::repeat_n("..", ups)
            .chain(tail_components())
            .collect::<Vec<_>>()
            .join("/");
        Ok(Self {
            path,
            target,
            resolved,
        })
    }
}

struct Tree<'a> {
    root: &'a Path,
    limits: Limits,
    entries: u64,
    bytes: u64,
    names: HashMap<String, Name>,
    links: Vec<Link>,
    dirs: Vec<PathBuf>,
    buffer: Vec<u8>,
}

/// The link rules for packers outside this crate, so they match the unpack. Returns the written
/// target and the resolved path.
pub fn link_target(name: &[u8], target: &[u8]) -> Result<(String, String)> {
    let path = match names::EntryPath::parse(name) {
        Ok(Some(path)) => path,
        Ok(None) => return Err(Error::Internal("a link entry has an empty name".to_owned())),
        Err(error) => {
            return Err(Error::Internal(format!(
                "a link entry name is not valid: {error}"
            )));
        }
    };
    let link = Link::new(path, target)?;
    Ok((link.target, link.resolved))
}

impl<'a> Tree<'a> {
    fn new(root: &'a Path, limits: Limits) -> Self {
        Self {
            root,
            limits,
            entries: 0,
            bytes: 0,
            names: HashMap::new(),
            links: Vec::new(),
            dirs: vec![root.to_path_buf()],
            buffer: vec![0; COPY_BUFFER_BYTES],
        }
    }

    fn count_entry(&mut self) -> Result<()> {
        self.entries += 1;
        self.check_entries(self.entries)
    }

    fn check_entries(&self, entries: u64) -> Result<()> {
        if entries > self.limits.entries {
            return Err(archive_refused(format!(
                "it has more than {} entries",
                self.limits.entries
            )));
        }
        Ok(())
    }

    fn add_bytes(&mut self, bytes: u64) -> Result<()> {
        self.bytes = self.bytes.saturating_add(bytes);
        if self.bytes > self.limits.bytes {
            return Err(self.too_big());
        }
        Ok(())
    }

    fn too_big(&self) -> Error {
        archive_refused(format!(
            "it unpacks to more than {} bytes",
            self.limits.bytes
        ))
    }

    fn dir(&mut self, path: &EntryPath) -> Result<()> {
        self.claim(path, Kind::Folder)
    }

    fn file(
        &mut self,
        path: &EntryPath,
        executable: bool,
        size: u64,
        data: &mut dyn Read,
    ) -> Result<()> {
        self.claim(path, Kind::File)?;
        if self.bytes.saturating_add(size) > self.limits.bytes {
            return Err(self.too_big());
        }
        let target_buf = path.to_path(self.root);
        let target: &Path = &target_buf;
        let mut file = sys::create_file(target, executable)
            .map_err(|e| create_error(path.as_str(), target, e))?;
        let written = self.copy(path, data, &mut file, target, size)?;
        if written != size {
            let held = if written > size {
                "more".to_owned()
            } else {
                written.to_string()
            };
            return Err(refused(
                path.as_str().as_bytes(),
                format!("holds {held} bytes, but its header lists {size}"),
            ));
        }
        file.sync_data().map_err(|e| Error::io("flush", target, e))
    }

    /// Copies at most one byte past `size`, counting against the size cap before writing.
    fn copy(
        &mut self,
        path: &EntryPath,
        data: &mut dyn Read,
        file: &mut File,
        target: &Path,
        size: u64,
    ) -> Result<u64> {
        let mut data = data.take(size.saturating_add(1));
        let mut copied = 0;
        loop {
            let n = match data.read(&mut self.buffer) {
                Ok(0) => return Ok(copied),
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    return Err(refused(
                        path.as_str().as_bytes(),
                        format!("cannot be read: {}", escape_untrusted(&e.to_string())),
                    ));
                }
            };
            copied += n as u64;
            self.add_bytes(n as u64)?;
            file.write_all(&self.buffer[..n])
                .map_err(|e| Error::io("write", target, e))?;
        }
    }

    /// Rule 3 is checked once every entry is known. Windows refuses any link.
    fn symlink(&mut self, path: EntryPath, target: &[u8]) -> Result<()> {
        let link = Link::new(path, target)?;
        self.claim(&link.path, Kind::Link)?;
        if cfg!(windows) {
            return Err(refused(
                link.path.as_str().as_bytes(),
                format!(
                    "is a link to {:?}, and archives with links are refused on Windows",
                    link.target
                ),
            ));
        }
        self.links.push(link);
        Ok(())
    }

    /// Records `path` and its parent folders, refusing names equal after case folding and anything
    /// inside a file or link.
    fn claim(&mut self, path: &EntryPath, kind: Kind) -> Result<()> {
        let full = path.as_str();
        let refuse = |why: String| refused(full.as_bytes(), why);
        let ends = full
            .match_indices('/')
            .map(|(end, _)| end)
            .chain([full.len()]);
        for end in ends {
            let name = &full[..end];
            let last = end == full.len();
            let want = if last { kind } else { Kind::Folder };
            let key = fold(name);
            if let Some(taken) = self.names.get_mut(&key) {
                if taken.path != name {
                    return Err(refuse(format!(
                        "differs only in case from {:?}",
                        taken.path
                    )));
                }
                if !last {
                    if taken.kind != Kind::Folder {
                        return Err(refuse(format!(
                            "is inside {:?}, which is a {}",
                            taken.path,
                            taken.kind.noun()
                        )));
                    }
                    continue;
                }
                if taken.kind != want {
                    return Err(refuse(format!(
                        "is both a {} and a {}",
                        taken.kind.noun(),
                        want.noun()
                    )));
                }
                if taken.listed {
                    return Err(refuse("is listed twice".to_owned()));
                }
                // A folder that entries inside it implied, now listed itself.
                taken.listed = true;
                continue;
            }
            if !last {
                self.count_entry()?;
            }
            if want == Kind::Folder {
                self.make_dir(name)?;
            }
            self.names.insert(
                key,
                Name {
                    path: name.to_owned(),
                    kind: want,
                    listed: last,
                },
            );
        }
        Ok(())
    }

    fn make_dir(&mut self, name: &str) -> Result<()> {
        let path = name
            .split('/')
            .fold(self.root.to_path_buf(), |path, component| {
                path.join(component)
            });
        sys::create_dir(&path).map_err(|e| create_error(name, &path, e))?;
        self.dirs.push(path);
        Ok(())
    }

    /// Link rule 3: a folder on the way to the target that is itself a link.
    fn link_on_the_way<'l>(&self, link: &'l Link) -> Option<&'l str> {
        link.resolved
            .match_indices('/')
            .map(|(end, _)| &link.resolved[..end])
            .find(|folder| {
                self.names
                    .get(&fold(folder))
                    .is_some_and(|name| name.kind == Kind::Link)
            })
    }

    /// Checks rule 3, creates links, then syncs folders, root last.
    fn finish(self) -> Result<()> {
        for link in &self.links {
            if let Some(folder) = self.link_on_the_way(link) {
                return Err(refused(
                    link.path.as_str().as_bytes(),
                    format!(
                        "is a link to {:?}, which passes through the link {folder:?}",
                        link.target
                    ),
                ));
            }
        }
        #[cfg(unix)]
        for link in &self.links {
            let at_buf = link.path.to_path(self.root);
            let at: &Path = &at_buf;
            sys::symlink(&link.target, at).map_err(|e| create_error(link.path.as_str(), at, e))?;
        }
        for dir in self.dirs.iter().rev() {
            sys::sync_dir(dir).map_err(|e| Error::io("flush", dir, e))?;
        }
        Ok(())
    }
}

/// Best effort: `create_new` refuses whatever folding misses.
fn fold(name: &str) -> String {
    name.to_lowercase()
}

fn refused(entry: &[u8], reason: impl Into<String>) -> Error {
    Error::ArchiveEntryRefused {
        entry: String::from_utf8_lossy(entry).into_owned(),
        reason: reason.into(),
    }
}

fn archive_refused(reason: impl Into<String>) -> Error {
    Error::ArchiveRefused {
        reason: reason.into(),
    }
}

/// "Already exists" means two entries this file system treats as one name.
fn create_error(entry: &str, path: &Path, error: io::Error) -> Error {
    if error.kind() == io::ErrorKind::AlreadyExists {
        refused(
            entry.as_bytes(),
            "is the same name as another entry on this file system",
        )
    } else {
        Error::io("create", path, error)
    }
}

#[cfg(unix)]
mod sys {
    use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
    use std::io;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
    use std::path::Path;

    const DIR_MODE: u32 = 0o755;
    const EXECUTABLE_MODE: u32 = 0o755;
    const FILE_MODE: u32 = 0o644;

    /// The mode is set again so the umask cannot change it.
    pub(super) fn create_dir(path: &Path) -> io::Result<()> {
        DirBuilder::new().mode(DIR_MODE).create(path)?;
        fs::set_permissions(path, Permissions::from_mode(DIR_MODE))
    }

    /// Never overwrites or follows a link.
    pub(super) fn create_file(path: &Path, executable: bool) -> io::Result<File> {
        let mode = if executable {
            EXECUTABLE_MODE
        } else {
            FILE_MODE
        };
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(path)?;
        file.set_permissions(Permissions::from_mode(mode))?;
        Ok(file)
    }

    pub(super) fn symlink(target: &str, link: &Path) -> io::Result<()> {
        std::os::unix::fs::symlink(target, link)
    }

    pub(super) fn sync_dir(path: &Path) -> io::Result<()> {
        File::open(path)?.sync_all()
    }
}

#[cfg(windows)]
mod sys {
    use std::fs::{self, File, OpenOptions};
    use std::io;
    use std::path::Path;

    /// Inherits the data folder's DACL.
    pub(super) fn create_dir(path: &Path) -> io::Result<()> {
        fs::create_dir(path)
    }

    pub(super) fn create_file(path: &Path, _executable: bool) -> io::Result<File> {
        OpenOptions::new().write(true).create_new(true).open(path)
    }

    /// Windows cannot sync a folder.
    pub(super) fn sync_dir(_path: &Path) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
