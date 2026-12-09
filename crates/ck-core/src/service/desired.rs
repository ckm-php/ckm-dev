//! The services the user last left running (round 25):
//! `<data>/state/desired-services.json`, `{"version":1,"running":[ids]}`.
//!
//! - **Who writes it:** the supervisor. A start that reaches `Running`
//!   adds the service; a stop that succeeds removes it. Shutdown's stop of
//!   every service, Apply & restart and runtime actions never touch it, so
//!   the file survives them and a reboot. Two callers put back the exact
//!   bytes they found ([`snapshot`], [`restore`]): an update's check
//!   (`restart::update_in_place`), because the check's start and stop are
//!   not the user's, and a restart whose start failed
//!   (`restart::restart_service`), because the user still wants it.
//! - **What it means:** a missing file is a first run (`None`); an empty
//!   list is a user who stopped everything (`Some(empty)`). The app starts
//!   the list at launch, or what the sites need when there is no file.
//! - **Writes** are atomic ([`layout::write_atomic`]). The supervisor runs
//!   one thread and calls these without an `.await` between the read and the
//!   write, so two changes never interleave.

use std::fs;
use std::io;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::layout;
use crate::paths::Paths;
use crate::service::spec::ServiceId;

/// The file's schema version.
const VERSION: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DesiredFile {
    version: u32,
    running: Vec<ServiceId>,
}

/// The services the user last left running, in the order they were
/// started. `None` when the file does not exist yet (a first run).
pub fn load(paths: &Paths) -> Result<Option<Vec<ServiceId>>> {
    let path = paths.desired_services_file();
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Error::io("read", path, e)),
    };
    let file: DesiredFile = serde_json::from_slice(&bytes).map_err(|source| Error::BadFile {
        path: path.clone(),
        source,
    })?;
    if file.version != VERSION {
        return Err(Error::Internal(format!(
            "{} has version {}; this build reads version {VERSION}",
            path.display(),
            file.version
        )));
    }
    Ok(Some(file.running))
}

/// Records that `id` runs. Creates the file when it is missing; an id
/// already listed is not repeated.
pub fn add(paths: &Paths, id: &ServiceId) -> Result<()> {
    let mut running = load(paths)?.unwrap_or_default();
    if running.contains(id) {
        return Ok(());
    }
    running.push(id.clone());
    save(paths, running)
}

/// Records that the user stopped `id`. A missing file is written with an
/// empty list, because a stop is the user's choice as much as a start.
pub fn remove(paths: &Paths, id: &ServiceId) -> Result<()> {
    let existing = load(paths)?;
    let had_file = existing.is_some();
    let mut running = existing.unwrap_or_default();
    let before = running.len();
    running.retain(|listed| listed != id);
    if had_file && running.len() == before {
        return Ok(());
    }
    save(paths, running)
}

/// The file's exact bytes, `None` when it does not exist, for [`restore`].
pub fn snapshot(paths: &Paths) -> Result<Option<Vec<u8>>> {
    let path = paths.desired_services_file();
    match fs::read(&path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::io("read", path, e)),
    }
}

/// Puts back a [`snapshot`] exactly: its bytes, or no file at all. An
/// update's check starts and stops a service only to test it, which the
/// supervisor records like any user's start or stop; this undoes that.
pub fn restore(paths: &Paths, snapshot: Option<Vec<u8>>) -> Result<()> {
    let path = paths.desired_services_file();
    match snapshot {
        Some(bytes) => layout::write_atomic(&path, &bytes),
        None => match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(Error::io("remove", path, e)),
        },
    }
}

fn save(paths: &Paths, running: Vec<ServiceId>) -> Result<()> {
    let file = DesiredFile {
        version: VERSION,
        running,
    };
    let mut bytes = serde_json::to_vec(&file)
        .map_err(|e| Error::Internal(format!("cannot encode the desired services: {e}")))?;
    bytes.push(b'\n');
    layout::write_atomic(&paths.desired_services_file(), &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::Profile;
    use crate::test_support::TempDir;

    fn id(text: &str) -> ServiceId {
        ServiceId::new(text).unwrap()
    }

    #[test]
    fn a_missing_file_is_not_an_empty_list_and_add_and_remove_keep_the_order() {
        let root = TempDir::new("desired");
        let paths = Paths {
            home: root.path().to_path_buf(),
            data: root.path().join("data"),
            profile: Profile::Isolated,
        };
        layout::ensure(&paths).unwrap();

        // First run: no file, which is not "the user stopped everything".
        assert_eq!(load(&paths).unwrap(), None);

        add(&paths, &id("mysql")).unwrap();
        add(&paths, &id("nginx")).unwrap();
        add(&paths, &id("mysql")).unwrap();
        assert_eq!(load(&paths).unwrap(), Some(vec![id("mysql"), id("nginx")]));
        let text = fs::read_to_string(paths.desired_services_file()).unwrap();
        assert_eq!(text, "{\"version\":1,\"running\":[\"mysql\",\"nginx\"]}\n");

        remove(&paths, &id("mysql")).unwrap();
        remove(&paths, &id("nginx")).unwrap();
        // Everything stopped is an empty list, still on disk.
        assert_eq!(load(&paths).unwrap(), Some(Vec::new()));

        // A stop before any start is recorded too.
        fs::remove_file(paths.desired_services_file()).unwrap();
        remove(&paths, &id("nginx")).unwrap();
        assert_eq!(load(&paths).unwrap(), Some(Vec::new()));

        // Another schema version is refused, not guessed.
        fs::write(
            paths.desired_services_file(),
            b"{\"version\":2,\"running\":[]}",
        )
        .unwrap();
        assert!(load(&paths).is_err());
    }
}
