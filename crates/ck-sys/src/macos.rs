//! macOS process identity through libproc (`proc_pidinfo`, `proc_pidpath`).
//!
//! Linux reads the same facts from `/proc` with safe std code.

use std::ffi::OsStr;
use std::io;
use std::mem;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use crate::unix::{Owner, Pid};

/// The start time of `pid`, in microseconds since the Unix epoch.
///
/// `Ok(None)` when no such process exists or it is a zombie.
pub fn process_start_time(pid: Pid) -> io::Result<Option<u64>> {
    let Some(info) = bsd_info(pid, false)?.filter(|info| info.pbi_status != libc::SZOMB) else {
        return Ok(None);
    };
    let micros = info
        .pbi_start_tvsec
        .checked_mul(1_000_000)
        .and_then(|seconds| seconds.checked_add(info.pbi_start_tvusec))
        .ok_or_else(|| io::Error::other(format!("start time of pid {pid} is out of range")))?;
    Ok(Some(micros))
}

/// Reads the kernel-reported credentials for `pid`, including for an unreaped
/// child that still pins its group. `None` if it no longer exists.
pub fn process_owner(pid: Pid) -> io::Result<Option<Owner>> {
    let Some(short) = short_bsd_info(pid, true)? else {
        return Ok(None);
    };
    // A zombie loses the credential reference the full record reads. Its short
    // record still carries the three uids, which is enough for the identity
    // check made before its process group is cleaned up.
    if short.pbsi_status == libc::SZOMB {
        return Ok(Some(Owner {
            real: short.pbsi_ruid,
            effective: short.pbsi_uid,
            saved: short.pbsi_svuid,
        }));
    }
    match bsd_info(pid, true) {
        Ok(info) => Ok(info.map(|info| Owner {
            real: info.pbi_ruid,
            effective: info.pbi_uid,
            saved: info.pbi_svuid,
        })),
        Err(error) if error.raw_os_error() == Some(libc::EPERM) => {
            // The process may have become a zombie between the two lookups.
            // Only then is the short record an acceptable substitute.
            match short_bsd_info(pid, true)? {
                Some(info) if info.pbsi_status == libc::SZOMB => Ok(Some(Owner {
                    real: info.pbsi_ruid,
                    effective: info.pbsi_uid,
                    saved: info.pbsi_svuid,
                })),
                _ => Err(error),
            }
        }
        Err(error) => Err(error),
    }
}

/// Whether a process group contains exactly its pinned leader and no other
/// pid, including unreaped zombies. A full buffer, an empty result and any
/// extra pid all answer `false`; a failed lookup is an error.
#[allow(
    unsafe_code,
    reason = "libproc has no safe wrapper for process-group membership"
)]
pub(super) fn group_has_only_leader(leader: Pid) -> io::Result<bool> {
    const CAPACITY: usize = 64;
    let mut pids = [0 as libc::pid_t; CAPACITY];
    let size = libc::c_int::try_from(CAPACITY * mem::size_of::<libc::pid_t>())
        .map_err(io::Error::other)?;
    // SAFETY: `pids` is writable, correctly aligned storage for `size` bytes,
    // exactly its capacity of pid_t entries. `proc_listpgrppids` writes at
    // most that many pids and reports how many it wrote.
    let count = unsafe {
        libc::proc_listpgrppids(
            leader.as_raw(),
            pids.as_mut_ptr().cast::<libc::c_void>(),
            size,
        )
    };
    if count < 0 {
        return Err(io::Error::last_os_error());
    }
    let count = usize::try_from(count).map_err(io::Error::other)?;
    if count == 0 || count >= CAPACITY {
        return Ok(false);
    }
    Ok(count == 1 && pids[0] == leader.as_raw())
}

/// Safety contract: calls `proc_pidinfo(PROC_PIDTBSDINFO)` with a zeroed
/// `proc_bsdinfo` owned by this function and its exact size, and reads the
/// struct only when the call reports that it filled all of it.
#[allow(unsafe_code, reason = "libproc has no safe wrapper in std or libc")]
fn bsd_info(pid: Pid, include_exited: bool) -> io::Result<Option<libc::proc_bsdinfo>> {
    // SAFETY: `proc_bsdinfo` holds only integers and integer arrays, for which
    // all-zero bytes are a valid value.
    let mut info: libc::proc_bsdinfo = unsafe { mem::zeroed() };
    let size =
        libc::c_int::try_from(mem::size_of::<libc::proc_bsdinfo>()).map_err(io::Error::other)?;
    let buffer = (&raw mut info).cast::<libc::c_void>();
    // SAFETY: `buffer` points at `info`, which this function owns and which is
    // exactly `size` bytes long.
    // A nonzero argument to PROC_PIDTBSDINFO includes unreaped zombies.
    let written = unsafe {
        libc::proc_pidinfo(
            pid.as_raw(),
            libc::PROC_PIDTBSDINFO,
            u64::from(include_exited),
            buffer,
            size,
        )
    };
    if written <= 0 {
        return gone_or_error();
    }
    if written != size {
        return Err(io::Error::other(format!(
            "proc_pidinfo returned {written} of {size} bytes for pid {pid}"
        )));
    }
    Ok(Some(info))
}

/// Reads the short BSD record, which macOS exempts from the same-user check
/// and which keeps the uids of an unreaped zombie. Live processes use the full
/// record in [`process_owner`] instead.
///
/// Safety contract: calls `proc_pidinfo(PROC_PIDT_SHORTBSDINFO)` with a zeroed
/// `proc_bsdshortinfo` owned by this function and its exact size, and reads the
/// struct only when the call reports that it filled all of it.
#[allow(unsafe_code, reason = "libproc has no safe wrapper in std or libc")]
fn short_bsd_info(pid: Pid, include_exited: bool) -> io::Result<Option<libc::proc_bsdshortinfo>> {
    // SAFETY: `proc_bsdshortinfo` holds only integers and integer arrays, for
    // which all-zero bytes are a valid value.
    let mut info: libc::proc_bsdshortinfo = unsafe { mem::zeroed() };
    let size = libc::c_int::try_from(mem::size_of::<libc::proc_bsdshortinfo>())
        .map_err(io::Error::other)?;
    let buffer = (&raw mut info).cast::<libc::c_void>();
    // SAFETY: `buffer` points at `info`, which this function owns and which is
    // exactly `size` bytes long.
    // A nonzero argument to PROC_PIDT_SHORTBSDINFO includes unreaped zombies.
    let written = unsafe {
        libc::proc_pidinfo(
            pid.as_raw(),
            libc::PROC_PIDT_SHORTBSDINFO,
            u64::from(include_exited),
            buffer,
            size,
        )
    };
    if written <= 0 {
        return gone_or_error();
    }
    if written != size {
        return Err(io::Error::other(format!(
            "proc_pidinfo returned {written} of {size} bytes for pid {pid}"
        )));
    }
    Ok(Some(info))
}

/// The absolute path of the executable that `pid` runs.
///
/// `Ok(None)` when no such process exists.
///
/// Safety contract: calls `proc_pidpath` with a buffer of
/// `PROC_PIDPATHINFO_MAXSIZE` bytes owned by this function, and reads only the
/// length the call returns.
#[allow(unsafe_code, reason = "libproc has no safe wrapper in std or libc")]
pub fn process_exe(pid: Pid) -> io::Result<Option<PathBuf>> {
    let capacity = u32::try_from(libc::PROC_PIDPATHINFO_MAXSIZE).map_err(io::Error::other)?;
    let mut path = vec![0_u8; usize::try_from(capacity).map_err(io::Error::other)?];
    let buffer = path.as_mut_ptr().cast::<libc::c_void>();
    // SAFETY: `buffer` points at `path`, which this function owns and which is
    // exactly `capacity` bytes long.
    let length = unsafe { libc::proc_pidpath(pid.as_raw(), buffer, capacity) };
    if length <= 0 {
        return gone_or_error();
    }
    let length = usize::try_from(length).map_err(io::Error::other)?;
    let Some(bytes) = path.get(..length) else {
        return Err(io::Error::other(format!(
            "proc_pidpath returned a length of {length} for pid {pid}"
        )));
    };
    Ok(Some(PathBuf::from(OsStr::from_bytes(bytes))))
}

/// Maps a failed libproc call: `ESRCH` means the process is gone.
fn gone_or_error<T>() -> io::Result<Option<T>> {
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ESRCH) {
        Ok(None)
    } else {
        Err(error)
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::CommandExt;
    use std::process::Command;
    use std::thread;
    use std::time::{Duration, Instant};

    use super::*;
    use crate::unix::tests::Reap;
    use crate::unix::{ChildExit, Delivery, Signal, child_exit, effective_uid, signal_process};

    #[test]
    fn identity_is_read_while_alive_and_none_once_reaped() {
        let mut child = Reap(Command::new("sleep").arg("30").spawn().unwrap());
        let pid = Pid::new(child.0.id()).unwrap();
        assert!(
            process_start_time(pid)
                .unwrap()
                .is_some_and(|micros| micros > 0)
        );
        let exe = process_exe(pid).unwrap().unwrap();
        assert!(exe.is_absolute() && exe.ends_with("sleep"), "{exe:?}");

        assert_eq!(signal_process(pid, Signal::Term).unwrap(), Delivery::Sent);
        assert!(!child.0.wait().unwrap().success());
        assert_eq!(process_start_time(pid).unwrap(), None);
        assert_eq!(process_exe(pid).unwrap(), None);
    }

    #[test]
    fn owner_is_read_from_an_unreaped_child() {
        let child = Reap(Command::new("sleep").arg("30").spawn().unwrap());
        let pid = Pid::new(child.0.id()).unwrap();
        let owner = process_owner(pid).unwrap().unwrap();
        assert_eq!(owner.effective, effective_uid());

        assert_eq!(signal_process(pid, Signal::Term).unwrap(), Delivery::Sent);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match child_exit(pid).unwrap() {
                ChildExit::Running => {
                    assert!(Instant::now() < deadline, "the child did not exit");
                    thread::sleep(Duration::from_millis(10));
                }
                ChildExit::Unreaped => break,
                ChildExit::NotWaitable => {
                    panic!("the child was reaped before its owner was read")
                }
            }
        }
        assert_eq!(process_owner(pid).unwrap(), Some(owner));
    }

    #[test]
    #[allow(
        unsafe_code,
        reason = "placing a test child in an existing group needs pre_exec"
    )]
    fn a_live_worker_keeps_the_group_from_counting_as_only_the_leader() {
        let leader = Reap(
            Command::new("sleep")
                .arg("30")
                .process_group(0)
                .spawn()
                .unwrap(),
        );
        let leader_pid = Pid::new(leader.0.id()).unwrap();
        let mut worker = Reap({
            let mut command = Command::new("sleep");
            command.arg("30");
            let join_leader_group = move || {
                // SAFETY: `setpgid` touches no Rust memory and only changes the
                // calling child, which has just forked and not yet execed.
                if unsafe { libc::setpgid(0, leader_pid.as_raw()) } == -1 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            };
            // SAFETY: `pre_exec` runs after fork and before exec in the child;
            // the callback owns only a copied pid and raw OS calls.
            unsafe {
                command.pre_exec(join_leader_group);
            }
            command.spawn().unwrap()
        });
        assert!(!group_has_only_leader(leader_pid).unwrap());

        worker.0.kill().unwrap();
        let worker_pid = Pid::new(worker.0.id()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match child_exit(worker_pid).unwrap() {
                ChildExit::Running => {
                    assert!(Instant::now() < deadline, "the worker did not exit");
                    thread::sleep(Duration::from_millis(10));
                }
                ChildExit::Unreaped => break,
                ChildExit::NotWaitable => panic!("the worker was reaped too early"),
            }
        }
        assert!(!group_has_only_leader(leader_pid).unwrap());

        worker.0.wait().unwrap();
        assert!(group_has_only_leader(leader_pid).unwrap());
    }

    #[test]
    fn a_lone_zombie_leader_is_recognized_until_it_is_reaped() {
        let mut leader = Reap(
            Command::new("sleep")
                .arg("30")
                .process_group(0)
                .spawn()
                .unwrap(),
        );
        let pid = Pid::new(leader.0.id()).unwrap();

        assert_eq!(signal_process(pid, Signal::Term).unwrap(), Delivery::Sent);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match child_exit(pid).unwrap() {
                ChildExit::Running => {
                    assert!(Instant::now() < deadline, "the child did not exit");
                    thread::sleep(Duration::from_millis(10));
                }
                ChildExit::Unreaped => break,
                ChildExit::NotWaitable => panic!("the child was reaped too early"),
            }
        }
        assert!(group_has_only_leader(pid).unwrap());

        leader.0.wait().unwrap();
        assert!(!group_has_only_leader(pid).unwrap());
    }
}
