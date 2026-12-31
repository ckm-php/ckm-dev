//! One service process: the port check, the spawn, the task that watches an
//! owned child, signals, readiness and the stop sequence.
//!
//! An owned child's watcher is its only reaper and sends all its signals. On
//! Unix it checks for exit without reaping, so the child pins the original
//! group id until cleanup. An adopted process is not our child; it gets only
//! graceful stops, with its identity and group checked before signalling.

use std::ffi::OsString;
use std::fmt;
#[cfg(any(unix, windows))]
use std::io;
#[cfg(unix)]
use std::io::Write;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
#[cfg(unix)]
use std::process::ExitStatus;
use std::process::Stdio;
use std::time::Duration;

use tokio::net::TcpStream;
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{self, Instant};

#[cfg(unix)]
use ck_sys::unix::{self, ChildExit, Delivery, Owner, Pid, Signal};
#[cfg(windows)]
use ck_sys::windows::{
    CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CREATE_SUSPENDED, Job, resume_initial_thread,
};

use crate::error::{Error, Result};
use crate::layout;
use crate::paths::Paths;
#[cfg(unix)]
use crate::service::identity;
#[cfg(unix)]
use crate::service::manager::Adopted;
use crate::service::manager::{KILL_WAIT, READY_POLL_INTERVAL};
use crate::service::spec::{ReadyCheck, ServiceSpec, StopMethod, StopSignal};

/// How long one loopback connect may take, in the port check and readiness.
/// A connect to a closed port can take seconds on Windows.
const CONNECT_TIMEOUT: Duration = Duration::from_millis(200);

/// How often a Unix child is checked for exit or group cleanup retried,
/// and how often a stop checks an adopted process for exit.
#[cfg(unix)]
const EXIT_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// The variables every service inherits from the supervisor; everything
/// else is cleared, except the names a spec adds (`inherit_env`). `PATH` is
/// deliberately absent: programs are absolute, and an adapter that needs a
/// search path sets it in its own spec.
#[cfg(unix)]
pub(super) const INHERITED_VARS: [&str; 1] = ["TMPDIR"];
#[cfg(windows)]
pub(super) const INHERITED_VARS: [&str; 3] = ["TEMP", "TMP", "SystemRoot"];

/// Set to the profile's home folder, so the services of a test profile stay
/// inside it.
#[cfg(unix)]
pub(super) const OS_HOME_VAR: &str = "HOME";
#[cfg(windows)]
pub(super) const OS_HOME_VAR: &str = "USERPROFILE";

/// Fails with `port_in_use`, naming the port, when something already holds
/// `127.0.0.1` on a port the spec declares (none for a service whose port is
/// 0). A port is never changed.
pub(super) async fn check_ports(spec: &ServiceSpec) -> Result<()> {
    for port in spec.ports() {
        check_port(spec, port).await?;
    }
    Ok(())
}

async fn check_port(spec: &ServiceSpec, port: u16) -> Result<()> {
    let address = loopback(port);
    let in_use = || Error::PortInUse {
        service: spec.id.to_string(),
        port,
    };
    match std::net::TcpListener::bind(address) {
        Ok(listener) => drop(listener),
        Err(error) if is_port_taken(&error) => return Err(in_use()),
        Err(error) => {
            return Err(Error::StartFailed {
                service: spec.id.to_string(),
                reason: format!("cannot check port {port}: {error}"),
            });
        }
    }
    // Here a bind to 127.0.0.1 can succeed beside a listener on 0.0.0.0.
    #[cfg(any(target_os = "macos", windows))]
    if connects(address).await {
        return Err(in_use());
    }
    Ok(())
}

/// Windows reports a port that another socket holds exclusively, or that the
/// system reserves, as access denied.
fn is_port_taken(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::AddrInUse
        || (cfg!(windows) && error.kind() == std::io::ErrorKind::PermissionDenied)
}

fn loopback(port: u16) -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, port))
}

async fn connects(address: SocketAddr) -> bool {
    matches!(
        time::timeout(CONNECT_TIMEOUT, TcpStream::connect(address)).await,
        Ok(Ok(_))
    )
}

/// Gives `command` the service environment, its working folder (the
/// profile's data folder unless the spec names one), no input, and the
/// service's log as its output.
///
/// The environment is cleared, then gets [`INHERITED_VARS`], the profile's
/// home, the spec's inherited names that the supervisor has, and last the
/// spec's own variables.
fn prepare(command: &mut Command, spec: &ServiceSpec, paths: &Paths) -> Result<()> {
    let log_path = paths.service_log(&spec.id);
    let log = layout::open_log(&log_path)?;
    let log_for_errors = log
        .try_clone()
        .map_err(|error| Error::io("open", &log_path, error))?;
    command
        .env_clear()
        .envs(
            INHERITED_VARS
                .iter()
                .filter_map(|name| std::env::var_os(name).map(|value| (name, value))),
        )
        .env(OS_HOME_VAR, &paths.home)
        .envs(
            spec.inherit_env
                .iter()
                .filter_map(|name| std::env::var_os(name).map(|value| (name, value))),
        )
        .envs(
            spec.env
                .iter()
                .map(|(name, value)| (name.as_os_str(), value.as_os_str())),
        )
        .current_dir(spec.working_dir.as_deref().unwrap_or(&paths.data))
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(log_for_errors);
    Ok(())
}

/// Why the spec's working folder cannot be used, if it cannot. Checked
/// before a spawn, which would otherwise fail as if the program were
/// missing.
fn working_dir_problem(spec: &ServiceSpec) -> Option<String> {
    let dir = spec.working_dir.as_ref()?;
    match std::fs::metadata(dir) {
        Ok(metadata) if metadata.is_dir() => None,
        Ok(_) => Some(format!(
            "its working folder {} is not a folder",
            dir.display()
        )),
        Err(error) => Some(format!(
            "cannot use its working folder {}: {error}",
            dir.display()
        )),
    }
}

/// A service child that no task watches yet. Until one does, nothing can
/// reap it, so `pid` is still its own.
#[derive(Debug)]
pub(super) struct Spawned {
    child: Child,
    pid: u32,
    #[cfg(unix)]
    protected: bool,
    #[cfg(windows)]
    job: Job,
}

/// Kept internal so an unconfirmed cleanup still uses the existing IPC error.
#[derive(Debug)]
pub(super) enum LaunchFailure {
    Clean(Error),
    #[cfg(windows)]
    Unconfirmed {
        error: Error,
        pid: u32,
        exit: oneshot::Receiver<()>,
    },
}

impl From<Error> for LaunchFailure {
    fn from(error: Error) -> Self {
        Self::Clean(error)
    }
}

/// Spawns the service with an argument list, never a shell, as the leader of
/// its own process group (Unix) or with no window (Windows). On Windows the
/// child starts suspended and is only resumed once it is in its Job.
pub(super) async fn spawn(
    spec: &ServiceSpec,
    paths: &Paths,
) -> std::result::Result<Spawned, LaunchFailure> {
    let failed = |reason: String| Error::StartFailed {
        service: spec.id.to_string(),
        reason,
    };
    if let Some(reason) = working_dir_problem(spec) {
        return Err(failed(reason).into());
    }
    #[cfg(windows)]
    let job = if spec.protected {
        Job::protected()
    } else {
        Job::kill_on_close()
    }
    .map_err(|error| failed(format!("cannot create its Job Object: {error}")))?;
    let mut command = Command::new(&spec.program);
    command.args(&spec.args);
    prepare(&mut command, spec, paths)?;
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP | CREATE_SUSPENDED);
    let child = command
        .spawn()
        .map_err(|error| failed(format!("cannot run {}: {error}", spec.program.display())))?;
    let pid = child
        .id()
        .ok_or_else(|| failed("it exited before it could be watched".to_owned()))?;
    #[cfg(windows)]
    let child = {
        let confined = job
            .assign(&child)
            .map_err(|error| format!("cannot put it in a Job Object: {error}"))
            .and_then(|()| {
                resume_initial_thread(pid)
                    .map_err(|error| format!("cannot resume its initial thread: {error}"))
            });
        if let Err(reason) = confined {
            return Err(clean_up_failed_start(child, pid, failed, reason, KILL_WAIT).await);
        }
        child
    };
    Ok(Spawned {
        child,
        pid,
        #[cfg(unix)]
        protected: spec.protected,
        #[cfg(windows)]
        job,
    })
}

#[cfg(windows)]
trait FailedChild: Send + 'static {
    fn terminate(&mut self) -> io::Result<()>;
    fn wait_for_exit(&mut self) -> impl Future<Output = io::Result<()>> + Send;
}

#[cfg(windows)]
impl FailedChild for Child {
    fn terminate(&mut self) -> io::Result<()> {
        self.start_kill()
    }

    async fn wait_for_exit(&mut self) -> io::Result<()> {
        self.wait().await.map(|_| ())
    }
}

#[cfg(windows)]
async fn clean_up_failed_start(
    mut child: impl FailedChild,
    pid: u32,
    failed: impl FnOnce(String) -> Error,
    reason: String,
    limit: Duration,
) -> LaunchFailure {
    // Job assignment may have failed, so use the child's own handle.
    let cleanup_error = match child.terminate() {
        Err(error) => format!("cannot terminate the child: {error}"),
        Ok(()) => match time::timeout(limit, child.wait_for_exit()).await {
            Ok(Ok(())) => return LaunchFailure::Clean(failed(reason)),
            Ok(Err(error)) => format!("cannot wait for the child: {error}"),
            Err(_) => format!("the child did not exit within {limit:?}"),
        },
    };
    let (confirmed, exit) = oneshot::channel();
    tokio::spawn(async move {
        loop {
            time::sleep(Duration::from_secs(1)).await;
            // TerminateProcess can fail when the child has already exited.
            // Even then, only a successful wait confirms that it is gone.
            let _ = child.terminate();
            if matches!(
                time::timeout(limit, child.wait_for_exit()).await,
                Ok(Ok(()))
            ) {
                drop(child);
                let _ = confirmed.send(());
                break;
            }
        }
    });
    LaunchFailure::Unconfirmed {
        error: failed(format!("{reason}; exit is unconfirmed: {cleanup_error}")),
        pid,
        exit,
    }
}

impl Spawned {
    pub(super) fn pid(&self) -> u32 {
        self.pid
    }

    /// Nothing to do on Windows: [`spawn`] put the child in its Job before
    /// resuming it. An unprotected service's Job is kill-on-close; a protected
    /// service's is not.
    #[cfg(windows)]
    pub(super) async fn confine(&mut self) -> std::result::Result<(), String> {
        Ok(())
    }

    /// Nothing to do on Unix: the child has led its own process group since
    /// the spawn.
    #[cfg(unix)]
    pub(super) async fn confine(&mut self) -> std::result::Result<(), String> {
        Ok(())
    }

    /// Runs `action` unless the child has already exited.
    fn act(
        &mut self,
        action: Action,
        #[cfg(unix)] read_owner: impl FnOnce(Pid) -> io::Result<Option<Owner>>,
    ) -> ActionResult {
        if self.has_exited()? {
            return Ok(Reached::Exited);
        }
        #[cfg(unix)]
        return self.deliver_unix(action, read_owner);
        #[cfg(windows)]
        self.deliver(action)
    }

    /// Whether the leader has exited. The action path must not reap it.
    #[cfg(unix)]
    fn has_exited(&self) -> Result<bool> {
        self.unix_pid()
            .and_then(unix::exited_without_reaping)
            .map_err(|error| Error::os("check a service process", error))
    }

    #[cfg(unix)]
    fn unix_pid(&self) -> io::Result<Pid> {
        Pid::new(self.pid).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    }

    #[cfg(windows)]
    fn has_exited(&mut self) -> Result<bool> {
        self.child
            .try_wait()
            .map(|status| status.is_some())
            .map_err(|error| Error::os("check a service process", error))
    }

    #[cfg(unix)]
    fn deliver_unix(
        &self,
        action: Action,
        read_owner: impl FnOnce(Pid) -> io::Result<Option<Owner>>,
    ) -> ActionResult {
        let pid = self
            .unix_pid()
            .map_err(|error| Error::os("identify a service process", error))?;
        require_current_owner(pid, read_owner).map_err(|error| {
            ActionError::Unverifiable(Error::os("verify a service process before acting", error))
        })?;
        let sent = match action {
            Action::Check => {
                return if self.has_exited()? {
                    Ok(Reached::Exited)
                } else {
                    Ok(Reached::Verified)
                };
            }
            Action::Signal(stop) => unix::signal_process(pid, stop.into()),
            Action::Kill => unix::signal_group(pid, Signal::Kill),
        }
        .map_err(|error| Error::os("signal a service process", error))
        .map(reached);
        // A graceful signal can race with the leader's exit. A group signal
        // error, on the other hand, must not count as a successful cleanup.
        if matches!(action, Action::Signal(_)) && sent.is_err() && self.has_exited()? {
            return Ok(Reached::Exited);
        }
        sent.map_err(Into::into)
    }

    /// Only a waitable leader pins its pid. Never signal a group on `ECHILD`.
    #[cfg(unix)]
    fn can_reap(
        &self,
        read_owner: impl FnOnce(Pid) -> io::Result<Option<Owner>>,
        kill_group: impl FnOnce(Pid, Signal) -> io::Result<Delivery>,
    ) -> io::Result<bool> {
        let pid = self.unix_pid()?;
        match unix::child_exit(pid)? {
            ChildExit::Running => Ok(false),
            ChildExit::Unreaped => {
                if !self.protected {
                    require_current_owner(pid, read_owner)?;
                    // `NoSuchProcess` is benign; every other error must keep
                    // the leader unreaped and the record installed.
                    match kill_group(pid, Signal::Kill)? {
                        Delivery::Sent | Delivery::NoSuchProcess => {}
                    }
                }
                Ok(true)
            }
            ChildExit::NotWaitable => {
                Err(io::Error::other("the service child is no longer waitable"))
            }
        }
    }

    #[cfg(windows)]
    fn deliver(&mut self, action: Action) -> ActionResult {
        match action {
            Action::Kill => self
                .job
                .terminate(1)
                .map_err(|error| Error::os("terminate the Job Object of a service", error))?,
        }
        Ok(Reached::Sent)
    }
}

#[cfg(unix)]
fn require_current_owner(
    pid: Pid,
    read_owner: impl FnOnce(Pid) -> io::Result<Option<Owner>>,
) -> io::Result<()> {
    let owner = read_owner(pid)?
        .ok_or_else(|| io::Error::other("could not verify the service process credentials"))?;
    if let Some(reason) = identity::owner_mismatch(owner, unix::effective_uid()) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, reason));
    }
    Ok(())
}

/// What can be done to a service process.
#[derive(Debug, Clone, Copy)]
enum Action {
    /// Verify that the owned child is live and still runs as us (Unix).
    #[cfg(unix)]
    Check,
    /// Send this signal to the process-group leader (Unix).
    #[cfg(unix)]
    Signal(StopSignal),
    /// Kill the whole process group (Unix) or terminate the Job (Windows).
    Kill,
}

/// Whether an action reached the process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reached {
    Sent,
    #[cfg(unix)]
    Verified,
    /// The process had already gone, so nothing was sent.
    Exited,
}

type ActionResult = std::result::Result<Reached, ActionError>;

#[derive(Debug)]
enum ActionError {
    /// This refusal must not turn a graceful stop into a forced one.
    #[cfg(unix)]
    Unverifiable(Error),
    Other(Error),
}

impl From<Error> for ActionError {
    fn from(error: Error) -> Self {
        Self::Other(error)
    }
}

impl fmt::Display for ActionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            #[cfg(unix)]
            Self::Unverifiable(error) => error.fmt(f),
            Self::Other(error) => error.fmt(f),
        }
    }
}

#[cfg(unix)]
fn reached(delivery: Delivery) -> Reached {
    match delivery {
        Delivery::Sent => Reached::Sent,
        Delivery::NoSuchProcess => Reached::Exited,
    }
}

#[derive(Debug)]
struct ActionRequest {
    action: Action,
    reply: oneshot::Sender<ActionResult>,
}

/// The way to an owned child: its watcher task, and its exit once known.
#[derive(Debug, Clone)]
pub(super) struct ChildLink {
    actions: mpsc::Sender<ActionRequest>,
    /// A description of the exit status, once the child has exited.
    exit: watch::Receiver<Option<String>>,
}

/// How an owned child exited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Exit {
    /// The exit status in words, for errors and the log.
    pub(super) description: String,
    /// Exit code 0. A non-zero code, a signal, or a status that could not be
    /// read is not a success, so restart on crash may act on it.
    pub(super) success: bool,
}

/// Starts the task that owns and watches `spawned` from now on.
///
/// After group cleanup (Unix) and reaping, the task calls `on_exit` with the
/// exit, then publishes its description to every [`ChildLink`]. On shutdown the
/// Unix child can outlive the watcher and be adopted later; on Windows an
/// unprotected service's kill-on-close Job ends it, while a protected one
/// survives.
pub(super) fn start_watcher(
    spawned: Spawned,
    on_exit: impl FnOnce(&Exit) + Send + 'static,
) -> ChildLink {
    watch_child(
        spawned,
        on_exit,
        #[cfg(unix)]
        unix::process_owner,
    )
}

fn watch_child(
    spawned: Spawned,
    on_exit: impl FnOnce(&Exit) + Send + 'static,
    #[cfg(unix)] read_owner: impl Fn(Pid) -> io::Result<Option<Owner>> + Send + 'static,
) -> ChildLink {
    let (actions, requests) = mpsc::channel(1);
    let (exit_sender, exit) = watch::channel(None);
    tokio::spawn(run_watcher(
        spawned,
        requests,
        exit_sender,
        on_exit,
        #[cfg(unix)]
        read_owner,
    ));
    ChildLink { actions, exit }
}

async fn run_watcher(
    mut spawned: Spawned,
    mut requests: mpsc::Receiver<ActionRequest>,
    exit: watch::Sender<Option<String>>,
    on_exit: impl FnOnce(&Exit) + Send + 'static,
    #[cfg(unix)] read_owner: impl Fn(Pid) -> io::Result<Option<Owner>>,
) {
    #[cfg(unix)]
    let status = wait_owned_exit(
        &mut spawned,
        &mut requests,
        read_owner,
        unix::signal_group_after_owner_check,
    )
    .await;
    #[cfg(windows)]
    let status = loop {
        tokio::select! {
            status = spawned.child.wait() => break status,
            Some(request) = requests.recv() => {
                // The asker may have stopped waiting; the action stands anyway.
                let _ = request.reply.send(spawned.act(request.action));
            }
        }
    };
    let ended = match status {
        Ok(status) => Exit {
            description: status.to_string(),
            success: status.success(),
        },
        Err(error) => Exit {
            description: format!("its exit status could not be read: {error}"),
            success: false,
        },
    };
    // On Windows this closes the Job. An unprotected service's kill-on-close
    // Job ends anything left inside it; a protected service's survives.
    drop(spawned);
    on_exit(&ended);
    exit.send_replace(Some(ended.description));
}

#[cfg(unix)]
async fn wait_owned_exit(
    spawned: &mut Spawned,
    requests: &mut mpsc::Receiver<ActionRequest>,
    read_owner: impl Fn(Pid) -> io::Result<Option<Owner>>,
    kill_group: impl Fn(Pid, Signal) -> io::Result<Delivery>,
) -> io::Result<ExitStatus> {
    let mut poll = time::interval(EXIT_POLL_INTERVAL);
    poll.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
    let mut last_error = None;
    loop {
        tokio::select! {
            _ = poll.tick() => match spawned.can_reap(&read_owner, &kill_group) {
                Ok(true) => return spawned.child.wait().await,
                Ok(false) => last_error = None,
                Err(error) => {
                    let message = error.to_string();
                    if last_error.as_deref() != Some(message.as_str()) {
                        // Best effort, without panicking or flooding the log
                        // if the same error keeps the service from exiting.
                        let _ = writeln!(io::stderr().lock(),
                            "error checking or cleaning up service process group {}: {message}; retrying",
                            spawned.pid);
                        last_error = Some(message);
                    }
                }
            },
            Some(request) = requests.recv() => {
                // The asker may have stopped waiting; the action stands anyway.
                let _ = request.reply.send(spawned.act(request.action, &read_owner));
            }
        }
    }
}

impl ChildLink {
    async fn act(&self, action: Action) -> ActionResult {
        let (reply, answer) = oneshot::channel();
        if self
            .actions
            .send(ActionRequest { action, reply })
            .await
            .is_err()
        {
            // The watcher has finished: the child exited and was reaped.
            return Ok(Reached::Exited);
        }
        // The watcher drops a request without an answer only once the child
        // has exited.
        answer.await.unwrap_or(Ok(Reached::Exited))
    }

    async fn wait_exit(&self, limit: Duration) -> bool {
        let mut exit = self.exit.clone();
        matches!(
            time::timeout(limit, exit.wait_for(Option::is_some)).await,
            Ok(Ok(_))
        )
    }
}

/// A service process as the manager holds it.
#[derive(Debug, Clone)]
pub(super) enum Handle {
    /// A child this supervisor spawned.
    Owned(ChildLink),
    /// A process adopted from an earlier supervisor (Unix).
    #[cfg(unix)]
    Adopted(Adopted),
}

impl Handle {
    #[cfg(unix)]
    async fn check_before_stop_command(
        &self,
        read_owner: impl Fn(Pid) -> io::Result<Option<Owner>>,
    ) -> std::result::Result<bool, ActionError> {
        match self {
            Self::Owned(link) => Ok(link.act(Action::Check).await? == Reached::Verified),
            Self::Adopted(adopted) => adopted
                .check_before_action(read_owner)
                .map_err(ActionError::Unverifiable),
        }
    }

    async fn act(&self, action: Action) -> ActionResult {
        match self {
            Self::Owned(link) => link.act(action).await,
            #[cfg(unix)]
            Self::Adopted(adopted) => {
                let Action::Signal(stop) = action else {
                    return Err(
                        Error::Internal("cannot force-kill an adopted service".to_owned()).into(),
                    );
                };
                if !adopted
                    .check_before_action(unix::process_owner)
                    .map_err(ActionError::Unverifiable)?
                {
                    return Ok(Reached::Exited);
                }
                let sent = unix::signal_process(adopted.pid(), stop.into())
                    .map_err(|error| Error::os("signal an adopted service process", error))
                    .map(reached);
                if sent.is_err() && adopted.has_exited()? {
                    return Ok(Reached::Exited);
                }
                sent.map_err(Into::into)
            }
        }
    }

    /// Waits up to `limit` for the process to exit; true once it has.
    async fn wait_exit(&self, limit: Duration) -> bool {
        match self {
            Self::Owned(link) => link.wait_exit(limit).await,
            #[cfg(unix)]
            Self::Adopted(adopted) => {
                let deadline = Instant::now().checked_add(limit);
                loop {
                    if adopted.has_exited().unwrap_or(false) {
                        return true;
                    }
                    if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                        return false;
                    }
                    time::sleep(EXIT_POLL_INTERVAL).await;
                }
            }
        }
    }
}

/// The result of waiting for a new child to be ready.
#[derive(Debug)]
pub(super) enum Readiness {
    Ready,
    /// The child exited; how.
    Exited(String),
    /// This port still refused connections at the deadline.
    TimedOut(u16),
}

/// Waits until the new child is ready by the spec's [`ReadyCheck`].
pub(super) async fn wait_ready(spec: &ServiceSpec, link: &ChildLink) -> Readiness {
    match spec.ready {
        ReadyCheck::Port => wait_for_ports(spec, link).await,
        ReadyCheck::AliveFor(window) => wait_alive(window, link).await,
    }
}

/// Ready once the child is still alive after `window`. The watcher publishes
/// an exit only after reaping, a poll later; one it publishes after the
/// window fails the promotion, or ends the running service like any exit.
async fn wait_alive(window: Duration, link: &ChildLink) -> Readiness {
    let mut exit = link.exit.clone();
    match time::timeout(window, exit.wait_for(Option::is_some)).await {
        Err(_) => Readiness::Ready,
        Ok(Ok(exited)) => Readiness::Exited(exited.as_deref().unwrap_or_default().to_owned()),
        Ok(Err(_)) => Readiness::Exited("its watcher has stopped".to_owned()),
    }
}

/// Tries a loopback connect to each port not yet ready every
/// [`READY_POLL_INTERVAL`] while the child is alive, up to the spec's
/// `ready_timeout`. Ready once the port and every extra port have accepted.
async fn wait_for_ports(spec: &ServiceSpec, link: &ChildLink) -> Readiness {
    let mut exit = link.exit.clone();
    let deadline = Instant::now().checked_add(spec.ready_timeout);
    let mut waiting: Vec<u16> = spec.ports().collect();
    loop {
        let exited = exit.borrow_and_update().clone();
        if let Some(description) = exited {
            return Readiness::Exited(description);
        }
        let mut still_waiting = Vec::with_capacity(waiting.len());
        for port in waiting {
            if !connects(loopback(port)).await {
                still_waiting.push(port);
            }
        }
        waiting = still_waiting;
        let Some(&port) = waiting.first() else {
            return Readiness::Ready;
        };
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Readiness::TimedOut(port);
        }
        tokio::select! {
            () = time::sleep(READY_POLL_INTERVAL) => {}
            changed = exit.changed() => {
                if changed.is_err() {
                    return Readiness::Exited("its watcher has stopped".to_owned());
                }
            }
        }
    }
}

/// The stop sequence (module docs of the manager, steps 1 to 4):
///
/// 1. The graceful step from the spec.
/// 2. Wait up to `stop_timeout`.
/// 3. Still alive and protected: give up. A protected service is never killed.
/// 4. For an owned, unprotected service, kill the group (Unix) or terminate
///    the Job (Windows), and wait up to [`KILL_WAIT`]. An adopted service
///    cannot pin the pid of its leader, so it gets no group kill.
///
/// `Ok` once the process has gone; `Err` with the reason while it still runs.
pub(super) async fn halt(
    spec: &ServiceSpec,
    paths: &Paths,
    handle: &Handle,
) -> std::result::Result<(), String> {
    halt_with_owner(
        spec,
        paths,
        handle,
        #[cfg(unix)]
        unix::process_owner,
    )
    .await
}

pub(super) async fn halt_with_owner(
    spec: &ServiceSpec,
    paths: &Paths,
    handle: &Handle,
    #[cfg(unix)] read_owner: impl Fn(Pid) -> io::Result<Option<Owner>>,
) -> std::result::Result<(), String> {
    let requested = match &spec.stop {
        StopMethod::Signal(signal) => match request_signal(handle, *signal).await {
            Ok(_) => Ok(()),
            #[cfg(unix)]
            Err(ActionError::Unverifiable(error)) => {
                return Err(format!("cannot send the stop signal: {error}"));
            }
            Err(error) => Err(format!("cannot send the stop signal: {error}")),
        },
        StopMethod::Command { program, args } => {
            #[cfg(unix)]
            if !handle
                .check_before_stop_command(read_owner)
                .await
                .map_err(|error| {
                    format!("cannot verify the service before its stop command: {error}")
                })?
            {
                // An exited owned leader may still pin its group for cleanup.
                if let Handle::Owned(link) = handle
                    && !link.wait_exit(spec.stop_timeout).await
                {
                    return Err("the child exited but its cleanup is not confirmed".to_owned());
                }
                return Ok(());
            }
            run_stop_command(spec, paths, program, args)
        }
    };
    let reason = match requested {
        Ok(()) => {
            if handle.wait_exit(spec.stop_timeout).await {
                return Ok(());
            }
            format!(
                "it was still running {:?} after the stop request",
                spec.stop_timeout
            )
        }
        Err(reason) => reason,
    };
    if spec.protected {
        return Err(format!("{reason}; it is protected, so it is not killed"));
    }
    #[cfg(unix)]
    if matches!(handle, Handle::Adopted(_)) {
        return Err(format!(
            "{reason}; it is adopted, so its group is not killed"
        ));
    }
    if let Err(error) = handle.act(Action::Kill).await {
        return Err(format!("{reason}, and killing it failed: {error}"));
    }
    if handle.wait_exit(KILL_WAIT).await {
        Ok(())
    } else {
        Err(format!(
            "{reason}, and it was still running {KILL_WAIT:?} after a kill"
        ))
    }
}

#[cfg(unix)]
async fn request_signal(handle: &Handle, signal: StopSignal) -> ActionResult {
    handle.act(Action::Signal(signal)).await
}

/// [`ServiceSpec::validate`] refuses a signal stop on Windows; this keeps the
/// refusal should one get here anyway.
#[cfg(windows)]
async fn request_signal(_handle: &Handle, _signal: StopSignal) -> ActionResult {
    Err(Error::Internal("Windows has no signals, so it needs a stop command".to_owned()).into())
}

/// Runs the stop command with the service's environment and log, and reaps it
/// in the background. It is a helper, not a service: one that still runs after
/// `stop_timeout` is killed.
fn run_stop_command(
    spec: &ServiceSpec,
    paths: &Paths,
    program: &Path,
    args: &[OsString],
) -> std::result::Result<(), String> {
    if let Some(reason) = working_dir_problem(spec) {
        return Err(format!(
            "cannot run the stop command {}: {reason}",
            program.display()
        ));
    }
    let mut command = Command::new(program);
    command.args(args).kill_on_drop(true);
    prepare(&mut command, spec, paths).map_err(|error| error.to_string())?;
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);
    let mut child = command
        .spawn()
        .map_err(|error| format!("cannot run the stop command {}: {error}", program.display()))?;
    let limit = spec.stop_timeout;
    tokio::spawn(async move {
        // Dropped after the limit, it is killed (`kill_on_drop`) and reaped.
        let _ = time::timeout(limit, child.wait()).await;
    });
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use std::cell::Cell;
    use std::collections::BTreeSet;
    use std::net::TcpListener;
    use std::os::unix::process::ExitStatusExt;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tokio::sync::Notify;

    use super::*;
    use crate::paths::Profile;
    use crate::service::spec::{DEFAULT_READY_TIMEOUT, ServiceId};
    use crate::test_support::TempDir;

    #[tokio::test]
    async fn owned_child_credentials_gate_both_signals_and_pre_reap_cleanup() {
        let child = {
            let _spawns = crate::test_support::spawn_guard();
            Command::new("/bin/sleep")
                .arg("30")
                .process_group(0)
                .kill_on_drop(true)
                .spawn()
                .unwrap()
        };
        let pid = Pid::new(child.id().unwrap()).unwrap();
        let mut spawned = Spawned {
            child,
            pid: pid.get(),
            protected: false,
        };
        let different_owner = |_| {
            let uid = unix::effective_uid();
            Ok(Some(Owner {
                real: uid,
                effective: uid.wrapping_add(1),
                saved: uid,
            }))
        };
        for action in [Action::Signal(StopSignal::Term), Action::Kill] {
            assert!(matches!(
                spawned.deliver_unix(action, different_owner),
                Err(ActionError::Unverifiable(Error::Os { source, .. }))
                    if source.kind() == io::ErrorKind::PermissionDenied
            ));
        }
        assert!(!spawned.has_exited().unwrap());
        spawned.child.start_kill().unwrap();
        time::timeout(Duration::from_secs(5), async {
            while !spawned.has_exited().unwrap() {
                time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            spawned
                .can_reap(different_owner, |_, _| panic!("must not signal the group"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(unix::child_exit(pid).unwrap(), ChildExit::Unreaped);
        spawned.child.wait().await.unwrap();
    }

    #[tokio::test]
    async fn owned_stop_command_requires_verified_child_credentials() {
        let root = TempDir::new("owned-stop");
        let paths = Paths {
            home: root.path().to_path_buf(),
            data: root.path().join("data"),
            profile: Profile::Isolated,
        };
        layout::ensure(&paths).unwrap();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let spec = ServiceSpec {
            id: ServiceId::new("sleeper").unwrap(),
            program: "/bin/sleep".into(),
            args: vec![],
            env: vec![],
            port: listener.local_addr().unwrap().port(),
            extra_ports: vec![],
            ready: ReadyCheck::Port,
            working_dir: None,
            inherit_env: vec![],
            stop: StopMethod::Command {
                program: "/usr/bin/true".into(),
                args: vec![],
            },
            protected: false,
            ready_timeout: DEFAULT_READY_TIMEOUT,
            stop_timeout: Duration::from_millis(100),
            restart: crate::service::supervise::RestartPolicy::PRODUCTION,
        };
        let child = {
            let _spawns = crate::test_support::spawn_guard();
            Command::new(&spec.program)
                .arg("30")
                .process_group(0)
                .kill_on_drop(true)
                .spawn()
                .unwrap()
        };
        let pid = Pid::new(child.id().unwrap()).unwrap();
        let spawned = Spawned {
            child,
            pid: pid.get(),
            protected: false,
        };
        let reads = Arc::new(AtomicUsize::new(0));
        let link = watch_child(spawned, |_| {}, {
            let reads = Arc::clone(&reads);
            move |pid| match reads.fetch_add(1, Ordering::Relaxed) {
                0 => Ok(Some(Owner {
                    effective: unix::effective_uid().wrapping_add(1),
                    ..unix::process_owner(pid)?.unwrap()
                })),
                1 => Err(io::ErrorKind::PermissionDenied.into()),
                _ => unix::process_owner(pid),
            }
        });
        let handle = Handle::Owned(link.clone());
        for (index, reason) in ["belongs to another user", "permission denied"]
            .into_iter()
            .enumerate()
        {
            let error = halt(&spec, &paths, &handle).await.unwrap_err();
            assert!(error.contains("cannot verify the service before its stop command"));
            assert!(error.to_lowercase().contains(reason), "{error}");
            assert_eq!(reads.load(Ordering::Relaxed), index + 1);
            assert!(!paths.service_log(&spec.id).exists());
            assert!(!unix::exited_without_reaping(pid).unwrap());
        }
        assert_eq!(link.act(Action::Kill).await.unwrap(), Reached::Sent);
        assert!(link.wait_exit(KILL_WAIT).await);
        halt(&spec, &paths, &handle).await.unwrap();
        assert!(!paths.service_log(&spec.id).exists());
    }

    #[tokio::test]
    async fn readiness_waits_for_the_port_and_every_extra_port() {
        let primary = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let extra = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let extra_port = extra.local_addr().unwrap().port();
        let closed = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let child = {
            let _spawns = crate::test_support::spawn_guard();
            Command::new("/bin/sleep")
                .arg("30")
                .process_group(0)
                .kill_on_drop(true)
                .spawn()
                .unwrap()
        };
        let pid = child.id().unwrap();
        let spawned = Spawned {
            child,
            pid,
            protected: false,
        };
        let link = watch_child(spawned, |_| {}, unix::process_owner);
        let spec = |extra_ports: Vec<u16>| ServiceSpec {
            id: ServiceId::new("mail").unwrap(),
            program: "/bin/sleep".into(),
            args: vec![],
            env: vec![],
            port: primary.local_addr().unwrap().port(),
            extra_ports,
            ready: ReadyCheck::Port,
            working_dir: None,
            inherit_env: vec![],
            stop: StopMethod::Signal(StopSignal::Term),
            protected: false,
            ready_timeout: Duration::from_millis(300),
            stop_timeout: Duration::from_secs(1),
            restart: crate::service::supervise::RestartPolicy::PRODUCTION,
        };

        let ready = wait_ready(&spec(vec![extra_port]), &link).await;
        assert!(matches!(ready, Readiness::Ready), "{ready:?}");
        let waiting = wait_ready(&spec(vec![extra_port, closed]), &link).await;
        assert!(
            matches!(waiting, Readiness::TimedOut(port) if port == closed),
            "{waiting:?}"
        );

        assert_eq!(link.act(Action::Kill).await.unwrap(), Reached::Sent);
        assert!(link.wait_exit(KILL_WAIT).await);
    }

    /// A spec's working folder and inherited names reach a real child: the
    /// names come after the profile's home and before the spec's own
    /// variables, and nothing else of the supervisor's environment does.
    #[test]
    fn a_child_gets_its_working_folder_and_only_the_variables_it_names() {
        let root = TempDir::new("spawn-env");
        let paths = Paths {
            home: root.path().to_path_buf(),
            data: root.path().join("data"),
            profile: Profile::Isolated,
        };
        layout::ensure(&paths).unwrap();
        let site = root.path().join("site folder");
        std::fs::create_dir(&site).unwrap();
        let spec = |id: &str, program: &str, working_dir: PathBuf| ServiceSpec {
            id: ServiceId::new(id).unwrap(),
            program: program.into(),
            args: vec![],
            env: vec![("CK_TEST_SPEC".into(), "from-spec".into())],
            port: 0,
            extra_ports: vec![],
            ready: ReadyCheck::AliveFor(Duration::from_secs(2)),
            working_dir: Some(working_dir),
            inherit_env: vec!["PATH".into()],
            stop: StopMethod::Signal(StopSignal::Term),
            protected: false,
            ready_timeout: DEFAULT_READY_TIMEOUT,
            stop_timeout: Duration::from_secs(1),
            restart: crate::service::supervise::RestartPolicy::PRODUCTION,
        };
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let run = |spec: &ServiceSpec| {
            let _spawns = crate::test_support::spawn_guard();
            rt.block_on(async {
                let mut spawned = spawn(spec, &paths).await.unwrap();
                assert!(spawned.child.wait().await.unwrap().success());
            });
            std::fs::read_to_string(paths.service_log(&spec.id)).unwrap()
        };

        let path = std::env::var_os("PATH").expect("the test runs with PATH set");
        let env = run(&spec("env", "/usr/bin/env", site.clone()));
        let names: BTreeSet<&str> = env
            .lines()
            .filter_map(|line| line.split_once('='))
            .map(|(name, _)| name)
            .collect();
        let mut expected = BTreeSet::from(["CK_TEST_SPEC", "HOME", "PATH"]);
        if std::env::var_os("TMPDIR").is_some() {
            expected.insert("TMPDIR");
        }
        assert_eq!(names, expected, "{env}");
        for line in [
            format!("PATH={}", path.to_string_lossy()),
            format!("HOME={}", paths.home.display()),
        ] {
            assert!(env.lines().any(|seen| seen == line), "{line} in {env}");
        }

        let pwd = run(&spec("pwd", "/bin/pwd", site.clone()));
        assert_eq!(
            pwd.trim_end(),
            std::fs::canonicalize(&site).unwrap().to_string_lossy()
        );

        // A missing folder is named as such, before any log or process.
        let gone = root.path().join("gone");
        let missing = spec("missing", "/bin/pwd", gone.clone());
        let failure = rt.block_on(spawn(&missing, &paths)).unwrap_err();
        assert!(
            matches!(
                &failure,
                LaunchFailure::Clean(Error::StartFailed { reason, .. })
                    if reason.contains(&gone.display().to_string())
            ),
            "{failure:?}"
        );
        assert!(!paths.service_log(&missing.id).exists());
    }

    #[tokio::test]
    async fn the_watcher_retries_group_cleanup_before_reaping() {
        let child = {
            let _spawns = crate::test_support::spawn_guard();
            Command::new("sleep")
                .arg("30")
                .process_group(0)
                .kill_on_drop(true)
                .spawn()
                .unwrap()
        };
        let pid = Pid::new(child.id().unwrap()).unwrap();
        let mut spawned = Spawned {
            child,
            pid: pid.get(),
            protected: false,
        };
        assert_eq!(
            unix::signal_process(pid, Signal::Term).unwrap(),
            Delivery::Sent
        );

        let (actions, mut requests) = mpsc::channel(1);
        let cleanup_failed = Notify::new();
        let may_succeed = Cell::new(false);
        let watcher = wait_owned_exit(
            &mut spawned,
            &mut requests,
            unix::process_owner,
            |group, signal| {
                assert_eq!((group, signal), (pid, Signal::Kill));
                assert_eq!(unix::child_exit(pid).unwrap(), ChildExit::Unreaped);
                if may_succeed.get() {
                    // The production wrapper treats macOS's lone-zombie EPERM as exit.
                    unix::signal_group_after_owner_check(group, signal)
                } else {
                    cleanup_failed.notify_one();
                    Err(io::ErrorKind::PermissionDenied.into())
                }
            },
        );
        tokio::pin!(watcher);
        tokio::select! {
            status = &mut watcher => panic!("reaped despite a failed group signal: {status:?}"),
            () = cleanup_failed.notified() => {}
            () = time::sleep(Duration::from_secs(5)) => panic!("no group cleanup attempted"),
        }

        let (reply, answer) = oneshot::channel();
        actions
            .try_send(ActionRequest {
                action: Action::Kill,
                reply,
            })
            .unwrap();
        tokio::select! {
            status = &mut watcher => panic!("reaped despite a failed group signal: {status:?}"),
            reached = answer => assert_eq!(reached.unwrap().unwrap(), Reached::Exited),
            () = time::sleep(Duration::from_secs(5)) => panic!("the watcher did not answer the stop"),
        }
        assert_eq!(unix::child_exit(pid).unwrap(), ChildExit::Unreaped);
        may_succeed.set(true);
        let status = time::timeout(Duration::from_secs(5), watcher)
            .await
            .unwrap()
            .unwrap();
        assert!(status.signal().is_some(), "{status}");
        assert_eq!(unix::child_exit(pid).unwrap(), ChildExit::NotWaitable);
    }
}

#[cfg(all(test, windows))]
pub(super) mod windows_test_support {
    use super::*;

    struct RefusingWait {
        attempts: usize,
        allow_exit: oneshot::Receiver<()>,
        retry_started: Option<oneshot::Sender<()>>,
    }

    impl FailedChild for RefusingWait {
        fn terminate(&mut self) -> io::Result<()> {
            self.attempts += 1;
            Ok(())
        }

        async fn wait_for_exit(&mut self) -> io::Result<()> {
            if self.attempts == 1 {
                // Wait errors, not just timeouts, must leave the launch
                // unconfirmed.
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            if let Some(retry_started) = self.retry_started.take() {
                let _ = retry_started.send(());
            }
            (&mut self.allow_exit).await.map_err(io::Error::other)
        }
    }

    pub(in crate::service) async fn launch_with_refusing_wait(
        allow_exit: oneshot::Receiver<()>,
        retry_started: oneshot::Sender<()>,
    ) -> LaunchFailure {
        clean_up_failed_start(
            RefusingWait {
                attempts: 0,
                allow_exit,
                retry_started: Some(retry_started),
            },
            42,
            |reason| Error::StartFailed {
                service: "test".to_owned(),
                reason,
            },
            "cannot assign its Job".to_owned(),
            KILL_WAIT,
        )
        .await
    }
}
