//! Unix process and user calls.

use std::fmt;
use std::fs;
use std::io;
use std::mem::MaybeUninit;

/// A pid safe for `kill(2)` and `killpg(2)`: 0, 1 and values above `i32::MAX` would signal groups
/// or init.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Pid(u32);

impl Pid {
    /// Refuses 0, 1 and values above `i32::MAX`; every later FFI call relies on this.
    pub fn new(raw: u32) -> Result<Self, InvalidPid> {
        match libc::pid_t::try_from(raw) {
            Ok(pid) if pid > 1 => Ok(Self(raw)),
            _ => Err(InvalidPid(raw)),
        }
    }

    /// The raw process id.
    pub fn get(self) -> u32 {
        self.0
    }

    pub(crate) fn as_raw(self) -> libc::pid_t {
        // Lossless: `new` keeps the value in range.
        self.0.cast_signed()
    }
}

impl TryFrom<u32> for Pid {
    type Error = InvalidPid;

    fn try_from(raw: u32) -> Result<Self, Self::Error> {
        Self::new(raw)
    }
}

impl fmt::Display for Pid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// A value that [`Pid::new`] refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidPid(pub u32);

impl fmt::Display for InvalidPid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} is not a process id that may be signalled", self.0)
    }
}

impl std::error::Error for InvalidPid {}

/// The signals ckm-dev sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    Term,
    /// Graceful exit for Nginx and PHP-FPM.
    Quit,
    Int,
    /// Never sent to a protected service.
    Kill,
}

impl Signal {
    fn number(self) -> libc::c_int {
        match self {
            Self::Term => libc::SIGTERM,
            Self::Quit => libc::SIGQUIT,
            Self::Int => libc::SIGINT,
            Self::Kill => libc::SIGKILL,
        }
    }
}

/// Whether a signal reached a process.
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    Sent,
    /// `ESRCH`.
    NoSuchProcess,
}

/// The effective user id of this process.
#[allow(unsafe_code, reason = "std has no call for the effective uid")]
pub fn effective_uid() -> u32 {
    // SAFETY: `geteuid` takes nothing and cannot fail.
    unsafe { libc::geteuid() }
}

/// Opens without following a final link (`ELOOP`) or waiting on a FIFO. Links higher up are
/// followed.
pub fn open_no_follow(path: &std::path::Path) -> io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;

    fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
}

/// Opens a folder without following a final link; use the descriptor, not the path, afterwards.
pub fn open_dir_no_follow(path: &std::path::Path) -> io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;

    fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
}

/// The pid holding a lock that conflicts with a write lock, asked with `F_GETLK`, never taken. The
/// pid may be 0 or -1; only `Some` versus `None` matters. Own locks read `None`.
#[cfg(target_os = "linux")]
#[allow(unsafe_code, reason = "std has no call that queries a record lock")]
pub fn record_lock_holder(file: &fs::File) -> io::Result<Option<i32>> {
    use std::os::fd::AsRawFd;

    // Small constants that fit `c_short`.
    let mut query = libc::flock {
        l_type: libc::F_WRLCK as libc::c_short,
        l_whence: libc::SEEK_SET as libc::c_short,
        l_start: 0,
        l_len: 0,
        l_pid: 0,
    };
    // SAFETY: `file` keeps the descriptor open; `query` is a writable `flock`.
    let result = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETLK, &raw mut query) };
    if result == -1 {
        return Err(io::Error::last_os_error());
    }
    if i32::from(query.l_type) == libc::F_UNLCK {
        Ok(None)
    } else {
        Ok(Some(query.l_pid))
    }
}

/// A process's real, effective and saved user ids.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Owner {
    pub real: u32,
    pub effective: u32,
    pub saved: u32,
}

/// Only `ESRCH` proves absence.
#[allow(
    unsafe_code,
    reason = "std has no non-signalling process existence probe"
)]
pub fn process_exists(pid: Pid) -> io::Result<bool> {
    // SAFETY: `Pid` is a single positive id and signal 0 delivers nothing.
    let result = unsafe { libc::kill(pid.as_raw(), 0) };
    delivery(result).map(|delivery| delivery == Delivery::Sent)
}

/// Reads the kernel-reported credentials for `pid`; `None` if it no longer exists.
#[cfg(target_os = "linux")]
pub fn process_owner(pid: Pid) -> io::Result<Option<Owner>> {
    let status = match fs::read(format!("/proc/{pid}/status")) {
        Ok(status) => status,
        Err(error) if error.kind() == io::ErrorKind::NotFound && !process_exists(pid)? => {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    parse_owner(&status).map(Some).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("/proc/{pid}/status has no valid Uid field"),
        )
    })
}

#[cfg(target_os = "linux")]
fn parse_owner(status: &[u8]) -> Option<Owner> {
    // The process name may be non-UTF-8; decode only the Uid row.
    let uids = status
        .split(|&byte| byte == b'\n')
        .find_map(|line| line.strip_prefix(b"Uid:"))?;
    let mut uids = std::str::from_utf8(uids).ok()?.split_ascii_whitespace();
    Some(Owner {
        real: uids.next()?.parse().ok()?,
        effective: uids.next()?.parse().ok()?,
        saved: uids.next()?.parse().ok()?,
    })
}

#[cfg(target_os = "macos")]
pub use crate::macos::process_owner;

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn process_owner(_pid: Pid) -> io::Result<Option<Owner>> {
    Err(io::ErrorKind::Unsupported.into())
}

/// `setsid`: fails with `EPERM` if this process leads a group, so call it in a child without its
/// own.
#[allow(unsafe_code, reason = "std's `CommandExt::setsid` is unstable")]
pub fn new_session() -> io::Result<()> {
    // SAFETY: `setsid` takes nothing and touches no memory.
    let session = unsafe { libc::setsid() };
    if session == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// A link to `/proc/self/fd` on Linux, `fdesc` on macOS.
const FD_DIR: &str = "/dev/fd";

/// Closes every descriptor of 3 and up, such as an inherited `flock`. Call only while
/// single-threaded and before anything owns such a descriptor. `EBADF` and `EINTR` are ignored.
#[allow(unsafe_code, reason = "std has no call that closes a raw descriptor")]
pub fn close_inherited_fds() -> io::Result<()> {
    let mut fds = Vec::new();
    for entry in fs::read_dir(FD_DIR)? {
        let name = entry?.file_name();
        let fd = name
            .to_str()
            .and_then(|name| name.parse::<libc::c_int>().ok());
        if let Some(fd) = fd.filter(|fd| *fd > libc::STDERR_FILENO) {
            fds.push(fd);
        }
    }
    for fd in fds {
        // SAFETY: no Rust value owns `fd`, and the listing was dropped.
        let result = unsafe { libc::close(fd) };
        if result == -1 {
            let error = io::Error::last_os_error();
            if !matches!(error.raw_os_error(), Some(libc::EBADF | libc::EINTR)) {
                return Err(error);
            }
        }
    }
    Ok(())
}

/// The state of a direct child as seen without reaping it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChildExit {
    Running,
    /// The pid stays pinned while no one else reaps it.
    Unreaped,
    NotWaitable,
}

/// `ECHILD` counts as exited.
pub fn exited_without_reaping(pid: Pid) -> io::Result<bool> {
    child_exit(pid).map(|state| state != ChildExit::Running)
}

/// Checks whether a direct child has exited and is still waitable.
#[allow(unsafe_code, reason = "std has no non-reaping exit check")]
pub fn child_exit(pid: Pid) -> io::Result<ChildExit> {
    // Some kernels leave siginfo untouched when WNOHANG finds nothing.
    let mut info = MaybeUninit::<libc::siginfo_t>::zeroed();
    let options = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
    // SAFETY: `info` is writable, aligned storage and `pid` is a positive id.
    let result = unsafe { libc::waitid(libc::P_PID, pid.get(), info.as_mut_ptr(), options) };
    if result == -1 {
        let error = io::Error::last_os_error();
        return if error.raw_os_error() == Some(libc::ECHILD) {
            Ok(ChildExit::NotWaitable)
        } else {
            Err(error)
        };
    }
    // SAFETY: zero is valid for `siginfo_t`, and `waitid` wrote it or left it zeroed.
    let info = unsafe { info.assume_init() };
    // SAFETY: after `WEXITED` or zeroed storage, `si_pid` is readable.
    let reported = unsafe { info.si_pid() };
    match reported {
        0 => Ok(ChildExit::Running),
        reported if reported == pid.as_raw() => Ok(ChildExit::Unreaped),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "waitid returned an unexpected pid",
        )),
    }
}

/// The actual process group of `pid` (`getpgid`).
#[allow(unsafe_code, reason = "std has no process group lookup")]
pub fn process_group(pid: Pid) -> io::Result<Pid> {
    // SAFETY: `getpgid` touches no memory and `Pid` is valid.
    let group = unsafe { libc::getpgid(pid.as_raw()) };
    if group == -1 {
        return Err(io::Error::last_os_error());
    }
    group_id(group)
}

/// The caller's actual process group (`getpgrp`).
#[allow(unsafe_code, reason = "std has no call for the caller's process group")]
pub fn own_process_group() -> io::Result<Pid> {
    // SAFETY: `getpgrp` takes nothing and touches no memory.
    let group = unsafe { libc::getpgrp() };
    group_id(group)
}

/// `killpg(0)` hits our own group and `killpg(1)` init.
fn group_id(group: libc::pid_t) -> io::Result<Pid> {
    Pid::new(group.cast_unsigned())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "unsafe process group id"))
}

/// The caller must have checked `pid` is still the process it means.
#[allow(
    unsafe_code,
    reason = "std can only send SIGKILL, through `Child::kill`"
)]
pub fn signal_process(pid: Pid, signal: Signal) -> io::Result<Delivery> {
    let (target, number) = (pid.as_raw(), signal.number());
    // SAFETY: `kill` touches no memory and `Pid` is one positive id other than init.
    let result = unsafe { libc::kill(target, number) };
    delivery(result)
}

/// Reaches the service and its children; the same identity rule as [`signal_process`] applies.
#[allow(unsafe_code, reason = "std has no call that signals a process group")]
pub fn signal_group(pid: Pid, signal: Signal) -> io::Result<Delivery> {
    let (group, number) = (pid.as_raw(), signal.number());
    // SAFETY: `killpg` touches no memory and `Pid` excludes 0 and 1.
    let result = unsafe { libc::killpg(group, number) };
    delivery(result)
}

/// For a verified, unreaped leader. macOS `killpg` returns `EPERM` for a zombie-only group: treated
/// as gone only if a probe shows just the leader.
#[cfg(target_os = "macos")]
pub fn signal_group_after_owner_check(pid: Pid, signal: Signal) -> io::Result<Delivery> {
    match signal_group(pid, signal) {
        Err(error) if error.raw_os_error() == Some(libc::EPERM) => {
            match crate::macos::group_has_only_leader(pid) {
                Ok(true) => Ok(Delivery::NoSuchProcess),
                Ok(false) | Err(_) => Err(error),
            }
        }
        other => other,
    }
}

/// A zombie group already reports `ESRCH` here.
#[cfg(not(target_os = "macos"))]
pub fn signal_group_after_owner_check(pid: Pid, signal: Signal) -> io::Result<Delivery> {
    signal_group(pid, signal)
}

/// `ESRCH` means the target is gone.
fn delivery(result: libc::c_int) -> io::Result<Delivery> {
    if result == 0 {
        return Ok(Delivery::Sent);
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ESRCH) {
        Ok(Delivery::NoSuchProcess)
    } else {
        Err(error)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::process::{Child, Command};
    use std::thread;
    use std::time::{Duration, Instant};

    use super::*;

    /// Kills a test child if a test fails before reaping it.
    pub(crate) struct Reap(pub(crate) Child);

    impl Drop for Reap {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[cfg(target_os = "linux")]
    const HOLD_LOCK_FILE: &str = "CK_SYS_TEST_HOLD_LOCK";

    /// Not a test: run as a child, because own locks never show to `F_GETLK`.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "a helper the record lock test runs in a child"]
    #[allow(unsafe_code, reason = "std has no call that takes a record lock")]
    fn hold_a_record_lock() {
        use std::io::Read as _;
        use std::os::fd::AsRawFd;

        let Some(path) = std::env::var_os(HOLD_LOCK_FILE) else {
            return;
        };
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .unwrap();
        let lock = libc::flock {
            l_type: libc::F_WRLCK as libc::c_short,
            l_whence: libc::SEEK_SET as libc::c_short,
            l_start: 0,
            l_len: 0,
            l_pid: 0,
        };
        // SAFETY: `file` keeps the descriptor open; `lock` is only read.
        let result = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETLK, &raw const lock) };
        assert_eq!(result, 0, "{}", io::Error::last_os_error());
        println!("locked");
        let _ = io::stdin().read_to_end(&mut Vec::new());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn record_lock_holder_sees_only_another_process() {
        use std::io::{BufRead as _, BufReader};
        use std::process::Stdio;

        let path = std::env::temp_dir().join(format!(
            "ck-sys-record-lock-{}-{:?}",
            std::process::id(),
            thread::current().id()
        ));
        fs::write(&path, b"").unwrap();
        let query = || record_lock_holder(&fs::File::open(&path).unwrap()).unwrap();
        assert_eq!(query(), None, "nothing holds a fresh file");

        let mut child = Reap(
            Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "unix::tests::hold_a_record_lock",
                    "--ignored",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env(HOLD_LOCK_FILE, &path)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let stdout = BufReader::new(child.0.stdout.take().unwrap());
        let mut lines = stdout.lines();
        assert!(
            // The harness's "test ... " has no line end yet.
            lines.any(|line| line.unwrap().ends_with("locked")),
            "the child never took the lock"
        );
        let holder = i32::try_from(child.0.id()).unwrap();
        assert_eq!(query(), Some(holder));

        drop(child.0.stdin.take());
        assert!(child.0.wait().unwrap().success());
        assert_eq!(query(), None, "the lock goes with its process");
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn pid_refuses_values_that_kill_treats_specially() {
        let too_large = u32::try_from(i32::MAX).unwrap() + 1;
        for raw in [0, 1, too_large, u32::MAX] {
            assert_eq!(Pid::new(raw), Err(InvalidPid(raw)));
        }
        let own = std::process::id();
        assert_eq!(Pid::new(own).map(Pid::get), Ok(own));
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn owner_is_read_while_a_child_is_live_and_none_once_reaped() {
        let uid = effective_uid();
        let mut child = Reap(Command::new("/bin/sleep").arg("30").spawn().unwrap());
        let pid = Pid::new(child.0.id()).unwrap();
        assert_eq!(
            process_owner(pid).unwrap(),
            Some(Owner {
                real: uid,
                effective: uid,
                saved: uid,
            })
        );
        child.0.kill().unwrap();
        child.0.wait().unwrap();
        assert_eq!(process_owner(pid).unwrap(), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn owner_parser_reads_only_the_uid_row() {
        assert_eq!(
            parse_owner(b"Name:\t\xff\nUid:\t1000\t1001\t1002\t1003\n"),
            Some(Owner {
                real: 1000,
                effective: 1001,
                saved: 1002,
            })
        );
        assert_eq!(parse_owner(b"Uid:\t1000\t1001\n"), None);
    }

    #[test]
    fn exit_probe_leaves_the_child_reapable() {
        let mut child = Reap(Command::new("sleep").arg("30").spawn().unwrap());
        let pid = Pid::new(child.0.id()).unwrap();
        assert!(!exited_without_reaping(pid).unwrap());
        assert_eq!(signal_process(pid, Signal::Term).unwrap(), Delivery::Sent);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !exited_without_reaping(pid).unwrap() {
            assert!(Instant::now() < deadline, "the child did not exit");
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(child.0.wait().unwrap().signal(), Some(libc::SIGTERM));
        assert!(exited_without_reaping(pid).unwrap(), "ECHILD means exited");
    }

    #[test]
    fn group_lookups_distinguish_inherited_and_new_groups() {
        let ours = own_process_group().unwrap();
        let own_pid = Pid::new(std::process::id()).unwrap();
        assert_eq!(process_group(own_pid).unwrap(), ours);
        let member = Reap(Command::new("sleep").arg("30").spawn().unwrap());
        let member_pid = Pid::new(member.0.id()).unwrap();
        assert_eq!(process_group(member_pid).unwrap(), ours);

        let mut leader = Reap(
            Command::new("sleep")
                .arg("30")
                .process_group(0)
                .spawn()
                .unwrap(),
        );
        let leader_pid = Pid::new(leader.0.id()).unwrap();
        assert_ne!(leader_pid, ours);
        assert_eq!(process_group(leader_pid).unwrap(), leader_pid);
        leader.0.kill().unwrap();
        leader.0.wait().unwrap();
        assert_eq!(
            process_group(leader_pid).unwrap_err().raw_os_error(),
            Some(libc::ESRCH)
        );
    }

    #[test]
    fn signals_reach_a_live_child_and_report_a_reaped_one_as_gone() {
        // A zombie still accepts signals, so check after `wait`.
        let mut child = Reap(Command::new("sleep").arg("30").spawn().unwrap());
        let pid = Pid::new(child.0.id()).unwrap();
        assert_eq!(signal_process(pid, Signal::Term).unwrap(), Delivery::Sent);
        assert_eq!(child.0.wait().unwrap().signal(), Some(libc::SIGTERM));
        assert_eq!(
            signal_process(pid, Signal::Term).unwrap(),
            Delivery::NoSuchProcess
        );

        let mut leader = Reap(
            Command::new("sleep")
                .arg("30")
                .process_group(0)
                .spawn()
                .unwrap(),
        );
        let group = Pid::new(leader.0.id()).unwrap();
        assert_eq!(signal_group(group, Signal::Term).unwrap(), Delivery::Sent);
        assert_eq!(leader.0.wait().unwrap().signal(), Some(libc::SIGTERM));
        assert_eq!(
            signal_group(group, Signal::Term).unwrap(),
            Delivery::NoSuchProcess
        );
    }
}
