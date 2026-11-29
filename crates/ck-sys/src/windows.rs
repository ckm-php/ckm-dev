//! Windows security, named-pipe and process calls.

use std::ffi::{OsStr, OsString, c_void};
use std::fs::{File, OpenOptions};
use std::io;
use std::mem;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Component, Path, Prefix};
use std::ptr;

use tokio::net::windows::named_pipe::{NamedPipeClient, NamedPipeServer, ServerOptions};
use tokio::process::Child;
use windows_sys::Win32::Foundation::{
    ERROR_NO_MORE_FILES, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS, FALSE, GENERIC_ALL, GENERIC_WRITE,
    HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, LocalFree, SetHandleInformation,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
    SDDL_REVISION_1, SE_FILE_OBJECT, SE_KERNEL_OBJECT, SE_OBJECT_TYPE,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, EqualSid, GetAce,
    GetSecurityDescriptorControl, GetTokenInformation, INHERIT_ONLY_ACE, INHERITED_ACE,
    OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SE_DACL_PROTECTED, SECURITY_ATTRIBUTES,
    TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateDirectoryW, DELETE, FILE_APPEND_DATA, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DELETE_CHILD,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
    FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, FILE_WRITE_EA, GetFinalPathNameByHandleW, READ_CONTROL,
    VOLUME_NAME_GUID, WRITE_DAC, WRITE_OWNER,
};
use windows_sys::Win32::System::Console::{
    GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_BASIC_LIMIT_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Pipes::{GetNamedPipeClientProcessId, GetNamedPipeServerProcessId};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, OpenThread,
    PROCESS_QUERY_LIMITED_INFORMATION, ResumeThread, THREAD_SUSPEND_RESUME,
};
use windows_sys::core::PWSTR;

/// Process creation flags for `Command::creation_flags`, so that `ck-core`
/// needs no `windows-sys` of its own.
pub use windows_sys::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CREATE_SUSPENDED,
};

/// Every instance of a pipe is in use; a client retries. A `u32`, while
/// `io::Error::raw_os_error` gives an `i32`.
pub use windows_sys::Win32::Foundation::ERROR_PIPE_BUSY;

// These ACE types live behind a windows-sys feature this crate doesn't use.
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
const ACCESS_DENIED_ACE_TYPE: u8 = 1;
const ACCESS_DENIED_OBJECT_ACE_TYPE: u8 = 6;
const ACCESS_DENIED_CALLBACK_ACE_TYPE: u8 = 10;
const ACCESS_DENIED_CALLBACK_OBJECT_ACE_TYPE: u8 = 12;

// Include DELETE_CHILD: a writable parent can let someone replace a child
// even when the child's own DACL grants no access.
const DIRECTORY_MUTATION: u32 = GENERIC_ALL
    | GENERIC_WRITE
    | DELETE
    | WRITE_DAC
    | WRITE_OWNER
    | FILE_WRITE_DATA
    | FILE_APPEND_DATA
    | FILE_WRITE_EA
    | FILE_WRITE_ATTRIBUTES
    | FILE_DELETE_CHILD;

// On a directory FILE_APPEND_DATA means FILE_ADD_SUBDIRECTORY and
// FILE_WRITE_DATA means FILE_ADD_FILE. A default local volume root may grant
// both to Authenticated Users; creating a new sibling cannot replace or
// retarget an existing ancestor.
const CREATE_RIGHTS: u32 = FILE_APPEND_DATA | FILE_WRITE_DATA;

// Modern system-drive roots also grant Authenticated Users Modify. Its other
// mutation bits act on the root object itself: a mounted volume root cannot
// be deleted or renamed, and none of them grants deletion, ownership or
// access-rule changes to an existing child.
const ROOT_ONLY_MUTATION: u32 = DELETE | FILE_WRITE_EA | FILE_WRITE_ATTRIBUTES;
const ROOT_SAFE_MUTATION: u32 = CREATE_RIGHTS | ROOT_ONLY_MUTATION;
const MUTATION_BEYOND_ROOT_SAFE: u32 = DIRECTORY_MUTATION & !ROOT_SAFE_MUTATION;

/// LocalSystem, BUILTIN\Administrators and TrustedInstaller, the accounts
/// besides the current user that a trusted ancestor admits.
const SYSTEM_SID: &str = "S-1-5-18";
const ADMINISTRATORS_SID: &str = "S-1-5-32-544";
const TRUSTED_INSTALLER_SID: &str =
    "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";

/// The current user's SID in string form (`S-1-5-21-…`), from the process token.
///
/// Safety contract: opens this process's token with `TOKEN_QUERY`, sizes and
/// reads `TokenUser` into a buffer owned by this function, converts the SID
/// with `ConvertSidToStringSidW`, and frees that string with `LocalFree`. The
/// token handle is owned and closed on every path.
pub fn current_user_sid() -> io::Result<String> {
    ProcessUser::current()?.sid_string()
}

/// Creates an instance of the pipe `name` (`\\.\pipe\…`) that only the current
/// user can open.
///
/// - The descriptor is `O:<current SID>D:P(A;;GA;;;<current SID>)`: the
///   current user owns it, and its protected DACL has one allow entry. The
///   explicit owner is what a client checks; without it an elevated process
///   would give the pipe to Administrators.
/// - Remote clients are rejected, and the handle is not inheritable.
/// - `first_instance` makes creation fail when the name already exists, so
///   another process cannot have squatted on it.
///
/// It must run inside a tokio runtime with I/O enabled. Outside one, tokio
/// 1.54 panics: its docs say it returns an error, but registering the pipe
/// calls `Handle::current()`, which panics.
///
/// Safety contract: builds the security descriptor with
/// `ConvertStringSecurityDescriptorToSecurityDescriptorW`, keeps it alive for
/// tokio's `create_with_security_attributes_raw` call (which requires a valid
/// `SECURITY_ATTRIBUTES` pointer), then frees it with `LocalFree`.
#[allow(
    unsafe_code,
    reason = "tokio takes a pipe's SECURITY_ATTRIBUTES only through an unsafe fn"
)]
pub fn private_pipe_server(name: &str, first_instance: bool) -> io::Result<NamedPipeServer> {
    let sid = current_user_sid()?;
    let descriptor = security_descriptor(&format!("O:{sid}D:P(A;;GA;;;{sid})"))?;
    let mut attributes = SECURITY_ATTRIBUTES {
        nLength: size_u32::<SECURITY_ATTRIBUTES>()?,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: FALSE,
    };
    let mut options = ServerOptions::new();
    options
        .reject_remote_clients(true)
        .first_pipe_instance(first_instance);
    let attributes_ptr = (&raw mut attributes).cast::<c_void>();
    // SAFETY: `attributes_ptr` points at a valid SECURITY_ATTRIBUTES whose
    // descriptor is owned by `descriptor`, which is dropped only after the call.
    let server = unsafe { options.create_with_security_attributes_raw(name, attributes_ptr) };
    drop(descriptor);
    server
}

/// Whether the client connected to `pipe` runs as the current user (token SID).
///
/// Safety contract: reads the client's process id with
/// `GetNamedPipeClientProcessId`, opens that process with
/// `PROCESS_QUERY_LIMITED_INFORMATION` and its token with `TOKEN_QUERY`,
/// compares the `TokenUser` SID with `EqualSid`, and closes both owned handles
/// on every path. The pipe handle is only borrowed.
#[allow(
    unsafe_code,
    reason = "GetNamedPipeClientProcessId has no safe wrapper"
)]
pub fn pipe_client_is_current_user(pipe: &NamedPipeServer) -> io::Result<bool> {
    let mut pid = 0_u32;
    // SAFETY: the pipe handle is borrowed from `pipe`, which outlives the call,
    // and `pid` is a local out-parameter.
    let found = unsafe { GetNamedPipeClientProcessId(pipe.as_raw_handle(), &raw mut pid) };
    if found == FALSE {
        return Err(io::Error::last_os_error());
    }
    runs_as_current_user(pid)
}

/// Whether the server end of `pipe` runs as the current user (token SID), and
/// the pipe itself is owned by the current user.
///
/// The owner check does not depend on the server's process id, so a server
/// that exits and has its id reused between the two reads still fails it.
///
/// Safety contract: as [`pipe_client_is_current_user`], starting from
/// `GetNamedPipeServerProcessId`; the owner is read from the borrowed pipe
/// handle with `GetSecurityInfo`.
#[allow(
    unsafe_code,
    reason = "GetNamedPipeServerProcessId has no safe wrapper"
)]
pub fn pipe_server_is_current_user(pipe: &NamedPipeClient) -> io::Result<bool> {
    let mut pid = 0_u32;
    // SAFETY: the pipe handle is borrowed from `pipe`, which outlives the call,
    // and `pid` is a local out-parameter.
    let found = unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &raw mut pid) };
    if found == FALSE {
        return Err(io::Error::last_os_error());
    }
    if !runs_as_current_user(pid)? {
        return Ok(false);
    }
    let pipe_security = SecurityInfo::read(pipe.as_raw_handle(), SE_KERNEL_OBJECT)?;
    Ok(pipe_security.owner_is(&ProcessUser::current()?))
}

/// Compares the token user of process `pid` with this process's.
///
/// Opening the peer process works the same from both ends (a client cannot
/// impersonate its server) and never changes the calling thread's token, which
/// on a tokio thread would leak into other tasks. A peer that cannot be opened
/// is an error, which callers treat as a refusal.
fn runs_as_current_user(pid: u32) -> io::Result<bool> {
    let peer = ProcessUser::of_pid(pid)?;
    Ok(ProcessUser::current()?.same_user(&peer))
}

/// Creates one private folder. The parent must exist; an existing folder
/// is never changed. Callers must have a trusted path to the parent.
///
/// The creation call sets the current user as owner and a protected DACL (no entries
/// inherited from the parent) that gives full control to the current user,
/// SYSTEM and Administrators only, and is inherited by every file and folder
/// inside. The explicit owner matters on an elevated token, whose new objects
/// may otherwise be owned by Administrators and fail [`is_private_dir`].
#[allow(
    unsafe_code,
    reason = "std cannot pass a security descriptor when creating a folder"
)]
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing folder name"))?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    // Canonicalizing the parent gives Win32 a verbatim path, including for
    // directories beyond MAX_PATH. The last component must not exist yet.
    let wide_path = wide_nul(std::fs::canonicalize(parent)?.join(name).as_os_str())?;
    let sid = current_user_sid()?;
    let descriptor = security_descriptor(&format!(
        "O:{sid}D:P(A;OICI;FA;;;{sid})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)"
    ))?;

    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_u32::<SECURITY_ATTRIBUTES>()?,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: FALSE,
    };
    // SAFETY: the NUL-terminated path, SECURITY_ATTRIBUTES and its descriptor
    // all remain alive for the call.
    let created = unsafe { CreateDirectoryW(wide_path.as_ptr(), &raw const attributes) };
    if created == FALSE {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Whether this entry is a Windows reparse point, such as a junction.
pub fn is_reparse_point(meta: &std::fs::Metadata) -> bool {
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// Checks one ancestor without following a reparse point at its final
/// component. Call from the volume root down so its parents are already
/// trusted. The owner and any ACE granting mutation must be trusted, even in
/// an inherited DACL. A local volume root may grant others only the
/// create-subdirectory and create-file rights, plus the root-object rights
/// that a default system-drive ACL carries with Modify. Unsupported ACEs fail
/// closed.
pub fn is_trusted_ancestor(path: &Path) -> io::Result<bool> {
    let dir = open_for_security(path)?;
    if !is_real_dir(&dir.metadata()?) {
        return Ok(false);
    }
    let security = SecurityInfo::read(dir.as_raw_handle(), SE_FILE_OBJECT)?;
    let own = current_user_sid()?;
    let trusted = |sid: &str| {
        sid == own || sid == SYSTEM_SID || sid == ADMINISTRATORS_SID || sid == TRUSTED_INSTALLER_SID
    };
    if security.owner.is_null() || !trusted(&sid_to_string(security.owner)?) {
        return Ok(false);
    }
    let local_root = is_local_volume_root(&dir, path)?;
    Ok(security.aces()?.is_some_and(|aces| {
        aces.iter().all(|ace| {
            if ace.flags & INHERIT_ONLY_ACE != 0 {
                // This ACE cannot grant access here. Check it where inherited.
                return true;
            }
            match ace.kind {
                ACCESS_ALLOWED_ACE_TYPE => {
                    !unsafe_ancestor_mutation(ace.mask, local_root)
                        || ace.allowed_sid.as_deref().is_some_and(trusted)
                }
                ACCESS_DENIED_ACE_TYPE
                | ACCESS_DENIED_OBJECT_ACE_TYPE
                | ACCESS_DENIED_CALLBACK_ACE_TYPE
                | ACCESS_DENIED_CALLBACK_OBJECT_ACE_TYPE => true,
                _ => false,
            }
        })
    }))
}

/// Whether an allow ACE gives an untrusted SID a mutation right this ancestor
/// must not grant. Only a verified local volume root may grant the create
/// rights and root-object Modify bits; every other mutation is refused
/// everywhere.
fn unsafe_ancestor_mutation(mask: u32, local_root: bool) -> bool {
    mask & DIRECTORY_MUTATION != 0 && !(local_root && (mask & MUTATION_BEYOND_ROOT_SAFE) == 0)
}

/// Whether the opened directory really is a local volume root. A drive letter
/// alone is not enough: a mapped drive or `SUBST` alias can look like `X:\`.
/// The handle's final GUID path must be exactly a volume root with no
/// components under it.
fn is_local_volume_root(dir: &File, path: &Path) -> io::Result<bool> {
    if !has_local_volume_root_shape(path) {
        return Ok(false);
    }
    match final_guid_path(dir.as_raw_handle()) {
        Ok(final_path) => Ok(is_volume_guid_root(&final_path)),
        // A mapped drive has no volume GUID. It simply does not qualify for
        // the root exception; its ACL still has to pass the normal check.
        Err(error) if error.raw_os_error() == Some(ERROR_PATH_NOT_FOUND as i32) => Ok(false),
        Err(error) => Err(error),
    }
}

/// Whether `path` has the shape of a disk or verbatim-disk volume root, not a
/// UNC share or any nested directory. The handle check above still decides
/// whether that letter is a real local volume.
fn has_local_volume_root_shape(path: &Path) -> bool {
    let mut components = path.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return false;
    };
    matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        && matches!(components.next(), Some(Component::RootDir))
        && components.next().is_none()
}

/// The final path of `handle` as a volume GUID path.
///
/// Safety contract: calls `GetFinalPathNameByHandleW` with an owned buffer and
/// passes its exact capacity; a reported need for more room is retried.
#[allow(unsafe_code, reason = "Windows has no safe final-path wrapper in std")]
fn final_guid_path(handle: HANDLE) -> io::Result<OsString> {
    let mut capacity = 256_u32;
    loop {
        let mut buffer = vec![0_u16; usize::try_from(capacity).map_err(io::Error::other)?];
        // SAFETY: `buffer` points at writable, correctly aligned storage of
        // `capacity` u16s, and `handle` is owned by the caller.
        let written = unsafe {
            GetFinalPathNameByHandleW(handle, buffer.as_mut_ptr(), capacity, VOLUME_NAME_GUID)
        };
        if written == 0 {
            return Err(io::Error::last_os_error());
        }
        if written >= capacity {
            capacity = written.saturating_add(1);
            continue;
        }
        let written = usize::try_from(written).map_err(io::Error::other)?;
        buffer.truncate(written);
        return Ok(OsString::from_wide(&buffer));
    }
}

/// Whether a final path is exactly `\\?\Volume{GUID}\`, with nothing below it.
fn is_volume_guid_root(path: &OsStr) -> bool {
    let Some(text) = path.to_str() else {
        return false;
    };
    let Some(rest) = text.strip_prefix(r"\\?\Volume") else {
        return false;
    };
    let Some((volume, remainder)) = rest.split_once('\\') else {
        return false;
    };
    volume.starts_with('{') && volume.ends_with('}') && remainder.is_empty()
}

fn open_for_security(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(READ_CONTROL | FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

fn is_real_dir(meta: &std::fs::Metadata) -> bool {
    meta.is_dir() && !is_reparse_point(meta)
}

/// Whether the folder `path` is private as [`create_private_dir`] leaves it: the
/// current user owns it, its DACL is protected, and every entry is an explicit
/// allow entry for the current user, SYSTEM or Administrators, with one for
/// the current user.
///
/// Safety contract: reads the owner and DACL through [`SecurityInfo`], which
/// owns the descriptor they point into.
pub fn is_private_dir(path: &Path) -> io::Result<bool> {
    let dir = open_for_security(path)?;
    if !is_real_dir(&dir.metadata()?) {
        return Ok(false);
    }
    let security = SecurityInfo::read(dir.as_raw_handle(), SE_FILE_OBJECT)?;
    let user = ProcessUser::current()?;
    if !security.owner_is(&user) || !security.dacl_protected()? {
        return Ok(false);
    }
    let Some(aces) = security.aces()? else {
        return Ok(false);
    };
    let own = user.sid_string()?;
    let mut admits_user = false;
    for ace in aces {
        let Some(sid) = ace.allowed_sid.filter(|_| ace.flags & INHERITED_ACE == 0) else {
            return Ok(false);
        };
        if sid == own {
            admits_user = true;
        } else if sid != SYSTEM_SID && sid != ADMINISTRATORS_SID {
            return Ok(false);
        }
    }
    Ok(admits_user)
}

/// Whether the current user owns the file or folder `path`.
///
/// Safety contract: as [`is_private_dir`].
pub fn is_owned_by_current_user(path: &Path) -> io::Result<bool> {
    let file = open_for_security(path)?;
    let security = SecurityInfo::read(file.as_raw_handle(), SE_FILE_OBJECT)?;
    Ok(security.owner_is(&ProcessUser::current()?))
}

/// A Job Object that confines a service process.
///
/// [`Job::kill_on_close`] makes every process in it die when its last handle
/// closes, so an unprotected service dies with the supervisor. [`Job::protected`]
/// sets no such limit, so a protected service survives the supervisor's crash
/// or logoff. A service never runs outside a Job.
#[derive(Debug)]
pub struct Job {
    handle: OwnedHandle,
}

impl Job {
    /// Creates an anonymous Job with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
    ///
    /// Dropping the `Job` closes its handle and ends every process in it. Use
    /// this for an unprotected service.
    ///
    /// Safety contract: creates the anonymous Job, then sets the kill-on-close
    /// limit with a struct this function owns.
    #[allow(unsafe_code, reason = "Job Objects have no safe wrapper in std")]
    pub fn kill_on_close() -> io::Result<Self> {
        let job = Self::create_anonymous()?;
        job.set_kill_on_close()?;
        Ok(job)
    }

    /// Creates an anonymous Job with no limits, for a protected service.
    ///
    /// The Job has no `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, so its processes
    /// survive the Job handle closing: a supervisor crash or logoff leaves them
    /// running. [`Job::terminate`] still ends them, but a protected service is
    /// never force-killed.
    ///
    /// Safety contract: creates the anonymous Job only; no limit struct is
    /// passed.
    #[allow(unsafe_code, reason = "Job Objects have no safe wrapper in std")]
    pub fn protected() -> io::Result<Self> {
        Self::create_anonymous()
    }

    /// Creates an anonymous Job with no limits yet.
    ///
    /// Safety contract: `CreateJobObjectW` with null attributes and name; the
    /// returned handle is checked and moved into an `OwnedHandle` at once.
    #[allow(unsafe_code, reason = "Job Objects have no safe wrapper in std")]
    fn create_anonymous() -> io::Result<Self> {
        // SAFETY: null attributes and a null name are allowed; a null result is
        // checked below.
        let raw = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` is a new Job handle that nothing else owns.
        let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
        Ok(Self { handle })
    }

    /// Sets `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` so the Job ends its processes
    /// when its last handle closes.
    ///
    /// Safety contract: the limit struct passed to `SetInformationJobObject` is
    /// owned by this function and passed with its exact size.
    #[allow(unsafe_code, reason = "Job Objects have no safe wrapper in std")]
    fn set_kill_on_close(&self) -> io::Result<()> {
        let limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
            BasicLimitInformation: JOBOBJECT_BASIC_LIMIT_INFORMATION {
                LimitFlags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                ..Default::default()
            },
            ..Default::default()
        };
        let length = size_u32::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>()?;
        let limits_ptr = (&raw const limits).cast::<c_void>();
        // SAFETY: the Job handle is owned by `self`; `limits_ptr` points at
        // `limits`, which this function owns and which is `length` bytes long.
        let set = unsafe {
            SetInformationJobObject(
                self.handle.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                limits_ptr,
                length,
            )
        };
        if set == FALSE {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Puts the `child` into this Job. A service must still be suspended.
    ///
    /// On failure the caller must terminate the child: a service never runs
    /// outside a Job. Fails when the child has already exited.
    ///
    /// Safety contract: borrows the child's process handle from tokio for the
    /// duration of `AssignProcessToJobObject` only; both handles stay owned by
    /// their owners.
    #[allow(unsafe_code, reason = "Job Objects have no safe wrapper in std")]
    pub fn assign(&self, child: &Child) -> io::Result<()> {
        let Some(process) = child.raw_handle() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the child has already exited",
            ));
        };
        // SAFETY: the Job handle is owned by `self` and the process handle by
        // `child`; both are open for the duration of the call.
        let assigned = unsafe { AssignProcessToJobObject(self.handle.as_raw_handle(), process) };
        if assigned == FALSE {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Ends every process in the Job with `exit_code`.
    ///
    /// Safety contract: `TerminateJobObject` on the owned handle; no memory is
    /// passed.
    #[allow(unsafe_code, reason = "Job Objects have no safe wrapper in std")]
    pub fn terminate(&self, exit_code: u32) -> io::Result<()> {
        // SAFETY: the Job handle is owned by `self` and open; no memory is passed.
        let terminated = unsafe { TerminateJobObject(self.handle.as_raw_handle(), exit_code) };
        if terminated == FALSE {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

/// Resumes the sole initial thread of a child created with `CREATE_SUSPENDED`.
///
/// Call only for a newly created, still-suspended child whose process handle
/// the caller keeps open to prevent PID reuse. No other code should manipulate
/// its threads during startup. Assign a service child to its Job first, and
/// terminate it on error rather than retrying the resume.
///
/// Safety contract: reads the thread ID from a Toolhelp snapshot and opens
/// only a non-inheritable handle with `THREAD_SUSPEND_RESUME`. The child is
/// newly created and still suspended, so its sole initial thread cannot have
/// exited and had its thread id recycled. The snapshot and thread handles are
/// owned and closed on every path.
#[allow(unsafe_code, reason = "Win32 thread resume has no safe wrapper")]
pub fn resume_initial_thread(pid: u32) -> io::Result<()> {
    let tid = initial_thread_id(pid)?;
    // SAFETY: OpenThread takes no pointers; a null result is checked below.
    let raw = unsafe { OpenThread(THREAD_SUSPEND_RESUME, FALSE, tid) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw` is a new thread handle that nothing else owns.
    let thread = unsafe { OwnedHandle::from_raw_handle(raw) };
    // SAFETY: `thread` owns the open handle with THREAD_SUSPEND_RESUME access.
    let previous = unsafe { ResumeThread(thread.as_raw_handle()) };
    match previous {
        1 => Ok(()),
        u32::MAX => Err(io::Error::last_os_error()),
        _ => Err(io::Error::other(format!(
            "expected an initial thread suspend count of 1, got {previous}"
        ))),
    }
}

/// Finds the one thread belonging to `pid` in a system-wide snapshot.
#[allow(unsafe_code, reason = "Toolhelp thread snapshots have no safe wrapper")]
fn initial_thread_id(pid: u32) -> io::Result<u32> {
    let size = size_u32::<THREADENTRY32>()?;
    // SAFETY: the flags request only threads, so Windows ignores the PID.
    // The invalid-handle sentinel is checked below.
    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, pid) };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw` is a new snapshot handle that nothing else owns.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(raw) };

    let mut entry = THREADENTRY32 {
        dwSize: size,
        ..Default::default()
    };
    // SAFETY: the snapshot is open and `entry` is a sized local out-parameter.
    let mut found = unsafe { Thread32First(snapshot.as_raw_handle(), &raw mut entry) };
    let mut tid = None;
    while found != FALSE {
        if entry.dwSize != size {
            return Err(io::Error::other(
                "the thread snapshot returned an incomplete entry",
            ));
        }
        if entry.th32OwnerProcessID == pid && tid.replace(entry.th32ThreadID).is_some() {
            return Err(io::Error::other(
                "the suspended child has more than one thread",
            ));
        }
        entry.dwSize = size;
        // SAFETY: the snapshot stays open and `entry` is reset to its full size.
        found = unsafe { Thread32Next(snapshot.as_raw_handle(), &raw mut entry) };
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() != Some(ERROR_NO_MORE_FILES.cast_signed()) {
        return Err(error);
    }
    tid.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "the suspended child has no thread"))
}

/// Marks this process's standard input, output and error handles as not
/// inheritable.
///
/// Call it before spawning the detached supervisor, so that the supervisor does
/// not hold a caller's pipe open (`$x = ck start …` would otherwise hang).
///
/// Safety contract: `GetStdHandle` for each of the three handles, skipping null
/// and invalid ones, then `SetHandleInformation` to clear
/// `HANDLE_FLAG_INHERIT`. The handles are borrowed, never closed.
#[allow(unsafe_code, reason = "std cannot change a handle's inherit flag")]
pub fn stop_std_handle_inheritance() -> io::Result<()> {
    for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: `GetStdHandle` takes a constant and returns a borrowed handle,
        // or null or INVALID_HANDLE_VALUE, which are skipped below.
        let handle = unsafe { GetStdHandle(which) };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            continue;
        }
        // SAFETY: `handle` is this process's open std handle; only its inherit
        // flag changes, and it is not closed.
        let set = unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) };
        if set == FALSE {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Memory that a Win32 call allocated and that `LocalFree` releases.
struct LocalMemory(*mut c_void);

impl Drop for LocalMemory {
    #[allow(unsafe_code, reason = "LocalFree has no safe wrapper")]
    fn drop(&mut self) {
        if self.0.is_null() {
            return;
        }
        // SAFETY: the pointer came from a Win32 call whose memory is released
        // with `LocalFree`, and this guard is its only owner, so it is freed once.
        unsafe { LocalFree(self.0) };
    }
}

/// Builds a self-relative security descriptor from SDDL.
#[allow(unsafe_code, reason = "SDDL conversion has no safe wrapper")]
fn security_descriptor(sddl: &str) -> io::Result<LocalMemory> {
    let wide = wide_nul(OsStr::new(sddl))?;
    let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
    // SAFETY: `wide` is NUL-terminated and outlives the call; `descriptor` is a
    // local out-parameter, and the optional size out-parameter is null.
    let converted = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide.as_ptr(),
            SDDL_REVISION_1,
            &raw mut descriptor,
            ptr::null_mut(),
        )
    };
    if converted == FALSE {
        return Err(io::Error::last_os_error());
    }
    Ok(LocalMemory(descriptor))
}

/// The owner and DACL of an object, read back from the system.
struct SecurityInfo {
    /// Owns the self-relative descriptor that `owner` and `dacl` point into.
    descriptor: LocalMemory,
    /// Null when the descriptor has no owner.
    owner: PSID,
    /// Null for a NULL DACL, which admits everyone.
    dacl: *mut ACL,
}

/// One entry of a DACL.
struct Ace {
    kind: u8,
    flags: u32,
    /// Access mask for a plain allow entry.
    mask: u32,
    /// The SID in string form for an allow entry; `None` for any other kind.
    allowed_sid: Option<String>,
}

impl SecurityInfo {
    /// Reads the owner and DACL from a handle the caller keeps open.
    #[allow(unsafe_code, reason = "security descriptors are read through Win32")]
    fn read(handle: HANDLE, kind: SE_OBJECT_TYPE) -> io::Result<Self> {
        let which = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
        let mut owner: PSID = ptr::null_mut();
        let mut dacl: *mut ACL = ptr::null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
        // SAFETY: the caller keeps `handle` open for the call; `owner`,
        // `dacl` and `descriptor` are local out-parameters, and group
        // and SACL are null because they are not requested.
        let status = unsafe {
            GetSecurityInfo(
                handle,
                kind,
                which,
                &raw mut owner,
                ptr::null_mut(),
                &raw mut dacl,
                ptr::null_mut(),
                &raw mut descriptor,
            )
        };
        if status != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(status.cast_signed()));
        }
        Ok(Self {
            descriptor: LocalMemory(descriptor),
            owner,
            dacl,
        })
    }

    /// Whether `user` owns the object.
    #[allow(unsafe_code, reason = "EqualSid has no safe wrapper")]
    fn owner_is(&self, user: &ProcessUser) -> bool {
        if self.owner.is_null() {
            return false;
        }
        // SAFETY: `self.owner` points into the descriptor that `self` owns, and
        // `user` keeps its own SID alive for the call.
        let equal = unsafe { EqualSid(self.owner, user.sid()) };
        equal != FALSE
    }

    /// Whether the DACL is protected from inheriting its parent's entries.
    #[allow(
        unsafe_code,
        reason = "GetSecurityDescriptorControl has no safe wrapper"
    )]
    fn dacl_protected(&self) -> io::Result<bool> {
        let mut control = 0_u16;
        let mut revision = 0_u32;
        // SAFETY: the descriptor is owned by `self` and alive; the
        // out-parameters are locals.
        let read = unsafe {
            GetSecurityDescriptorControl(self.descriptor.0, &raw mut control, &raw mut revision)
        };
        if read == FALSE {
            return Err(io::Error::last_os_error());
        }
        Ok(control & SE_DACL_PROTECTED != 0)
    }

    /// The DACL's entries, or `None` for a NULL DACL.
    #[allow(unsafe_code, reason = "ACL entries are read through Win32")]
    fn aces(&self) -> io::Result<Option<Vec<Ace>>> {
        if self.dacl.is_null() {
            return Ok(None);
        }
        // SAFETY: `self.dacl` points at the ACL header inside the descriptor
        // that `self` owns.
        let header = unsafe { self.dacl.read() };
        let mut aces = Vec::with_capacity(usize::from(header.AceCount));
        for index in 0..u32::from(header.AceCount) {
            let mut ace: *mut c_void = ptr::null_mut();
            // SAFETY: `index` is below the ACL's entry count, the ACL lives in
            // `self`, and `ace` is a local out-parameter.
            let found = unsafe { GetAce(self.dacl, index, &raw mut ace) };
            if found == FALSE {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: `ace` points at an entry inside the live ACL, and every
            // entry starts with an ACE_HEADER.
            let ace_header = unsafe { ace.cast::<ACE_HEADER>().read() };
            let (mask, allowed_sid) = if ace_header.AceType == ACCESS_ALLOWED_ACE_TYPE {
                // SAFETY: the OS returned an allow ACE, which starts with
                // ACCESS_ALLOWED_ACE, inside the live ACL.
                let allow = unsafe { ace.cast::<ACCESS_ALLOWED_ACE>().read() };
                // An allow entry stores its SID at `SidStart`, inside the ACL.
                let sid = ace
                    .cast::<u8>()
                    .wrapping_add(mem::offset_of!(ACCESS_ALLOWED_ACE, SidStart))
                    .cast::<c_void>();
                (allow.Mask, Some(sid_to_string(sid)?))
            } else {
                (0, None)
            };
            aces.push(Ace {
                kind: ace_header.AceType,
                flags: u32::from(ace_header.AceFlags),
                mask,
                allowed_sid,
            });
        }
        Ok(Some(aces))
    }
}

/// The user a process runs as: the `TOKEN_USER` of its token.
struct ProcessUser {
    /// `u64` elements keep the buffer aligned for `TOKEN_USER`, which starts
    /// with a pointer. The SID it points at lies in the same buffer.
    buffer: Vec<u64>,
}

impl ProcessUser {
    /// The user this process runs as.
    #[allow(unsafe_code, reason = "GetCurrentProcess has no safe wrapper")]
    fn current() -> io::Result<Self> {
        // SAFETY: `GetCurrentProcess` takes no arguments and returns a
        // pseudo-handle that needs no closing.
        let process = unsafe { GetCurrentProcess() };
        Self::of_process(process)
    }

    /// The user that process `pid` runs as.
    #[allow(unsafe_code, reason = "OpenProcess has no safe wrapper")]
    fn of_pid(pid: u32) -> io::Result<Self> {
        // SAFETY: `OpenProcess` takes no pointers; a null result is checked below.
        let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` is a new process handle that nothing else owns.
        let process = unsafe { OwnedHandle::from_raw_handle(raw) };
        Self::of_process(process.as_raw_handle())
    }

    /// Reads `TokenUser` from the token of `process`, which the caller keeps open.
    #[allow(unsafe_code, reason = "token calls have no safe wrapper")]
    fn of_process(process: HANDLE) -> io::Result<Self> {
        let mut raw_token: HANDLE = ptr::null_mut();
        // SAFETY: `process` is open for the duration of the call, and
        // `raw_token` is a local out-parameter.
        let opened = unsafe { OpenProcessToken(process, TOKEN_QUERY, &raw mut raw_token) };
        if opened == FALSE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: on success `raw_token` is a new token handle that nothing else owns.
        let token = unsafe { OwnedHandle::from_raw_handle(raw_token) };

        let mut needed = 0_u32;
        // SAFETY: a null buffer of length 0 only asks for the size, which is
        // written to the local `needed`.
        let sized = unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                ptr::null_mut(),
                0,
                &raw mut needed,
            )
        };
        // The size query fails by design (ERROR_INSUFFICIENT_BUFFER); only a
        // missing size means a real error.
        if sized == FALSE && needed == 0 {
            return Err(io::Error::last_os_error());
        }
        let length = usize::try_from(needed).map_err(io::Error::other)?;
        if length < mem::size_of::<TOKEN_USER>() {
            return Err(io::Error::other(
                "the token's user information is too short",
            ));
        }

        let mut buffer = vec![0_u64; length.div_ceil(mem::size_of::<u64>())];
        let buffer_ptr = buffer.as_mut_ptr().cast::<c_void>();
        let mut returned = 0_u32;
        // SAFETY: `buffer_ptr` points at `buffer`, which this function owns and
        // which is at least `needed` bytes long; `returned` is a local
        // out-parameter.
        let read = unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                buffer_ptr,
                needed,
                &raw mut returned,
            )
        };
        if read == FALSE {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { buffer })
    }

    /// The user SID. It points into `self.buffer`, so it is valid while `self` lives.
    #[allow(
        unsafe_code,
        reason = "reads the TOKEN_USER that GetTokenInformation wrote"
    )]
    fn sid(&self) -> PSID {
        // SAFETY: `of_process` filled the buffer with a TOKEN_USER and checked
        // that it is large enough; `u64` elements keep it aligned for one.
        let user = unsafe { self.buffer.as_ptr().cast::<TOKEN_USER>().read() };
        user.User.Sid
    }

    #[allow(unsafe_code, reason = "EqualSid has no safe wrapper")]
    fn same_user(&self, other: &Self) -> bool {
        let (mine, theirs) = (self.sid(), other.sid());
        // SAFETY: both SIDs point into buffers that the system filled and that
        // `self` and `other` keep alive for the call.
        let equal = unsafe { EqualSid(mine, theirs) };
        equal != FALSE
    }

    fn sid_string(&self) -> io::Result<String> {
        sid_to_string(self.sid())
    }
}

/// `sid` in string form (`S-1-5-…`). The caller keeps the SID alive and valid
/// for the call: it points into a buffer or descriptor the system filled.
#[allow(unsafe_code, reason = "ConvertSidToStringSidW has no safe wrapper")]
fn sid_to_string(sid: PSID) -> io::Result<String> {
    let mut wide: PWSTR = ptr::null_mut();
    // SAFETY: the caller keeps `sid` valid for the call, and `wide` is a local
    // out-parameter.
    let converted = unsafe { ConvertSidToStringSidW(sid, &raw mut wide) };
    if converted == FALSE {
        return Err(io::Error::last_os_error());
    }
    let _allocation = LocalMemory(wide.cast());
    let mut units = Vec::new();
    loop {
        // SAFETY: the system wrote a NUL-terminated string at `wide`, and the
        // loop stops at the NUL, so every unit read lies inside it.
        let unit = unsafe { wide.wrapping_add(units.len()).read() };
        if unit == 0 {
            break;
        }
        units.push(unit);
    }
    String::from_utf16(&units).map_err(io::Error::other)
}

/// `value` as a NUL-terminated UTF-16 string. An interior NUL is refused,
/// because Win32 would silently cut the string short there.
fn wide_nul(value: &OsStr) -> io::Result<Vec<u16>> {
    let mut wide: Vec<u16> = value.encode_wide().collect();
    if wide.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a path or descriptor contains a NUL character",
        ));
    }
    wide.push(0);
    Ok(wide)
}

/// The size of `T` as the `u32` that Win32 length fields take.
fn size_u32<T>() -> io::Result<u32> {
    u32::try_from(mem::size_of::<T>()).map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use tokio::net::windows::named_pipe::ClientOptions;
    use tokio::process::Command;
    use tokio::time;

    use super::*;

    fn unique(prefix: &str) -> String {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        format!("{prefix}-{}-{nanos}", std::process::id())
    }

    #[tokio::test]
    async fn a_suspended_child_exits_only_after_resume() {
        let cmd = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\cmd.exe");
        let mut child = Command::new(cmd)
            .args(["/d", "/c", "exit", "0"])
            .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        assert!(child.try_wait().unwrap().is_none());

        resume_initial_thread(child.id().unwrap()).unwrap();
        let status = time::timeout(Duration::from_secs(10), child.wait())
            .await
            .expect("the resumed child should exit")
            .unwrap();
        assert!(status.success(), "{status}");
    }

    /// A suspended `cmd` that stays alive for about a minute once resumed:
    /// `ping` to loopback, one echo a second. It needs no console or network.
    fn sleeping_command() -> Command {
        let cmd = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\cmd.exe");
        let mut command = Command::new(cmd);
        command
            .args(["/d", "/c", "ping -n 60 127.0.0.1 > nul"])
            .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED)
            .kill_on_drop(true);
        command
    }

    #[tokio::test]
    async fn a_protected_child_survives_its_job_handle_closing() {
        let job = Job::protected().unwrap();
        let mut child = sleeping_command().spawn().unwrap();
        let pid = child.id().unwrap();
        job.assign(&child).unwrap();
        resume_initial_thread(pid).unwrap();

        // Give it a moment to start running, then close the Job's last handle.
        time::sleep(Duration::from_millis(300)).await;
        assert!(
            child.try_wait().unwrap().is_none(),
            "the child exited before its Job closed"
        );
        drop(job);

        time::sleep(Duration::from_secs(1)).await;
        assert!(
            child.try_wait().unwrap().is_none(),
            "a protected child died when its Job handle closed"
        );

        child.start_kill().unwrap();
        time::timeout(Duration::from_secs(10), child.wait())
            .await
            .expect("the child did not exit after being killed")
            .unwrap();
    }

    #[tokio::test]
    async fn an_unprotected_child_dies_when_its_job_handle_closes() {
        let job = Job::kill_on_close().unwrap();
        let mut child = sleeping_command().spawn().unwrap();
        let pid = child.id().unwrap();
        job.assign(&child).unwrap();
        resume_initial_thread(pid).unwrap();

        time::sleep(Duration::from_millis(300)).await;
        assert!(
            child.try_wait().unwrap().is_none(),
            "the child exited before its Job closed"
        );
        drop(job);

        let status = time::timeout(Duration::from_secs(10), child.wait())
            .await
            .expect("an unprotected child should die with its Job handle")
            .unwrap();
        assert!(
            !status.success(),
            "an unprotected child survived its Job handle"
        );
    }

    #[test]
    fn pipe_dacl_allows_only_the_current_user_and_both_peers_pass() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .build()
            .unwrap();
        let name = format!(r"\\.\pipe\{}", unique("ck-sys-test"));
        runtime.block_on(async {
            let server = private_pipe_server(&name, true).unwrap();
            assert!(private_pipe_server(&name, true).is_err());

            let user = ProcessUser::current().unwrap();
            let pipe = SecurityInfo::read(server.as_raw_handle(), SE_KERNEL_OBJECT).unwrap();
            assert!(pipe.owner_is(&user));
            let aces = pipe.aces().unwrap().unwrap();
            assert_eq!(aces.len(), 1);
            assert_eq!(aces[0].allowed_sid, Some(user.sid_string().unwrap()));

            let client = ClientOptions::new().open(&name).unwrap();
            server.connect().await.unwrap();
            assert!(pipe_client_is_current_user(&server).unwrap());
            assert!(pipe_server_is_current_user(&client).unwrap());
        });
    }

    #[test]
    fn a_local_volume_root_may_grant_only_safe_root_object_rights() {
        assert!(has_local_volume_root_shape(Path::new(r"C:\")));
        assert!(has_local_volume_root_shape(Path::new(r"\\?\C:\")));
        assert!(!has_local_volume_root_shape(Path::new(r"C:\Users")));
        assert!(!has_local_volume_root_shape(Path::new(r"\\server\share\")));

        let root_modify = CREATE_RIGHTS | DELETE | FILE_WRITE_EA | FILE_WRITE_ATTRIBUTES;
        assert!(!unsafe_ancestor_mutation(FILE_APPEND_DATA, true));
        assert!(!unsafe_ancestor_mutation(FILE_WRITE_DATA, true));
        assert!(!unsafe_ancestor_mutation(CREATE_RIGHTS, true));
        assert!(!unsafe_ancestor_mutation(root_modify, true));
        assert!(unsafe_ancestor_mutation(root_modify, false));
        for safe in [FILE_APPEND_DATA, FILE_WRITE_DATA, CREATE_RIGHTS] {
            assert!(
                unsafe_ancestor_mutation(safe, false),
                "a nested folder must refuse {safe:#x}"
            );
        }
        for root_only in [DELETE, FILE_WRITE_EA, FILE_WRITE_ATTRIBUTES] {
            assert!(
                unsafe_ancestor_mutation(root_only, false),
                "a nested folder must refuse {root_only:#x}"
            );
        }
        for dangerous in [
            FILE_DELETE_CHILD,
            WRITE_DAC,
            WRITE_OWNER,
            GENERIC_WRITE,
            GENERIC_ALL,
        ] {
            assert!(
                unsafe_ancestor_mutation(dangerous, true),
                "a local volume root must refuse {dangerous:#x} on its own"
            );
            assert!(
                unsafe_ancestor_mutation(root_modify | dangerous, true),
                "a local volume root must refuse {dangerous:#x} with Modify"
            );
        }
    }

    #[test]
    fn a_volume_guid_root_has_no_components_below_it() {
        let root = OsStr::new(r"\\?\Volume{00000000-0000-0000-0000-000000000000}\");
        assert!(is_volume_guid_root(root));
        assert!(!is_volume_guid_root(OsStr::new(
            r"\\?\Volume{00000000-0000-0000-0000-000000000000}\subst"
        )));
        assert!(!is_volume_guid_root(OsStr::new(r"\\?\C:\")));
        assert!(!is_volume_guid_root(OsStr::new(r"\\?\UNC\server\share\")));
    }

    #[test]
    fn a_drive_root_is_accepted_only_when_its_handle_is_a_local_volume_root() {
        let current = std::env::current_dir().unwrap();
        let root = current.ancestors().last().unwrap();
        let dir = open_for_security(root).unwrap();
        assert!(
            is_local_volume_root(&dir, root).unwrap(),
            "{} is a local volume root",
            root.display()
        );
    }

    #[test]
    fn private_dir_is_created_with_a_protected_dacl_and_explicit_entries_only() {
        let path = std::env::temp_dir().join(unique("ck-sys-test"));
        create_private_dir(&path).unwrap();
        let recreate = create_private_dir(&path);
        let private = is_private_dir(&path);
        let dir = open_for_security(&path).unwrap();
        let folder = SecurityInfo::read(dir.as_raw_handle(), SE_FILE_OBJECT).unwrap();
        let protected = folder.dacl_protected().unwrap();
        let aces = folder.aces().unwrap().unwrap();
        let own = ProcessUser::current().unwrap().sid_string().unwrap();
        drop(folder);
        drop(dir);
        std::fs::remove_dir(&path).unwrap();

        assert_eq!(recreate.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert!(private.unwrap());
        assert!(protected);
        assert_eq!(aces.len(), 3);
        assert!(
            aces.iter()
                .all(|ace| ace.allowed_sid.is_some() && ace.flags & INHERITED_ACE == 0)
        );
        assert!(
            aces.iter()
                .any(|ace| ace.allowed_sid.as_deref() == Some(own.as_str()))
        );
    }
}
