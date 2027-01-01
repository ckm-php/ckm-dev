//! The services last left running (`state/desired-services.json`), written only on a user start or
//! stop. A missing file is a first run. One thread, no `.await` between read and write.

use std::fs;
use std::io;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::layout;
use crate::paths::Paths;
use crate::service::spec::ServiceId;

const VERSION: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DesiredFile {
    version: u32,
    running: Vec<ServiceId>,
}

/// The services the user last left running, in the order they were started.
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

/// Records that `id` runs.
pub fn add(paths: &Paths, id: &ServiceId) -> Result<()> {
    let mut running = load(paths)?.unwrap_or_default();
    if running.contains(id) {
        return Ok(());
    }
    running.push(id.clone());
    save(paths, running)
}

/// A stop is the user's choice too.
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

/// Restores `id`'s entry as `before` had it, keeping other entries. With no file before, an empty
/// list is removed, so it stays a first run.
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

        assert_eq!(load(&paths).unwrap(), None);

        add(&paths, &id("mysql")).unwrap();
        add(&paths, &id("nginx")).unwrap();
        add(&paths, &id("mysql")).unwrap();
        assert_eq!(load(&paths).unwrap(), Some(vec![id("mysql"), id("nginx")]));
        let text = fs::read_to_string(paths.desired_services_file()).unwrap();
        assert_eq!(text, "{\"version\":1,\"running\":[\"mysql\",\"nginx\"]}\n");

        remove(&paths, &id("mysql")).unwrap();
        remove(&paths, &id("nginx")).unwrap();
        assert_eq!(load(&paths).unwrap(), Some(Vec::new()));

        fs::remove_file(paths.desired_services_file()).unwrap();
        remove(&paths, &id("nginx")).unwrap();
        assert_eq!(load(&paths).unwrap(), Some(Vec::new()));

        fs::write(
            paths.desired_services_file(),
            b"{\"version\":2,\"running\":[]}",
        )
        .unwrap();
        assert!(load(&paths).is_err());
    }
}
