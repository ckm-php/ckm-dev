//! Process identity, to tell a pid from a later reuse (D20): the start time, plus the boot id on
//! Linux, and the process's user (the uids on Unix, the token SID on Windows). Unix re-checks it
//! before every signal, though a small race remains. Windows adopts only a protected service,
//! through its named Job, and holds the process open, so its pid cannot be reused while adopted.

use std::io;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[cfg(unix)]
use ck_sys::unix::{self, Owner, Pid};
#[cfg(windows)]
use ck_sys::windows::{JobQuery, ProcessHandle};

use crate::error::{Error, Result};

/// The identity of one process, as seen at spawn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessIdentity {
    /// Compared for equality only. Linux: clock ticks since boot; macOS: microseconds since the
    /// Unix epoch; Windows: the creation time in 100 ns units since 1601 (`FILETIME`).
    pub start_time: u64,
    /// For diagnostics only, never for verification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exe: Option<PathBuf>,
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

#[cfg(test)]
mod windows_rule_tests {
    use super::*;

    fn unread<T>() -> io::Result<T> {
        panic!("read after a proven mismatch")
    }

    fn denied<T>() -> io::Result<T> {
        Err(io::ErrorKind::PermissionDenied.into())
    }

    fn recorded(start_time: u64) -> ProcessIdentity {
        ProcessIdentity {
            start_time,
            exe: None,
            boot_id: None,
        }
    }

    #[test]
    fn a_windows_process_must_run_from_its_recorded_creation_under_our_user_in_its_job() {
        let expected = recorded(133_000_000_000_000_000);
        let created = expected.start_time;
        let running = || Ok(false);
        let yes = || Ok(true);
        assert_eq!(
            windows_mismatch(&expected, running, || Ok(created), yes, yes).unwrap(),
            None
        );
        assert_eq!(
            windows_mismatch(&expected, running, || Ok(created), yes, || Ok(false)).unwrap(),
            Some("it is not in its Job")
        );
        assert_eq!(
            windows_mismatch(&expected, running, || Ok(created), || Ok(false), unread).unwrap(),
            Some("it belongs to another user")
        );
        assert_eq!(
            windows_mismatch(&expected, running, || Ok(created + 1), unread, unread).unwrap(),
            Some("it started at a different time")
        );
        assert_eq!(
            windows_mismatch(&expected, yes, unread, unread, unread).unwrap(),
            Some("it is no longer running")
        );
    }

    /// A read that fails leaves the process unverifiable, whichever read it is.
    #[test]
    fn a_failed_windows_read_is_never_proof_of_exit() {
        let expected = recorded(7);
        let results = [
            windows_mismatch(&expected, denied, unread, unread, unread),
            windows_mismatch(&expected, || Ok(false), denied, unread, unread),
            windows_mismatch(&expected, || Ok(false), || Ok(7), denied, unread),
            windows_mismatch(&expected, || Ok(false), || Ok(7), || Ok(true), denied),
        ];
        for result in results {
            assert!(matches!(
                classify(result.map_err(|error| Error::os("inspect a service process", error))),
                IdentityCheck::Unverifiable(Error::Os { source, .. })
                    if source.kind() == io::ErrorKind::PermissionDenied
            ));
        }
    }

    /// Job names are per session: without one, only a process that is provably not ours is gone.
    #[test]
    fn a_missing_job_is_proof_only_once_no_process_of_ours_runs_at_the_pid() {
        let expected = recorded(7);
        let running = || Ok(false);
        assert!(ours_without_job(&expected, running, || Ok(7), || Ok(true)).unwrap());
        assert!(!ours_without_job(&expected, || Ok(true), unread, unread).unwrap());
        assert!(!ours_without_job(&expected, running, || Ok(8), unread).unwrap());
        assert!(!ours_without_job(&expected, running, || Ok(7), || Ok(false)).unwrap());
        for result in [
            ours_without_job(&expected, denied, unread, unread),
            ours_without_job(&expected, running, denied, unread),
            ours_without_job(&expected, running, || Ok(7), denied),
        ] {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        }
    }

    #[test]
    fn only_a_record_well_before_the_boot_is_from_an_earlier_boot() {
        const HOUR: u64 = 36_000_000_000;
        let boot = 133_000_000_000_000_000;
        assert!(recorded_before_boot(&recorded(boot - HOUR - 1), Some(boot)));
        assert!(recorded_before_boot(&recorded(0), Some(boot)));
        for start in [boot - HOUR, boot - 1, boot, boot + HOUR] {
            assert!(
                !recorded_before_boot(&recorded(start), Some(boot)),
                "{start}"
            );
        }
        assert!(!recorded_before_boot(&recorded(0), None), "no boot time");
        assert!(!recorded_before_boot(&recorded(u64::MAX), Some(boot)));
    }

    #[test]
    fn a_windows_pid_that_is_not_a_multiple_of_4_is_forged() {
        assert!(![0, 4, 8, 1_000_004].into_iter().any(forged_windows_pid));
        assert!([1, 2, 3, 4_097].into_iter().all(forged_windows_pid));
    }
}

/// An observation, not permission to adopt or signal.
#[cfg(unix)]
pub fn read(pid: Pid) -> Result<Option<ProcessIdentity>> {
    let Some(start_time) = os::start_time(pid)? else {
        return Ok(None);
    };
    let boot_id = boot_id()?;
    // Not representable in the JSON record.
    let exe = os::executable(pid).filter(|path| path.to_str().is_some());
    // The pid may have been reused meanwhile.
    if os::start_time(pid)? != Some(start_time) {
        return Ok(None);
    }
    Ok(Some(ProcessIdentity {
        start_time,
        exe,
        boot_id,
    }))
}

/// An observation at spawn, not permission to adopt or signal. The caller holds the child's own
/// handle, so the pid is still the child's.
#[cfg(windows)]
pub fn read(pid: u32) -> Result<Option<ProcessIdentity>> {
    let inspect = |error| Error::os("inspect a new service process", error);
    let Some(process) = ProcessHandle::open(pid).map_err(inspect)? else {
        return Ok(None);
    };
    if process.has_exited().map_err(inspect)? {
        return Ok(None);
    }
    Ok(Some(ProcessIdentity {
        start_time: process.creation_time().map_err(inspect)?,
        exe: None,
        boot_id: None,
    }))
}

#[derive(Debug)]
pub enum IdentityCheck {
    Same,
    /// The recorded process is no longer live at this pid under our user (on Windows, also in its
    /// Job).
    Gone(&'static str),
    /// An inspection failed; we cannot tell whether the process is still ours.
    Unverifiable(Error),
}

impl IdentityCheck {
    /// Only [`IdentityCheck::Same`] is `Ok`; a proven mismatch is [`Error::IdentityMismatch`].
    fn into_result(self, pid: u32) -> Result<()> {
        match self {
            Self::Same => Ok(()),
            Self::Gone(reason) => Err(Error::IdentityMismatch {
                pid,
                reason: reason.to_owned(),
            }),
            Self::Unverifiable(error) => Err(error),
        }
    }
}

/// D20 on Windows, each read made only when the ones before it pass: still running, the recorded
/// creation time, the supervisor's user, inside its Job. A failed read is an error (unverifiable),
/// never proof of exit.
#[cfg(any(windows, test))]
pub(super) fn windows_mismatch(
    expected: &ProcessIdentity,
    exited: impl FnOnce() -> io::Result<bool>,
    creation_time: impl FnOnce() -> io::Result<u64>,
    same_user: impl FnOnce() -> io::Result<bool>,
    in_job: impl FnOnce() -> io::Result<bool>,
) -> io::Result<Option<&'static str>> {
    if exited()? {
        return Ok(Some("it is no longer running"));
    }
    if creation_time()? != expected.start_time {
        return Ok(Some("it started at a different time"));
    }
    if !same_user()? {
        return Ok(Some("it belongs to another user"));
    }
    if !in_job()? {
        return Ok(Some("it is not in its Job"));
    }
    Ok(None)
}

/// Windows gives only multiples of 4, and `OpenProcess` ignores the low two bits, so any other
/// recorded pid would open its neighbour: the record is forged.
#[cfg(any(windows, test))]
pub(super) fn forged_windows_pid(pid: u32) -> bool {
    !pid.is_multiple_of(4)
}

/// With no Job to check: still running, from the recorded creation time, as our user. A failed
/// read is an error, never proof that it is not ours.
#[cfg(any(windows, test))]
pub(super) fn ours_without_job(
    expected: &ProcessIdentity,
    exited: impl FnOnce() -> io::Result<bool>,
    creation_time: impl FnOnce() -> io::Result<u64>,
    same_user: impl FnOnce() -> io::Result<bool>,
) -> io::Result<bool> {
    Ok(windows_mismatch(expected, exited, creation_time, same_user, || Ok(true))?.is_none())
}

/// No process started before the computer did still runs. The margin covers a small clock step
/// forward after the record, which moves the computed boot time but not the recorded creation time.
/// `boot` is in the same units as [`ProcessIdentity::start_time`] on Windows.
#[cfg(any(windows, test))]
pub(super) fn recorded_before_boot(expected: &ProcessIdentity, boot: Option<u64>) -> bool {
    /// One hour in 100 ns units.
    const MARGIN: u64 = 36_000_000_000;
    boot.is_some_and(|boot| expected.start_time.saturating_add(MARGIN) < boot)
}

/// A recorded protected service opened for adoption (Windows). The process handle keeps its pid
/// from being reused; the Job handle, query-only, keeps the Job's name for the next supervisor.
#[cfg(windows)]
#[derive(Debug)]
pub struct Pinned {
    pid: u32,
    process: ProcessHandle,
    job: JobQuery,
}

#[cfg(windows)]
impl Pinned {
    /// `Ok(Err(reason))` when the recorded process is provably gone or the record is forged; any
    /// other failure is unverifiable. The Job comes first: the service holds its own handle to
    /// it, so its name stays while the service runs. Job names are per session and records per
    /// user, though, so a missing name is proof only once the pid holds no process of ours from
    /// the recorded creation time.
    pub fn open(
        pid: u32,
        job_name: &str,
        expected: &ProcessIdentity,
    ) -> Result<std::result::Result<Self, &'static str>> {
        if forged_windows_pid(pid) {
            return Ok(Err("its recorded pid is not one Windows gives"));
        }
        let Some(job) =
            JobQuery::open(job_name).map_err(|error| Error::os("open a service's Job", error))?
        else {
            return Self::without_job(pid, expected);
        };
        // Ours keeps the name while our service runs, so another owner means ours is gone.
        if !job
            .owned_by_current_user()
            .map_err(|error| Error::os("read the owner of a service's Job", error))?
        {
            return Ok(Err("its Job belongs to another user"));
        }
        let Some(process) =
            ProcessHandle::open(pid).map_err(|error| Error::os("open a service process", error))?
        else {
            return Ok(Err("it is no longer running"));
        };
        Ok(Ok(Self { pid, process, job }))
    }

    /// No Job of that name in this session. It may still run in another session of ours, under a
    /// name this one cannot see; then the record stays and nothing is adopted or signalled.
    fn without_job(
        pid: u32,
        expected: &ProcessIdentity,
    ) -> Result<std::result::Result<Self, &'static str>> {
        const GONE: &str = "its Job is gone, so it is no longer running";
        let inspect = |error| Error::os("inspect a service process without its Job", error);
        let ours = ProcessHandle::open(pid).and_then(|process| match process {
            None => Ok(false),
            Some(process) => ours_without_job(
                expected,
                || process.has_exited(),
                || process.creation_time(),
                || process.runs_as_current_user(),
            ),
        });
        // A refusal is unverifiable, since an elevated process of ours may refuse us, unless the
        // record is from before the computer started, such as a pid another user's process took
        // after a restart.
        let ours = match ours {
            Err(_) if recorded_before_boot(expected, ck_sys::windows::boot_time()) => false,
            ours => ours.map_err(inspect)?,
        };
        if ours {
            return Err(Error::Internal(format!(
                "process {pid} is ours and from the recorded start, but its Job is not visible \
                 from this session; stop it from the session that started it"
            )));
        }
        Ok(Err(GONE))
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Only [`IdentityCheck::Same`] permits adopting it or launching its stop command.
    pub fn check(&self, expected: &ProcessIdentity) -> IdentityCheck {
        classify(
            windows_mismatch(
                expected,
                || self.process.has_exited(),
                || self.process.creation_time(),
                || self.process.runs_as_current_user(),
                || self.process.is_in(&self.job),
            )
            .map_err(|error| Error::os("inspect a service process", error)),
        )
    }

    /// Like [`Pinned::check`], but as an error.
    pub fn verify(&self, expected: &ProcessIdentity) -> Result<()> {
        self.check(expected).into_result(self.pid)
    }
}

/// Never reads the executable path; only [`IdentityCheck::Same`] permits signalling.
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

/// Like [`check`], but as an error.
#[cfg(unix)]
pub fn verify(pid: Pid, expected: &ProcessIdentity) -> Result<()> {
    check(pid, expected).into_result(pid.get())
}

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

    /// `None` when gone or a zombie.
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
        // A zombie has exited.
        Ok((!matches!(stat.state, 'Z' | 'X')).then_some(stat.start_ticks))
    }

    #[derive(Debug, PartialEq, Eq)]
    struct Stat {
        state: char,
        start_ticks: u64,
    }

    /// Parses `/proc/<pid>/stat`: the command name may hold spaces and `)`, so parse after the last
    /// `)`.
    fn parse_stat(stat: &[u8]) -> Option<Stat> {
        let close = stat.iter().rposition(|&byte| byte == b')')?;
        let rest = std::str::from_utf8(stat.get(close + 1..)?).ok()?;
        let mut fields = rest.split_ascii_whitespace();
        let state = fields.next()?.chars().next()?;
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

/// Not targets (D17): nothing is adopted.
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
