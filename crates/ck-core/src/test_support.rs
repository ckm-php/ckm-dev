//! Helpers shared by ck-core's unit tests.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

/// Held by a test while it spawns a child, and by a test that needs a closed
/// file lock to be free, or a closed file to be open nowhere, at once. Between
/// fork and exec a Unix child holds copies of every descriptor of this test
/// process, so what another test thread closes in that window stays open, and
/// locked, until the child execs.
static SPAWN_LOCK: Mutex<()> = Mutex::new(());

/// Takes [`SPAWN_LOCK`]; a test that panicked while holding it does not
/// poison it for the others.
pub(crate) fn spawn_guard() -> MutexGuard<'static, ()> {
    SPAWN_LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A fresh folder under the system temp folder, removed on drop.
pub(crate) struct TempDir(PathBuf);

impl TempDir {
    /// Creates a new private folder. It fails rather than reuse a folder
    /// that already exists, which another user could have planted.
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

    /// Creates a fresh private folder under the shortest unique name the
    /// system temp folder allows: `ck<pid>-<n>`. The real MySQL refuses a
    /// Unix socket path over 107 bytes, which the default name can exceed
    /// when the temp folder sits deep under a home, so the contract test
    /// plants its profile here. Folders that already exist are skipped,
    /// never reused.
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

/// Creates `path` as a fresh private folder; an error means it exists or
/// cannot be made, and the caller decides what that means.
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
