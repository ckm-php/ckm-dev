//! The system trust store (round 23, D30): the local CA installed under
//! one fixed name, on an explicit sync, never at service start.
//!
//! The contract every future round keeps:
//!
//! - The CA is installed only as `ck-dev-ca.crt` in the system's local
//!   folder, only by the `trust-apply` helper flag, and only after the
//!   caller proved the file carries our `.test`-only CA profile
//!   (`ck_certs::validate_ca_profile`): a local user cannot make root
//!   trust an arbitrary certificate, because the profile a planted file
//!   must match can only ever speak for `.test`.
//! - Removal is the user's: `ck trust remove` takes the file back out and
//!   refreshes the bundle. Firefox keeps its own store either way; that
//!   import stays a documented manual step.

use std::{fs, io, path::Path, path::PathBuf, process::Command};

use crate::error::{Error, Result};
use crate::paths::Paths;

/// The one file name CK Dev owns in the system's local certificate folder.
pub const INSTALLED_NAME: &str = "ck-dev-ca.crt";

/// Debian and Ubuntu's local certificate folder, merged into the system
/// bundle by `update-ca-certificates`.
#[cfg(target_os = "linux")]
pub const SYSTEM_CA_DIR: &str = "/usr/local/share/ca-certificates";

/// Where the installed CA lives.
#[cfg(target_os = "linux")]
pub fn installed_path() -> PathBuf {
    Path::new(SYSTEM_CA_DIR).join(INSTALLED_NAME)
}

/// What a sync would find, for `ck trust status` and the app's notice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustStatus {
    /// The installed CA is byte-for-byte the profile's own.
    Current,
    /// A file is installed but it is not this profile's CA (another
    /// profile's, or a stale one).
    NeedsSync,
    /// Nothing is installed under our name.
    NotInstalled,
}

/// Whether the system store holds exactly this profile's CA. Reading the
/// installed file needs no elevation: the folder is world-readable.
#[cfg(target_os = "linux")]
pub fn status(paths: &Paths) -> TrustStatus {
    let Ok(installed) = fs::read(installed_path()) else {
        return TrustStatus::NotInstalled;
    };
    match fs::read(paths.ca_cert_file()) {
        Ok(ours) if ours == installed => TrustStatus::Current,
        _ => TrustStatus::NeedsSync,
    }
}

/// Copies already-validated CA bytes into the system's local folder and
/// refreshes the bundle. Runs as root, from the `trust-apply` helper. The
/// bytes are the ones the caller read once and proved against the
/// `.test`-only profile — this never re-opens any path, so nothing can
/// change under the source between the check and the write, and a local
/// user cannot make root trust anything wider.
#[cfg(target_os = "linux")]
pub fn install(bytes: &[u8]) -> Result<()> {
    let installed = installed_path();
    let dir = installed
        .parent()
        .ok_or_else(|| Error::Internal(format!("{} has no parent folder", installed.display())))?;
    // Same folder, same name, hidden temporary: the bundle never sees a
    // half-written certificate, and the rename is atomic.
    let tmp = dir.join(format!(".{INSTALLED_NAME}.ck-new"));
    fs::write(&tmp, bytes).map_err(|e| Error::io("write", &tmp, e))?;
    fs::rename(&tmp, &installed).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        Error::io("install", &installed, e)
    })?;
    refresh_bundle()
}

/// Removes the installed CA and refreshes the bundle. Runs as root, from
/// the `trust-remove` helper. The file goes by name: a foreign file at
/// CK Dev's reserved name is exactly the thing worth removing.
#[cfg(target_os = "linux")]
pub fn remove() -> Result<()> {
    let installed = installed_path();
    match fs::remove_file(&installed) {
        Ok(()) => refresh_bundle(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::io("remove", &installed, e)),
    }
}

/// Merges the local folder into the system bundle. `update-ca-certificates`
/// is Debian and Ubuntu's tool; a system without it is outside this
/// round's host list (D26), and the error says so.
#[cfg(target_os = "linux")]
fn refresh_bundle() -> Result<()> {
    match Command::new("update-ca-certificates").status() {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(Error::Internal(format!(
            "update-ca-certificates did not finish (exit {}); \
             run it by hand to complete the change",
            status.code().unwrap_or(-1),
        ))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Err(Error::Internal(
            "update-ca-certificates is not installed; this round supports \
             Debian and Ubuntu (D26)"
                .to_owned(),
        )),
        Err(e) => Err(Error::os("run update-ca-certificates", e)),
    }
}
