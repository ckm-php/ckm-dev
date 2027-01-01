//! macOS process identity through libproc; Linux reads the same from `/proc`.

use std::ffi::OsStr;
use std::io;
use std::mem;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use crate::unix::{Owner, Pid};

/// Microseconds since the epoch; `Ok(None)` for no process or a zombie.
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

/// Also reads an unreaped child that still pins its group.
pub fn process_owner(pid: Pid) -> io::Result<Option<Owner>> {
    let Some(short) = short_bsd_info(pid, true)? else {
        return Ok(None);
    };
    // A zombie loses the full record's credentials; the short record keeps the uids.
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
            // It may have become a zombie between the lookups.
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

/// Only the leader left, with no other pid, zombies included. A full buffer or empty result is
/// `false`.
#[allow(
    unsafe_code,
    reason = "libproc has no safe wrapper for process-group membership"
)]
pub(super) fn group_has_only_leader(leader: Pid) -> io::Result<bool> {
    const CAPACITY: usize = 64;
    let mut pids = [0 as libc::pid_t; CAPACITY];
    let size = libc::c_int::try_from(CAPACITY * mem::size_of::<libc::pid_t>())
        .map_err(io::Error::other)?;
    // SAFETY: `pids` is writable, aligned storage of exactly `size` bytes; at most that is written.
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

#[allow(unsafe_code, reason = "libproc has no safe wrapper in std or libc")]
fn bsd_info(pid: Pid, include_exited: bool) -> io::Result<Option<libc::proc_bsdinfo>> {
    // SAFETY: `proc_bsdinfo` is all integers, so all-zero is valid.
    let mut info: libc::proc_bsdinfo = unsafe { mem::zeroed() };
    let size =
        libc::c_int::try_from(mem::size_of::<libc::proc_bsdinfo>()).map_err(io::Error::other)?;
    let buffer = (&raw mut info).cast::<libc::c_void>();
    // SAFETY: `buffer` points at `info`, owned here and `size` bytes long.
    // A nonzero argument includes unreaped zombies.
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

/// The short record skips the same-user check and keeps a zombie's uids.
#[allow(unsafe_code, reason = "libproc has no safe wrapper in std or libc")]
fn short_bsd_info(pid: Pid, include_exited: bool) -> io::Result<Option<libc::proc_bsdshortinfo>> {
    // SAFETY: `proc_bsdshortinfo` is all integers, so all-zero is valid.
    let mut info: libc::proc_bsdshortinfo = unsafe { mem::zeroed() };
    let size = libc::c_int::try_from(mem::size_of::<libc::proc_bsdshortinfo>())
        .map_err(io::Error::other)?;
    let buffer = (&raw mut info).cast::<libc::c_void>();
    // SAFETY: `buffer` points at `info`, owned here and `size` bytes long.
    // A nonzero argument includes unreaped zombies.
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

/// `Ok(None)` when no such process.
#[allow(unsafe_code, reason = "libproc has no safe wrapper in std or libc")]
pub fn process_exe(pid: Pid) -> io::Result<Option<PathBuf>> {
    let capacity = u32::try_from(libc::PROC_PIDPATHINFO_MAXSIZE).map_err(io::Error::other)?;
    let mut path = vec![0_u8; usize::try_from(capacity).map_err(io::Error::other)?];
    let buffer = path.as_mut_ptr().cast::<libc::c_void>();
    // SAFETY: `buffer` points at `path`, owned here and `capacity` bytes long.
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

/// `ESRCH` means the process is gone.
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
                // SAFETY: `setpgid` touches no memory and only changes this freshly forked child.
                if unsafe { libc::setpgid(0, leader_pid.as_raw()) } == -1 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            };
            // SAFETY: runs between fork and exec; it holds only a copied pid and raw calls.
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
