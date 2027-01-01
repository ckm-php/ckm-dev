//! Temporary test folders and a containment check, shared with `release_build.rs`.

use std::fs::{self, DirBuilder};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{env, process, thread};

/// Private; removed on drop.
#[derive(Debug)]
pub struct TempRoot(PathBuf);

impl TempRoot {
    pub fn create() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);

        // Short for the socket path; the time stops reuse of a leftover folder.
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.subsec_nanos());
        let name = format!(
            "ck-it-{}-{}-{nanos}",
            process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let path = env::temp_dir().join(name);
        private_dir_builder()
            .create(&path)
            .unwrap_or_else(|error| panic!("cannot create {}: {error}", path.display()));
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        // Windows may briefly hold files open.
        for _ in 0..50 {
            match fs::remove_dir_all(&self.0) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    thread::sleep(Duration::from_millis(100));
                }
                _ => return,
            }
        }
    }
}

#[cfg(unix)]
fn private_dir_builder() -> DirBuilder {
    use std::os::unix::fs::DirBuilderExt;

    let mut builder = DirBuilder::new();
    builder.mode(0o700);
    builder
}

/// The Windows temp folder is already private.
#[cfg(windows)]
fn private_dir_builder() -> DirBuilder {
    DirBuilder::new()
}

/// Compares canonical components, since test variables accept `..`. Missing tails are appended;
/// panics if it cannot resolve.
pub fn is_inside(path: &Path, root: &Path) -> bool {
    let root = fs::canonicalize(root)
        .unwrap_or_else(|error| panic!("cannot resolve {}: {error}", root.display()));
    let path = resolve(path);
    path != root && path.starts_with(&root)
}

fn resolve(path: &Path) -> PathBuf {
    let mut missing = Vec::new();
    let mut existing = path;
    let canonical = loop {
        match fs::canonicalize(existing) {
            Ok(canonical) => break canonical,
            Err(error) => {
                let absent = fs::symlink_metadata(existing)
                    .is_err_and(|error| error.kind() == io::ErrorKind::NotFound);
                let (true, Some(name), Some(parent)) =
                    (absent, existing.file_name(), existing.parent())
                else {
                    panic!("cannot resolve {}: {error}", path.display());
                };
                missing.push(name);
                existing = parent;
            }
        }
    };
    missing
        .iter()
        .rev()
        .fold(canonical, |resolved, name| resolved.join(name))
}
