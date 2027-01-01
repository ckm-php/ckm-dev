//! A download that matched the catalog's pins.

use std::fs::{self, File};
use std::io::Seek;
use std::path::{Path, PathBuf};

use crate::catalog::schema::ArchiveFormat;
use crate::error::{Error, Result};

/// Holds the handle the bytes were hashed through, so the file cannot be swapped before unpack.
/// Removed on drop.
#[derive(Debug)]
pub(crate) struct VerifiedFile {
    // Declared before `part` so the handle closes first, which Windows needs.
    pub(in crate::download) file: File,
    pub(in crate::download) part: PartFile,
    pub(in crate::download) format: ArchiveFormat,
}

impl VerifiedFile {
    pub(crate) fn format(&self) -> ArchiveFormat {
        self.format
    }

    pub(crate) fn reader(&mut self) -> Result<&mut File> {
        self.file
            .rewind()
            .map_err(|e| Error::io("rewind", self.part.path(), e))?;
        Ok(&mut self.file)
    }

    /// A read-only archive with no download, for tests; removed on drop.
    #[cfg(test)]
    pub(crate) fn for_test(path: &Path, format: ArchiveFormat) -> Self {
        Self {
            file: File::open(path).unwrap(),
            part: PartFile {
                path: path.to_path_buf(),
            },
            format,
        }
    }
}

#[derive(Debug)]
pub(crate) struct PartFile {
    pub(in crate::download) path: PathBuf,
}

impl PartFile {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for PartFile {
    fn drop(&mut self) {
        // Best effort: the next install of this version removes a leftover.
        let _ = fs::remove_file(&self.path);
    }
}
