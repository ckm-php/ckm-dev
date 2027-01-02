//! Starts, stops and watches services: ports are never changed, protected services never killed,
//! one operation per service at a time. Crashed services restart (D39).

use std::collections::{BTreeSet, HashMap};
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
use crate::service::identity::{self, IdentityCheck, ProcessIdentity};
use crate::service::process::{self, Exit, Handle, LaunchFailure, Readiness, Spawned};
use crate::service::record::{self, RECORD_SCHEMA, ScannedRecord, ServiceRecord};
use crate::service::restart;
use crate::service::spec::{ReadyCheck, ServiceId, ServiceSpec};
use crate::service::state::ServiceState;
use crate::service::supervise::{self, Decision};
use crate::site::startup;

/// How often readiness is tried while a service starts.
pub const READY_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// How long to wait for exit after a force-kill.
pub const KILL_WAIT: Duration = Duration::from_secs(5);

/// How often adopted processes are checked for exit.
pub const ADOPTED_CHECK_INTERVAL: Duration = Duration::from_secs(2);

/// Must be well within a client's wait for the start.
#[cfg(unix)]
const ORPHAN_STOP_WAIT: Duration = Duration::from_secs(3);

/// What [`Manager::adopt`] did with one record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordOutcome {
    /// Matched its record and counts as running.
    Adopted(ServiceId),
    /// The file was deleted; only an orphaned start-up command is ever signalled.
    Discarded { file: PathBuf, reason: String },
    /// The file was kept and the service cannot start.
    Preserved { file: PathBuf, reason: String },
}

#[cfg(all(test, windows))]
mod windows_tests {
    use std::ffi::OsString;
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

    /// Its libtest name, so the test binary can run it as a service.
    const END_JOB_HELPER: &str = "service::manager::windows_tests::end_job_helper";
    const END_JOB_ROLE: &str = "CK_TEST_END_JOB_ROLE";
    const END_JOB_PORT: &str = "CK_TEST_END_JOB_PORT";

    fn helper_args() -> Vec<OsString> {
        [END_JOB_HELPER, "--exact", "--ignored", "--nocapture"]
            .into_iter()
            .map(OsString::from)
            .collect()
    }

    /// The service of the test below: as `parent` it runs itself again as `child`, which holds
    /// the port. Without the variables it does nothing.
    #[test]
    #[ignore = "only the service of ending_the_job_ends_the_service_and_its_child"]
    fn end_job_helper() {
        let Some(port) = std::env::var_os(END_JOB_PORT) else {
            return;
        };
        match std::env::var(END_JOB_ROLE).as_deref() {
            Ok("parent") => {
                let _ = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(helper_args())
                    .env(END_JOB_ROLE, "child")
                    .status();
            }
            Ok("child") => {
                let port: u16 = port.to_str().unwrap().parse().unwrap();
                let _listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).unwrap();
                std::thread::sleep(Duration::from_secs(120));
            }
            _ => {}
        }
    }

    #[tokio::test]
    async fn ending_the_job_ends_the_service_and_its_child() {
        let root = TempDir::new("end-job");
        let paths = Paths {
            home: root.path().to_path_buf(),
            data: root.path().join("data"),
            profile: Profile::Isolated,
        };
        crate::layout::ensure(&paths).unwrap();
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let spec = ServiceSpec {
            id: ServiceId::new("cgi").unwrap(),
            program: std::env::current_exe().unwrap(),
            args: helper_args(),
            env: vec![
                (END_JOB_ROLE.into(), "parent".into()),
                (END_JOB_PORT.into(), port.to_string().into()),
            ],
            port,
            extra_ports: Vec::new(),
            ready: ReadyCheck::Port,
            working_dir: None,
            inherit_env: Vec::new(),
            stop: StopMethod::EndJob,
            protected: false,
            ready_timeout: DEFAULT_READY_TIMEOUT,
            stop_timeout: DEFAULT_STOP_TIMEOUT,
            restart: RestartPolicy {
                min_uptime: Duration::ZERO,
                ..RestartPolicy::PRODUCTION
            },
        };
        // Wanted running, so only the stop itself keeps its non-zero exit from counting as a crash.
        desired::add(&paths, &spec.id).unwrap();
        let manager = Manager::new(paths, vec![spec]).unwrap();
        let started = manager.start("cgi").await.unwrap();
        assert_eq!(started.state, ServiceState::Running);

        let stopped = manager.stop("cgi").await.unwrap();
        assert_eq!(
            (stopped.state, stopped.pid, stopped.last_error),
            (ServiceState::Stopped, None, None)
        );
        // Only the child held the port, so a free port means the whole Job ended.
        tokio::time::timeout(KILL_WAIT, async {
            while TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_err() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap();
        let after = manager.status();
        assert_eq!(
            (after[0].restarts, after[0].restart_at.as_deref()),
            (0, None)
        );
    }
}

/// Owns every service.
#[derive(Debug)]
pub struct Manager {
    paths: Arc<Paths>,
    /// `stop_all` walks it backwards.
    services: Vec<Arc<Service>>,
    supervision: Arc<Supervision>,
}

impl Drop for Manager {
    /// A waiting restart must not outlive the manager.
    fn drop(&mut self) {
        self.supervision.enabled.store(false, Ordering::SeqCst);
    }
}

impl Manager {
    /// Registers validated specs with unique ids.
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

    /// Where restart-on-crash lines go; the first call wins.
    pub fn set_log(&self, log: fn(&str)) {
        let _ = self.supervision.log.set(log);
    }

    /// After a failed shutdown.
    pub fn resume_restarts(&self) {
        self.supervision.enabled.store(true, Ordering::SeqCst);
    }

    /// Reads the records once at start and adopts matching, unclaimed processes; on Windows only
    /// protected services, through their named Jobs. Unverifiable claims block their services;
    /// stale ones are deleted. Only orphaned start-up commands (Unix) are signalled.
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
        let outcomes = {
            let (scanned, mut outcomes) = self.stop_orphaned_commands(scanned).await;
            outcomes.extend(self.adopt_records(&scanned, identity::verify));
            outcomes
        };
        #[cfg(windows)]
        let outcomes = self.adopt_records(&scanned);
        self.watch_adopted();
        Ok(outcomes)
    }

    /// Sends `SIGTERM` to start-up commands that cannot be adopted (site or command gone, port
    /// changed) after the usual identity checks; never kills. One that stays keeps its record.
    #[cfg(unix)]
    async fn stop_orphaned_commands(
        &self,
        scanned: Vec<ScannedRecord>,
    ) -> (Vec<ScannedRecord>, Vec<RecordOutcome>) {
        let mut claims = HashMap::<u32, usize>::new();
        for record in scanned.iter().filter_map(|entry| entry.record.as_ref()) {
            *claims.entry(record.pid).or_default() += 1;
        }
        let mut rest = Vec::new();
        let mut signalled = Vec::new();
        for entry in scanned {
            // Left to adoption's rules.
            let orphan = entry
                .record
                .as_ref()
                .filter(|record| claims.get(&record.pid) == Some(&1))
                .and_then(|record| {
                    self.orphaned_command(record)
                        .map(|command| (record.service.clone(), command))
                });
            match orphan {
                None => rest.push(entry),
                Some((service, command)) => {
                    let _ = unix::signal_group(command.pid, unix::Signal::Term);
                    signalled.push((entry.file, service, command));
                }
            }
        }

        let deadline = Instant::now() + ORPHAN_STOP_WAIT;
        let mut outcomes = Vec::new();
        for (file, id, command) in signalled {
            while !matches!(command.has_exited(), Ok(true)) && Instant::now() < deadline {
                tokio::time::sleep(READY_POLL_INTERVAL).await;
            }
            if matches!(command.has_exited(), Ok(true)) {
                let reason = format!(
                    "stopped the start-up command it recorded (process {}), which could not be \
                     adopted",
                    command.pid
                );
                outcomes.push(discard(file, reason));
                continue;
            }
            let reason = format!(
                "its start-up command (process {}) did not stop when asked; it is not killed",
                command.pid
            );
            if let Some(service) = self.services.iter().find(|service| service.spec.id == id) {
                service.lock().block(ServiceState::Failed, reason.clone());
            }
            outcomes.push(RecordOutcome::Preserved { file, reason });
        }
        (rest, outcomes)
    }

    /// The start-up command a record names, if it cannot be adopted but passes the stop checks.
    #[cfg(unix)]
    fn orphaned_command(&self, record: &ServiceRecord) -> Option<Adopted> {
        let adoptable = self
            .services
            .iter()
            .any(|service| service.spec.id == record.service && service.spec.port == record.port);
        if adoptable || !startup::is_service(&record.service) {
            return None;
        }
        let command = Adopted {
            pid: Pid::new(record.pid).ok()?,
            identity: record.identity.clone()?,
            other_services: Vec::new(),
        };
        matches!(command.check_before_action(unix::process_owner), Ok(true)).then_some(command)
    }

    #[cfg(unix)]
    fn adopt_records(
        &self,
        scanned: &[ScannedRecord],
        verify: impl Fn(Pid, &ProcessIdentity) -> Result<()>,
    ) -> Vec<RecordOutcome> {
        let classified = scanned
            .iter()
            .map(|entry| self.classify_record(entry, &verify))
            .collect();
        settle(scanned, classified)
    }

    #[cfg(windows)]
    fn adopt_records(&self, scanned: &[ScannedRecord]) -> Vec<RecordOutcome> {
        let classified = scanned
            .iter()
            .map(|entry| self.classify_record(entry))
            .collect();
        settle(scanned, classified)
    }

    /// Never waits for an operation.
    pub fn status(&self) -> Vec<ServiceStatus> {
        self.services
            .iter()
            .map(|service| service.lock().status.clone())
            .collect()
    }

    /// Starts `service`; clears the restart count and any waiting restart.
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

    /// A service waiting to restart becomes `stopped`.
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

    /// Stops all for shutdown, continuing past failures; turns restarts off.
    pub async fn stop_all(&self) -> Result<()> {
        self.supervision.enabled.store(false, Ordering::SeqCst);
        let mut first_error = None;
        for service in self.services.iter().rev() {
            // Wait instead of failing with `busy`.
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

    fn classify_record(
        &self,
        entry: &ScannedRecord,
        #[cfg(unix)] verify: impl Fn(Pid, &ProcessIdentity) -> Result<()>,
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
        // Port 0 matches only a record without a port.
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
        self.claim(
            service,
            record.pid,
            identity,
            #[cfg(unix)]
            verify,
        )
    }

    #[cfg(unix)]
    fn claim<'a>(
        &self,
        service: &'a Arc<Service>,
        pid: u32,
        identity: &ProcessIdentity,
        verify: impl Fn(Pid, &ProcessIdentity) -> Result<()>,
    ) -> std::result::Result<AdoptionClaim<'a>, String> {
        let pid = Pid::new(pid).map_err(|error| error.to_string())?;
        let adopted = Adopted {
            pid,
            identity: identity.clone(),
            other_services: self.others(service),
        };
        let verify_identity = || verify(pid, identity).map_err(AdmissionFailure::identity);
        let identity = verify_identity();
        let guards = adopted.check_guards();
        if let Err(AdmissionFailure::Refused(error)) = guards {
            return Err(error.to_string());
        }
        // A proven exit or mismatch stays stale even if the group lookup fails; otherwise recheck
        // identity after it.
        let admission = identity
            .and(guards)
            .and_then(|()| verify_identity())
            .map(|()| adopted);
        Ok(AdoptionClaim {
            service,
            pid: pid.get(),
            admission,
        })
    }

    /// Only a protected service, in the Job named for it, as our user, from its recorded creation
    /// time. The pinned handles keep the pid and the Job's name while it stays adopted.
    #[cfg(windows)]
    fn claim<'a>(
        &self,
        service: &'a Arc<Service>,
        pid: u32,
        identity: &ProcessIdentity,
    ) -> std::result::Result<AdoptionClaim<'a>, String> {
        if !service.spec.protected {
            return Err(
                "an unprotected service's Job ends it with its supervisor on Windows".to_owned(),
            );
        }
        let pinned = match process::job_name(&self.paths, &service.spec.id)
            .and_then(|job| identity::Pinned::open(pid, &job, identity))
        {
            Ok(Ok(pinned)) => pinned,
            Ok(Err(reason)) => {
                return Ok(AdoptionClaim {
                    service,
                    pid,
                    admission: Err(AdmissionFailure::Refused(Error::IdentityMismatch {
                        pid,
                        reason: reason.to_owned(),
                    })),
                });
            }
            Err(error) => {
                return Ok(AdoptionClaim {
                    service,
                    pid,
                    admission: Err(AdmissionFailure::Unverifiable(error)),
                });
            }
        };
        let adopted = Adopted {
            pinned: Arc::new(pinned),
            identity: identity.clone(),
            other_services: self.others(service),
        };
        let identity = adopted.verify().map_err(AdmissionFailure::identity);
        let guards = adopted.check_guards();
        if let Err(AdmissionFailure::Refused(error)) = guards {
            return Err(error.to_string());
        }
        // The open handle pins the pid, so no recheck is needed after the guards.
        let admission = identity.and(guards).map(|()| adopted);
        Ok(AdoptionClaim {
            service,
            pid,
            admission,
        })
    }

    fn others(&self, service: &Arc<Service>) -> Vec<Weak<Service>> {
        self.services
            .iter()
            .filter(|other| !Arc::ptr_eq(other, service))
            .map(Arc::downgrade)
            .collect()
    }

    /// Holds services weakly, so it ends with the manager.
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

struct AdoptionClaim<'a> {
    service: &'a Service,
    pid: u32,
    admission: std::result::Result<Adopted, AdmissionFailure>,
}

#[derive(Default)]
struct PidClaims {
    admissible: usize,
    unverifiable: Option<String>,
}

/// Considers every same-pid claim before deleting or installing any record.
fn settle(
    scanned: &[ScannedRecord],
    classified: Vec<std::result::Result<AdoptionClaim<'_>, String>>,
) -> Vec<RecordOutcome> {
    let mut pids = HashMap::<u32, PidClaims>::new();
    for claim in classified.iter().flatten() {
        let claims = pids.entry(claim.pid).or_default();
        match &claim.admission {
            Ok(_) => claims.admissible += 1,
            Err(AdmissionFailure::Unverifiable(error)) => {
                claims.unverifiable.get_or_insert_with(|| error.to_string());
            }
            Err(AdmissionFailure::Refused(_)) => {}
        }
    }
    scanned
        .iter()
        .zip(classified)
        .map(|(entry, classification)| {
            let AdoptionClaim {
                service,
                pid,
                admission,
            } = match classification {
                Ok(claim) => claim,
                Err(reason) => return discard(entry.file.clone(), reason),
            };
            let claims = &pids[&pid];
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
                    Ok(adopted) => {
                        service.lock().adopt(adopted);
                        RecordOutcome::Adopted(service.spec.id.clone())
                    }
                    Err(failure) => discard(entry.file.clone(), failure.into_error().to_string()),
                }
            }
        })
        .collect()
}

fn port_words(port: u16) -> String {
    if port == 0 {
        "no port".to_owned()
    } else {
        format!("port {port}")
    }
}

fn discard(file: PathBuf, reason: String) -> RecordOutcome {
    let reason = match record::delete(&file) {
        Ok(()) => reason,
        Err(error) => format!("{reason}; deleting it failed: {error}"),
    };
    RecordOutcome::Discarded { file, reason }
}

/// Proven refusal versus inspection error; the error variant alone cannot tell.
enum AdmissionFailure {
    Refused(Error),
    Unverifiable(Error),
}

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

#[derive(Debug, Clone)]
pub(super) struct Adopted {
    #[cfg(unix)]
    pid: Pid,
    /// Holds the process open, so its pid is never reused, and its Job, so the name lasts.
    #[cfg(windows)]
    pinned: Arc<identity::Pinned>,
    identity: ProcessIdentity,
    other_services: Vec<Weak<Service>>,
}

/// A proven mismatch counts as exit; a failed inspection stays an error.
fn exited(check: IdentityCheck) -> Result<bool> {
    match check {
        IdentityCheck::Same => Ok(false),
        IdentityCheck::Gone(_) => Ok(true),
        IdentityCheck::Unverifiable(error) => Err(error),
    }
}

#[cfg(unix)]
impl Adopted {
    pub(super) fn pid(&self) -> Pid {
        self.pid
    }

    fn pid_number(&self) -> u32 {
        self.pid.get()
    }

    pub(super) fn has_exited(&self) -> Result<bool> {
        self.has_exited_with(unix::process_owner)
    }

    fn has_exited_with(
        &self,
        read_owner: impl FnOnce(Pid) -> io::Result<Option<Owner>>,
    ) -> Result<bool> {
        exited(identity::check_with_owner(
            self.pid,
            &self.identity,
            read_owner,
        ))
    }

    pub(super) fn check_before_action(
        &self,
        read_owner: impl Fn(Pid) -> io::Result<Option<Owner>>,
    ) -> Result<bool> {
        if self.has_exited_with(&read_owner)? {
            return Ok(false);
        }
        self.check_guards().map_err(AdmissionFailure::into_error)?;
        // Catch an exit or reuse during the lookups.
        self.has_exited_with(read_owner).map(|exited| !exited)
    }

    fn check_group(&self) -> std::result::Result<(), AdmissionFailure> {
        let group = unix::process_group(self.pid).map_err(|error| {
            AdmissionFailure::Unverifiable(Error::os("look up a service process group", error))
        })?;
        let our_group = unix::own_process_group().map_err(|error| {
            AdmissionFailure::Unverifiable(Error::os("look up the supervisor process group", error))
        })?;
        if group == our_group {
            return Err(self.refuse("it is in the supervisor process group"));
        }
        if group != self.pid {
            return Err(self.refuse("it does not lead its own process group"));
        }
        Ok(())
    }
}

#[cfg(windows)]
impl Adopted {
    fn pid_number(&self) -> u32 {
        self.pinned.pid()
    }

    fn verify(&self) -> Result<()> {
        self.pinned.verify(&self.identity)
    }

    pub(super) fn has_exited(&self) -> Result<bool> {
        exited(self.pinned.check(&self.identity))
    }

    /// D20: rechecked right before its stop command is launched.
    pub(super) fn check_before_action(&self) -> Result<bool> {
        if self.has_exited()? {
            return Ok(false);
        }
        self.check_guards().map_err(AdmissionFailure::into_error)?;
        self.has_exited().map(|exited| !exited)
    }
}

impl Adopted {
    fn refuse(&self, reason: &str) -> AdmissionFailure {
        AdmissionFailure::Refused(Error::Internal(format!(
            "cannot use process {} as a service: {reason}",
            self.pid_number()
        )))
    }

    fn check_guards(&self) -> std::result::Result<(), AdmissionFailure> {
        let pid = self.pid_number();
        if pid == std::process::id() {
            return Err(self.refuse("it is the supervisor"));
        }
        #[cfg(unix)]
        self.check_group()?;
        for service in self.other_services.iter().filter_map(Weak::upgrade) {
            let inner = service.lock();
            if inner.status.pid == Some(pid)
                && inner
                    .process
                    .as_ref()
                    .is_some_and(|process| process.exited.is_none())
            {
                return Err(self.refuse("another registered service already uses its pid"));
            }
        }
        Ok(())
    }
}

#[derive(Debug)]
struct Service {
    spec: ServiceSpec,
    /// Held by the start or stop in progress.
    op: Arc<Mutex<()>>,
    /// Every transition happens under this lock, never held across `.await`.
    inner: StdMutex<Inner>,
    supervision: Arc<Supervision>,
}

#[derive(Debug)]
struct Supervision {
    enabled: AtomicBool,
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

    /// A poisoned lock still holds a consistent snapshot.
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

    /// The watcher's call when the owned child exits; a crash schedules a restart.
    fn child_exited(self: &Arc<Self>, paths: &Arc<Paths>, generation: u64, exit: &Exit) {
        // Read before the lock: it is a file.
        let wanted = !exit.success && self.supervision.enabled() && self.desired(paths);
        let mut inner = self.lock();
        if !inner.is_current(generation) {
            return;
        }
        if inner.status.state == ServiceState::Starting {
            // The start in progress ends the transition.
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
        // A clean exit is never restarted.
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

    /// An unreadable file says no.
    fn desired(&self, paths: &Paths) -> bool {
        matches!(desired::load(paths), Ok(Some(running)) if running.contains(&self.spec.id))
    }

    /// Schedules a restart or gives up; returns the log line.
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

    /// False once there is nothing left to watch.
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
    /// `Some` only while `starting`, `running` or `stopping`.
    process: Option<Process>,
    /// A process may exist but cannot be managed.
    blocked: bool,
    generations: u64,
    /// For the minimum uptime; `None` for adopted processes, never restarted.
    running_since: Option<Instant>,
    restarts: Restarts,
}

#[derive(Debug, Default)]
struct Restarts {
    history: Vec<Instant>,
    /// Moved on by every user start or stop, so a stale restart task does nothing.
    ticket: u64,
    waiting: bool,
}

#[derive(Debug)]
struct Process {
    generation: u64,
    handle: Handle,
    /// An exit during `starting`; the start ends the transition.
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

    /// A user action forgets the history and replaces a waiting restart.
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

    fn adopt(&mut self, adopted: Adopted) {
        let pid = adopted.pid_number();
        let generation = self.next_generation();
        self.install(generation, Handle::Adopted(adopted), pid);
        self.status.adopted = true;
        self.enter(ServiceState::Running);
    }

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

    /// `stopping` becomes `stopped`, anything else `failed`.
    fn process_gone(&mut self, paths: &Paths, error: String) {
        if self.status.state == ServiceState::Stopping {
            self.finish(paths, ServiceState::Stopped, None);
        } else {
            self.finish(paths, ServiceState::Failed, Some(error));
        }
    }

    fn finish(&mut self, paths: &Paths, state: ServiceState, error: Option<String>) {
        // A stale record is deleted by the next adoption.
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

fn now() -> Option<String> {
    OffsetDateTime::now_utc().format(&Rfc3339).ok()
}

fn due_in(delay: Duration) -> Option<String> {
    let delay = SignedDuration::try_from(delay).ok()?;
    OffsetDateTime::now_utc()
        .checked_add(delay)?
        .format(&Rfc3339)
        .ok()
}

/// Starts the service after its delay only if nothing replaced this restart, the user still wants
/// it and no operation is running.
async fn restart_later(service: Weak<Service>, paths: Arc<Paths>, ticket: u64, delay: Duration) {
    tokio::time::sleep(delay).await;
    let Some(service) = service.upgrade() else {
        return;
    };
    // No `.await` before the operation lock, so nothing interleaves.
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
    // A failed restart counts as an attempt; the ticket tells if a user acted meanwhile.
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

/// Operations run in their own task so a closed connection cannot leave a transition half done.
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
    // Read before the watcher can reap, so `pid` is still the child's.
    let identity = identity_of(pid);
    let link = {
        let mut inner = service.lock();
        let generation = inner.next_generation();
        let watcher = Arc::clone(&service);
        let watcher_paths = Arc::clone(&paths);
        // The exit callback waits for this lock, so the process is installed first.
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
            identity: Some(identity),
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
                // Without confirmation, keep the service blocked for this supervisor's life.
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

fn identity_of(pid: u32) -> std::result::Result<ProcessIdentity, String> {
    #[cfg(unix)]
    let pid = Pid::new(pid).map_err(|error| error.to_string())?;
    match identity::read(pid) {
        Ok(Some(identity)) => Ok(identity),
        Ok(None) => Err("it exited as soon as it started".to_owned()),
        Err(error) => Err(format!("cannot read its process identity: {error}")),
    }
}

fn exited_while_starting(spec: &ServiceSpec, paths: &Paths, description: &str) -> String {
    format!(
        "it exited while starting ({description}); see {}",
        paths.service_log(&spec.id).display()
    )
}

/// The log tail is the user's script output and may be long.
const START_LOG_TAIL_BYTES: usize = 1024;

/// Appends the log tail for port-less services and start-up commands.
fn with_log_tail(spec: &ServiceSpec, paths: &Paths, reason: String) -> String {
    let own_script = startup::is_service(&spec.id);
    if !own_script && matches!(spec.ready, ReadyCheck::Port) {
        return reason;
    }
    match restart::log_tail(paths, &spec.id) {
        Some(tail) => format!("{reason}\n{}", last_bytes(&tail, START_LOG_TAIL_BYTES)),
        None => reason,
    }
}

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

fn fail_start(service: &Service, paths: &Paths, reason: String) -> Result<ServiceStatus> {
    let reason = with_log_tail(&service.spec, paths, reason);
    service
        .lock()
        .finish(paths, ServiceState::Failed, Some(reason.clone()));
    Err(start_failed(&service.spec, reason))
}

/// Stops the child; if it cannot, it keeps its record and stays `stopping`.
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
        // A user stop replaces a waiting restart.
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
        // Still running: keep the record and refuse another start.
        Err(reason) if inner.is_current(generation) => {
            inner.status.last_error = Some(reason.clone());
            Err(Error::StopFailed {
                service: service.spec.id.to_string(),
                reason,
            })
        }
        _ => {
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
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::process::{Child, Command};

    use super::*;
    use crate::paths::Profile;
    use crate::service::spec::{
        DEFAULT_READY_TIMEOUT, DEFAULT_STOP_TIMEOUT, StopMethod, StopSignal,
    };
    use crate::service::supervise::RestartPolicy;
    use crate::test_support::TempDir;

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
                // An earlier claim for the same pid must not be deleted.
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

    #[test]
    fn a_failed_start_quotes_at_most_the_last_kib_of_its_log() {
        assert_eq!(last_bytes("short", START_LOG_TAIL_BYTES), "short");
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

    /// A clean exit later is not restarted.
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
        let mut specs = vec![
            spec("alive", "30", window),
            spec("brief", "2", window),
            spec("broken", "--ck-not-an-option", Duration::from_secs(5)),
            ServiceSpec {
                program: PathBuf::from("/bin/sh"),
                args: vec!["-c".into(), "printf '%03000d\\n' 7; exit 1".into()],
                ..spec("noisy", "", Duration::from_secs(5))
            },
        ];
        let free = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        specs.push(ServiceSpec {
            program: PathBuf::from("/bin/sh"),
            args: vec!["-c".into(), "echo tunnel refused; exit 3".into()],
            port: free,
            ready: ReadyCheck::Port,
            ..spec("site-tunnel-0badc0de", "", window)
        });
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

            manager.start("noisy").await.unwrap_err();
            let noisy = status("noisy").last_error.unwrap();
            let (_, kept) = noisy
                .split_once("(cut: only its last 1024 bytes follow)\n")
                .unwrap_or_else(|| panic!("{noisy}"));
            assert!(kept.len() <= 1024 && kept.ends_with('7'), "{kept}");

            let tunnel = manager.start("site-tunnel-0badc0de").await.unwrap_err();
            assert!(tunnel.to_string().contains("tunnel refused"), "{tunnel}");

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
        // Preparing the helper would have opened the log.
        assert!(!paths.service_log(&spec.id).exists());
        assert!(child.0.try_wait().unwrap().is_none());
    }

    #[tokio::test]
    async fn an_orphaned_startup_command_is_stopped_with_its_group() {
        let root = TempDir::new("orphan");
        let paths = Paths {
            home: root.path().to_path_buf(),
            data: root.path().join("data"),
            profile: Profile::Isolated,
        };
        std::fs::create_dir_all(paths.records_dir()).unwrap();
        let spawn = |group: i32| {
            let _spawns = crate::test_support::spawn_guard();
            OwnChild(
                Command::new("sleep")
                    .arg("30")
                    .process_group(group)
                    .spawn()
                    .unwrap(),
            )
        };
        let mut orphan = spawn(0);
        let mut member = spawn(i32::try_from(orphan.0.id()).unwrap());
        let mut stranger = spawn(0);
        let gone = ServiceId::new("site-gone-0badc0de").unwrap();
        let reused = ServiceId::new("site-reused-0badc0de").unwrap();
        for (id, child) in [(&gone, &orphan), (&reused, &stranger)] {
            let pid = Pid::new(child.0.id()).unwrap();
            let mut identity = identity::read(pid).unwrap().expect("the child runs");
            if *id == reused {
                identity.start_time = identity.start_time.wrapping_add(1);
            }
            record::write(
                &paths,
                &ServiceRecord {
                    schema: RECORD_SCHEMA,
                    service: id.clone(),
                    port: 0,
                    pid: pid.get(),
                    identity: Some(identity),
                },
            )
            .unwrap();
        }
        let manager = Manager::new(paths.clone(), Vec::new()).unwrap();

        let outcomes = manager.adopt().await.unwrap();

        assert_eq!(outcomes.len(), 2, "{outcomes:?}");
        assert!(
            outcomes.iter().any(|outcome| matches!(
                outcome,
                RecordOutcome::Discarded { file, reason }
                    if *file == paths.record_file(&gone)
                        && reason.contains("stopped the start-up command")
            )),
            "{outcomes:?}"
        );
        assert!(record::scan(&paths).unwrap().is_empty());
        for child in [&mut orphan, &mut member] {
            assert!(child.0.wait().unwrap().signal().is_some());
        }
        assert!(
            stranger.0.try_wait().unwrap().is_none(),
            "a process with another identity must not be signalled"
        );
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

        // Same id and port, so only identity decides.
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
