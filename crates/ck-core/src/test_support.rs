//! Helpers shared by ck-core's unit tests.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

/// Held while spawning or when a lock must be free: a forked child briefly holds copies of every
/// descriptor.
static SPAWN_LOCK: Mutex<()> = Mutex::new(());

/// A panicked holder does not poison it.
pub(crate) fn spawn_guard() -> MutexGuard<'static, ()> {
    SPAWN_LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) struct TempDir(PathBuf);

impl TempDir {
    /// Fails rather than reuse a folder another user could have planted.
    pub(crate) fn new(tag: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("ck-sup-{tag}-{}-{nanos}-{n}", std::process::id()));
        create_private(&path).unwrap();
        Self(path)
    }

    /// The shortest unique name: MySQL refuses socket paths over 107 bytes.
    #[cfg(unix)]
    pub(crate) fn new_short() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let start = NEXT.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        for n in start..start + 1000 {
            let path = std::env::temp_dir().join(format!("ck{pid}-{n}"));
            if create_private(&path).is_ok() {
                return Self(path);
            }
        }
        panic!(
            "no free short temp folder under {}",
            std::env::temp_dir().display()
        );
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

pub(crate) fn create_private(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        let mut builder = std::fs::DirBuilder::new();
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(path)
    }
    #[cfg(not(unix))]
    std::fs::DirBuilder::new().create(path)
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
