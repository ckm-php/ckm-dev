//! Identity records (`run/services/<id>.json`): written after spawn, deleted after stop, read for
//! adoption.

use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::layout;
use crate::paths::Paths;
use crate::service::identity::ProcessIdentity;
use crate::service::spec::ServiceId;

/// The record format version.
pub const RECORD_SCHEMA: u32 = 1;

/// The contents of `run/services/<id>.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceRecord {
    pub schema: u32,
    pub service: ServiceId,
    pub port: u16,
    pub pid: u32,
    /// `None` on Windows; a Unix record without it is never adopted.
    pub identity: Option<ProcessIdentity>,
}

/// One file found in `run/services/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScannedRecord {
    pub file: PathBuf,
    /// `None` when unreadable, invalid or another schema.
    pub record: Option<ServiceRecord>,
}

/// Writes the record for `record.service` atomically, 0600.
pub fn write(paths: &Paths, record: &ServiceRecord) -> Result<()> {
    let json = serde_json::to_vec_pretty(record).map_err(|error| {
        Error::Internal(format!(
            "cannot encode the record of {}: {error}",
            record.service
        ))
    })?;
    layout::write_atomic(&paths.record_file(&record.service), &json)
}

/// Deletes the record for `id`.
pub fn remove(paths: &Paths, id: &ServiceId) -> Result<()> {
    delete(&paths.record_file(id))
}

/// Every file in `run/services/`; anything invalid comes back with `record: None` so adoption
/// deletes it.
pub fn scan(paths: &Paths) -> Result<Vec<ScannedRecord>> {
    let dir = paths.records_dir();
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(Error::io("read", dir, error)),
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| Error::io("read", &dir, error))?;
        let file_type = entry.file_type().ok();
        if file_type.is_some_and(|file_type| file_type.is_dir()) {
            continue;
        }
        let file = entry.path();
        let record = if file_type.is_some_and(|file_type| file_type.is_file()) {
            parse(&file)
        } else {
            None
        };
        found.push(ScannedRecord { file, record });
    }
    found.sort_by(|a, b| a.file.cmp(&b.file));
    Ok(found)
}

pub(super) fn delete(file: &Path) -> Result<()> {
    match fs::remove_file(file) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(Error::io("delete", file, error)),
    }
}

/// A real record is a few hundred bytes.
const MAX_RECORD_BYTES: u64 = 64 * 1024;

fn parse(file: &Path) -> Option<ServiceRecord> {
    let mut bytes = Vec::new();
    fs::File::open(file)
        .ok()?
        .take(MAX_RECORD_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_RECORD_BYTES {
        return None;
    }
    let record: ServiceRecord = serde_json::from_slice(&bytes).ok()?;
    let own_name = format!("{}.json", record.service);
    (record.schema == RECORD_SCHEMA && file.file_name() == Some(OsStr::new(&own_name)))
        .then_some(record)
}
