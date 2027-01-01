//! Starts, stops and watches service processes.
//!
//! **Start:**
//! 1. Port check: bind `127.0.0.1:port` and drop it, for each port the spec
//!    declares; on macOS and Windows also try a connect. Busy gives
//!    `port_in_use`; the port is never changed. A service whose port is 0
//!    declares none.
//! 2. Spawn with an argument list and a cleared environment plus a short
//!    allow-list and the spec's inherited names, in the spec's working folder
//!    (the data folder by default), in its own process group (Unix) or a Job
//!    (Windows). An unprotected service gets a kill-on-close Job; a protected
//!    one a Job with no such limit. If Job setup fails, no restart is allowed
//!    until the child is confirmed gone. Output goes to the service's log.
//! 3. Write the identity record.
//! 4. Readiness, by the spec's `ready`: a TCP connect every
//!    [`READY_POLL_INTERVAL`] while the child is alive, up to the spec's
//!    `ready_timeout`; or, for a service with no port, the child still alive
//!    after the spec's window. A port-less service's failed start carries the
//!    last lines of its log, the only account of what went wrong.
//!
//! **Stop:**
//! 1. The graceful step from the spec.
//! 2. Wait `stop_timeout`.
//! 3. Still alive and protected: `stop_failed`, and it stays `stopping`.
//! 4. An adopted service also stops only gracefully. Otherwise kill the group
//!    (Unix) or terminate the Job (Windows), then wait up to [`KILL_WAIT`].
//!
//! One operation per service at a time; a second one gets `busy`. `status`
//! reads a snapshot and never waits.
//!
//! **Watching.** A task owns each spawned child and notices its exit. On
//! Unix it cleans up unprotected groups before reaping. Only after that does
//! a `running` service become `failed`, or a `stopping` one `stopped`.
//! Adopted processes are checked every [`ADOPTED_CHECK_INTERVAL`] instead.
//! A start that fails after the spawn uses the stop sequence, keeping the
//! record and staying `stopping` if the process cannot be cleaned up.
//!
//! **Restart on crash (D39).** An owned child that was `running` for the
//! spec's `restart.min_uptime`, with no stop in progress, and that exits
//! non-zero or by a signal while its id is in `desired-services.json` is
//! started again after the policy's delay ([`supervise`]), by the same
//! start path a user start takes: the port is checked and never changed,
//! nothing is killed, and the desired list is never written. A user start
//! or stop replaces a restart that waits; `stop_all` turns restarts off.
//! A clean exit, a failed start, an adopted or blocked service are never
//! restarted. Too many crashes in the window leave the service `failed`.
//!
//! The manager expects `layout::ensure` to have created the data folders.

use std::collections::BTreeSet;
#[cfg(unix)]
use std::collections::HashMap;
#[cfg(unix)]
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant};

use time::format_description::well_known::Rfc3339;
use time::{OffsetDateTime, SignedDuration};
use tokio::sync::{Mutex, OwnedMutexGuard};
use tokio::task::JoinHandle;

#[cfg(unix)]
use ck_sys::unix::{self, Owner, Pid};

use crate::error::{Error, Result};
use crate::ipc::protocol::ServiceStatus;
use crate::paths::Paths;
use crate::service::desired;
use crate::service::identity::ProcessIdentity;
#[cfg(unix)]
use crate::service::identity::{self, IdentityCheck};
use crate::service::process::{self, Exit, Handle, LaunchFailure, Readiness, Spawned};
#[cfg(unix)]
use crate::service::record::ScannedRecord;
use crate::service::record::{self, RECORD_SCHEMA, ServiceRecord};
use crate::service::restart;
use crate::service::spec::{ReadyCheck, ServiceId, ServiceSpec};
use crate::service::state::ServiceState;
use crate::service::supervise::{self, Decision};

/// How often readiness is tried while a service starts.
pub const READY_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// How long to wait for exit after a force-kill.
pub const KILL_WAIT: Duration = Duration::from_secs(5);

/// How often adopted processes are checked for exit. The timer runs only while
/// adopted services exist.
pub const ADOPTED_CHECK_INTERVAL: Duration = Duration::from_secs(2);

/// What [`Manager::adopt`] did with one record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordOutcome {
    /// The process matched its record and now counts as running (Unix).
    Adopted(ServiceId),
    /// The file was deleted and nothing was signalled.
    Discarded { file: PathBuf, reason: String },
    /// The file was kept and the service cannot start. Nothing was signalled.
    Preserved { file: PathBuf, reason: String },
}

#[cfg(all(test, windows))]
mod windows_tests {
    use std::net::{Ipv4Addr, TcpListener};

    use super::*;
    use crate::paths::Profile;
    use crate::service::process::windows_test_support::launch_with_refusing_wait;
    use crate::service::spec::{DEFAULT_READY_TIMEOUT, DEFAULT_STOP_TIMEOUT, StopMethod};
    use crate::service::supervise::RestartPolicy;
    use crate::test_support::TempDir;

    #[tokio::test]
    async fn a_failed_launch_with_a_refusing_wait_blocks_restart_until_exit_is_confirmed() {
        let root = TempDir::new("failed-launch");
        let paths = Paths {
            home: root.path().to_path_buf(),
            data: root.path().join("data"),
            profile: Profile::Isolated,
        };
        let program = root.path().join("never-run.exe");
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let spec = ServiceSpec {
            id: ServiceId::new("test").unwrap(),
            program: program.clone(),
            args: vec![],
            env: vec![],
            port: listener.local_addr().unwrap().port(),
            extra_ports: Vec::new(),
            ready: ReadyCheck::Port,
            working_dir: None,
            inherit_env: Vec::new(),
            stop: StopMethod::Command {
                program,
                args: vec![],
            },
            protected: false,
            ready_timeout: DEFAULT_READY_TIMEOUT,
            stop_timeout: DEFAULT_STOP_TIMEOUT,
            restart: RestartPolicy::PRODUCTION,
        };
        let manager = Manager::new(paths, vec![spec]).unwrap();
        let service = manager.find("test").unwrap();
        service.lock().enter(ServiceState::Starting);

        let (allow_exit, confirmation) = tokio::sync::oneshot::channel();
        let (retry_started, retry) = tokio::sync::oneshot::channel();
        let failure = launch_with_refusing_wait(confirmation, retry_started).await;
        assert!(matches!(&failure, LaunchFailure::Unconfirmed { .. }));
        let error = handle_launch_failure(service, failure);
        assert!(error.to_string().contains("exit is unconfirmed"));
        assert_eq!(manager.status()[0].state, ServiceState::Stopping);
        assert_eq!(manager.status()[0].pid, Some(42));
        assert!(matches!(
            manager.start("test").await,
            Err(Error::StartFailed { reason, .. }) if reason.contains("restart is blocked")
        ));
        assert!(matches!(
            manager.stop("test").await,
            Err(Error::StopFailed { reason, .. }) if reason.contains("exit is unconfirmed")
        ));
        assert!(matches!(
            manager.stop_all().await,
            Err(Error::StopFailed { service, .. }) if service == "test"
        ));
        tokio::time::timeout(KILL_WAIT, retry)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(manager.status()[0].state, ServiceState::Stopping);

        allow_exit.send(()).unwrap();
        tokio::time::timeout(KILL_WAIT, async {
            while manager.status()[0].state != ServiceState::Stopped {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(manager.status()[0].pid, None);
        assert!(!service.lock().blocked);
        manager.stop_all().await.unwrap();
    }
}

/// Owns every service. It is `Send + Sync`, shared between connections
/// behind an `Arc`.
#[derive(Debug)]
pub struct Manager {
    paths: Arc<Paths>,
    /// In the order of the specs; `stop_all` walks it backwards.
    services: Vec<Arc<Service>>,
    supervision: Arc<Supervision>,
}

impl Drop for Manager {
    /// A restart that still waits must not start a service of a manager
    /// that is gone.
    fn drop(&mut self) {
        self.supervision.enabled.store(false, Ordering::SeqCst);
    }
}

impl Manager {
    /// Registers `specs`, each validated, with unique ids. Every service
    /// starts `stopped`.
    pub fn new(paths: Paths, specs: Vec<ServiceSpec>) -> Result<Self> {
        let supervision = Arc::new(Supervision {
            enabled: AtomicBool::new(true),
            log: OnceLock::new(),
        });
        let mut ids = BTreeSet::new();
        let mut services = Vec::with_capacity(specs.len());
        for spec in specs {
            spec.validate()?;
            if !ids.insert(spec.id.clone()) {
                return Err(Error::InvalidSpec {
                    service: spec.id.to_string(),
                    reason: "it is registered twice".to_owned(),
                });
            }
            services.push(Arc::new(Service::new(spec, Arc::clone(&supervision))));
        }
        Ok(Self {
            paths: Arc::new(paths),
            services,
            supervision,
        })
    }

    /// Sends restart on crash's lines (one per scheduled restart, and the
    /// give-up) to `log`. Only the first call counts.
    pub fn set_log(&self, log: fn(&str)) {
        let _ = self.supervision.log.set(log);
    }

    /// Turns restart on crash back on after [`Manager::stop_all`] turned it
    /// off, for a shutdown that failed and left the supervisor running.
    pub fn resume_restarts(&self) {
        self.supervision.enabled.store(true, Ordering::SeqCst);
    }

    /// Reads the identity records once, at supervisor start.
    ///
    /// On Unix, a record for a registered service can be adopted if its
    /// identity matches a live, unclaimed group leader outside our group.
    /// An unverifiable claim preserves all non-structurally-refused claims
    /// for that pid and blocks their services. Verified conflicts, stale and
    /// invalid records are deleted.
    /// Nothing is signalled.
    /// On Windows every record is deleted.
    ///
    /// On Unix it also starts the liveness check of the adopted processes,
    /// which ends once none is left or the manager is dropped.
    pub async fn adopt(&self) -> Result<Vec<RecordOutcome>> {
        if self.services.iter().any(|service| {
            let inner = service.lock();
            inner.process.is_some() || inner.blocked
        }) {
            return Err(Error::Internal(
                "records are adopted only before any service starts".to_owned(),
            ));
        }
        let scanned = record::scan(&self.paths)?;
        #[cfg(unix)]
        let outcomes = self.adopt_records(&scanned, identity::verify);
        #[cfg(windows)]
        let outcomes = scanned
            .into_iter()
            .map(|entry| {
                discard(
                    entry.file,
                    "services do not outlive the supervisor on Windows".to_owned(),
                )
            })
            .collect();
        #[cfg(unix)]
        self.watch_adopted();
        Ok(outcomes)
    }

    #[cfg(unix)]
    fn adopt_records(
        &self,
        scanned: &[ScannedRecord],
        verify: impl Fn(Pid, &ProcessIdentity) -> Result<()>,
    ) -> Vec<RecordOutcome> {
        let mut pids = HashMap::<Pid, PidClaims>::new();
        let classified: Vec<_> = scanned
            .iter()
            .map(|entry| {
                let claim = self.classify_record(entry, &verify)?;
                let claims = pids.entry(claim.adopted.pid).or_default();
                match &claim.admission {
                    Ok(()) => claims.admissible += 1,
                    Err(AdmissionFailure::Unverifiable(error)) => {
                        claims.unverifiable.get_or_insert_with(|| error.to_string());
                    }
                    Err(AdmissionFailure::Refused(_)) => {}
                }
                Ok(claim)
            })
            .collect();

        // Do not delete or install any record until all same-pid claims have
        // been considered, including a later lookup failure.
        scanned
            .iter()
            .zip(classified)
            .map(|(entry, classification)| {
                let AdoptionClaim {
                    service,
                    adopted,
                    admission,
                } = match classification {
                    Ok(claim) => claim,
                    Err(reason) => return discard(entry.file.clone(), reason),
                };
                let claims = &pids[&adopted.pid];
                if let Some(reason) = &claims.unverifiable {
                    service.lock().block(ServiceState::Failed, reason.clone());
                    RecordOutcome::Preserved {
                        file: entry.file.clone(),
                        reason: reason.clone(),
                    }
                } else if claims.admissible >= 2 {
                    discard(
                        entry.file.clone(),
                        "another registered service records the same live pid".to_owned(),
                    )
                } else {
                    match admission {
                        Ok(()) => {
                            service.lock().adopt(adopted);
                            RecordOutcome::Adopted(service.spec.id.clone())
                        }
                        Err(failure) => {
                            discard(entry.file.clone(), failure.into_error().to_string())
                        }
                    }
                }
            })
            .collect()
    }

    /// A snapshot of every service. Never waits for an operation.
    pub fn status(&self) -> Vec<ServiceStatus> {
        self.services
            .iter()
            .map(|service| service.lock().status.clone())
            .collect()
    }

    /// Starts `service`, or reports it as it is when it already runs. It
    /// replaces a restart on crash that waits, and clears the restart count.
    pub async fn start(&self, service: &str) -> Result<ServiceStatus> {
        let service = Arc::clone(self.find(service)?);
        let op = service.try_begin()?;
        service.lock().cancel_restart();
        join_op(tokio::spawn(start_service(
            service,
            Arc::clone(&self.paths),
            op,
        )))
        .await
    }

    /// Stops `service`, or reports it as it is when it is already stopped.
    /// A service waiting to restart after a crash is `stopped` instead.
    pub async fn stop(&self, service: &str) -> Result<ServiceStatus> {
        let service = Arc::clone(self.find(service)?);
        let op = service.try_begin()?;
        join_op(tokio::spawn(stop_service(
            service,
            Arc::clone(&self.paths),
            op,
        )))
        .await
    }

    /// Stops every service, for shutdown. If one fails to stop, the others
    /// are still stopped before returning the error. Restart on crash is off
    /// from here on ([`Manager::resume_restarts`]).
    pub async fn stop_all(&self) -> Result<()> {
        self.supervision.enabled.store(false, Ordering::SeqCst);
        let mut first_error = None;
        for service in self.services.iter().rev() {
            // Shutdown waits for an operation in progress instead of failing
            // with `busy`.
            let op = Arc::clone(&service.op).lock_owned().await;
            let task = tokio::spawn(stop_service(
                Arc::clone(service),
                Arc::clone(&self.paths),
                op,
            ));
            if let Err(error) = join_op(task).await
                && first_error.is_none()
            {
                first_error = Some(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    fn find(&self, service: &str) -> Result<&Arc<Service>> {
        self.services
            .iter()
            .find(|candidate| candidate.spec.id.as_str() == service)
            .ok_or_else(|| Error::UnknownService(service.to_owned()))
    }

    #[cfg(unix)]
    fn classify_record(
        &self,
        entry: &ScannedRecord,
        verify: impl Fn(Pid, &ProcessIdentity) -> Result<()>,
    ) -> std::result::Result<AdoptionClaim<'_>, String> {
        let Some(record) = entry.record.as_ref() else {
            return Err("it is not a valid record".to_owned());
        };
        let Some(service) = self
            .services
            .iter()
            .find(|service| service.spec.id == record.service)
        else {
            return Err("its service is not registered".to_owned());
        };
        // A port-less service records 0, so it still matches only a record
        // with no port.
        if record.port != service.spec.port {
            return Err(format!(
                "it was recorded with {}, but the service now uses {}",
                port_words(record.port),
                port_words(service.spec.port)
            ));
        }
        let Some(identity) = record.identity.as_ref() else {
            return Err("it has no process identity".to_owned());
        };
        let pid = Pid::new(record.pid).map_err(|error| error.to_string())?;
        let adopted = Adopted {
            pid,
            identity: identity.clone(),
            other_services: self
                .services
                .iter()
                .filter(|other| !Arc::ptr_eq(other, service))
                .map(Arc::downgrade)
                .collect(),
        };
        let verify_identity = || verify(pid, identity).map_err(AdmissionFailure::identity);
        let identity = verify_identity();
        let guards = adopted.check_guards();
        if let Err(AdmissionFailure::Refused(error)) = guards {
            return Err(error.to_string());
        }
        // A proven exit or identity mismatch is still stale when the group
        // lookup fails. If both checks pass, recheck identity after the lookup.
        let admission = identity.and(guards).and_then(|()| verify_identity());
        Ok(AdoptionClaim {
            service,
            adopted,
            admission,
        })
    }

    /// Checks the adopted processes every [`ADOPTED_CHECK_INTERVAL`] until
    /// none is left. It holds the services weakly, so it also ends with the
    /// manager.
    #[cfg(unix)]
    fn watch_adopted(&self) {
        let mut watched: Vec<Weak<Service>> = self
            .services
            .iter()
            .filter(|service| service.lock().adopted().is_some())
            .map(Arc::downgrade)
            .collect();
        if watched.is_empty() {
            return;
        }
        let paths = Arc::downgrade(&self.paths);
        tokio::spawn(async move {
            while !watched.is_empty() {
                tokio::time::sleep(ADOPTED_CHECK_INTERVAL).await;
                let Some(live_paths) = paths.upgrade() else {
                    return;
                };
                watched.retain(|service| {
                    service
                        .upgrade()
                        .is_some_and(|service| service.check_adopted(&live_paths))
                });
            }
        });
    }
}

#[cfg(unix)]
struct AdoptionClaim<'a> {
    service: &'a Service,
    adopted: Adopted,
    admission: std::result::Result<(), AdmissionFailure>,
}

#[cfg(unix)]
#[derive(Default)]
struct PidClaims {
    admissible: usize,
    unverifiable: Option<String>,
}

/// A port as records and status carry it, where 0 means none.
#[cfg(unix)]
fn port_words(port: u16) -> String {
    if port == 0 {
        "no port".to_owned()
    } else {
        format!("port {port}")
    }
}

/// Deletes a record file that was not adopted. Nothing is signalled.
fn discard(file: PathBuf, reason: String) -> RecordOutcome {
    let reason = match record::delete(&file) {
        Ok(()) => reason,
        Err(error) => format!("{reason}; deleting it failed: {error}"),
    };
    RecordOutcome::Discarded { file, reason }
}

/// Distinguishes a proven refusal from an inspection error. The error variant
/// alone is not enough: malformed OS identity data can also give `Internal`.
#[cfg(unix)]
enum AdmissionFailure {
    Refused(Error),
    Unverifiable(Error),
}

#[cfg(unix)]
impl AdmissionFailure {
    fn identity(error: Error) -> Self {
        match error {
            Error::IdentityMismatch { .. } => Self::Refused(error),
            _ => Self::Unverifiable(error),
        }
    }

    fn into_error(self) -> Error {
        match self {
            Self::Refused(error) | Self::Unverifiable(error) => error,
        }
    }
}

/// An adopted leader and the registry entries that must not also claim it.
#[cfg(unix)]
#[derive(Debug, Clone)]
pub(super) struct Adopted {
    pid: Pid,
    identity: ProcessIdentity,
    other_services: Vec<Weak<Service>>,
}

#[cfg(unix)]
impl Adopted {
    pub(super) fn pid(&self) -> Pid {
        self.pid
    }

    pub(super) fn has_exited(&self) -> Result<bool> {
        self.has_exited_with(unix::process_owner)
    }

    fn has_exited_with(
        &self,
        read_owner: impl FnOnce(Pid) -> io::Result<Option<Owner>>,
    ) -> Result<bool> {
        match identity::check_with_owner(self.pid, &self.identity, read_owner) {
            IdentityCheck::Same => Ok(false),
            IdentityCheck::Gone(_) => Ok(true),
            IdentityCheck::Unverifiable(error) => Err(error),
        }
    }

    /// True only if the recorded process is live and may be asked to stop.
    pub(super) fn check_before_action(
        &self,
        read_owner: impl Fn(Pid) -> io::Result<Option<Owner>>,
    ) -> Result<bool> {
        if self.has_exited_with(&read_owner)? {
            return Ok(false);
        }
        self.check_guards().map_err(AdmissionFailure::into_error)?;
        // Catch an exit or reuse during the group and registry lookups.
        self.has_exited_with(read_owner).map(|exited| !exited)
    }

    fn check_guards(&self) -> std::result::Result<(), AdmissionFailure> {
        let refuse = |reason| {
            AdmissionFailure::Refused(Error::Internal(format!(
                "cannot use process {} as a service: {reason}",
                self.pid
            )))
        };
        if self.pid.get() == std::process::id() {
            return Err(refuse("it is the supervisor"));
        }
        let group = unix::process_group(self.pid).map_err(|error| {
            AdmissionFailure::Unverifiable(Error::os("look up a service process group", error))
        })?;
        let our_group = unix::own_process_group().map_err(|error| {
            AdmissionFailure::Unverifiable(Error::os("look up the supervisor process group", error))
        })?;
        if group == our_group {
            return Err(refuse("it is in the supervisor process group"));
        }
        if group != self.pid {
            return Err(refuse("it does not lead its own process group"));
        }
        for service in self.other_services.iter().filter_map(Weak::upgrade) {
            let inner = service.lock();
            if inner.status.pid == Some(self.pid.get())
                && inner
                    .process
                    .as_ref()
                    .is_some_and(|process| process.exited.is_none())
            {
                return Err(refuse("another registered service already uses its pid"));
            }
        }
        Ok(())
    }
}

/// One registered service.
#[derive(Debug)]
struct Service {
    spec: ServiceSpec,
    /// Held by the one start or stop in progress; a failed `try_lock` means
    /// `busy`.
    op: Arc<Mutex<()>>,
    /// The status snapshot and the current process. Every transition is made
    /// under this lock, and it is never held across an `.await`.
    inner: StdMutex<Inner>,
    supervision: Arc<Supervision>,
}

/// What restart on crash shares between the manager and its services.
#[derive(Debug)]
struct Supervision {
    /// Off from the start of `stop_all` (and when the manager is dropped);
    /// the supervisor turns it back on when a shutdown fails.
    enabled: AtomicBool,
    /// Where the restart lines go: the supervisor's log, once it sets it.
    log: OnceLock<fn(&str)>,
}

impl Supervision {
    fn enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }

    fn log(&self, line: &str) {
        if let Some(log) = self.log.get() {
            log(line);
        }
    }
}

impl Service {
    fn new(spec: ServiceSpec, supervision: Arc<Supervision>) -> Self {
        let status = ServiceStatus {
            id: spec.id.clone(),
            state: ServiceState::Stopped,
            pid: None,
            port: spec.port,
            since: None,
            adopted: false,
            protected: spec.protected,
            last_error: None,
            restarts: 0,
            restart_at: None,
        };
        Self {
            spec,
            op: Arc::new(Mutex::new(())),
            inner: StdMutex::new(Inner {
                status,
                process: None,
                blocked: false,
                generations: 0,
                running_since: None,
                restarts: Restarts::default(),
            }),
            supervision,
        }
    }

    /// Every transition completes inside one critical section, so even a
    /// poisoned lock holds a consistent snapshot.
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn try_begin(&self) -> Result<OwnedMutexGuard<()>> {
        Arc::clone(&self.op)
            .try_lock_owned()
            .map_err(|_| Error::Busy {
                service: self.spec.id.to_string(),
            })
    }

    /// Called by the watcher task when the owned child `generation` exits.
    /// A crash (see the module's restart on crash) schedules a restart.
    fn child_exited(self: &Arc<Self>, paths: &Arc<Paths>, generation: u64, exit: &Exit) {
        // Read before the lock is taken: it is a file.
        let wanted = !exit.success && self.supervision.enabled() && self.desired(paths);
        let mut inner = self.lock();
        if !inner.is_current(generation) {
            return;
        }
        if inner.status.state == ServiceState::Starting {
            // The start in progress sees this and ends the transition itself.
            if let Some(process) = inner.process.as_mut() {
                process.exited = Some(exit.description.clone());
            }
            return;
        }
        let crashed = wanted
            && inner.status.state == ServiceState::Running
            && !inner.blocked
            && inner
                .running_since
                .is_some_and(|since| since.elapsed() >= self.spec.restart.min_uptime);
        // A clean exit is never restarted, so it reads as the end it was.
        let what = if exit.success {
            format!(
                "ended on its own ({}) and is not restarted",
                exit.description
            )
        } else {
            format!("exited unexpectedly ({})", exit.description)
        };
        inner.process_gone(paths, format!("it {what}"));
        if crashed {
            let line = self.after_crash(&mut inner, paths, &what);
            drop(inner);
            self.supervision.log(&line);
        }
    }

    /// Whether the user wants this service running: its id is in
    /// `desired-services.json`. An unreadable file says no.
    fn desired(&self, paths: &Paths) -> bool {
        matches!(desired::load(paths), Ok(Some(running)) if running.contains(&self.spec.id))
    }

    /// Restart on crash's decision after `what` happened (a crash, or a
    /// restart that did not start): schedule the next restart, or give up
    /// and leave the service `failed`. Returns the line for the log.
    fn after_crash(self: &Arc<Self>, inner: &mut Inner, paths: &Arc<Paths>, what: &str) -> String {
        let policy = self.spec.restart;
        let now = Instant::now();
        inner
            .restarts
            .history
            .retain(|at| now.saturating_duration_since(*at) < policy.window);
        let id = &self.spec.id;
        match policy.decide(&inner.restarts.history, now) {
            Decision::GiveUp => {
                let reason = format!(
                    "it crashed {} times in {} and was not restarted again (last: {what})",
                    inner.restarts.history.len() + 1,
                    supervise::describe(policy.window),
                );
                inner.restarts.waiting = false;
                inner.status.restart_at = None;
                inner.status.last_error = Some(reason.clone());
                if inner.status.state != ServiceState::Failed {
                    inner.enter(ServiceState::Failed);
                }
                format!("{id}: {reason}")
            }
            Decision::Wait(delay) => {
                inner.restarts.history.push(now);
                inner.restarts.ticket += 1;
                let ticket = inner.restarts.ticket;
                inner.restarts.waiting = true;
                inner.status.restarts = inner.status.restarts.saturating_add(1);
                inner.status.restart_at = due_in(delay);
                // A restart that did not start can leave it `stopped`; one
                // that waits to restart is `failed`, so it reads as such.
                if inner.status.state != ServiceState::Failed {
                    inner.enter(ServiceState::Failed);
                }
                tokio::spawn(restart_later(
                    Arc::downgrade(self),
                    Arc::clone(paths),
                    ticket,
                    delay,
                ));
                format!(
                    "{id} {what}; restart {} of {} in {}",
                    inner.restarts.history.len(),
                    policy.max_in_window,
                    supervise::describe(delay),
                )
            }
        }
    }

    /// One liveness check of the adopted process. False once there is nothing
    /// left to watch.
    #[cfg(unix)]
    fn check_adopted(&self, paths: &Paths) -> bool {
        let Some((generation, adopted)) = self.lock().adopted() else {
            return false;
        };
        if !matches!(adopted.has_exited(), Ok(true)) {
            return true;
        }
        let mut inner = self.lock();
        if inner.is_current(generation) {
            inner.process_gone(paths, "it is no longer running".to_owned());
        }
        false
    }
}

#[derive(Debug)]
struct Inner {
    status: ServiceStatus,
    /// `Some` while a process may be alive, which is only in `starting`,
    /// `running` or `stopping`.
    process: Option<Process>,
    /// A process may still exist but cannot be managed as a running service.
    blocked: bool,
    /// The last generation handed out.
    generations: u64,
    /// When the owned child last became `running`, for the crash rule's
    /// minimum uptime. `None` for an adopted process, which is never
    /// restarted.
    running_since: Option<Instant>,
    restarts: Restarts,
}

/// Restart on crash's bookkeeping since the user last started or stopped
/// the service. `status.restarts` counts the restarts and
/// `status.restart_at` is set while one waits.
#[derive(Debug, Default)]
struct Restarts {
    /// When each restart was scheduled, oldest first, within the window.
    history: Vec<Instant>,
    /// Handed out with each scheduled restart and moved on by every user
    /// start or stop, so a restart task acts only while nothing replaced it.
    ticket: u64,
    /// A restart is scheduled and has not begun.
    waiting: bool,
}

#[derive(Debug)]
struct Process {
    /// Tells this process from a later one of the same service.
    generation: u64,
    handle: Handle,
    /// How an owned child exited while it was `starting`. The start in
    /// progress ends the transition.
    exited: Option<String>,
}

impl Inner {
    fn block(&mut self, state: ServiceState, reason: String) {
        self.blocked = true;
        self.status.last_error = Some(reason);
        self.enter(state);
    }

    fn enter(&mut self, state: ServiceState) {
        self.status.state = state;
        self.status.since = now();
    }

    /// A user start or stop: forgets restart on crash's history and
    /// replaces a restart that waits. True when one waited.
    fn cancel_restart(&mut self) -> bool {
        self.restarts.ticket += 1;
        self.restarts.history.clear();
        self.status.restarts = 0;
        self.status.restart_at = None;
        std::mem::take(&mut self.restarts.waiting)
    }

    fn is_current(&self, generation: u64) -> bool {
        self.process
            .as_ref()
            .is_some_and(|process| process.generation == generation)
    }

    fn next_generation(&mut self) -> u64 {
        self.generations += 1;
        self.generations
    }

    fn install(&mut self, generation: u64, handle: Handle, pid: u32) {
        self.process = Some(Process {
            generation,
            handle,
            exited: None,
        });
        self.status.pid = Some(pid);
    }

    #[cfg(unix)]
    fn adopt(&mut self, adopted: Adopted) {
        let pid = adopted.pid.get();
        let generation = self.next_generation();
        self.install(generation, Handle::Adopted(adopted), pid);
        self.status.adopted = true;
        self.enter(ServiceState::Running);
    }

    /// The generation and identity of the adopted process, if that is what runs.
    #[cfg(unix)]
    fn adopted(&self) -> Option<(u64, Adopted)> {
        match &self.process {
            Some(Process {
                generation,
                handle: Handle::Adopted(adopted),
                ..
            }) => Some((*generation, adopted.clone())),
            _ => None,
        }
    }

    /// The current process has gone, and no operation is ending it: a
    /// `stopping` service is now `stopped`, any other `failed`.
    fn process_gone(&mut self, paths: &Paths, error: String) {
        if self.status.state == ServiceState::Stopping {
            self.finish(paths, ServiceState::Stopped, None);
        } else {
            self.finish(paths, ServiceState::Failed, Some(error));
        }
    }

    /// Ends the current process's entry: its record is deleted, and the
    /// service is `state` with no pid. `error` replaces `last_error` when set.
    fn finish(&mut self, paths: &Paths, state: ServiceState, error: Option<String>) {
        // A record that cannot be deleted is harmless: it no longer matches a
        // live process, so the next adoption deletes it.
        let _ = record::remove(paths, &self.status.id);
        self.process = None;
        self.running_since = None;
        self.status.pid = None;
        self.status.adopted = false;
        if error.is_some() {
            self.status.last_error = error;
        }
        self.enter(state);
    }
}

/// The current time in RFC 3339 UTC, for `since`.
fn now() -> Option<String> {
    OffsetDateTime::now_utc().format(&Rfc3339).ok()
}

/// The time `delay` from now in RFC 3339 UTC, for `restart_at`.
fn due_in(delay: Duration) -> Option<String> {
    let delay = SignedDuration::try_from(delay).ok()?;
    OffsetDateTime::now_utc()
        .checked_add(delay)?
        .format(&Rfc3339)
        .ok()
}

/// Restart on crash's start, `delay` after the crash. It starts the service
/// only while nothing replaced this restart (`ticket`), restarts are still
/// on, the user still wants the service running and it is not blocked. A
/// user operation in progress wins: this restart is dropped.
async fn restart_later(service: Weak<Service>, paths: Arc<Paths>, ticket: u64, delay: Duration) {
    tokio::time::sleep(delay).await;
    let Some(service) = service.upgrade() else {
        return;
    };
    // No `.await` from these checks until the operation lock is taken, as
    // in the supervisor's own start: on its one thread nothing interleaves.
    let wanted = service.supervision.enabled() && service.desired(&paths);
    let op = match service.try_begin() {
        Ok(op) => op,
        Err(_) => {
            let mut inner = service.lock();
            if inner.restarts.ticket == ticket {
                inner.restarts.waiting = false;
                inner.status.restart_at = None;
            }
            return;
        }
    };
    {
        let mut inner = service.lock();
        if inner.restarts.ticket != ticket || !inner.restarts.waiting {
            return;
        }
        inner.restarts.waiting = false;
        inner.status.restart_at = None;
        if !wanted || inner.blocked || inner.process.is_some() {
            return;
        }
    }
    let started = join_op(tokio::spawn(start_service(
        Arc::clone(&service),
        Arc::clone(&paths),
        op,
    )))
    .await;
    let Err(error) = started else {
        return;
    };
    // A restart that did not start (a busy port too) counts as an attempt.
    // Between the start's end and here a user operation may have run: the
    // ticket tells.
    let line = {
        let mut inner = service.lock();
        let retry = inner.restarts.ticket == ticket
            && service.supervision.enabled()
            && !inner.blocked
            && inner.process.is_none()
            && matches!(
                inner.status.state,
                ServiceState::Failed | ServiceState::Stopped
            );
        if !retry {
            return;
        }
        service.after_crash(
            &mut inner,
            &paths,
            &format!("did not start again ({error})"),
        )
    };
    service.supervision.log(&line);
}

fn start_failed(spec: &ServiceSpec, reason: String) -> Error {
    Error::StartFailed {
        service: spec.id.to_string(),
        reason,
    }
}

/// Waits for an operation's task. Operations run in their own task, so a
/// caller that gives up (a closed connection) cannot leave a service halfway
/// through a transition.
async fn join_op(task: JoinHandle<Result<ServiceStatus>>) -> Result<ServiceStatus> {
    task.await
        .map_err(|error| Error::Internal(format!("a service operation ended early: {error}")))?
}

async fn start_service(
    service: Arc<Service>,
    paths: Arc<Paths>,
    _op: OwnedMutexGuard<()>,
) -> Result<ServiceStatus> {
    let spec = &service.spec;
    {
        let mut inner = service.lock();
        if inner.blocked {
            return Err(start_failed(
                spec,
                format!(
                    "restart is blocked: {}",
                    inner
                        .status
                        .last_error
                        .as_deref()
                        .unwrap_or("exit is unconfirmed")
                ),
            ));
        }
        match inner.status.state {
            ServiceState::Running => return Ok(inner.status.clone()),
            ServiceState::Starting | ServiceState::Stopping => {
                return Err(start_failed(
                    spec,
                    "an earlier stop has not finished; stop it again first".to_owned(),
                ));
            }
            ServiceState::Stopped | ServiceState::Failed => inner.enter(ServiceState::Starting),
        }
    }

    let mut spawned = match launch(spec, &paths).await {
        Ok(spawned) => spawned,
        Err(failure) => return Err(handle_launch_failure(&service, failure)),
    };
    if let Err(reason) = spawned.confine().await {
        return fail_start(&service, &paths, reason);
    }

    let pid = spawned.pid();
    // Read before the watcher takes the child: until then nothing can reap
    // it, so `pid` is still its own.
    let identity = identity_of(pid);
    let link = {
        let mut inner = service.lock();
        let generation = inner.next_generation();
        let watcher = Arc::clone(&service);
        let watcher_paths = Arc::clone(&paths);
        // The exit callback takes this lock, so it runs only after the
        // process is installed below.
        let link = process::start_watcher(spawned, move |exit| {
            watcher.child_exited(&watcher_paths, generation, exit);
        });
        inner.install(generation, Handle::Owned(link.clone()), pid);
        link
    };
    let handle = Handle::Owned(link.clone());

    let recorded = identity.and_then(|identity| {
        let record = ServiceRecord {
            schema: RECORD_SCHEMA,
            service: spec.id.clone(),
            port: spec.port,
            pid,
            identity,
        };
        record::write(&paths, &record).map_err(|error| format!("cannot write its record: {error}"))
    });
    if let Err(reason) = recorded {
        return abort_start(&service, &paths, &handle, reason).await;
    }

    match process::wait_ready(spec, &link).await {
        Readiness::Ready => promote(&service, &paths),
        Readiness::Exited(description) => fail_start(
            &service,
            &paths,
            exited_while_starting(spec, &paths, &description),
        ),
        Readiness::TimedOut(port) => {
            let reason = format!(
                "it did not accept connections on port {port} within {:?}",
                spec.ready_timeout
            );
            abort_start(&service, &paths, &handle, reason).await
        }
    }
}

/// The steps up to and including the spawn.
async fn launch(spec: &ServiceSpec, paths: &Paths) -> std::result::Result<Spawned, LaunchFailure> {
    spec.validate()?;
    process::check_ports(spec).await?;
    process::spawn(spec, paths).await
}

fn handle_launch_failure(service: &Arc<Service>, failure: LaunchFailure) -> Error {
    match failure {
        LaunchFailure::Clean(error) => {
            let mut inner = service.lock();
            inner.status.last_error = Some(error.to_string());
            inner.enter(ServiceState::Stopped);
            error
        }
        #[cfg(windows)]
        LaunchFailure::Unconfirmed { error, pid, exit } => {
            {
                let mut inner = service.lock();
                inner.status.pid = Some(pid);
                inner.block(ServiceState::Stopping, error.to_string());
            }
            let service = Arc::downgrade(service);
            tokio::spawn(async move {
                // A closed channel without confirmation must leave the
                // service blocked for the life of this supervisor.
                if exit.await.is_ok()
                    && let Some(service) = service.upgrade()
                {
                    let mut inner = service.lock();
                    inner.blocked = false;
                    inner.status.pid = None;
                    inner.enter(ServiceState::Stopped);
                }
            });
            error
        }
    }
}

/// The identity to record for a child that nothing has reaped yet.
#[cfg(unix)]
fn identity_of(pid: u32) -> std::result::Result<Option<ProcessIdentity>, String> {
    let pid = Pid::new(pid).map_err(|error| error.to_string())?;
    match identity::read(pid) {
        Ok(Some(identity)) => Ok(Some(identity)),
        Ok(None) => Err("it exited as soon as it started".to_owned()),
        Err(error) => Err(format!("cannot read its process identity: {error}")),
    }
}

/// Windows never adopts, so its records carry no identity.
#[cfg(windows)]
fn identity_of(_pid: u32) -> std::result::Result<Option<ProcessIdentity>, String> {
    Ok(None)
}

fn exited_while_starting(spec: &ServiceSpec, paths: &Paths, description: &str) -> String {
    format!(
        "it exited while starting ({description}); see {}",
        paths.service_log(&spec.id).display()
    )
}

/// The most of a service's log a failed start copies into its
/// `last_error`, and so into the supervisor log: the output is the user's
/// script's and may be long.
const START_LOG_TAIL_BYTES: usize = 1024;

/// `reason`, followed for a service with no port by the last lines of its
/// log, at most [`START_LOG_TAIL_BYTES`] of them: no port refused it, so
/// the log is all that tells why it failed.
fn with_log_tail(spec: &ServiceSpec, paths: &Paths, reason: String) -> String {
    match spec.ready {
        ReadyCheck::Port => reason,
        ReadyCheck::AliveFor(_) => match restart::log_tail(paths, &spec.id) {
            Some(tail) => format!("{reason}\n{}", last_bytes(&tail, START_LOG_TAIL_BYTES)),
            None => reason,
        },
    }
}

/// The end of `text` within `limit` bytes, cut on a character boundary
/// and marked as cut when it was.
fn last_bytes(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let mut start = text.len() - limit;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    format!(
        "(cut: only its last {limit} bytes follow)\n{}",
        &text[start..]
    )
}

/// Readiness passed: `running`, unless the child exited meanwhile.
fn promote(service: &Service, paths: &Paths) -> Result<ServiceStatus> {
    let mut inner = service.lock();
    let exited = match inner.process.as_ref() {
        Some(process) => process.exited.clone(),
        None => Some("its process has gone".to_owned()),
    };
    match exited {
        None => {
            inner.status.last_error = None;
            inner.running_since = Some(Instant::now());
            inner.enter(ServiceState::Running);
            Ok(inner.status.clone())
        }
        Some(description) => {
            let reason = with_log_tail(
                &service.spec,
                paths,
                exited_while_starting(&service.spec, paths, &description),
            );
            inner.finish(paths, ServiceState::Failed, Some(reason.clone()));
            Err(start_failed(&service.spec, reason))
        }
    }
}

/// The start failed and no process of it is left: `failed`.
fn fail_start(service: &Service, paths: &Paths, reason: String) -> Result<ServiceStatus> {
    let reason = with_log_tail(&service.spec, paths, reason);
    service
        .lock()
        .finish(paths, ServiceState::Failed, Some(reason.clone()));
    Err(start_failed(&service.spec, reason))
}

/// The start failed after the spawn: the child is stopped as a stop would do
/// it. If it cannot be stopped or cleaned up, it keeps its record and the
/// service stays `stopping`.
async fn abort_start(
    service: &Service,
    paths: &Paths,
    handle: &Handle,
    reason: String,
) -> Result<ServiceStatus> {
    let halted = process::halt(&service.spec, paths, handle).await;
    let mut inner = service.lock();
    let alive = inner
        .process
        .as_ref()
        .is_some_and(|process| process.exited.is_none());
    match halted {
        Err(still_running) if alive => {
            let reason = with_log_tail(&service.spec, paths, format!("{reason}; {still_running}"));
            inner.status.last_error = Some(reason.clone());
            inner.enter(ServiceState::Stopping);
            Err(start_failed(&service.spec, reason))
        }
        _ => {
            let reason = with_log_tail(&service.spec, paths, reason);
            inner.finish(paths, ServiceState::Failed, Some(reason.clone()));
            Err(start_failed(&service.spec, reason))
        }
    }
}

async fn stop_service(
    service: Arc<Service>,
    paths: Arc<Paths>,
    _op: OwnedMutexGuard<()>,
) -> Result<ServiceStatus> {
    let (generation, handle) = {
        let mut inner = service.lock();
        // The user's stop, or shutdown's, replaces a restart on crash that
        // waits; the service it would have started is stopped.
        if inner.cancel_restart() && inner.process.is_none() {
            inner.enter(ServiceState::Stopped);
        }
        let Some(process) = &inner.process else {
            #[cfg(windows)]
            if inner.blocked
                && inner.status.pid.is_some()
                && inner.status.state == ServiceState::Stopping
            {
                return Err(Error::StopFailed {
                    service: service.spec.id.to_string(),
                    reason: inner
                        .status
                        .last_error
                        .clone()
                        .unwrap_or_else(|| "exit is unconfirmed".to_owned()),
                });
            }
            return Ok(inner.status.clone());
        };
        let current = (process.generation, process.handle.clone());
        inner.enter(ServiceState::Stopping);
        current
    };
    let halted = process::halt(&service.spec, &paths, &handle).await;
    let mut inner = service.lock();
    match halted {
        // Still running or waiting for group cleanup: keep its record and
        // do not let another start through.
        Err(reason) if inner.is_current(generation) => {
            inner.status.last_error = Some(reason.clone());
            Err(Error::StopFailed {
                service: service.spec.id.to_string(),
                reason,
            })
        }
        _ => {
            // An owned child's watcher has usually finished this already.
            if inner.is_current(generation) {
                inner.finish(&paths, ServiceState::Stopped, None);
            }
            Ok(inner.status.clone())
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::net::{Ipv4Addr, TcpListener};
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command};

    use super::*;
    use crate::paths::Profile;
    use crate::service::spec::{
        DEFAULT_READY_TIMEOUT, DEFAULT_STOP_TIMEOUT, StopMethod, StopSignal,
    };
    use crate::service::supervise::RestartPolicy;
    use crate::test_support::TempDir;

    /// Kills and reaps the test's own child, even when an assertion fails.
    struct OwnChild(Child);

    impl Drop for OwnChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[tokio::test]
    async fn adoption_refuses_unsafe_groups_and_conflicting_live_records() {
        let root = TempDir::new("adoption-guards");
        let paths = Paths {
            home: root.path().to_path_buf(),
            data: root.path().join("data"),
            profile: Profile::Isolated,
        };
        std::fs::create_dir_all(paths.records_dir()).unwrap();
        let _spawns = crate::test_support::spawn_guard();
        let sleep = || {
            let mut command = Command::new("/bin/sleep");
            command.arg("30");
            command
        };
        let our_group = OwnChild(sleep().spawn().unwrap());
        let other_leader = OwnChild(sleep().process_group(0).spawn().unwrap());
        let unverifiable = OwnChild(sleep().process_group(0).spawn().unwrap());
        let other_member = OwnChild(
            sleep()
                .process_group(i32::try_from(other_leader.0.id()).unwrap())
                .spawn()
                .unwrap(),
        );
        let cases = [
            ("own-pid", std::process::id(), "it is the supervisor"),
            (
                "own-group",
                our_group.0.id(),
                "in the supervisor process group",
            ),
            (
                "nonleader",
                other_member.0.id(),
                "does not lead its own process group",
            ),
            ("alias", other_leader.0.id(), "records the same live pid"),
            (
                "protected",
                other_leader.0.id(),
                "records the same live pid",
            ),
            ("uncertain-protected", unverifiable.0.id(), "read the owner"),
            ("uncertain-z-alias", unverifiable.0.id(), "read the owner"),
        ];
        let listeners = cases.map(|_| TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap());
        let mut specs = Vec::new();
        let unavailable = PathBuf::from("/test/unavailable-credentials");
        for ((name, pid, _), listener) in cases.iter().zip(&listeners) {
            let port = listener.local_addr().unwrap().port();
            let id = ServiceId::new(*name).unwrap();
            let mut identity = identity::read(Pid::new(*pid).unwrap()).unwrap().unwrap();
            if *name == "uncertain-z-alias" {
                identity.exe = Some(unavailable.clone());
            }
            record::write(
                &paths,
                &ServiceRecord {
                    schema: RECORD_SCHEMA,
                    service: id.clone(),
                    port,
                    pid: *pid,
                    identity: Some(identity),
                },
            )
            .unwrap();
            specs.push(ServiceSpec {
                id,
                program: PathBuf::from("/bin/sleep"),
                args: Vec::new(),
                env: Vec::new(),
                port,
                extra_ports: Vec::new(),
                ready: ReadyCheck::Port,
                working_dir: None,
                inherit_env: Vec::new(),
                stop: StopMethod::Signal(StopSignal::Term),
                protected: name.ends_with("protected"),
                ready_timeout: DEFAULT_READY_TIMEOUT,
                stop_timeout: DEFAULT_STOP_TIMEOUT,
                restart: RestartPolicy::PRODUCTION,
            });
        }
        drop(_spawns);

        let manager = Manager::new(paths.clone(), specs.clone()).unwrap();
        let scanned = record::scan(&paths).unwrap();
        let alias_reads = std::cell::Cell::new(0);
        let outcomes = manager.adopt_records(&scanned, |pid, identity| {
            if identity.exe.as_ref() == Some(&unavailable) {
                alias_reads.set(alias_reads.get() + 1);
                // The alias verifies once, then its next lookup fails. An
                // earlier claim for the same PID must not be deleted.
                if alias_reads.get() == 2 {
                    return Err(Error::os(
                        "read the owner of a process",
                        io::ErrorKind::PermissionDenied.into(),
                    ));
                }
            }
            identity::verify(pid, identity)
        });
        assert_eq!(outcomes.len(), cases.len());
        for (name, _, expected) in cases {
            let file = paths.record_file(&ServiceId::new(name).unwrap());
            let preserve = name.starts_with("uncertain");
            assert!(
                outcomes.iter().any(|outcome| match outcome {
                    RecordOutcome::Preserved {
                        file: found,
                        reason,
                    } if preserve => {
                        *found == file && reason.contains(expected)
                    }
                    RecordOutcome::Discarded {
                        file: found,
                        reason,
                    } if !preserve => {
                        *found == file && reason.contains(expected)
                    }
                    _ => false,
                }),
                "expected {name} to be refused: {outcomes:?}"
            );
            let status = manager.find(name).unwrap().lock().status.clone();
            assert_eq!(status.pid, None);
            let start = manager.start(name).await;
            if preserve {
                assert_eq!(status.state, ServiceState::Failed);
                assert!(matches!(
                    start,
                    Err(Error::StartFailed { reason, .. }) if reason.contains("restart is blocked")
                ));
            } else {
                assert_eq!(status.state, ServiceState::Stopped);
                // Reaching the normal port check proves the start is not blocked.
                assert!(matches!(start, Err(Error::PortInUse { .. })), "{start:?}");
            }
        }
        let preserved: Vec<_> = scanned
            .into_iter()
            .filter(|entry| {
                entry
                    .record
                    .as_ref()
                    .is_some_and(|record| record.service.as_str().starts_with("uncertain"))
            })
            .collect();
        assert_eq!(record::scan(&paths).unwrap(), preserved);
        manager.stop_all().await.unwrap(); // No managed pid to stop.
        drop(manager);

        let manager = Manager::new(paths.clone(), specs.clone()).unwrap();
        let outcomes = manager.adopt().await.unwrap();
        assert_eq!(outcomes.len(), 2);
        assert!(outcomes.iter().all(|outcome| matches!(
            outcome,
            RecordOutcome::Discarded { reason, .. } if reason.contains("records the same live pid")
        )));
        for name in ["uncertain-protected", "uncertain-z-alias"] {
            assert!(matches!(
                manager.start(name).await,
                Err(Error::PortInUse { .. })
            ));
        }
        assert!(record::scan(&paths).unwrap().is_empty());
        drop(manager);

        let manager = Manager::new(paths, specs).unwrap();
        assert!(manager.adopt().await.unwrap().is_empty());
        assert!(!unix::exited_without_reaping(Pid::new(unverifiable.0.id()).unwrap()).unwrap());
    }

    #[tokio::test]
    async fn a_busy_extra_port_refuses_the_start_and_names_that_port() {
        let root = TempDir::new("extra-port");
        let paths = Paths {
            home: root.path().to_path_buf(),
            data: root.path().join("data"),
            profile: Profile::Isolated,
        };
        crate::layout::ensure(&paths).unwrap();
        let free = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let busy = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let busy_port = busy.local_addr().unwrap().port();
        let spec = ServiceSpec {
            id: ServiceId::new("mail").unwrap(),
            program: PathBuf::from("/bin/sleep"),
            args: vec!["30".into()],
            env: vec![],
            port: free,
            extra_ports: vec![busy_port],
            ready: ReadyCheck::Port,
            working_dir: None,
            inherit_env: Vec::new(),
            stop: StopMethod::Signal(StopSignal::Term),
            protected: false,
            ready_timeout: DEFAULT_READY_TIMEOUT,
            stop_timeout: DEFAULT_STOP_TIMEOUT,
            restart: RestartPolicy::PRODUCTION,
        };
        let manager = Manager::new(paths.clone(), vec![spec]).unwrap();

        let start = manager.start("mail").await;

        assert!(
            matches!(&start, Err(Error::PortInUse { port, .. }) if *port == busy_port),
            "{start:?}"
        );
        let message = start.unwrap_err().to_string();
        assert!(message.contains(&busy_port.to_string()), "{message}");
        let status = manager.status();
        assert_eq!(status[0].state, ServiceState::Stopped);
        assert_eq!(status[0].pid, None);
        assert!(!paths.record_file(&ServiceId::new("mail").unwrap()).exists());
    }

    /// A failed start quotes at most the last 1 KiB of the log, cut on a
    /// character boundary and saying so.
    #[test]
    fn a_failed_start_quotes_at_most_the_last_kib_of_its_log() {
        assert_eq!(last_bytes("short", START_LOG_TAIL_BYTES), "short");
        // "é" is two bytes; the cut falls inside the first one kept.
        let log = format!("{}é{}", "a".repeat(10), "b".repeat(1023));
        let quoted = last_bytes(&log, START_LOG_TAIL_BYTES);
        let (note, kept) = quoted.split_once('\n').unwrap();
        assert_eq!(note, "(cut: only its last 1024 bytes follow)");
        assert_eq!(kept, "b".repeat(1023));
        let log = format!("{}é{}", "a".repeat(10), "b".repeat(1022));
        let kept = last_bytes(&log, START_LOG_TAIL_BYTES);
        assert!(
            kept.ends_with(&format!("\né{}", "b".repeat(1022))),
            "{kept}"
        );
    }

    /// A service with no port runs once it has stayed alive for its window
    /// and records port 0. One that exits first is a failed start quoting its
    /// log. A clean exit 0 later is not restarted, although the user wants it
    /// running and its policy asks for no minimum uptime.
    #[test]
    fn a_port_less_service_is_ready_once_it_stays_alive() {
        let root = TempDir::new("alive-for");
        let paths = Paths {
            home: root.path().to_path_buf(),
            data: root.path().join("data"),
            profile: Profile::Isolated,
        };
        crate::layout::ensure(&paths).unwrap();
        let spec = |id: &str, arg: &str, window: Duration| ServiceSpec {
            id: ServiceId::new(id).unwrap(),
            program: PathBuf::from("/bin/sleep"),
            args: vec![arg.into()],
            env: Vec::new(),
            port: 0,
            extra_ports: Vec::new(),
            ready: ReadyCheck::AliveFor(window),
            working_dir: None,
            inherit_env: Vec::new(),
            stop: StopMethod::Signal(StopSignal::Term),
            protected: false,
            ready_timeout: DEFAULT_READY_TIMEOUT,
            stop_timeout: DEFAULT_STOP_TIMEOUT,
            restart: RestartPolicy {
                min_uptime: Duration::ZERO,
                ..RestartPolicy::PRODUCTION
            },
        };
        let window = Duration::from_millis(300);
        // An exit ends the wait at once, so a long window costs nothing and
        // leaves no doubt that `broken` exits within it.
        let specs = vec![
            spec("alive", "30", window),
            spec("brief", "2", window),
            spec("broken", "--ck-not-an-option", Duration::from_secs(5)),
            ServiceSpec {
                program: PathBuf::from("/bin/sh"),
                args: vec!["-c".into(), "printf '%03000d\\n' 7; exit 1".into()],
                ..spec("noisy", "", Duration::from_secs(5))
            },
        ];
        desired::add(&paths, &ServiceId::new("brief").unwrap()).unwrap();
        let manager = Manager::new(paths.clone(), specs).unwrap();
        let status = |id: &str| {
            manager
                .status()
                .into_iter()
                .find(|entry| entry.id.as_str() == id)
                .unwrap()
        };
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _spawns = crate::test_support::spawn_guard();
        rt.block_on(async {
            let alive = manager.start("alive").await.unwrap();
            assert_eq!((alive.state, alive.port), (ServiceState::Running, 0));
            let records = record::scan(&paths).unwrap();
            assert!(
                matches!(
                    records.as_slice(),
                    [ScannedRecord { record: Some(found), .. }]
                        if found.port == 0 && Some(found.pid) == alive.pid
                ),
                "{records:?}"
            );

            let broken = manager.start("broken").await.unwrap_err().to_string();
            let log = broken
                .split_once("The last lines of the broken log")
                .map(|(_, log)| log);
            assert!(log.is_some_and(|log| log.contains("sleep")), "{broken}");
            let failed = status("broken");
            assert_eq!((failed.state, failed.pid), (ServiceState::Failed, None));

            // Long output: only its last KiB reaches `last_error`.
            manager.start("noisy").await.unwrap_err();
            let noisy = status("noisy").last_error.unwrap();
            let (_, kept) = noisy
                .split_once("(cut: only its last 1024 bytes follow)\n")
                .unwrap_or_else(|| panic!("{noisy}"));
            assert!(kept.len() <= 1024 && kept.ends_with('7'), "{kept}");

            let brief = manager.start("brief").await.unwrap();
            assert_eq!(brief.state, ServiceState::Running);
            tokio::time::timeout(Duration::from_secs(10), async {
                while status("brief").state == ServiceState::Running {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await
            .unwrap();
            let exited = status("brief");
            assert_eq!(exited.state, ServiceState::Failed);
            assert_eq!((exited.restarts, exited.restart_at), (0, None));

            let stopped = manager.stop("alive").await.unwrap();
            assert_eq!(stopped.state, ServiceState::Stopped);
            assert!(record::scan(&paths).unwrap().is_empty());
        });
    }

    #[tokio::test]
    async fn adopted_stop_command_is_not_launched_if_credentials_do_not_verify() {
        let root = TempDir::new("adopted-stop");
        let paths = Paths {
            home: root.path().to_path_buf(),
            data: root.path().join("data"),
            profile: Profile::Isolated,
        };
        crate::layout::ensure(&paths).unwrap();
        let mut child = {
            let _spawns = crate::test_support::spawn_guard();
            OwnChild(
                Command::new("/bin/sleep")
                    .arg("30")
                    .process_group(0)
                    .spawn()
                    .unwrap(),
            )
        };
        let pid = Pid::new(child.0.id()).unwrap();
        let handle = Handle::Adopted(Adopted {
            pid,
            identity: identity::read(pid).unwrap().unwrap(),
            other_services: vec![],
        });
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let spec = ServiceSpec {
            id: ServiceId::new("sleeper").unwrap(),
            program: PathBuf::from("/bin/sleep"),
            args: vec![],
            env: vec![],
            port: listener.local_addr().unwrap().port(),
            extra_ports: Vec::new(),
            ready: ReadyCheck::Port,
            working_dir: None,
            inherit_env: Vec::new(),
            stop: StopMethod::Command {
                program: PathBuf::from("/usr/bin/true"),
                args: vec![],
            },
            protected: false,
            ready_timeout: DEFAULT_READY_TIMEOUT,
            stop_timeout: DEFAULT_STOP_TIMEOUT,
            restart: RestartPolicy::PRODUCTION,
        };
        let owner = unix::process_owner(pid).unwrap().unwrap();
        let different = Owner {
            effective: unix::effective_uid().wrapping_add(1),
            ..owner
        };
        process::halt_with_owner(&spec, &paths, &handle, |_| Ok(Some(different)))
            .await
            .unwrap();
        let error = process::halt_with_owner(&spec, &paths, &handle, |_| {
            Err(io::ErrorKind::PermissionDenied.into())
        })
        .await
        .unwrap_err();
        assert!(error.contains("cannot verify the service before its stop command"));
        // Preparing the helper would have opened the log synchronously.
        assert!(!paths.service_log(&spec.id).exists());
        assert!(child.0.try_wait().unwrap().is_none());
    }

    #[tokio::test]
    async fn a_record_with_another_start_time_is_deleted_and_never_signalled() {
        let root = TempDir::new("manager");
        let paths = Paths {
            home: root.path().to_path_buf(),
            data: root.path().join("data"),
            profile: Profile::Isolated,
        };
        std::fs::create_dir_all(paths.records_dir()).unwrap();

        let mut child = {
            let _spawns = crate::test_support::spawn_guard();
            OwnChild(
                Command::new("sleep")
                    .arg("30")
                    .process_group(0)
                    .spawn()
                    .unwrap(),
            )
        };
        let pid = Pid::new(child.0.id()).unwrap();
        let real = identity::read(pid).unwrap().expect("the child runs");
        identity::verify(pid, &real).unwrap();

        let forged = ProcessIdentity {
            start_time: real.start_time.wrapping_add(1),
            ..real
        };
        assert!(matches!(
            identity::verify(pid, &forged),
            Err(Error::IdentityMismatch { .. })
        ));

        // Registered with the same id and port, so only the identity can
        // decide.
        let id = ServiceId::new("sleeper").unwrap();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        record::write(
            &paths,
            &ServiceRecord {
                schema: RECORD_SCHEMA,
                service: id.clone(),
                port,
                pid: pid.get(),
                identity: Some(forged),
            },
        )
        .unwrap();
        let spec = ServiceSpec {
            id: id.clone(),
            program: PathBuf::from("/bin/sleep"),
            args: Vec::new(),
            env: Vec::new(),
            port,
            extra_ports: Vec::new(),
            ready: ReadyCheck::Port,
            working_dir: None,
            inherit_env: Vec::new(),
            stop: StopMethod::Signal(StopSignal::Term),
            protected: false,
            ready_timeout: DEFAULT_READY_TIMEOUT,
            stop_timeout: DEFAULT_STOP_TIMEOUT,
            restart: RestartPolicy::PRODUCTION,
        };
        let manager = Manager::new(paths.clone(), vec![spec]).unwrap();

        let outcomes = manager.adopt().await.unwrap();

        assert!(
            matches!(
                outcomes.as_slice(),
                [RecordOutcome::Discarded { file, reason }]
                    if *file == paths.record_file(&id)
                        && reason.contains("it started at a different time")
            ),
            "{outcomes:?}"
        );
        assert!(!paths.record_file(&id).exists());
        let status = manager.status();
        assert_eq!(status[0].state, ServiceState::Stopped);
        assert_eq!(status[0].pid, None);
        assert!(
            child.0.try_wait().unwrap().is_none(),
            "the test's child must not have been signalled"
        );
    }
}
