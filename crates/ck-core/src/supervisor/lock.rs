//! The single-instance lock on `run/supervisor.lock`. The file stays empty: a Windows lock is
//! mandatory and would stop clients reading it.

use std::fs::{File, TryLockError};

use crate::error::{Error, Result};
use crate::layout;
use crate::paths::Paths;

/// Proof that this process is the one supervisor; released on drop.
#[derive(Debug)]
pub struct InstanceLock {
    _file: File,
}

impl InstanceLock {
    /// Takes the lock, `Ok(None)` when held. std opens it non-inheritable, so children never hold
    /// it.
    pub fn try_acquire(paths: &Paths) -> Result<Option<Self>> {
        let path = paths.lock_file();
        // Write access is needed to create it; Windows locks only read or write handles.
        let file = layout::private_file_options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|e| Error::io("open", &path, e))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { _file: file })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(Error::io("lock", path, e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::paths::Profile;
    use crate::test_support::{self, TempDir};

    #[test]
    fn a_second_lock_on_the_same_folder_is_refused_while_the_first_is_held() {
        // A forked child would keep the lock after the drop.
        let _spawns = test_support::spawn_guard();
        let root = TempDir::new("lock");
        let paths = Paths {
            home: root.path().to_path_buf(),
            data: root.path().join("data"),
            profile: Profile::Isolated,
        };
        fs::create_dir_all(paths.run_dir()).unwrap();

        let first = InstanceLock::try_acquire(&paths)
            .unwrap()
            .expect("nobody holds the lock yet");
        // A second open, as a second supervisor makes.
        assert!(InstanceLock::try_acquire(&paths).unwrap().is_none());
        assert!(InstanceLock::try_acquire(&paths).unwrap().is_none());

        drop(first);
        let again = InstanceLock::try_acquire(&paths).unwrap();
        assert!(again.is_some(), "dropping the lock must release it");
        assert_eq!(fs::metadata(paths.lock_file()).unwrap().len(), 0);
    }
}
