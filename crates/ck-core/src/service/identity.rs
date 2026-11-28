//! Process identity: what tells one process from a later one with the same pid.
//!
//! - **Linux:** the start time from `/proc/<pid>/stat` (clock ticks since boot)
//!   and the boot id from `/proc/sys/kernel/random/boot_id`.
//! - **macOS:** the start time from `ck_sys::macos::process_start_time`
//!   (microseconds since the epoch). No boot id.
//! - **Windows:** not used. Services live and die with their Job, are never
//!   adopted, and are signalled only through Job handles.
//!
//! On Unix, verification also checks that the process still belongs to the
//! supervisor's effective uid. The executable path is only for diagnostics.
//! Identity is re-checked immediately before every adopted-process signal,
//! but a small race between the check and delivery remains.

#[cfg(unix)]
use std::io;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[cfg(unix)]
use ck_sys::unix::{self, Owner, Pid};

#[cfg(unix)]
use crate::error::{Error, Result};

/// The identity of one process, as seen at spawn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessIdentity {
    /// Opaque platform start time; compared for equality only.
    pub start_time: u64,
    /// Best-effort executable path for diagnostics; never used to verify.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exe: Option<PathBuf>,
    /// Linux only; `None` elsewhere.
    pub boot_id: Option<String>,
}

#[cfg(test)]
mod record_tests {
    use super::*;

    #[test]
    fn executable_is_optional_without_changing_existing_records() {
        let old = serde_json::json!({
            "start_time": 42,
            "boot_id": null,
            "exe": "/bin/sleep",
        });
        let identity: ProcessIdentity = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(serde_json::to_value(&identity).unwrap(), old);

        let without_exe = serde_json::json!({"start_time": 42, "boot_id": null});
        let identity: ProcessIdentity = serde_json::from_value(without_exe.clone()).unwrap();
        assert_eq!(serde_json::to_value(&identity).unwrap(), without_exe);
        assert!(
            serde_json::from_value::<ProcessIdentity>(
                serde_json::json!({"start_time": 42, "boot_id": null, "extra": 1})
            )
            .is_err()
        );
    }
}

/// The identity of the live process `pid`; `Ok(None)` when it has exited.
/// This records an observation, not permission to adopt or signal the process.
#[cfg(unix)]
pub fn read(pid: Pid) -> Result<Option<ProcessIdentity>> {
    let Some(start_time) = os::start_time(pid)? else {
        return Ok(None);
    };
    let boot_id = boot_id()?;
    // A non-UTF-8 path cannot be written to the JSON record either.
    let exe = os::executable(pid).filter(|path| path.to_str().is_some());
    // Do not record an executable obtained after the original pid was reused.
    if os::start_time(pid)? != Some(start_time) {
        return Ok(None);
    }
    Ok(Some(ProcessIdentity {
        start_time,
        exe,
        boot_id,
    }))
}

/// Whether a PID still identifies the service we are allowed to manage.
#[cfg(unix)]
#[derive(Debug)]
pub enum IdentityCheck {
    Same,
    /// The recorded process is no longer live at this pid under our user.
    Gone(&'static str),
    /// An inspection failed; we cannot tell whether the process is still ours.
    Unverifiable(Error),
}

/// Checks the recorded start time, boot id and current owner without reading
/// the executable path. Only [`IdentityCheck::Same`] permits signalling.
#[cfg(unix)]
pub fn check(pid: Pid, expected: &ProcessIdentity) -> IdentityCheck {
    check_with_owner(pid, expected, unix::process_owner)
}

#[cfg(unix)]
pub(super) fn check_with_owner(
    pid: Pid,
    expected: &ProcessIdentity,
    read_owner: impl FnOnce(Pid) -> io::Result<Option<Owner>>,
) -> IdentityCheck {
    classify(check_mismatch(pid, expected, read_owner))
}

/// Like [`check`], but reports a mismatch or an inspection failure as an error.
#[cfg(unix)]
pub fn verify(pid: Pid, expected: &ProcessIdentity) -> Result<()> {
    match check(pid, expected) {
        IdentityCheck::Same => Ok(()),
        IdentityCheck::Gone(reason) => Err(Error::IdentityMismatch {
            pid: pid.get(),
            reason: reason.to_owned(),
        }),
        IdentityCheck::Unverifiable(error) => Err(error),
    }
}

#[cfg(unix)]
fn classify(mismatch: Result<Option<&'static str>>) -> IdentityCheck {
    match mismatch {
        Ok(None) => IdentityCheck::Same,
        Ok(Some(reason)) => IdentityCheck::Gone(reason),
        Err(error) => IdentityCheck::Unverifiable(error),
    }
}

#[cfg(unix)]
fn check_mismatch(
    pid: Pid,
    expected: &ProcessIdentity,
    read_owner: impl FnOnce(Pid) -> io::Result<Option<Owner>>,
) -> Result<Option<&'static str>> {
    let Some(start_time) = os::start_time(pid)? else {
        return Ok(Some("it is no longer running"));
    };
    if boot_id()? != expected.boot_id {
        return Ok(Some("the computer has restarted since it was recorded"));
    }
    if start_time != expected.start_time {
        return Ok(Some("it started at a different time"));
    }
    let Some(owner) =
        read_owner(pid).map_err(|error| Error::os("read the owner of a process", error))?
    else {
        return Ok(Some("it is no longer running"));
    };
    if let Some(reason) = owner_mismatch(owner, unix::effective_uid()) {
        return Ok(Some(reason));
    }
    // Catch an exit or pid reuse during the credential lookup.
    if os::start_time(pid)? != Some(start_time) {
        return Ok(Some("it is no longer running"));
    }
    Ok(None)
}

#[cfg(unix)]
pub(super) fn owner_mismatch(owner: Owner, uid: u32) -> Option<&'static str> {
    (owner.real != uid || owner.effective != uid).then_some("it belongs to another user")
}

#[cfg(target_os = "linux")]
fn boot_id() -> Result<Option<String>> {
    const BOOT_ID: &str = "/proc/sys/kernel/random/boot_id";
    std::fs::read_to_string(BOOT_ID)
        .map(|id| Some(id.trim().to_owned()))
        .map_err(|error| Error::io("read", BOOT_ID, error))
}

#[cfg(all(unix, not(target_os = "linux")))]
fn boot_id() -> Result<Option<String>> {
    Ok(None)
}

#[cfg(target_os = "linux")]
mod os {
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};

    use ck_sys::unix::{Pid, process_exists};

    use crate::error::{Error, Result};

    fn proc_dir(pid: Pid) -> PathBuf {
        Path::new("/proc").join(pid.to_string())
    }

    pub(super) fn executable(pid: Pid) -> Option<PathBuf> {
        fs::read_link(proc_dir(pid).join("exe")).ok()
    }

    /// The start time in clock ticks since boot; `None` when the process is
    /// gone or a zombie.
    pub(super) fn start_time(pid: Pid) -> Result<Option<u64>> {
        let path = proc_dir(pid).join("stat");
        start_time_from(fs::read(&path), &path, || process_exists(pid))
    }

    fn start_time_from(
        bytes: io::Result<Vec<u8>>,
        path: &Path,
        exists: impl FnOnce() -> io::Result<bool>,
    ) -> Result<Option<u64>> {
        let bytes = match bytes {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if !exists().map_err(|error| Error::os("check whether a process exists", error))? {
                    return Ok(None);
                }
                return Err(Error::io("read", path, error));
            }
            Err(error) => return Err(Error::io("read", path, error)),
        };
        let stat = parse_stat(&bytes).ok_or_else(|| {
            Error::Internal(format!("{} has an unexpected format", path.display()))
        })?;
        // A zombie has exited and only waits to be reaped.
        Ok((!matches!(stat.state, 'Z' | 'X')).then_some(stat.start_ticks))
    }

    #[derive(Debug, PartialEq, Eq)]
    struct Stat {
        state: char,
        start_ticks: u64,
    }

    /// Parses `/proc/<pid>/stat` (`proc_pid_stat(5)`). The command name
    /// (field 2) may hold spaces, `)` and bytes that are not UTF-8, so parsing
    /// starts after the last `)`: field 3 is the state, field 22 the start time.
    fn parse_stat(stat: &[u8]) -> Option<Stat> {
        let close = stat.iter().rposition(|&byte| byte == b')')?;
        let rest = std::str::from_utf8(stat.get(close + 1..)?).ok()?;
        let mut fields = rest.split_ascii_whitespace();
        let state = fields.next()?.chars().next()?;
        // Skip fields 4 to 21.
        let start_ticks = fields.nth(18)?.parse().ok()?;
        Some(Stat { state, start_ticks })
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::service::identity::{IdentityCheck, classify};

        #[test]
        fn hidden_procfs_entry_is_not_proof_of_exit() {
            let path = Path::new("/proc/test/stat");
            let missing = || Err(io::ErrorKind::NotFound.into());
            for existence in [Ok(true), Err(io::ErrorKind::PermissionDenied.into())] {
                assert!(matches!(
                    classify(start_time_from(missing(), path, || existence).map(|_| None)),
                    IdentityCheck::Unverifiable(_)
                ));
            }
            assert_eq!(
                start_time_from(missing(), path, || Ok(false)).unwrap(),
                None
            );
        }

        #[test]
        fn stat_is_parsed_after_the_last_parenthesis() {
            let stat = b"4242 (a) (b) S 1 4242 4242 0 -1 4194304 120 0 0 0 1 0 0 0 20 0 1 0 \
                98765 2265088 200 18446744073709551615 1 1 0 0 0 0 0 0 0 0 0 0 17 2 0 0\n";
            assert_eq!(
                parse_stat(stat),
                Some(Stat {
                    state: 'S',
                    start_ticks: 98765
                })
            );

            assert_eq!(parse_stat(b"4242 (a) (b) S 1 4242"), None);
            assert_eq!(parse_stat(b"4242 no parenthesis S 1"), None);
        }
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use std::io;
    use std::process::{Child, Command};
    use std::time::{Duration, Instant};

    use super::*;

    struct Sleeper(Child);

    impl Drop for Sleeper {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn identity_ignores_executable_but_checks_time_and_exit() {
        let mut child = {
            let _spawns = crate::test_support::spawn_guard();
            Sleeper(Command::new("/bin/sleep").arg("30").spawn().unwrap())
        };
        let pid = Pid::new(child.0.id()).unwrap();
        let mut identity = read(pid).unwrap().unwrap();
        for exe in [Some(PathBuf::from("/not/the/same/executable")), None] {
            identity.exe = exe;
            verify(pid, &identity).unwrap();
        }

        let wrong_start = ProcessIdentity {
            start_time: identity.start_time.wrapping_add(1),
            ..identity.clone()
        };
        assert!(matches!(
            verify(pid, &wrong_start),
            Err(Error::IdentityMismatch { reason, .. }) if reason == "it started at a different time"
        ));

        #[cfg(target_os = "linux")]
        {
            let wrong_boot = ProcessIdentity {
                boot_id: Some("another boot".to_owned()),
                ..identity.clone()
            };
            assert!(matches!(
                verify(pid, &wrong_boot),
                Err(Error::IdentityMismatch { reason, .. })
                    if reason == "the computer has restarted since it was recorded"
            ));
        }

        child.0.kill().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !unix::exited_without_reaping(pid).unwrap() {
            assert!(Instant::now() < deadline, "the child did not exit");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(matches!(check(pid, &identity), IdentityCheck::Gone(_)));
        child.0.wait().unwrap();
        assert!(matches!(check(pid, &identity), IdentityCheck::Gone(_)));
    }

    #[test]
    fn inspection_errors_are_not_mistaken_for_a_gone_process() {
        for kind in [io::ErrorKind::PermissionDenied, io::ErrorKind::InvalidData] {
            let error = Error::os("read the owner of a process", kind.into());
            assert!(matches!(
                classify(Err(error)),
                IdentityCheck::Unverifiable(Error::Os { source, .. }) if source.kind() == kind
            ));
        }
    }

    #[test]
    fn both_real_and_effective_uids_must_match() {
        let ours = Owner {
            real: 1000,
            effective: 1000,
            saved: 1000,
        };
        assert_eq!(owner_mismatch(ours, 1000), None);
        for owner in [
            Owner { real: 1001, ..ours },
            Owner {
                effective: 1001,
                ..ours
            },
        ] {
            assert!(matches!(
                classify(Ok(owner_mismatch(owner, 1000))),
                IdentityCheck::Gone("it belongs to another user")
            ));
        }
    }
}

#[cfg(target_os = "macos")]
mod os {
    use std::path::PathBuf;

    use ck_sys::macos;
    use ck_sys::unix::Pid;

    use crate::error::{Error, Result};

    pub(super) fn executable(pid: Pid) -> Option<PathBuf> {
        macos::process_exe(pid).ok().flatten()
    }

    pub(super) fn start_time(pid: Pid) -> Result<Option<u64>> {
        macos::process_start_time(pid)
            .map_err(|error| Error::os("read the start time of a process", error))
    }
}

/// Other Unix systems are not targets (D17): nothing is ever adopted there.
#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
mod os {
    use std::path::PathBuf;

    use ck_sys::unix::Pid;

    use crate::error::{Error, Result};

    pub(super) fn executable(_pid: Pid) -> Option<PathBuf> {
        None
    }

    pub(super) fn start_time(_pid: Pid) -> Result<Option<u64>> {
        Err(Error::Internal(
            "process identity is not supported on this OS".to_owned(),
        ))
    }
}
