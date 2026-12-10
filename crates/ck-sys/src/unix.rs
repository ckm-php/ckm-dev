//! Unix process and user calls: the effective uid, sessions, descriptors and
//! signals.

use std::fmt;
use std::fs;
use std::io;
use std::mem::MaybeUninit;

/// A process id that is safe to pass to `kill(2)` and `killpg(2)`.
///
/// `kill` gives special meaning to some values, so `Pid` refuses them:
/// 0 signals the caller's own process group, 1 is init, and anything above
/// `i32::MAX` becomes a negative `pid_t` (-1 signals every process the user
/// owns; other negative values signal a whole group).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Pid(u32);

impl Pid {
    /// Checks `raw` and wraps it. Refuses 0, 1 and values above `i32::MAX`.
    ///
    /// Safety contract: pure; every later FFI call relies on this check.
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

    /// The id as the `pid_t` that libc takes.
    pub(crate) fn as_raw(self) -> libc::pid_t {
        // Lossless: `new` keeps the value in `2..=i32::MAX`.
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
    /// `SIGTERM`: ask the process to exit.
    Term,
    /// `SIGQUIT`: graceful exit for servers that use it (Nginx, PHP-FPM).
    Quit,
    /// `SIGINT`: interrupt.
    Int,
    /// `SIGKILL`: cannot be caught. Never sent to a protected service.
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
    /// The kernel accepted the signal.
    Sent,
    /// No such process or group exists (`ESRCH`).
    NoSuchProcess,
}

/// The effective user id of this process.
///
/// Safety contract: wraps `geteuid`, which takes no arguments, touches no
/// memory and cannot fail.
#[allow(unsafe_code, reason = "std has no call for the effective uid")]
pub fn effective_uid() -> u32 {
    // SAFETY: `geteuid` takes no arguments, touches no memory and cannot fail.
    unsafe { libc::geteuid() }
}

/// Opens `path` for reading without following a symbolic link as its last
/// component (`O_NOFOLLOW`: a link fails with `ELOOP`) and without waiting
/// on a FIFO or device (`O_NONBLOCK`), so the caller can check what it
/// opened with `File::metadata` before reading it. Links in the folders
/// above the last component are still followed.
pub fn open_no_follow(path: &std::path::Path) -> io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;

    fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
}

/// Opens the folder at `path` without following a symbolic link as its last
/// component (`O_DIRECTORY | O_NOFOLLOW`): a link or anything else that is
/// not a folder fails (Linux reports a link as `ENOTDIR` here). The caller
/// then checks what it holds with `File::metadata` and reaches the folder's
/// entries through the descriptor, never through the path again.
pub fn open_dir_no_follow(path: &std::path::Path) -> io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;

    fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
}

/// Whether another process holds a POSIX record lock (`fcntl`) that would
/// conflict with a write lock over the whole of `file`: `Some` with the
/// holder's pid as the kernel reports it, else `None`. It only asks
/// (`F_GETLK`) and never takes a lock, so a read-only descriptor is enough.
/// Record locks are kernel-wide, so a holder inside a snap or flatpak
/// sandbox is seen too. Only `Some` against `None` means anything: the pid
/// is 0 for a holder in another pid namespace and -1 for an open-file lock.
/// A lock this process holds itself never conflicts and reads as `None`.
#[cfg(target_os = "linux")]
#[allow(unsafe_code, reason = "std has no call that queries a record lock")]
pub fn record_lock_holder(file: &fs::File) -> io::Result<Option<i32>> {
    use std::os::fd::AsRawFd;

    // `F_WRLCK` and `SEEK_SET` are small constants that fit `c_short`.
    let mut query = libc::flock {
        l_type: libc::F_WRLCK as libc::c_short,
        l_whence: libc::SEEK_SET as libc::c_short,
        l_start: 0,
        l_len: 0,
        l_pid: 0,
    };
    // SAFETY: the descriptor is open for as long as `file` is borrowed, and
    // `query` is a valid, writable `flock` that `F_GETLK` only fills in.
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

/// Probes a single pid without delivering a signal. Only `ESRCH` proves
/// absence: permission and other errors leave its existence unverified.
#[allow(
    unsafe_code,
    reason = "std has no non-signalling process existence probe"
)]
pub fn process_exists(pid: Pid) -> io::Result<bool> {
    // SAFETY: Pid guarantees a single positive process id, and signal 0
    // checks existence/permission without delivering a signal.
    let result = unsafe { libc::kill(pid.as_raw(), 0) };
    delivery(result).map(|delivery| delivery == Delivery::Sent)
}

/// Reads the kernel-reported credentials for `pid`; `None` if it no longer
/// exists.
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
    // The process name can contain non-UTF-8 bytes; decode only the Uid row.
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

/// Makes this process the leader of a new session and process group, detached
/// from any controlling terminal (`setsid`).
///
/// Fails with `EPERM` when this process already leads a process group, which
/// is the case for a command typed in a shell; call it only in a child spawned
/// without its own group.
///
/// Safety contract: wraps `setsid`, which takes no arguments and touches no
/// memory; the error comes from `errno`.
#[allow(unsafe_code, reason = "std's `CommandExt::setsid` is unstable")]
pub fn new_session() -> io::Result<()> {
    // SAFETY: `setsid` takes no arguments and touches no memory.
    let session = unsafe { libc::setsid() };
    if session == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// The folder that lists this process's open descriptors: on Linux a link to
/// `/proc/self/fd`, on macOS the `fdesc` file system.
const FD_DIR: &str = "/dev/fd";

/// Closes every descriptor above standard error (3 and up) that this process
/// holds, such as a caller's `flock` inherited by a detached child.
///
/// It lists `FD_DIR` into a list first and closes the listing before closing
/// anything, so the listing's own descriptor is never closed under it; that
/// number then fails with `EBADF`, which is ignored.
///
/// Call it only while the process has one thread and nothing in it owns a
/// descriptor of 3 or above, as at the very start of `main`: a Rust value that
/// owns one of them would be left holding a closed number.
///
/// Safety contract: wraps `close` on numbers read from the listing. Closing a
/// number that no Rust value owns touches no memory; `EBADF` and `EINTR` (the
/// descriptor is released either way, so it is not retried) are not errors.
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
        // SAFETY: `close` touches no memory, and the caller guarantees that no
        // Rust value owns `fd`; the listing that also used a number here was
        // dropped when the loop above ended.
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
    /// The exited child still pins its pid, provided no other caller reaps it.
    Unreaped,
    /// `ECHILD`: this pid is no longer waitable by the caller.
    NotWaitable,
}

/// Whether a direct child has exited, without reaping it. `ECHILD` counts as
/// exited. Use [`child_exit`] if you also need to know whether the pid is pinned.
pub fn exited_without_reaping(pid: Pid) -> io::Result<bool> {
    child_exit(pid).map(|state| state != ChildExit::Running)
}

/// Checks whether a direct child has exited and is still waitable.
#[allow(unsafe_code, reason = "std has no non-reaping exit check")]
pub fn child_exit(pid: Pid) -> io::Result<ChildExit> {
    // Some kernels leave siginfo untouched when WNOHANG finds no exit.
    let mut info = MaybeUninit::<libc::siginfo_t>::zeroed();
    let options = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
    // SAFETY: `info` is writable, correctly aligned storage for a siginfo_t,
    // and Pid guarantees `pid` is a positive, representable process id.
    let result = unsafe { libc::waitid(libc::P_PID, pid.get(), info.as_mut_ptr(), options) };
    if result == -1 {
        let error = io::Error::last_os_error();
        return if error.raw_os_error() == Some(libc::ECHILD) {
            Ok(ChildExit::NotWaitable)
        } else {
            Err(error)
        };
    }
    // SAFETY: zero is valid for the fields of siginfo_t, and `waitid` either
    // wrote a valid child result or left the zero-initialized storage intact.
    let info = unsafe { info.assume_init() };
    // SAFETY: a nonzero pid here can only come from a child exit (WEXITED);
    // a zero-initialized siginfo_t also has a readable, zero si_pid.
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

/// The actual process group of `pid` (`getpgid`). A missing process or a
/// group id that cannot safely be signalled is an error.
#[allow(unsafe_code, reason = "std has no process group lookup")]
pub fn process_group(pid: Pid) -> io::Result<Pid> {
    // SAFETY: `getpgid` touches no memory, and `Pid` wraps a valid pid_t.
    let group = unsafe { libc::getpgid(pid.as_raw()) };
    if group == -1 {
        return Err(io::Error::last_os_error());
    }
    group_id(group)
}

/// The caller's actual process group (`getpgrp`). A group id that cannot
/// safely be signalled is an error.
#[allow(unsafe_code, reason = "std has no call for the caller's process group")]
pub fn own_process_group() -> io::Result<Pid> {
    // SAFETY: `getpgrp` takes no arguments and touches no memory.
    let group = unsafe { libc::getpgrp() };
    group_id(group)
}

/// Uses [`Pid::new`]'s 0 and 1 exclusions: `killpg(0)` would signal our own
/// group and `killpg(1)` would signal init.
fn group_id(group: libc::pid_t) -> io::Result<Pid> {
    Pid::new(group.cast_unsigned())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "unsafe process group id"))
}

/// Sends `signal` to the single process `pid` (`kill(pid, sig)`).
///
/// The caller must have checked that `pid` is still the process it means:
/// an owned child that has not been reaped, or an adopted process whose
/// identity was re-checked immediately before.
///
/// Safety contract: wraps `kill`, which touches no memory. [`Pid`] guarantees a
/// positive `pid_t` other than 1, so the call can never reach a group, every
/// process of the user, or init.
#[allow(
    unsafe_code,
    reason = "std can only send SIGKILL, through `Child::kill`"
)]
pub fn signal_process(pid: Pid, signal: Signal) -> io::Result<Delivery> {
    let (target, number) = (pid.as_raw(), signal.number());
    // SAFETY: `kill` touches no memory, and `Pid` makes `target` a single
    // positive pid other than init.
    let result = unsafe { libc::kill(target, number) };
    delivery(result)
}

/// Sends `signal` to the process group whose leader is `pid` (`killpg`).
///
/// Services are spawned as leaders of their own group, so this reaches the
/// service and every child it started. The same identity rule as
/// [`signal_process`] applies to the leader.
///
/// Safety contract: wraps `killpg`, which touches no memory. [`Pid`] excludes
/// 0, which would signal the caller's own group, and 1.
#[allow(unsafe_code, reason = "std has no call that signals a process group")]
pub fn signal_group(pid: Pid, signal: Signal) -> io::Result<Delivery> {
    let (group, number) = (pid.as_raw(), signal.number());
    // SAFETY: `killpg` touches no memory, and `Pid` keeps `group` away from 0
    // (the caller's own group) and 1.
    let result = unsafe { libc::killpg(group, number) };
    delivery(result)
}

/// Sends `signal` to a group whose leader the caller has verified and already
/// confirmed as an unreaped child with [`child_exit`].
///
/// On macOS, POSIX `killpg` returns `EPERM` when the group has no signallable
/// live member; an unreaped zombie leader is skipped. For pre-reap cleanup
/// that means the group is already gone, but only when a read-only membership
/// probe confirms that the lone pinned leader is all that remains. Every
/// other result, including a failed probe, keeps the original error.
///
/// This is not the general group kill: a live leader must still report a real
/// signal error, even if its credentials changed after the caller's check.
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

/// The cleanup wrapper is a direct pass-through where a zombie group still
/// reports `ESRCH`, so no probe is needed.
#[cfg(not(target_os = "macos"))]
pub fn signal_group_after_owner_check(pid: Pid, signal: Signal) -> io::Result<Delivery> {
    signal_group(pid, signal)
}

/// Maps the return value of `kill` or `killpg`; `ESRCH` means the target is gone.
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

    /// Kills and reaps a test child when a test fails before reaping it, so no
    /// `sleep` outlives the run. `Child::kill` after a reap is a harmless error.
    pub(crate) struct Reap(pub(crate) Child);

    impl Drop for Reap {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// The file the [`hold_a_record_lock`] child locks.
    #[cfg(target_os = "linux")]
    const HOLD_LOCK_FILE: &str = "CK_SYS_TEST_HOLD_LOCK";

    /// Not a test: [`record_lock_holder_sees_only_another_process`] runs it
    /// in a child of this test binary, because a lock this process took
    /// would not show to its own query. It takes the write lock, says so,
    /// and keeps it until its stdin closes.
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
        // SAFETY: the descriptor is open while `file` lives, and `lock` is a
        // valid `flock` that `F_SETLK` only reads.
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
            // The harness's own "test … " has no line end yet.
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
        // A zombie still accepts signals, so "gone" is checked only after `wait`.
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
