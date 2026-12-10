//! The services the user last left running (round 25):
//! `<data>/state/desired-services.json`, `{"version":1,"running":[ids]}`.
//!
//! - **Who writes it:** the supervisor. A start that reaches `Running`
//!   adds the service; a stop that succeeds removes it. Shutdown's stop of
//!   every service, Apply & restart and runtime actions never touch it, so
//!   the file survives them and a reboot. An update's check
//!   (`restart::update_in_place`) and a settings change
//!   (`restart::apply_settings`) put back the entries of the services they
//!   stopped and started as they found them ([`put_back`]), because those
//!   starts and stops are not the user's. A restart whose start failed
//!   (`restart::restart_service`) puts back only that service's entry,
//!   because the user still wants it. Each leaves any other client's change
//!   to another entry made meanwhile.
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

/// Puts `id`'s entry back as `before` (a [`load`]) had it, leaving every
/// other entry as it is now: listed again (at the end) when it was listed,
/// unlisted when it was not. With no file before, `id` is unlisted and a
/// list left empty goes too, so a first run stays a first run rather than
/// becoming "the user stopped everything".
pub fn put_back(paths: &Paths, id: &ServiceId, before: Option<&[ServiceId]>) -> Result<()> {
    if before.is_some_and(|listed| listed.contains(id)) {
        return add(paths, id);
    }
    let Some(mut now) = load(paths)? else {
        return Ok(());
    };
    let count = now.len();
    now.retain(|listed| listed != id);
    if before.is_none() && now.is_empty() {
        let path = paths.desired_services_file();
        return match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(Error::io("remove", path, e)),
        };
    }
    if now.len() == count {
        return Ok(());
    }
    save(paths, now)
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
