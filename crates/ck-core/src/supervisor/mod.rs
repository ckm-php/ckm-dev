//! The background supervisor: one per user and data folder, owning every service (D19). Started on
//! demand; no idle exit, no start at login. On Windows it also stops every service at sign-out,
//! shutdown and restart, and when its stop event is signalled.

use std::future::pending;
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc as std_mpsc;
use std::time::Duration;

use serde::Serialize;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot};
use tokio::time::timeout;

use crate::certs::CertProvider;
use crate::error::{Error, ErrorBody, ErrorCode, Result};
use crate::ipc::endpoint::Endpoint;
use crate::ipc::protocol::{
    Empty, HelloReply, PROTOCOL, Request, Response, ServiceStatus, StatusReply,
};
use crate::ipc::transport::{Connection, Listener};
use crate::ipc::{
    FIRST_FRAME_TIMEOUT, IDLE_TIMEOUT, MAX_CONNECTIONS, MAX_REQUEST_BYTES, MAX_RESPONSE_BYTES,
};
use crate::layout;
use crate::paths::{BuildKind, Paths};
use crate::service::manager::RecordOutcome;
use crate::service::state::ServiceState;
use crate::service::{Manager, ServiceId, desired};
use crate::site;

use self::lock::InstanceLock;

pub mod lock;
mod log;
pub mod registry;

/// So a lasting failure cannot busy-loop.
const ACCEPT_RETRY: Duration = Duration::from_millis(100);

/// Clients close first, after reading their reply.
const DRAIN_WAIT: Duration = Duration::from_secs(2);

const CLIENT_NAME_CHARS: usize = 64;

/// Runs until shutdown on a current-thread runtime. Returns quietly if another supervisor holds the
/// lock. A protected service that will not stop keeps it running.
pub async fn run(paths: Paths, certs: &dyn CertProvider) -> Result<()> {
    layout::ensure(&paths)?;
    let Some(lock) = InstanceLock::try_acquire(&paths)? else {
        return Ok(());
    };
    let endpoint = Endpoint::locate(&paths.data)?.ok_or_else(|| {
        Error::Internal(format!(
            "the data folder {} disappeared while the supervisor started",
            paths.data.display()
        ))
    })?;
    let mut listener = Listener::bind(&endpoint, &lock)?;
    let permits = Arc::new(Semaphore::new(MAX_CONNECTIONS));

    let served = serve(&mut listener, &permits, &endpoint, paths, certs).await;

    // Socket first, since only the lock holder may remove it; then the lock, so a new supervisor
    // can start while last replies are read.
    let closed = listener.close();
    drop(lock);
    if served.is_ok() {
        log::info("stopped listening");
    }
    drain(&permits).await;
    served.and(closed)
}

/// Signals, certificates, registry, adoption, then the accept loop.
async fn serve(
    listener: &mut Listener,
    permits: &Arc<Semaphore>,
    endpoint: &Endpoint,
    paths: Paths,
    certs: &dyn CertProvider,
) -> Result<()> {
    let mut signals = sys::Signals::install(endpoint)?;
    // Certificates exist before any config names them (D30); failure refuses the start.
    let sites = site::load(&paths)?;
    certs.ensure_certs(&paths, &sites)?;
    let specs = registry::load(&paths)?;
    let manager = Manager::new(paths.clone(), specs)?;
    manager.set_log(|line| log::warn(line));
    for outcome in manager.adopt().await? {
        log_adoption(&outcome);
    }

    let (shutdowns, mut requests) = mpsc::channel(MAX_CONNECTIONS);
    let shared = Arc::new(Shared {
        manager,
        paths,
        hello: hello_reply(endpoint),
        stopping: AtomicBool::new(false),
        shutdowns,
    });
    log::info(format_args!(
        "started: version {}, pid {}, {:?} build, data folder {}, listening on {endpoint}, \
         {} services registered",
        shared.hello.version,
        shared.hello.pid,
        shared.hello.build,
        endpoint.data.display(),
        shared.manager.status().len(),
    ));

    let mut stop_all = pin!(None);
    let mut requester = None;
    // Told when the shutdown under way ends, whatever its outcome.
    let mut waiting = Vec::new();
    loop {
        let event = tokio::select! {
            accepted = listener.accept() => Event::Accepted(accepted),
            stop = signals.recv() => Event::Shutdown {
                cause: format!("{} received", stop.cause),
                answer: None,
                done: stop.done,
            },
            Some(request) = requests.recv() => Event::Shutdown {
                cause: format!("{} asked", request.client),
                answer: Some(request.answer),
                done: None,
            },
            outcome = async {
                match stop_all.as_mut().as_pin_mut() {
                    Some(stop) => stop.await,
                    None => pending().await,
                }
            } => Event::ShutdownFinished(outcome),
        };
        match event {
            Event::Accepted(accepted) => admit(accepted, permits, &shared).await,
            Event::Shutdown {
                cause,
                answer,
                done,
            } => {
                waiting.extend(done);
                if stop_all.is_some() {
                    if let Some(answer) = answer {
                        let _ = answer.send(Err(shutdown_in_progress()));
                    }
                } else {
                    log::info(format_args!("shutting down: {cause}"));
                    shared.stopping.store(true, Ordering::SeqCst);
                    requester = answer;
                    stop_all.set(Some(shared.manager.stop_all()));
                }
            }
            Event::ShutdownFinished(outcome) => {
                stop_all.set(None);
                for done in waiting.drain(..) {
                    let _ = done.send(());
                }
                let success = outcome.is_ok();
                if let Err(error) = &outcome {
                    log::error(format_args!(
                        "the shutdown failed, so the supervisor keeps running: {error}"
                    ));
                    shared.stopping.store(false, Ordering::SeqCst);
                    shared.manager.resume_restarts();
                } else {
                    // Queued requests are duplicates of this shutdown.
                    requests.close();
                }
                if let Some(answer) = requester.take() {
                    let _ = answer.send(outcome);
                }
                if success {
                    while let Ok(request) = requests.try_recv() {
                        let _ = request.answer.send(Err(shutdown_in_progress()));
                    }
                    return Ok(());
                }
            }
        }
    }
}

enum Event {
    Accepted(Result<Connection>),
    Shutdown {
        cause: String,
        answer: Option<oneshot::Sender<Result<()>>>,
        done: Option<std_mpsc::Sender<()>>,
    },
    ShutdownFinished(Result<()>),
}

/// A stop the OS asked for.
struct Stop {
    cause: &'static str,
    /// Windows' end of the session: told when the shutdown ends, since Windows may end the
    /// process once the watcher returns.
    done: Option<std_mpsc::Sender<()>>,
}

impl Stop {
    fn signal(cause: &'static str) -> Self {
        Self { cause, done: None }
    }
}

struct ShutdownRequest {
    client: String,
    answer: oneshot::Sender<Result<()>>,
}

struct Shared {
    manager: Manager,
    /// Only [`Shared::start`] and [`Shared::stop`] write `desired-services.json`.
    paths: Paths,
    hello: HelloReply,
    /// Set during shutdown so `start` is refused.
    stopping: AtomicBool,
    shutdowns: mpsc::Sender<ShutdownRequest>,
}

fn shutdown_in_progress() -> Error {
    Error::SupervisorUnavailable {
        detail: "a shutdown is already in progress".to_owned(),
    }
}

async fn admit(accepted: Result<Connection>, permits: &Arc<Semaphore>, shared: &Arc<Shared>) {
    match accepted {
        Ok(connection) => match Arc::clone(permits).try_acquire_owned() {
            Ok(permit) => {
                tokio::spawn(converse(connection, Arc::clone(shared), permit));
            }
            // Closed unanswered.
            Err(_) => log::warn(format_args!(
                "refused a connection: {MAX_CONNECTIONS} are already open"
            )),
        },
        Err(Error::PeerRejected) => log::warn("refused a connection from another user"),
        Err(error) => {
            log::error(error);
            tokio::time::sleep(ACCEPT_RETRY).await;
        }
    }
}

/// The client closes first, so a reply is never cut off.
async fn converse(mut connection: Connection, shared: Arc<Shared>, _permit: OwnedSemaphorePermit) {
    let mut client = "a client".to_owned();
    let mut wait = FIRST_FRAME_TIMEOUT;
    loop {
        let received = timeout(wait, connection.recv::<Request>(MAX_REQUEST_BYTES)).await;
        let request = match received {
            Ok(Ok(Some(request))) => request,
            Ok(Ok(None)) | Err(_) => return,
            Ok(Err(error)) => {
                refuse(&mut connection, &client, &error).await;
                return;
            }
        };
        wait = IDLE_TIMEOUT;
        if let Request::Hello { client: name, .. } = &request {
            client = name.chars().take(CLIENT_NAME_CHARS).collect();
        }
        let response = dispatch(request, &shared, &client).await;
        if let Err(error) = reply(&mut connection, &response).await {
            log::warn(format_args!("cannot answer {client}: {error}"));
            return;
        }
    }
}

/// Replies why when it can, then closes: the stream is out of step after an unread body.
async fn refuse(connection: &mut Connection, client: &str, error: &Error) {
    log::warn(format_args!("dropped a connection from {client}: {error}"));
    if matches!(error, Error::FrameTooLarge { .. } | Error::Malformed(_)) {
        let response: Response<Empty> = Response::Err(ErrorBody::from(error));
        let _ = reply(connection, &response).await;
    }
}

/// Bounded, so a client that stops reading cannot hold the connection.
async fn reply<T: Serialize>(connection: &mut Connection, response: &Response<T>) -> Result<()> {
    let sent = send_within(connection, response).await;
    match sent {
        Err(Error::FrameTooLarge { len, limit }) => {
            let too_large: Response<Empty> = Response::Err(ErrorBody {
                code: ErrorCode::Internal,
                message: format!("the reply of {len} bytes is over the {limit}-byte limit"),
            });
            send_within(connection, &too_large).await
        }
        other => other,
    }
}

async fn send_within<T: Serialize>(connection: &mut Connection, message: &T) -> Result<()> {
    timeout(IDLE_TIMEOUT, connection.send(message, MAX_RESPONSE_BYTES))
        .await
        .map_err(|_| Error::Timeout("the client to read its reply"))?
}

#[derive(Serialize)]
#[serde(untagged)]
enum Data {
    Hello(HelloReply),
    Status(StatusReply),
    Service(ServiceStatus),
    Empty(Empty),
}

async fn dispatch(request: Request, shared: &Shared, client: &str) -> Response<Data> {
    let result = match request {
        // Answered for any protocol: the client may still send `shutdown`.
        Request::Hello { protocol, .. } => {
            if protocol != PROTOCOL {
                log::warn(format_args!(
                    "{client} speaks protocol {protocol}, this supervisor {PROTOCOL}"
                ));
            }
            Ok(Data::Hello(shared.hello.clone()))
        }
        Request::Status {} => Ok(Data::Status(StatusReply {
            services: shared.manager.status(),
        })),
        Request::Start { service } => shared.start(&service, client).await.map(Data::Service),
        Request::Stop { service } => shared.stop(&service, client).await.map(Data::Service),
        Request::Shutdown {} => shared
            .shutdown(client)
            .await
            .map(|()| Data::Empty(Empty {})),
    };
    match result {
        Ok(data) => Response::Ok(data),
        Err(error) => Response::Err(ErrorBody::from(&error)),
    }
}

impl Shared {
    async fn start(&self, service: &str, client: &str) -> Result<ServiceStatus> {
        // No `.await` before the manager takes the lock and one thread, so shutdown refuses this
        // start or waits for it.
        if self.stopping.load(Ordering::SeqCst) {
            return Err(Error::SupervisorUnavailable {
                detail: "it is shutting down".to_owned(),
            });
        }
        log::info(format_args!("{client} asked to start {service}"));
        let result = self.manager.start(service).await;
        log_outcome("start", service, &result);
        if let Ok(status) = &result
            && status.state == ServiceState::Running
        {
            self.remember(&status.id, true);
        }
        result
    }

    async fn stop(&self, service: &str, client: &str) -> Result<ServiceStatus> {
        log::info(format_args!("{client} asked to stop {service}"));
        let result = self.manager.stop(service).await;
        log_outcome("stop", service, &result);
        if let Ok(status) = &result {
            self.remember(&status.id, false);
        }
        result
    }

    /// Records user start and stop. No `.await` between read and write; a failed write is only
    /// logged.
    fn remember(&self, id: &ServiceId, running: bool) {
        let written = if running {
            desired::add(&self.paths, id)
        } else {
            desired::remove(&self.paths, id)
        };
        if let Err(error) = written {
            log::warn(format_args!(
                "cannot record {id} as {} for the next launch: {error}",
                if running { "running" } else { "stopped" }
            ));
        }
    }

    async fn shutdown(&self, client: &str) -> Result<()> {
        if self.shutdowns.is_closed() {
            // The queue closes only after every service stopped.
            return Ok(());
        }
        if self.stopping.load(Ordering::SeqCst) {
            return Err(shutdown_in_progress());
        }
        let (answer, outcome) = oneshot::channel();
        let request = ShutdownRequest {
            client: client.to_owned(),
            answer,
        };
        if self.shutdowns.send(request).await.is_err() {
            return Ok(());
        }
        outcome.await.unwrap_or_else(|_| {
            Err(Error::Internal(
                "the shutdown ended without an outcome".to_owned(),
            ))
        })
    }
}

fn hello_reply(endpoint: &Endpoint) -> HelloReply {
    HelloReply {
        protocol: PROTOCOL,
        version: env!("CARGO_PKG_VERSION").to_owned(),
        pid: std::process::id(),
        build: BuildKind::current(),
        data_dir: endpoint.data.clone(),
    }
}

fn log_adoption(outcome: &RecordOutcome) {
    match outcome {
        RecordOutcome::Adopted(id) => {
            log::info(format_args!(
                "adopted {id}, still running from an earlier supervisor"
            ));
        }
        RecordOutcome::Discarded { file, reason } => {
            log::warn(format_args!("discarded {}: {reason}", file.display()));
        }
        RecordOutcome::Preserved { file, reason } => {
            log::warn(format_args!(
                "preserved {}; service start blocked: {reason}",
                file.display()
            ));
        }
    }
}

fn log_outcome(action: &str, service: &str, result: &Result<ServiceStatus>) {
    match result {
        Ok(status) => log::info(format_args!(
            "{action} {service}: {:?}, pid {:?}",
            status.state, status.pid
        )),
        Err(error) => log::warn(format_args!("{action} {service}: {error}")),
    }
}

/// `setsid`, then closes inherited descriptors (such as a caller's `flock`). Call first, while
/// single-threaded.
pub fn detach() -> Result<()> {
    sys::detach()
}

/// Waits up to [`DRAIN_WAIT`] for connections to end.
async fn drain(permits: &Semaphore) {
    let all = u32::try_from(MAX_CONNECTIONS).unwrap_or(u32::MAX);
    if timeout(DRAIN_WAIT, permits.acquire_many(all))
        .await
        .is_err()
    {
        log::warn("closed connections that were still open");
    }
}

#[cfg(unix)]
use self::unix as sys;
#[cfg(windows)]
use self::windows as sys;

#[cfg(unix)]
mod unix {
    use tokio::signal::unix::{Signal, SignalKind, signal};

    use super::Stop;
    use crate::error::{Error, Result};
    use crate::ipc::endpoint::Endpoint;

    /// No process group, so `setsid` can make it a session leader.
    pub(super) fn detach() -> Result<()> {
        ck_sys::unix::new_session()
            .map_err(|e| Error::os("leave the caller's session (setsid)", e))?;
        ck_sys::unix::close_inherited_fds()
            .map_err(|e| Error::os("close the descriptors inherited from the caller", e))
    }

    pub(super) struct Signals {
        terminate: Signal,
        interrupt: Signal,
    }

    impl Signals {
        pub(super) fn install(_endpoint: &Endpoint) -> Result<Self> {
            Ok(Self {
                terminate: signal(SignalKind::terminate())
                    .map_err(|e| Error::os("handle SIGTERM", e))?,
                interrupt: signal(SignalKind::interrupt())
                    .map_err(|e| Error::os("handle SIGINT", e))?,
            })
        }

        /// Cancel safe.
        pub(super) async fn recv(&mut self) -> Stop {
            tokio::select! {
                _ = self.terminate.recv() => Stop::signal("SIGTERM"),
                _ = self.interrupt.recv() => Stop::signal("SIGINT"),
            }
        }
    }
}

#[cfg(windows)]
mod windows {
    use std::sync::mpsc as std_mpsc;

    use ck_sys::windows::{SessionEnd, SessionNotice, SessionWatcher};
    use tokio::signal::windows::{CtrlBreak, CtrlC, CtrlClose, ctrl_break, ctrl_c, ctrl_close};
    use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

    use super::{Stop, log};
    use crate::branding::DISPLAY_NAME;
    use crate::error::{Error, Result};
    use crate::ipc::endpoint::{self, Endpoint};
    use crate::service::adapters::SHUTDOWN_BUDGET;

    /// Windows: already detached by creation flags.
    pub(super) fn detach() -> Result<()> {
        Ok(())
    }

    pub(super) struct Signals {
        ctrl_c: CtrlC,
        ctrl_break: CtrlBreak,
        ctrl_close: CtrlClose,
        /// Dropped before the watcher, so no queued stop keeps its thread waiting.
        session: UnboundedReceiver<Stop>,
        /// Dropping it closes the stop event before the instance lock is released.
        _watcher: SessionWatcher,
    }

    impl Signals {
        /// Creates the stop event; an existing object of its name (a squatter) refuses the start.
        pub(super) fn install(endpoint: &Endpoint) -> Result<Self> {
            let sid = ck_sys::windows::current_user_sid()
                .map_err(|e| Error::os("read the current user's SID", e))?;
            let name = endpoint::stop_event_name(&endpoint.data, &sid);
            let (sender, session) = unbounded_channel();
            let reason = format!("{DISPLAY_NAME} is stopping its services.");
            let watcher = SessionWatcher::start(&name, &reason, move |notice| {
                forward(&sender, notice);
            })
            .map_err(|e| Error::os("watch for the session's end and the stop event", e))?;
            Ok(Self {
                ctrl_c: ctrl_c().map_err(|e| Error::os("handle Ctrl+C", e))?,
                ctrl_break: ctrl_break().map_err(|e| Error::os("handle Ctrl+Break", e))?,
                ctrl_close: ctrl_close().map_err(|e| Error::os("handle closing the console", e))?,
                session,
                _watcher: watcher,
            })
        }

        /// Cancel safe.
        pub(super) async fn recv(&mut self) -> Stop {
            tokio::select! {
                _ = self.ctrl_c.recv() => Stop::signal("Ctrl+C"),
                _ = self.ctrl_break.recv() => Stop::signal("Ctrl+Break"),
                _ = self.ctrl_close.recv() => Stop::signal("console close"),
                Some(stop) = self.session.recv() => stop,
            }
        }
    }

    /// On the watcher's thread. At the session's end it waits for the shutdown, at most as long as
    /// a client waits for one: Windows may end the process as soon as this returns.
    fn forward(sender: &UnboundedSender<Stop>, notice: SessionNotice) {
        match notice {
            SessionNotice::StopEvent => {
                let _ = sender.send(Stop::signal("the stop event"));
            }
            SessionNotice::SessionEnd(end) => {
                let (done, finished) = std_mpsc::channel();
                let stop = Stop {
                    cause: end_cause(end),
                    done: Some(done),
                };
                if sender.send(stop).is_ok() {
                    let _ = finished.recv_timeout(SHUTDOWN_BUDGET);
                }
            }
            SessionNotice::Failed(error) => log::error(format_args!(
                "no longer watching for the session's end and the stop event: {error}"
            )),
        }
    }

    fn end_cause(end: SessionEnd) -> &'static str {
        match end {
            SessionEnd::SignOut => "sign-out",
            SessionEnd::ShutdownOrRestart => "shutdown or restart",
            SessionEnd::CloseApp => "a close request from Windows",
        }
    }
}
