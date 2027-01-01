//! The client side. `connect` and `shutdown` never start a supervisor; `ensure` does.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use serde::de::DeserializeOwned;
use tokio::time::{Instant, sleep, sleep_until, timeout, timeout_at};

use crate::error::{Error, Result};
use crate::ipc::endpoint::Endpoint;
use crate::ipc::protocol::{Empty, HelloReply, Request, Response, ServiceStatus, StatusReply};
use crate::ipc::transport::{Connection, handshake, handshake_for_shutdown};
use crate::ipc::{MAX_REQUEST_BYTES, MAX_RESPONSE_BYTES};
use crate::layout;
use crate::paths::{DATA_VAR, HOME_VAR, Paths, Profile};

/// The arguments `ensure` passes to start the supervisor.
pub const SUPERVISOR_RUN_ARGS: [&str; 3] = ["supervisor", "run", "--detached"];

/// How long `ensure` waits for a new supervisor to answer.
pub const SPAWN_WAIT: Duration = Duration::from_secs(10);

/// Longer when one-time MySQL or PostgreSQL initialization may run first.
const SPAWN_WAIT_INIT: Duration = Duration::from_secs(60);

const CONNECT_DEADLINE: Duration = Duration::from_secs(5);

/// Longer than any start or stop (PostgreSQL may take 60 s).
const CALL_DEADLINE: Duration = Duration::from_secs(90);

/// The reply comes only after every service has stopped.
pub(crate) const SHUTDOWN_DEADLINE: Duration = crate::service::adapters::SHUTDOWN_BUDGET;

const EXIT_WAIT: Duration = Duration::from_secs(15);

const POLL_INTERVAL: Duration = Duration::from_millis(100);

const LOG_TAIL_LINES: usize = 20;

const LOG_TAIL_BYTES: u64 = 16 * 1024;

/// A connection to the supervisor that passed the peer check and `hello`.
#[derive(Debug)]
pub struct Client {
    /// `None` after a failed request: a late reply could still be in flight.
    connection: Option<Connection>,
    hello: HelloReply,
}

/// Connects to the running supervisor;
/// [`Error::SupervisorUnavailable`](crate::Error::SupervisorUnavailable) when none is.
pub async fn connect(paths: &Paths) -> Result<Client> {
    within(
        CONNECT_DEADLINE,
        "the supervisor to answer",
        open_client(paths),
    )
    .await
}

async fn open_client(paths: &Paths) -> Result<Client> {
    let endpoint = Endpoint::locate(&paths.data)?.ok_or_else(not_running)?;
    let mut connection = Connection::open(&endpoint).await?;
    let hello = handshake(&mut connection, &endpoint).await?;
    Ok(Client {
        connection: Some(connection),
        hello,
    })
}

/// Connects, starting a detached supervisor first when none runs.
pub async fn ensure(paths: &Paths) -> Result<Client> {
    match connect(paths).await {
        Err(Error::SupervisorUnavailable { .. }) => {}
        connected => return connected,
    }
    layout::ensure(paths)?;
    let child = spawn_supervisor(paths)?;
    wait_for_supervisor(paths, child).await
}

/// Stops every service and the supervisor; `Ok(false)` when none ran. `hello` and `shutdown` never
/// change, so this also stops a supervisor of another protocol version.
pub async fn shutdown(paths: &Paths) -> Result<bool> {
    let Some(endpoint) = Endpoint::locate(&paths.data)? else {
        return Ok(false);
    };
    let opened = within(
        CONNECT_DEADLINE,
        "the supervisor to answer",
        Connection::open(&endpoint),
    )
    .await;
    let mut connection = match opened {
        Ok(connection) => connection,
        Err(Error::SupervisorUnavailable { .. }) => return Ok(false),
        Err(error) => return Err(error),
    };

    let original = within(
        CONNECT_DEADLINE,
        "the supervisor to answer",
        handshake_for_shutdown(&mut connection, &endpoint),
    )
    .await?;

    let answer = within(
        SHUTDOWN_DEADLINE,
        "the supervisor to stop its services",
        exchange::<Empty>(&mut connection, &Request::Shutdown {}),
    )
    .await;
    // The supervisor waits for the client to close first.
    drop(connection);
    answer?.into_result()?;
    wait_until_gone(&endpoint, original.pid).await?;
    Ok(true)
}

impl Client {
    /// The supervisor's reply to `hello`.
    pub fn hello(&self) -> &HelloReply {
        &self.hello
    }

    pub async fn status(&mut self) -> Result<StatusReply> {
        self.call(&Request::Status {}).await
    }

    pub async fn start(&mut self, service: &str) -> Result<ServiceStatus> {
        self.call(&Request::Start {
            service: service.to_owned(),
        })
        .await
    }

    pub async fn stop(&mut self, service: &str) -> Result<ServiceStatus> {
        self.call(&Request::Stop {
            service: service.to_owned(),
        })
        .await
    }

    /// Sends `request` and reads its reply within [`CALL_DEADLINE`].
    async fn call<T: DeserializeOwned>(&mut self, request: &Request) -> Result<T> {
        let connection = self
            .connection
            .as_mut()
            .ok_or_else(|| Error::SupervisorUnavailable {
                detail: "an earlier request on this connection failed".to_owned(),
            })?;
        let answer = within(
            CALL_DEADLINE,
            "the supervisor to answer",
            exchange::<T>(connection, request),
        )
        .await;
        match answer {
            Ok(response) => response.into_result().map_err(Error::from),
            Err(error) => {
                self.connection = None;
                Err(error)
            }
        }
    }
}

async fn exchange<T: DeserializeOwned>(
    connection: &mut Connection,
    request: &Request,
) -> Result<Response<T>> {
    connection.send(request, MAX_REQUEST_BYTES).await?;
    connection
        .recv::<Response<T>>(MAX_RESPONSE_BYTES)
        .await?
        .ok_or_else(|| Error::SupervisorUnavailable {
            detail: "it closed the connection without answering".to_owned(),
        })
}

async fn within<T>(
    limit: Duration,
    what: &'static str,
    future: impl Future<Output = Result<T>>,
) -> Result<T> {
    timeout(limit, future)
        .await
        .map_err(|_| Error::Timeout(what))?
}

fn not_running() -> Error {
    Error::SupervisorUnavailable {
        detail: "it is not running".to_owned(),
    }
}

/// Retries until the new supervisor answers. A child exiting 0 lost the lock to another, so keep
/// waiting for that one.
async fn wait_for_supervisor(paths: &Paths, mut child: Child) -> Result<Client> {
    let wait = if crate::config::mysql_init_pending(paths)
        || crate::config::postgresql_init_pending(paths)
    {
        SPAWN_WAIT_INIT
    } else {
        SPAWN_WAIT
    };
    let deadline = Instant::now() + wait;
    let mut lost_the_lock = false;
    loop {
        match connect(paths).await {
            // Not answering yet, or still initializing.
            Err(Error::SupervisorUnavailable { .. } | Error::Timeout(_)) => {}
            connected => return connected,
        }
        if !lost_the_lock {
            match child.try_wait() {
                Ok(None) => {}
                Ok(Some(status)) if status.success() => lost_the_lock = true,
                Ok(Some(status)) => {
                    return Err(not_started(paths, &format!("it exited with {status}")));
                }
                Err(e) => return Err(Error::os("check on the new supervisor", e)),
            }
        }
        if Instant::now() >= deadline {
            let reason = format!("it did not answer within {} s", wait.as_secs());
            return Err(not_started(paths, &reason));
        }
        sleep(POLL_INTERVAL).await;
    }
}

/// The error for a supervisor that did not come up, with the end of its log.
fn not_started(paths: &Paths, reason: &str) -> Error {
    let log = paths.supervisor_log();
    let tail = log_tail(&log);
    let tail = if tail.is_empty() {
        "(nothing)".to_owned()
    } else {
        tail
    };
    Error::SupervisorUnavailable {
        detail: format!(
            "it did not start: {reason}. The end of {}:\n{tail}",
            log.display()
        ),
    }
}

fn log_tail(path: &Path) -> String {
    let Ok(mut file) = File::open(path) else {
        return String::new();
    };
    let len = file.metadata().map(|meta| meta.len()).unwrap_or(0);
    if file
        .seek(SeekFrom::Start(len.saturating_sub(LOG_TAIL_BYTES)))
        .is_err()
    {
        return String::new();
    }
    let mut bytes = Vec::new();
    if file.take(LOG_TAIL_BYTES).read_to_end(&mut bytes).is_err() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    let skip = lines.len().saturating_sub(LOG_TAIL_LINES);
    lines[skip..].join("\n")
}

/// Polls until the endpoint has no listener or a replacement answers.
async fn wait_until_gone(endpoint: &Endpoint, original_pid: u32) -> Result<()> {
    let deadline = Instant::now() + EXIT_WAIT;
    loop {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let probe = timeout_at(
            deadline.min(now + CONNECT_DEADLINE),
            ExitProbe::at(endpoint),
        )
        .await;
        if Instant::now() >= deadline {
            break;
        }
        if probe.is_ok_and(|probe| probe.confirms_exit(original_pid)) {
            return Ok(());
        }
        sleep_until(deadline.min(Instant::now() + POLL_INTERVAL)).await;
    }
    Err(Error::Timeout("the supervisor to exit"))
}

/// `SupervisorUnavailable` on open means no listener; during `hello` it can mean a busy supervisor.
enum ExitProbe {
    OpenFailed(Error),
    Greeted(Result<HelloReply>),
}

impl ExitProbe {
    async fn at(endpoint: &Endpoint) -> Self {
        match Connection::open(endpoint).await {
            Ok(mut connection) => {
                Self::Greeted(handshake_for_shutdown(&mut connection, endpoint).await)
            }
            Err(error) => Self::OpenFailed(error),
        }
    }

    fn confirms_exit(self, original_pid: u32) -> bool {
        if original_pid == 0 {
            return false;
        }
        match self {
            Self::OpenFailed(Error::SupervisorUnavailable { .. }) => true,
            Self::Greeted(Ok(hello)) => hello.pid != 0 && hello.pid != original_pid,
            _ => false,
        }
    }
}

/// Spawns a detached supervisor without waiting. A reinstall while the app runs replaces the
/// binary, so the path is checked first.
fn spawn_supervisor(paths: &Paths) -> Result<Child> {
    let exe = crate::hosts::program_path()?;
    sys::spawn_detached(&exe, paths)
}

/// Runs in the data folder (so no caller folder is held open) with the test-profile variables for
/// `paths`.
fn supervisor_command(exe: &Path, paths: &Paths) -> Result<Command> {
    let log_path = paths.supervisor_log();
    let log = layout::open_log(&log_path)?;
    let log_for_errors = log
        .try_clone()
        .map_err(|e| Error::io("open", &log_path, e))?;
    let mut command = Command::new(exe);
    command
        .args(SUPERVISOR_RUN_ARGS)
        .current_dir(&paths.data)
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(log_for_errors);
    match paths.profile {
        Profile::Isolated => command
            .env(HOME_VAR, &paths.home)
            .env(DATA_VAR, &paths.data),
        Profile::Standard => command.env_remove(HOME_VAR).env_remove(DATA_VAR),
    };
    Ok(command)
}

#[cfg(unix)]
use self::unix as sys;
#[cfg(windows)]
use self::windows as sys;

#[cfg(unix)]
mod unix {
    use std::path::Path;
    use std::process::Child;

    use super::supervisor_command;
    use crate::error::{Error, Result};
    use crate::paths::Paths;

    /// No process group: the child calls `setsid`, which a group leader cannot.
    pub(super) fn spawn_detached(exe: &Path, paths: &Paths) -> Result<Child> {
        supervisor_command(exe, paths)?
            .spawn()
            .map_err(|e| Error::io("run", exe, e))
    }
}

#[cfg(windows)]
mod windows {
    use std::io;
    use std::os::windows::process::CommandExt;
    use std::path::Path;
    use std::process::Child;

    use ck_sys::windows::{
        CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW,
        stop_std_handle_inheritance,
    };

    use super::supervisor_command;
    use crate::error::{Error, Result};
    use crate::paths::Paths;

    /// No console, a new process group and breakaway from the caller's Job. Std handles are made
    /// non-inheritable so no caller pipe is held open.
    pub(super) fn spawn_detached(exe: &Path, paths: &Paths) -> Result<Child> {
        stop_std_handle_inheritance()
            .map_err(|e| Error::os("make the standard handles non-inheritable", e))?;
        let detached = CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP;
        let spawned = match spawn_with_flags(exe, paths, detached | CREATE_BREAKAWAY_FROM_JOB)? {
            // The Job forbids breakaway, so stay in it.
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                spawn_with_flags(exe, paths, detached)?
            }
            other => other,
        };
        spawned.map_err(|e| Error::io("run", exe, e))
    }

    fn spawn_with_flags(exe: &Path, paths: &Paths, flags: u32) -> Result<io::Result<Child>> {
        Ok(supervisor_command(exe, paths)?
            .creation_flags(flags)
            .spawn())
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::path::PathBuf;

    use super::*;
    use crate::ipc::protocol::PROTOCOL;
    use crate::paths::BuildKind;

    #[test]
    fn only_an_absent_listener_or_a_valid_replacement_confirms_exit() {
        let original_pid = 42;
        let hello = HelloReply {
            protocol: PROTOCOL,
            version: "0.1.0".to_owned(),
            pid: original_pid,
            build: BuildKind::Debug,
            data_dir: PathBuf::from("expected"),
        };
        let inconclusive = [
            (
                "busy pipe",
                ExitProbe::OpenFailed(Error::os(
                    "connect to the pipe",
                    io::ErrorKind::WouldBlock.into(),
                )),
            ),
            ("peer rejected", ExitProbe::OpenFailed(Error::PeerRejected)),
            (
                "EOF during hello",
                ExitProbe::Greeted(Err(Error::SupervisorUnavailable {
                    detail: "it closed the connection without answering".to_owned(),
                })),
            ),
            (
                "malformed hello",
                ExitProbe::Greeted(Err(Error::Malformed(
                    serde_json::from_str::<HelloReply>("{}").unwrap_err(),
                ))),
            ),
            (
                "wrong folder",
                ExitProbe::Greeted(Err(Error::WrongSupervisor {
                    expected: hello.data_dir.clone(),
                    actual: PathBuf::from("other"),
                })),
            ),
            ("same pid", ExitProbe::Greeted(Ok(hello.clone()))),
            (
                "zero pid",
                ExitProbe::Greeted(Ok(HelloReply {
                    pid: 0,
                    ..hello.clone()
                })),
            ),
        ];
        for (case, probe) in inconclusive {
            assert!(!probe.confirms_exit(original_pid), "{case}");
        }
        assert!(ExitProbe::OpenFailed(not_running()).confirms_exit(original_pid));
        assert!(
            ExitProbe::Greeted(Ok(HelloReply {
                pid: original_pid + 1,
                ..hello
            }))
            .confirms_exit(original_pid)
        );
    }
}
