//! Windows security, named-pipe, process and session-end calls.

use std::cell::RefCell;
use std::ffi::{OsStr, OsString, c_void};
use std::fs::{File, OpenOptions};
use std::io;
use std::mem;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Component, Path, Prefix};
use std::ptr;
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};

use tokio::net::windows::named_pipe::{NamedPipeClient, NamedPipeServer, ServerOptions};
use tokio::process::Child;
use windows_sys::Win32::Foundation::{
    DuplicateHandle, ERROR_ALREADY_EXISTS, ERROR_CLASS_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND,
    ERROR_INVALID_PARAMETER, ERROR_NO_MORE_FILES, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS, FALSE,
    FILETIME, GENERIC_ALL, GENERIC_WRITE, HANDLE, HANDLE_FLAG_INHERIT, HWND, INVALID_HANDLE_VALUE,
    LPARAM, LRESULT, LocalFree, SetHandleInformation, SetLastError, TRUE, WAIT_FAILED,
    WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM,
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
    AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_BASIC_LIMIT_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, OpenJobObjectW, SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Pipes::{GetNamedPipeClientProcessId, GetNamedPipeServerProcessId};
use windows_sys::Win32::System::Shutdown::{ShutdownBlockReasonCreate, ShutdownBlockReasonDestroy};
use windows_sys::Win32::System::SystemInformation::{GetSystemTimeAsFileTime, GetTickCount64};
use windows_sys::Win32::System::Threading::{
    CreateEventW, EVENT_MODIFY_STATE, GetCurrentProcess, GetProcessTimes, INFINITE, OpenEventW,
    OpenProcess, OpenProcessToken, OpenThread, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, ResumeThread, SetEvent, SetProcessShutdownParameters,
    THREAD_SUSPEND_RESUME, WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    MSG, MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, QS_ALLINPUT, RegisterClassExW,
    WM_CLOSE, WM_ENDSESSION, WM_QUERYENDSESSION, WM_QUIT, WNDCLASSEXW, WS_OVERLAPPED,
};
use windows_sys::core::PWSTR;

use crate::session_end::answer_end;

/// So `ck-core` needs no `windows-sys` of its own.
pub use windows_sys::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CREATE_SUSPENDED,
};

/// Every pipe instance is in use; the client retries.
pub use windows_sys::Win32::Foundation::ERROR_PIPE_BUSY;

// These ACE types are behind a feature we do not use.
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
const ACCESS_DENIED_ACE_TYPE: u8 = 1;
const ACCESS_DENIED_OBJECT_ACE_TYPE: u8 = 6;
const ACCESS_DENIED_CALLBACK_ACE_TYPE: u8 = 10;
const ACCESS_DENIED_CALLBACK_OBJECT_ACE_TYPE: u8 = 12;

// Behind a feature we do not use, like the ACE types.
const JOB_OBJECT_QUERY: u32 = 0x0004;

// A writable parent lets someone replace a child, whatever its DACL.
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

// On a directory these mean add-file and add-subdirectory, which default volume roots grant; a new
// sibling cannot replace an ancestor.
const CREATE_RIGHTS: u32 = FILE_APPEND_DATA | FILE_WRITE_DATA;

// System-drive roots grant Modify to all users; its other bits act on the root object only.
const ROOT_ONLY_MUTATION: u32 = DELETE | FILE_WRITE_EA | FILE_WRITE_ATTRIBUTES;
const ROOT_SAFE_MUTATION: u32 = CREATE_RIGHTS | ROOT_ONLY_MUTATION;
const MUTATION_BEYOND_ROOT_SAFE: u32 = DIRECTORY_MUTATION & !ROOT_SAFE_MUTATION;

/// SYSTEM, Administrators and TrustedInstaller: trusted ancestors besides the user.
const SYSTEM_SID: &str = "S-1-5-18";
const ADMINISTRATORS_SID: &str = "S-1-5-32-544";
const TRUSTED_INSTALLER_SID: &str =
    "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";

/// The current user's SID as a string.
pub fn current_user_sid() -> io::Result<String> {
    ProcessUser::current()?.sid_string()
}

/// A pipe only the current user can open: explicit owner, protected DACL, no remote clients, not
/// inheritable. `first_instance` stops squatting.
/// Must run inside a tokio runtime with I/O, or tokio panics.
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
    // SAFETY: `attributes_ptr` is valid and `descriptor` outlives the call.
    let server = unsafe { options.create_with_security_attributes_raw(name, attributes_ptr) };
    drop(descriptor);
    server
}

/// Whether the pipe's client runs as the current user.
#[allow(
    unsafe_code,
    reason = "GetNamedPipeClientProcessId has no safe wrapper"
)]
pub fn pipe_client_is_current_user(pipe: &NamedPipeServer) -> io::Result<bool> {
    let mut pid = 0_u32;
    // SAFETY: `pipe` outlives the call and `pid` is a local out-parameter.
    let found = unsafe { GetNamedPipeClientProcessId(pipe.as_raw_handle(), &raw mut pid) };
    if found == FALSE {
        return Err(io::Error::last_os_error());
    }
    runs_as_current_user(pid)
}

/// Checks the server's user and the pipe's owner, so a reused server pid still fails.
pub fn pipe_server_is_current_user(pipe: &NamedPipeClient) -> io::Result<bool> {
    if !runs_as_current_user(pipe_server_pid(pipe)?)? {
        return Ok(false);
    }
    let pipe_security = SecurityInfo::read(pipe.as_raw_handle(), SE_KERNEL_OBJECT)?;
    Ok(pipe_security.owner_is(&ProcessUser::current()?))
}

/// Passes this process's right to set the foreground window to the pipe's server, so the window
/// it shows comes to the front. Only a process that holds the right (the launch the user just
/// started) can pass it on; check the server with [`pipe_server_is_current_user`] first.
#[allow(unsafe_code, reason = "AllowSetForegroundWindow has no safe wrapper")]
pub fn allow_pipe_server_foreground(pipe: &NamedPipeClient) -> io::Result<()> {
    let pid = pipe_server_pid(pipe)?;
    // SAFETY: takes a plain process id; no memory is passed.
    if unsafe { AllowSetForegroundWindow(pid) } == FALSE {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[allow(
    unsafe_code,
    reason = "GetNamedPipeServerProcessId has no safe wrapper"
)]
fn pipe_server_pid(pipe: &NamedPipeClient) -> io::Result<u32> {
    let mut pid = 0_u32;
    // SAFETY: `pipe` outlives the call and `pid` is a local out-parameter.
    let found = unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &raw mut pid) };
    if found == FALSE {
        return Err(io::Error::last_os_error());
    }
    Ok(pid)
}

/// Opening the peer never changes a thread token; failure to open is a refusal.
fn runs_as_current_user(pid: u32) -> io::Result<bool> {
    let peer = ProcessUser::of_pid(pid)?;
    Ok(ProcessUser::current()?.same_user(&peer))
}

/// Creates a private folder: protected DACL for the user, SYSTEM and Administrators, with the user
/// as owner. The parent must exist and be trusted.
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
    // Canonicalizing gives a verbatim path for long names.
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
    // SAFETY: the path, attributes and descriptor outlive the call.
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

/// An ancestor whose owner and mutating ACEs are all trusted; call from the volume root down.
/// Unsupported ACEs fail closed.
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
                // It grants nothing here; checked where inherited.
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

/// Only a real local volume root may grant create rights and Modify bits.
fn unsafe_ancestor_mutation(mask: u32, local_root: bool) -> bool {
    mask & DIRECTORY_MUTATION != 0 && !(local_root && (mask & MUTATION_BEYOND_ROOT_SAFE) == 0)
}

/// A drive letter alone is not enough (`SUBST`, mapped drives): the final GUID path must be a
/// volume root.
fn is_local_volume_root(dir: &File, path: &Path) -> io::Result<bool> {
    if !has_local_volume_root_shape(path) {
        return Ok(false);
    }
    match final_guid_path(dir.as_raw_handle()) {
        Ok(final_path) => Ok(is_volume_guid_root(&final_path)),
        // A mapped drive has no volume GUID and gets no root exception.
        Err(error) if error.raw_os_error() == Some(ERROR_PATH_NOT_FOUND as i32) => Ok(false),
        Err(error) => Err(error),
    }
}

/// A disk or verbatim-disk root shape only.
fn has_local_volume_root_shape(path: &Path) -> bool {
    let mut components = path.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return false;
    };
    matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        && matches!(components.next(), Some(Component::RootDir))
        && components.next().is_none()
}

#[allow(unsafe_code, reason = "Windows has no safe final-path wrapper in std")]
fn final_guid_path(handle: HANDLE) -> io::Result<OsString> {
    let mut capacity = 256_u32;
    loop {
        let mut buffer = vec![0_u16; usize::try_from(capacity).map_err(io::Error::other)?];
        // SAFETY: `buffer` holds `capacity` u16s and the caller owns `handle`.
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

/// Exactly `\\?\Volume{GUID}\`.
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

/// Whether the folder is as [`create_private_dir`] leaves it.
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
pub fn is_owned_by_current_user(path: &Path) -> io::Result<bool> {
    let file = open_for_security(path)?;
    let security = SecurityInfo::read(file.as_raw_handle(), SE_FILE_OBJECT)?;
    Ok(security.owner_is(&ProcessUser::current()?))
}

/// A service's Job Object: kill-on-close for unprotected services; protected ones survive the
/// supervisor in a named Job the next supervisor reopens. Services always run inside one.
#[derive(Debug)]
pub struct Job {
    handle: OwnedHandle,
}

impl Job {
    /// Every process ends when the last handle closes.
    #[allow(unsafe_code, reason = "Job Objects have no safe wrapper in std")]
    pub fn kill_on_close() -> io::Result<Self> {
        let job = Self::create_anonymous()?;
        job.set_kill_on_close()?;
        Ok(job)
    }

    /// For protected services: no kill-on-close, named `name` (`Local\…`) so a later supervisor of
    /// this user can find it. Owned by the current user, with a protected DACL for the user, SYSTEM
    /// and Administrators. An existing object of that name is refused, never joined.
    #[allow(unsafe_code, reason = "Job Objects have no safe wrapper in std")]
    pub fn protected_named(name: &str) -> io::Result<Self> {
        let handle = create_private_named(name, "a Job", |attributes, wide_name| {
            // SAFETY: the caller keeps the attributes, their descriptor and the name alive for
            // the call; a null result is checked by the caller.
            unsafe { CreateJobObjectW(attributes, wide_name) }
        })?;
        Ok(Self { handle })
    }

    #[allow(unsafe_code, reason = "Job Objects have no safe wrapper in std")]
    fn create_anonymous() -> io::Result<Self> {
        // SAFETY: null attributes and name are allowed; a null result is checked below.
        let raw = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` is a new handle nothing else owns.
        let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
        Ok(Self { handle })
    }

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
        // SAFETY: `self` owns the Job; `limits_ptr` points at `length` bytes owned here.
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

    /// The child must still be suspended. On failure the caller terminates it.
    #[allow(unsafe_code, reason = "Job Objects have no safe wrapper in std")]
    pub fn assign(&self, child: &Child) -> io::Result<()> {
        let Some(process) = child.raw_handle() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the child has already exited",
            ));
        };
        // SAFETY: both handles are owned and open for the call.
        let assigned = unsafe { AssignProcessToJobObject(self.handle.as_raw_handle(), process) };
        if assigned == FALSE {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Gives the still-suspended `child` a query-only, non-inheritable handle to this Job. A name
    /// lasts only while a handle is open, so this keeps a protected Job findable after the
    /// supervisor's own handle closes, for exactly as long as the child runs. The child never
    /// uses it.
    #[allow(unsafe_code, reason = "DuplicateHandle has no safe wrapper")]
    pub fn share_with(&self, child: &Child) -> io::Result<()> {
        let Some(process) = child.raw_handle() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the child has already exited",
            ));
        };
        // SAFETY: returns a pseudo-handle that needs no closing.
        let current = unsafe { GetCurrentProcess() };
        let mut in_child: HANDLE = ptr::null_mut();
        // SAFETY: the Job and child handles are open for the call; `in_child` is a local
        // out-parameter naming a handle in the child's table, which the child alone owns.
        let duplicated = unsafe {
            DuplicateHandle(
                current,
                self.handle.as_raw_handle(),
                process,
                &raw mut in_child,
                JOB_OBJECT_QUERY,
                FALSE,
                0,
            )
        };
        if duplicated == FALSE {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Ends every process in the Job with `exit_code`.
    #[allow(unsafe_code, reason = "Job Objects have no safe wrapper in std")]
    pub fn terminate(&self, exit_code: u32) -> io::Result<()> {
        // SAFETY: the Job handle is open; no memory is passed.
        let terminated = unsafe { TerminateJobObject(self.handle.as_raw_handle(), exit_code) };
        if terminated == FALSE {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

/// A named Job reopened with query and read-control rights only: it can check membership and its
/// owner, and can end nothing.
#[derive(Debug)]
pub struct JobQuery {
    handle: OwnedHandle,
}

impl JobQuery {
    /// `Ok(None)` when no object has this name; any other failure is an error.
    #[allow(unsafe_code, reason = "OpenJobObjectW has no safe wrapper")]
    pub fn open(name: &str) -> io::Result<Option<Self>> {
        let wide_name = wide_nul(OsStr::new(name))?;
        // SAFETY: the name outlives the call; a null result is checked below.
        let raw =
            unsafe { OpenJobObjectW(JOB_OBJECT_QUERY | READ_CONTROL, FALSE, wide_name.as_ptr()) };
        if raw.is_null() {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_FILE_NOT_FOUND.cast_signed()) {
                return Ok(None);
            }
            return Err(error);
        }
        // SAFETY: `raw` is a new handle nothing else owns.
        let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
        Ok(Some(Self { handle }))
    }

    /// Whether the current user owns it, as [`Job::protected_named`] leaves it.
    pub fn owned_by_current_user(&self) -> io::Result<bool> {
        let security = SecurityInfo::read(self.handle.as_raw_handle(), SE_KERNEL_OBJECT)?;
        Ok(security.owner_is(&ProcessUser::current()?))
    }
}

/// A process opened only to inspect it, with `PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE`.
/// While this handle is open, Windows never gives its pid to another process.
#[derive(Debug)]
pub struct ProcessHandle {
    handle: OwnedHandle,
}

impl ProcessHandle {
    /// `Ok(None)` when no process has this pid. Any other failure, such as another user's process
    /// refusing access, is an error and never proof of exit.
    #[allow(unsafe_code, reason = "OpenProcess has no safe wrapper")]
    pub fn open(pid: u32) -> io::Result<Option<Self>> {
        // SAFETY: no pointers; a null result is checked below.
        let raw = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                FALSE,
                pid,
            )
        };
        if raw.is_null() {
            let error = io::Error::last_os_error();
            // How Windows answers a pid no process has.
            if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER.cast_signed()) {
                return Ok(None);
            }
            return Err(error);
        }
        // SAFETY: `raw` is a new handle nothing else owns.
        let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
        Ok(Some(Self { handle }))
    }

    /// Never waits; the open handle makes it this same process.
    #[allow(unsafe_code, reason = "WaitForSingleObject has no safe wrapper")]
    pub fn has_exited(&self) -> io::Result<bool> {
        // SAFETY: the handle is open with SYNCHRONIZE; a zero timeout returns at once.
        match unsafe { WaitForSingleObject(self.handle.as_raw_handle(), 0) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            WAIT_FAILED => Err(io::Error::last_os_error()),
            other => Err(io::Error::other(format!(
                "waiting on a process returned {other:#x}"
            ))),
        }
    }

    /// 100 ns intervals since 1601-01-01 UTC (a `FILETIME`), as Windows recorded its creation.
    #[allow(unsafe_code, reason = "GetProcessTimes has no safe wrapper")]
    pub fn creation_time(&self) -> io::Result<u64> {
        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        // SAFETY: the handle is open with limited query rights; the out-parameters are local.
        let read = unsafe {
            GetProcessTimes(
                self.handle.as_raw_handle(),
                &raw mut creation,
                &raw mut exit,
                &raw mut kernel,
                &raw mut user,
            )
        };
        if read == FALSE {
            return Err(io::Error::last_os_error());
        }
        Ok((u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime))
    }

    /// Whether its token's user SID is the current process's.
    pub fn runs_as_current_user(&self) -> io::Result<bool> {
        let user = ProcessUser::of_process(self.handle.as_raw_handle())?;
        Ok(ProcessUser::current()?.same_user(&user))
    }

    /// Whether it belongs to `job`.
    #[allow(unsafe_code, reason = "IsProcessInJob has no safe wrapper")]
    pub fn is_in(&self, job: &JobQuery) -> io::Result<bool> {
        let mut member = FALSE;
        // SAFETY: both handles are open with query rights; `member` is a local out-parameter.
        let checked = unsafe {
            IsProcessInJob(
                self.handle.as_raw_handle(),
                job.handle.as_raw_handle(),
                &raw mut member,
            )
        };
        if checked == FALSE {
            return Err(io::Error::last_os_error());
        }
        Ok(member != FALSE)
    }
}

/// Only for a newly created, still-suspended child whose handle stays open (so no pid reuse);
/// assign it to its Job first.
#[allow(unsafe_code, reason = "Win32 thread resume has no safe wrapper")]
pub fn resume_initial_thread(pid: u32) -> io::Result<()> {
    let tid = initial_thread_id(pid)?;
    // SAFETY: no pointers; a null result is checked below.
    let raw = unsafe { OpenThread(THREAD_SUSPEND_RESUME, FALSE, tid) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw` is a new handle nothing else owns.
    let thread = unsafe { OwnedHandle::from_raw_handle(raw) };
    // SAFETY: `thread` owns a handle with suspend-resume access.
    let previous = unsafe { ResumeThread(thread.as_raw_handle()) };
    match previous {
        1 => Ok(()),
        u32::MAX => Err(io::Error::last_os_error()),
        _ => Err(io::Error::other(format!(
            "expected an initial thread suspend count of 1, got {previous}"
        ))),
    }
}

#[allow(unsafe_code, reason = "Toolhelp thread snapshots have no safe wrapper")]
fn initial_thread_id(pid: u32) -> io::Result<u32> {
    let size = size_u32::<THREADENTRY32>()?;
    // SAFETY: only threads are requested; the sentinel is checked below.
    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, pid) };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw` is a new handle nothing else owns.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(raw) };

    let mut entry = THREADENTRY32 {
        dwSize: size,
        ..Default::default()
    };
    // SAFETY: the snapshot is open and `entry` is a sized out-parameter.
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
        // SAFETY: the snapshot is open and `entry` keeps its full size.
        found = unsafe { Thread32Next(snapshot.as_raw_handle(), &raw mut entry) };
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() != Some(ERROR_NO_MORE_FILES.cast_signed()) {
        return Err(error);
    }
    tid.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "the suspended child has no thread"))
}

/// Makes the std handles non-inheritable, so the detached supervisor does not hold a caller's pipe
/// open.
#[allow(unsafe_code, reason = "std cannot change a handle's inherit flag")]
pub fn stop_std_handle_inheritance() -> io::Result<()> {
    for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: returns a borrowed handle; null and invalid are skipped.
        let handle = unsafe { GetStdHandle(which) };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            continue;
        }
        // SAFETY: only the inherit flag of an open handle changes.
        let set = unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) };
        if set == FALSE {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// When the computer started, in the units of [`ProcessHandle::creation_time`]: the clock now less
/// the time since the start, which counts sleep and hibernation (Microsoft's `GetTickCount64`
/// page points to `QueryUnbiasedInterruptTime` for the time without them). `None` if the clock
/// reads earlier than that. A later clock change moves the result with it.
#[allow(unsafe_code, reason = "the clock calls have no safe wrapper")]
pub fn boot_time() -> Option<u64> {
    let mut now = FILETIME::default();
    // SAFETY: `now` is a local out-parameter.
    unsafe { GetSystemTimeAsFileTime(&raw mut now) };
    // SAFETY: no arguments.
    let uptime_ms = unsafe { GetTickCount64() };
    let now = (u64::from(now.dwHighDateTime) << 32) | u64::from(now.dwLowDateTime);
    now.checked_sub(uptime_ms.checked_mul(10_000)?)
}

/// What a [`SessionWatcher`] reports.
#[derive(Debug)]
pub enum SessionNotice {
    /// The stop event was signalled.
    StopEvent,
    /// The session ends (`WM_ENDSESSION`). Windows may end the process as soon as the callback
    /// returns, so it returns only once stopping is over.
    SessionEnd(SessionEnd),
    /// Watching ended; nothing more will be reported.
    Failed(io::Error),
}

pub use crate::session_end::SessionEnd;

/// Watches, on a thread of its own, for the session's end and for a private named stop event.
///
/// A windowless or console process is not asked about sign-out or shutdown through console
/// control handlers once it loads user32, so the thread owns a hidden top-level window (never a
/// message-only one, which gets no broadcasts) and answers `WM_QUERYENDSESSION` and
/// `WM_ENDSESSION`. At `WM_QUERYENDSESSION` it registers a block reason, so Windows treats the
/// process like one with a visible window and gives `WM_ENDSESSION` more than 5 seconds, then
/// allows the end at once. The process's shutdown level is raised so Windows asks it before the
/// other applications of the session, the services included.
///
/// Any process on the desktop can post or send to a top-level window, so no window message ends
/// the watcher: it ends through an unnamed event only its owner holds.
#[derive(Debug)]
pub struct SessionWatcher {
    /// The hidden window's handle as an address, so the watcher stays `Send`.
    #[cfg(test)]
    window: usize,
    /// Set on drop to end the loop.
    quit: Arc<OwnedHandle>,
    thread: Option<JoinHandle<()>>,
}

/// The top of the applications' "shut down first" range (0x300–0x3FF); every process starts at
/// 0x280, and Windows asks the higher levels first.
const FIRST_SHUTDOWN_LEVEL: u32 = 0x3FF;

/// Local to this process; one class serves every watcher.
const WINDOW_CLASS: &str = "SessionWatcherWindow";

struct Watching {
    /// NUL-terminated.
    reason: Vec<u16>,
    notify: Box<dyn Fn(SessionNotice) + Send>,
}

thread_local! {
    /// The watcher thread's state, for its window procedure.
    static WATCHING: RefCell<Option<Watching>> = const { RefCell::new(None) };
}

impl SessionWatcher {
    /// Creates the stop event `event_name` (`Local\…`: this session's namespace) as
    /// [`Job::protected_named`] makes a Job: owned by the current user, a protected DACL for the
    /// user, SYSTEM and Administrators, not inheritable, and an existing object of that name
    /// refused. It resets itself when the wait sees it. `reason` is shown while Windows waits
    /// for the stop. `notify` runs on the watcher's thread.
    pub fn start(
        event_name: &str,
        reason: &str,
        notify: impl Fn(SessionNotice) + Send + 'static,
    ) -> io::Result<Self> {
        let event = create_private_named(event_name, "an event", create_auto_reset_event)?;
        let quit = Arc::new(unnamed_event()?);
        let watching = Watching {
            reason: wide_nul(OsStr::new(reason))?,
            notify: Box::new(notify),
        };
        let (ready, started) = mpsc::channel();
        let thread_quit = Arc::clone(&quit);
        let thread = thread::Builder::new()
            .name("session-watcher".to_owned())
            .spawn(move || watch(&event, &thread_quit, watching, &ready))?;
        match started.recv() {
            #[cfg_attr(
                not(test),
                expect(unused_variables, reason = "only tests use the window")
            )]
            Ok(Ok(window)) => Ok(Self {
                #[cfg(test)]
                window,
                quit,
                thread: Some(thread),
            }),
            Ok(Err(error)) => {
                let _ = thread.join();
                Err(error)
            }
            Err(_) => {
                let _ = thread.join();
                Err(io::Error::other(
                    "the session watcher ended before it started",
                ))
            }
        }
    }
}

impl Drop for SessionWatcher {
    /// Ends the loop and waits, so the event's name is gone when this returns.
    fn drop(&mut self) {
        // The thread has ended already if this fails; join either way.
        let _ = set_event(&self.quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[allow(unsafe_code, reason = "CreateEventW has no safe wrapper")]
fn create_auto_reset_event(attributes: *const SECURITY_ATTRIBUTES, name: *const u16) -> HANDLE {
    // SAFETY: the caller keeps the attributes, their descriptor and the name alive for the call;
    // a null result is checked by the caller.
    unsafe { CreateEventW(attributes, FALSE, FALSE, name) }
}

/// A manual-reset event with no name, not inheritable: only this process holds it.
#[allow(unsafe_code, reason = "CreateEventW has no safe wrapper")]
fn unnamed_event() -> io::Result<OwnedHandle> {
    // SAFETY: no attributes and no name; a null result is checked below.
    let raw = unsafe { CreateEventW(ptr::null(), TRUE, FALSE, ptr::null()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw` is a new handle nothing else owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}

#[allow(unsafe_code, reason = "SetEvent has no safe wrapper")]
fn set_event(event: &OwnedHandle) -> io::Result<()> {
    // SAFETY: the handle is an open event with EVENT_MODIFY_STATE.
    let set = unsafe { SetEvent(event.as_raw_handle()) };
    if set == FALSE {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// The watcher thread: window, shutdown level, then the loop. The window's address goes to
/// `ready` once messages to it will arrive.
fn watch(
    event: &OwnedHandle,
    quit: &OwnedHandle,
    watching: Watching,
    ready: &mpsc::Sender<io::Result<usize>>,
) {
    let window = match SessionWindow::create().and_then(|window| {
        ask_before_other_applications()?;
        Ok(window)
    }) {
        Ok(window) => window,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    WATCHING.set(Some(watching));
    let _ = ready.send(Ok(window.0.expose_provenance()));
    let outcome = wait_and_dispatch(event, quit);
    drop(window);
    if let Err(error) = outcome {
        notify(SessionNotice::Failed(error));
    }
    WATCHING.set(None);
}

#[allow(
    unsafe_code,
    reason = "SetProcessShutdownParameters has no safe wrapper"
)]
fn ask_before_other_applications() -> io::Result<()> {
    // SAFETY: no pointers; only this process's shutdown order changes.
    let set = unsafe { SetProcessShutdownParameters(FIRST_SHUTDOWN_LEVEL, 0) };
    if set == FALSE {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// `Ok` once `quit` is set; any other end is an error.
#[allow(unsafe_code, reason = "MsgWaitForMultipleObjects has no safe wrapper")]
fn wait_and_dispatch(event: &OwnedHandle, quit: &OwnedHandle) -> io::Result<()> {
    // The lowest signalled index wins, so `quit` first.
    let handles = [quit.as_raw_handle(), event.as_raw_handle()];
    loop {
        // SAFETY: `handles` holds two open event handles for the call.
        let woke =
            unsafe { MsgWaitForMultipleObjects(2, handles.as_ptr(), FALSE, INFINITE, QS_ALLINPUT) };
        match woke {
            QUIT_SET => return Ok(()),
            // The auto-reset event is unsignalled again.
            STOP_SET => notify(SessionNotice::StopEvent),
            MESSAGES_WAITING => dispatch_pending(),
            WAIT_FAILED => return Err(io::Error::last_os_error()),
            other => {
                return Err(io::Error::other(format!(
                    "waiting for the session's end returned {other:#x}"
                )));
            }
        }
    }
}

/// `MsgWaitForMultipleObjects` over `[quit, event]`.
const QUIT_SET: u32 = WAIT_OBJECT_0;
const STOP_SET: u32 = WAIT_OBJECT_0 + 1;
const MESSAGES_WAITING: u32 = WAIT_OBJECT_0 + 2;

/// Every queued message, since the wait wakes only for new ones. Sent messages, such as the end of
/// the session, reach the window procedure inside `PeekMessageW`. This thread never posts
/// `WM_QUIT`, so one came from another thread or process and is dropped: only the quit event
/// ends watching.
#[allow(unsafe_code, reason = "message calls have no safe wrapper")]
fn dispatch_pending() {
    let mut message = MSG::default();
    loop {
        // SAFETY: `message` is a local out-parameter; a null window reads this thread's queue.
        let found = unsafe { PeekMessageW(&raw mut message, ptr::null_mut(), 0, 0, PM_REMOVE) };
        if found == FALSE {
            return;
        }
        if message.message == WM_QUIT {
            continue;
        }
        // SAFETY: `message` was filled by `PeekMessageW` just before.
        unsafe { DispatchMessageW(&raw const message) };
    }
}

fn notify(notice: SessionNotice) {
    WATCHING.with_borrow(|watching| {
        if let Some(watching) = watching {
            (watching.notify)(notice);
        }
    });
}

/// The hidden top-level window; destroyed on drop, on its own thread.
struct SessionWindow(HWND);

impl SessionWindow {
    #[allow(unsafe_code, reason = "window calls have no safe wrapper")]
    fn create() -> io::Result<Self> {
        // SAFETY: a null name asks for this executable's module, which stays loaded.
        let instance = unsafe { GetModuleHandleW(ptr::null()) };
        if instance.is_null() {
            return Err(io::Error::last_os_error());
        }
        let class_name = wide_nul(OsStr::new(WINDOW_CLASS))?;
        let class = WNDCLASSEXW {
            cbSize: size_u32::<WNDCLASSEXW>()?,
            lpfnWndProc: Some(session_window_proc),
            hInstance: instance,
            lpszClassName: class_name.as_ptr(),
            ..Default::default()
        };
        // SAFETY: `class` and its name outlive the call; a zero atom is checked below.
        let atom = unsafe { RegisterClassExW(&raw const class) };
        if atom == 0 {
            let error = io::Error::last_os_error();
            // An earlier watcher registered it, with this same procedure.
            if error.raw_os_error() != Some(ERROR_CLASS_ALREADY_EXISTS.cast_signed()) {
                return Err(error);
            }
        }
        // No `WS_VISIBLE` and no parent: hidden, but top-level, so it gets the session's end.
        // SAFETY: the class is registered for `instance` and its name outlives the call; no parent,
        // menu or creation data; a null result is checked below.
        let window = unsafe {
            CreateWindowExW(
                0,
                class_name.as_ptr(),
                ptr::null(),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                instance,
                ptr::null(),
            )
        };
        if window.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(window))
    }
}

impl Drop for SessionWindow {
    #[allow(unsafe_code, reason = "DestroyWindow has no safe wrapper")]
    fn drop(&mut self) {
        // SAFETY: this thread created the window and destroys it once.
        unsafe { DestroyWindow(self.0) };
    }
}

/// What the window does with a message.
#[derive(Debug, PartialEq, Eq)]
enum SessionStep {
    /// `WM_QUERYENDSESSION`: register the block reason, then allow the end at once.
    Prepare,
    /// `WM_ENDSESSION`: stop unless the end was cancelled, then drop the reason.
    End(Option<SessionEnd>),
    /// `WM_CLOSE`, which would destroy the window by default: only the watcher's own thread ends
    /// it.
    Ignore,
    Other,
}

fn session_step(message: u32, wparam: WPARAM, lparam: LPARAM) -> SessionStep {
    match message {
        WM_QUERYENDSESSION => SessionStep::Prepare,
        WM_ENDSESSION => SessionStep::End(answer_end(wparam != 0, lparam.cast_unsigned())),
        WM_CLOSE => SessionStep::Ignore,
        _ => SessionStep::Other,
    }
}

/// Safe, so it coerces to `WNDPROC` with no `unsafe fn` of ours; its state is the thread-local.
#[allow(unsafe_code, reason = "window calls have no safe wrapper")]
extern "system" fn session_window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match session_step(message, wparam, lparam) {
        SessionStep::Prepare => {
            WATCHING.with_borrow(|watching| {
                if let Some(watching) = watching {
                    // SAFETY: this thread created `window`; the NUL-terminated reason lives in
                    // the thread-local for the call. Without it Windows allows only 5 seconds.
                    unsafe { ShutdownBlockReasonCreate(window, watching.reason.as_ptr()) };
                }
            });
            // TRUE: never veto the end of the session.
            1
        }
        SessionStep::End(end) => {
            if let Some(end) = end {
                notify(SessionNotice::SessionEnd(end));
            }
            // SAFETY: this thread created `window`.
            unsafe { ShutdownBlockReasonDestroy(window) };
            0
        }
        SessionStep::Ignore => 0,
        // SAFETY: the window procedure's own arguments, passed on unchanged.
        SessionStep::Other => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

/// Signals the event `name` made by [`SessionWatcher::start`], so that watcher's process stops.
/// `Ok(false)` when no object has this name. The handle is closed before this returns, so it never
/// keeps the name alive.
#[allow(unsafe_code, reason = "OpenEventW has no safe wrapper")]
pub fn signal_event(name: &str) -> io::Result<bool> {
    let wide_name = wide_nul(OsStr::new(name))?;
    // SAFETY: the name outlives the call; a null result is checked below.
    let raw = unsafe { OpenEventW(EVENT_MODIFY_STATE, FALSE, wide_name.as_ptr()) };
    if raw.is_null() {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_FILE_NOT_FOUND.cast_signed()) {
            return Ok(false);
        }
        return Err(error);
    }
    // SAFETY: `raw` is a new handle nothing else owns.
    let event = unsafe { OwnedHandle::from_raw_handle(raw) };
    set_event(&event)?;
    Ok(true)
}

struct LocalMemory(*mut c_void);

impl Drop for LocalMemory {
    #[allow(unsafe_code, reason = "LocalFree has no safe wrapper")]
    fn drop(&mut self) {
        if self.0.is_null() {
            return;
        }
        // SAFETY: a Win32 allocation this guard alone owns, freed once.
        unsafe { LocalFree(self.0) };
    }
}

/// Creates the named kernel object `name` (`what` names its kind in errors) through `create`: owned
/// by the current user, with a protected DACL for the user, SYSTEM and Administrators, and not
/// inheritable. An existing object of that name is refused, never joined.
#[allow(
    unsafe_code,
    reason = "last-error and handle calls have no safe wrapper"
)]
fn create_private_named(
    name: &str,
    what: &str,
    create: impl FnOnce(*const SECURITY_ATTRIBUTES, *const u16) -> HANDLE,
) -> io::Result<OwnedHandle> {
    let wide_name = wide_nul(OsStr::new(name))?;
    let sid = current_user_sid()?;
    let descriptor = security_descriptor(&format!(
        "O:{sid}D:P(A;;GA;;;{sid})(A;;GA;;;SY)(A;;GA;;;BA)"
    ))?;
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_u32::<SECURITY_ATTRIBUTES>()?,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: FALSE,
    };
    // SAFETY: only this thread's last-error value changes.
    unsafe { SetLastError(ERROR_SUCCESS) };
    let raw = create(&raw const attributes, wide_name.as_ptr());
    // Read at once: an existing object comes back as a success.
    let error = io::Error::last_os_error();
    if raw.is_null() {
        return Err(error);
    }
    // SAFETY: `raw` is a new handle nothing else owns.
    let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
    if error.raw_os_error() == Some(ERROR_ALREADY_EXISTS.cast_signed()) {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{what} named {name} already exists"),
        ));
    }
    Ok(handle)
}

#[allow(unsafe_code, reason = "SDDL conversion has no safe wrapper")]
fn security_descriptor(sddl: &str) -> io::Result<LocalMemory> {
    let wide = wide_nul(OsStr::new(sddl))?;
    let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
    // SAFETY: `wide` is NUL-terminated and outlives the call; the out-parameters are local or null.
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

struct SecurityInfo {
    /// Owns the descriptor that `owner` and `dacl` point into.
    descriptor: LocalMemory,
    /// Null when there is no owner.
    owner: PSID,
    /// Null DACL admits everyone.
    dacl: *mut ACL,
}

struct Ace {
    kind: u8,
    flags: u32,
    mask: u32,
    /// `None` for a non-allow entry.
    allowed_sid: Option<String>,
}

impl SecurityInfo {
    #[allow(unsafe_code, reason = "security descriptors are read through Win32")]
    fn read(handle: HANDLE, kind: SE_OBJECT_TYPE) -> io::Result<Self> {
        let which = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
        let mut owner: PSID = ptr::null_mut();
        let mut dacl: *mut ACL = ptr::null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
        // SAFETY: `handle` stays open; out-parameters are local, group and SACL not requested.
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

    #[allow(unsafe_code, reason = "EqualSid has no safe wrapper")]
    fn owner_is(&self, user: &ProcessUser) -> bool {
        if self.owner.is_null() {
            return false;
        }
        // SAFETY: `self` and `user` keep both SIDs alive.
        let equal = unsafe { EqualSid(self.owner, user.sid()) };
        equal != FALSE
    }

    #[allow(
        unsafe_code,
        reason = "GetSecurityDescriptorControl has no safe wrapper"
    )]
    fn dacl_protected(&self) -> io::Result<bool> {
        let mut control = 0_u16;
        let mut revision = 0_u32;
        // SAFETY: the descriptor is alive and the out-parameters are local.
        let read = unsafe {
            GetSecurityDescriptorControl(self.descriptor.0, &raw mut control, &raw mut revision)
        };
        if read == FALSE {
            return Err(io::Error::last_os_error());
        }
        Ok(control & SE_DACL_PROTECTED != 0)
    }

    /// `None` for a NULL DACL.
    #[allow(unsafe_code, reason = "ACL entries are read through Win32")]
    fn aces(&self) -> io::Result<Option<Vec<Ace>>> {
        if self.dacl.is_null() {
            return Ok(None);
        }
        // SAFETY: `self.dacl` points at an ACL header inside the owned descriptor.
        let header = unsafe { self.dacl.read() };
        let mut aces = Vec::with_capacity(usize::from(header.AceCount));
        for index in 0..u32::from(header.AceCount) {
            let mut ace: *mut c_void = ptr::null_mut();
            // SAFETY: `index` is in range and `ace` is a local out-parameter.
            let found = unsafe { GetAce(self.dacl, index, &raw mut ace) };
            if found == FALSE {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: every entry in the live ACL starts with an `ACE_HEADER`.
            let ace_header = unsafe { ace.cast::<ACE_HEADER>().read() };
            let (mask, allowed_sid) = if ace_header.AceType == ACCESS_ALLOWED_ACE_TYPE {
                // SAFETY: an allow ACE starts with `ACCESS_ALLOWED_ACE` inside the live ACL.
                let allow = unsafe { ace.cast::<ACCESS_ALLOWED_ACE>().read() };
                // The SID is at `SidStart`.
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

struct ProcessUser {
    /// `u64` keeps it aligned for `TOKEN_USER`; the SID points into the same buffer.
    buffer: Vec<u64>,
}

impl ProcessUser {
    #[allow(unsafe_code, reason = "GetCurrentProcess has no safe wrapper")]
    fn current() -> io::Result<Self> {
        // SAFETY: returns a pseudo-handle that needs no closing.
        let process = unsafe { GetCurrentProcess() };
        Self::of_process(process)
    }

    #[allow(unsafe_code, reason = "OpenProcess has no safe wrapper")]
    fn of_pid(pid: u32) -> io::Result<Self> {
        // SAFETY: no pointers; a null result is checked below.
        let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` is a new handle nothing else owns.
        let process = unsafe { OwnedHandle::from_raw_handle(raw) };
        Self::of_process(process.as_raw_handle())
    }

    #[allow(unsafe_code, reason = "token calls have no safe wrapper")]
    fn of_process(process: HANDLE) -> io::Result<Self> {
        let mut raw_token: HANDLE = ptr::null_mut();
        // SAFETY: `process` is open and `raw_token` is local.
        let opened = unsafe { OpenProcessToken(process, TOKEN_QUERY, &raw mut raw_token) };
        if opened == FALSE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a new token handle nothing else owns.
        let token = unsafe { OwnedHandle::from_raw_handle(raw_token) };

        let mut needed = 0_u32;
        // SAFETY: a null buffer only asks for the size.
        let sized = unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                ptr::null_mut(),
                0,
                &raw mut needed,
            )
        };
        // The size query fails by design; only a missing size is an error.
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
        // SAFETY: `buffer_ptr` points at at least `needed` owned bytes.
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

    /// Valid while `self` lives.
    #[allow(
        unsafe_code,
        reason = "reads the TOKEN_USER that GetTokenInformation wrote"
    )]
    fn sid(&self) -> PSID {
        // SAFETY: filled with a checked, aligned `TOKEN_USER`.
        let user = unsafe { self.buffer.as_ptr().cast::<TOKEN_USER>().read() };
        user.User.Sid
    }

    #[allow(unsafe_code, reason = "EqualSid has no safe wrapper")]
    fn same_user(&self, other: &Self) -> bool {
        let (mine, theirs) = (self.sid(), other.sid());
        // SAFETY: both SIDs are kept alive by `self` and `other`.
        let equal = unsafe { EqualSid(mine, theirs) };
        equal != FALSE
    }

    fn sid_string(&self) -> io::Result<String> {
        sid_to_string(self.sid())
    }
}

/// The caller keeps `sid` valid for the call.
#[allow(unsafe_code, reason = "ConvertSidToStringSidW has no safe wrapper")]
fn sid_to_string(sid: PSID) -> io::Result<String> {
    let mut wide: PWSTR = ptr::null_mut();
    // SAFETY: `sid` is valid and `wide` is local.
    let converted = unsafe { ConvertSidToStringSidW(sid, &raw mut wide) };
    if converted == FALSE {
        return Err(io::Error::last_os_error());
    }
    let _allocation = LocalMemory(wide.cast());
    let mut units = Vec::new();
    loop {
        // SAFETY: a NUL-terminated string; reads stop at the NUL.
        let unit = unsafe { wide.wrapping_add(units.len()).read() };
        if unit == 0 {
            break;
        }
        units.push(unit);
    }
    String::from_utf16(&units).map_err(io::Error::other)
}

/// An interior NUL is refused, since Win32 would truncate.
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
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        ENDSESSION_CLOSEAPP, ENDSESSION_LOGOFF, PostMessageW, SendMessageW, WM_APP,
    };

    use super::*;

    fn unique(prefix: &str) -> String {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        format!("{prefix}-{}-{nanos}", std::process::id())
    }

    /// As [`create_private_named`] leaves it: our owner, and a protected DACL of exactly the user,
    /// SYSTEM and Administrators.
    fn assert_private_object(handle: HANDLE) {
        let user = ProcessUser::current().unwrap();
        let security = SecurityInfo::read(handle, SE_KERNEL_OBJECT).unwrap();
        assert!(security.owner_is(&user));
        assert!(security.dacl_protected().unwrap());
        let allowed: Vec<_> = security
            .aces()
            .unwrap()
            .unwrap()
            .into_iter()
            .map(|ace| ace.allowed_sid.unwrap())
            .collect();
        assert_eq!(
            allowed,
            [
                user.sid_string().unwrap().as_str(),
                SYSTEM_SID,
                ADMINISTRATORS_SID
            ]
        );
    }

    fn suspended_exit_child() -> Child {
        let cmd = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\cmd.exe");
        Command::new(cmd)
            .args(["/d", "/c", "exit", "0"])
            .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED)
            .kill_on_drop(true)
            .spawn()
            .unwrap()
    }

    #[tokio::test]
    async fn a_suspended_child_exits_only_after_resume() {
        let mut child = suspended_exit_child();
        assert!(child.try_wait().unwrap().is_none());

        resume_initial_thread(child.id().unwrap()).unwrap();
        let status = time::timeout(Duration::from_secs(10), child.wait())
            .await
            .expect("the resumed child should exit")
            .unwrap();
        assert!(status.success(), "{status}");
    }

    /// What adoption relies on: the child's own handle keeps a protected Job and its name after
    /// the supervisor's handle closes, and the name goes with the child.
    #[tokio::test]
    async fn a_protected_named_job_outlives_its_handle_for_as_long_as_its_child_runs() {
        let name = format!(r"Local\{}", unique("ck-sys-test-job"));
        let job = Job::protected_named(&name).unwrap();
        assert_eq!(
            Job::protected_named(&name).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_private_object(job.handle.as_raw_handle());

        let mut child = suspended_exit_child();
        let pid = child.id().unwrap();
        job.assign(&child).unwrap();
        job.share_with(&child).unwrap();
        drop(job);
        assert!(
            time::timeout(Duration::from_secs(1), child.wait())
                .await
                .is_err(),
            "a protected child died when its Job handle closed"
        );

        let reopened = JobQuery::open(&name)
            .unwrap()
            .expect("the child's handle keeps the Job's name");
        assert!(reopened.owned_by_current_user().unwrap());
        let process = ProcessHandle::open(pid).unwrap().expect("the child runs");
        assert!(process.is_in(&reopened).unwrap());
        assert!(process.runs_as_current_user().unwrap());
        assert!(!process.has_exited().unwrap());
        let created = process.creation_time().unwrap();
        assert_ne!(created, 0);
        drop(reopened);

        resume_initial_thread(pid).unwrap();
        let status = time::timeout(Duration::from_secs(10), child.wait())
            .await
            .expect("the resumed child should exit")
            .unwrap();
        assert!(status.success(), "{status}");
        assert!(process.has_exited().unwrap());
        assert_eq!(process.creation_time().unwrap(), created);
        // The child's handles close as it ends.
        time::timeout(Duration::from_secs(5), async {
            while JobQuery::open(&name).unwrap().is_some() {
                time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the Job's name ends with its child");

        drop(process);
        drop(child);
        match ProcessHandle::open(pid) {
            Ok(None) => {}
            // Reused meanwhile, by our user or another.
            Ok(Some(reused)) => assert_ne!(reused.creation_time().unwrap(), created),
            Err(error) => assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error}"),
        }
    }

    #[test]
    fn the_computer_started_before_this_process() {
        let this = ProcessHandle::open(std::process::id()).unwrap().unwrap();
        let boot = boot_time().expect("the clock reads after the boot");
        assert!(boot <= this.creation_time().unwrap());
    }

    /// What the supervisor relies on for its stop event; only the owner's sign-out and shutdown
    /// checks reach the window's half.
    #[test]
    fn the_stop_event_is_private_refuses_a_second_creator_and_reaches_its_watcher() {
        let name = format!(r"Local\{}", unique("ck-sys-test-stop"));
        let event = create_private_named(&name, "an event", create_auto_reset_event).unwrap();
        assert_private_object(event.as_raw_handle());
        assert_eq!(
            create_private_named(&name, "an event", create_auto_reset_event)
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(
            SessionWatcher::start(&name, "testing", |_| {})
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
        drop(event);
        assert!(
            !signal_event(&name).unwrap(),
            "the name ends with its handle"
        );

        let (sender, notices) = mpsc::channel();
        let watcher = SessionWatcher::start(&name, "testing", move |notice| {
            let _ = sender.send(notice);
        })
        .unwrap();
        assert!(signal_event(&name).unwrap());
        let notice = notices.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(notice, SessionNotice::StopEvent), "{notice:?}");
        drop(watcher);
        assert!(
            !signal_event(&name).unwrap(),
            "dropping the watcher closes the event"
        );
        assert!(notices.try_recv().is_err(), "nothing else was reported");
    }

    /// The half of the session's end that a test can reach: the window procedure allows the end
    /// at once and, at the end, returns only after the stop it reported. A cancelled end stops
    /// nothing.
    #[test]
    #[allow(unsafe_code, reason = "SendMessageW has no safe wrapper")]
    fn the_end_of_the_session_is_answered_only_after_the_stop() {
        let name = format!(r"Local\{}", unique("ck-sys-test-end"));
        let (sender, notices) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let watcher = SessionWatcher::start(&name, "testing", move |notice| {
            let ending = matches!(notice, SessionNotice::SessionEnd(_));
            let _ = sender.send(notice);
            if ending {
                let _ = released.recv_timeout(Duration::from_secs(10));
            }
        })
        .unwrap();
        let send = |message: u32, wparam: WPARAM, lparam: LPARAM| {
            let window = ptr::with_exposed_provenance_mut::<c_void>(watcher.window);
            // SAFETY: no memory is passed; it returns once the watcher's thread has answered.
            unsafe { SendMessageW(window, message, wparam, lparam) }
        };
        assert_eq!(send(WM_QUERYENDSESSION, 0, 0), 1, "never veto the end");
        assert!(notices.try_recv().is_err(), "nothing stops before the end");

        let logoff = LPARAM::try_from(ENDSESSION_LOGOFF).unwrap();
        assert_eq!(send(WM_ENDSESSION, 0, logoff), 0);
        assert!(notices.try_recv().is_err(), "a cancelled end stops nothing");

        let close_app = LPARAM::try_from(ENDSESSION_CLOSEAPP).unwrap();
        for (lparam, expected) in [
            (logoff, SessionEnd::SignOut),
            (close_app, SessionEnd::CloseApp),
        ] {
            let (answered, answers) = mpsc::channel();
            thread::scope(|scope| {
                scope.spawn(|| {
                    let _ = answered.send(send(WM_ENDSESSION, 1, lparam));
                });
                let notice = notices.recv_timeout(Duration::from_secs(5)).unwrap();
                assert!(
                    matches!(notice, SessionNotice::SessionEnd(end) if end == expected),
                    "{notice:?}"
                );
                assert!(
                    answers.recv_timeout(Duration::from_millis(500)).is_err(),
                    "answered before the stop ended"
                );
                release.send(()).unwrap();
                assert_eq!(answers.recv_timeout(Duration::from_secs(5)).unwrap(), 0);
            });
        }
        drop(watcher);
    }

    /// Any process on the desktop can post to the window or the thread, a broadcast included, so
    /// no message may end the watcher or destroy its window.
    #[test]
    #[allow(unsafe_code, reason = "PostMessageW has no safe wrapper")]
    fn no_window_message_ends_the_watcher() {
        let name = format!(r"Local\{}", unique("ck-sys-test-post"));
        let (sender, notices) = mpsc::channel();
        let watcher = SessionWatcher::start(&name, "testing", move |notice| {
            let _ = sender.send(notice);
        })
        .unwrap();
        let window = ptr::with_exposed_provenance_mut::<c_void>(watcher.window);
        let close_app = LPARAM::try_from(ENDSESSION_CLOSEAPP).unwrap();
        // Posted messages arrive in order, so the close request's notice shows the ones before it
        // were read and the window still stood.
        for (message, wparam, lparam) in [
            (WM_APP, 0, 0),
            (WM_CLOSE, 0, 0),
            (WM_QUIT, 0, 0),
            (WM_ENDSESSION, 1, close_app),
        ] {
            // SAFETY: no memory is passed.
            let posted = unsafe { PostMessageW(window, message, wparam, lparam) };
            assert_ne!(posted, FALSE, "{message:#x}");
        }
        let notice = notices.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(
            matches!(notice, SessionNotice::SessionEnd(SessionEnd::CloseApp)),
            "{notice:?}"
        );

        assert!(signal_event(&name).unwrap());
        let notice = notices.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(notice, SessionNotice::StopEvent), "{notice:?}");
        drop(watcher);
        assert!(!signal_event(&name).unwrap(), "the drop ends the watcher");
        assert!(notices.try_recv().is_err(), "nothing failed");
    }

    #[test]
    fn the_window_never_vetoes_and_stops_at_the_end_of_the_session() {
        let logoff = LPARAM::try_from(ENDSESSION_LOGOFF).unwrap();
        assert_eq!(session_step(WM_QUERYENDSESSION, 0, 0), SessionStep::Prepare);
        assert_eq!(
            session_step(WM_ENDSESSION, 1, logoff),
            SessionStep::End(Some(SessionEnd::SignOut))
        );
        assert_eq!(
            session_step(WM_ENDSESSION, 0, logoff),
            SessionStep::End(None)
        );
        assert_eq!(session_step(WM_CLOSE, 0, 0), SessionStep::Ignore);
        assert_eq!(session_step(WM_APP, 0, 0), SessionStep::Other);
    }

    #[tokio::test]
    async fn an_unprotected_child_dies_when_its_job_handle_closes() {
        let job = Job::kill_on_close().unwrap();
        let mut child = suspended_exit_child();
        job.assign(&child).unwrap();
        assert!(
            child.try_wait().unwrap().is_none(),
            "the child exited before its Job closed"
        );
        // A suspended child cannot exit on its own.
        drop(job);

        time::timeout(Duration::from_secs(10), child.wait())
            .await
            .expect("an unprotected child should die with its Job handle")
            .unwrap();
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
