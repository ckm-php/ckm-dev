//! The last accepted catalog (`state/catalog-state.json`) and the lock that serializes accepts.

use std::cmp::Ordering;
use std::fs::{self, File, TryLockError};
use std::io;
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::catalog::schema::Sha256Digest;
use crate::error::{Error, Result};
use crate::layout;
use crate::paths::Paths;

/// How long [`CatalogLock::acquire`] retries before giving up.
pub const LOCK_TIMEOUT: Duration = Duration::from_secs(10);

const LOCK_RETRY: Duration = Duration::from_millis(20);

/// `state/catalog-state.json`: `{"sequence": 7, "payload_sha256": "<64 hex>"}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogState {
    pub sequence: u64,
    /// The SHA-256 of the decoded payload bytes.
    pub payload_sha256: Sha256Digest,
}

/// Whether an offered catalog replaces the stored one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Store,
    /// Same catalog: keep the state. `accept` never replaces a higher-sequence cache.
    Unchanged,
}

/// Compares an offered catalog with the stored state. Below the floor or lower than stored is
/// outdated; the same sequence with another payload is a conflict.
pub fn decide(
    stored: Option<&CatalogState>,
    offered: &CatalogState,
    min_sequence: u64,
) -> Result<Decision> {
    let newest = stored.map_or(min_sequence, |stored| stored.sequence.max(min_sequence));
    let outdated = || Error::CatalogOutdated {
        offered: offered.sequence,
        current: newest,
    };
    if offered.sequence < min_sequence {
        return Err(outdated());
    }
    let Some(stored) = stored else {
        return Ok(Decision::Store);
    };
    match offered.sequence.cmp(&stored.sequence) {
        Ordering::Less => Err(outdated()),
        Ordering::Equal if offered.payload_sha256 == stored.payload_sha256 => {
            Ok(Decision::Unchanged)
        }
        Ordering::Equal => Err(Error::CatalogConflict {
            sequence: stored.sequence,
        }),
        Ordering::Greater => Ok(Decision::Store),
    }
}

/// Reads the state. `Ok(None)` only when the file is missing; an unreadable one is an error, never
/// first use.
pub fn read(paths: &Paths) -> Result<Option<CatalogState>> {
    let path = paths.catalog_state_file();
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Error::io("read", path, e)),
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|source| Error::BadFile { path, source })
}

/// Replaces the state with `layout::write_atomic`.
pub fn write(paths: &Paths, state: &CatalogState) -> Result<()> {
    let json = serde_json::to_vec_pretty(state)
        .map_err(|error| Error::Internal(format!("cannot encode the catalog state: {error}")))?;
    layout::write_atomic(&paths.catalog_state_file(), &json)
}

/// Holds `state/catalog.lock` until dropped. The file stays empty.
#[derive(Debug)]
pub struct CatalogLock {
    _file: File,
}

impl CatalogLock {
    /// Takes the lock, or gives [`Error::Timeout`] after [`LOCK_TIMEOUT`].
    pub fn acquire(paths: &Paths) -> Result<Self> {
        let path = paths.catalog_lock_file();
        // Write access is needed to create it, and Windows locks only read or write handles.
        let file = layout::private_file_options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|e| Error::io("open", &path, e))?;
        let start = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Self { _file: file }),
                Err(TryLockError::WouldBlock) if start.elapsed() < LOCK_TIMEOUT => {
                    thread::sleep(LOCK_RETRY);
                }
                Err(TryLockError::WouldBlock) => return Err(Error::Timeout("the catalog lock")),
                Err(TryLockError::Error(e)) => return Err(Error::io("lock", &path, e)),
            }
        }
    }
}
