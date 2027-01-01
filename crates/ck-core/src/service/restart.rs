//! The engine around a change: stop the supervisor, do the change, start it
//! again and put back exactly the services that were running.
//!
//! - [`apply`] is the window's Apply & restart and `ck apply`: a restart with
//!   no change, so the stores (sites, runtime selections) are rendered.
//! - [`around`] runs a runtime change (install, select, uninstall) with the
//!   supervisor stopped, because those changes hold its instance lock.
//! - [`update_in_place`] replaces a slot's version and keeps it only when
//!   the slot's service reaches `Running` on it; otherwise the old version
//!   comes back.
//! - [`recover_pending`] resolves the updates an interrupted run left.
//! - [`keep_newest`] is the launch's rule for every single slot
//!   (`runtime::SINGLE_SLOTS`): a slot switches to its newest installed
//!   version through the same check, and older versions are removed.
//! - [`apply_settings`] saves a runtime's settings and keeps them only
//!   when its check passes; otherwise the previous store comes back.
//! - [`apply_site_rewrite`] puts a site's URL rewrite into Nginx's config:
//!   `nginx -t` first, then a running Nginx alone restarts, and the previous
//!   rules come back when it does not.
//! - [`refresh_adminer`] puts a PostgreSQL login change into Adminer's
//!   server block of the running config alone, `nginx -t` first, then a
//!   running Nginx alone restarts, and the previous bytes come back when
//!   it does not.
//!
//! Each is written against [`Session`], so tests drive it with an in-memory
//! supervisor instead of processes. [`Live`] is the real session over the
//! same IPC the CLI and the window use.
//!
//! Only services that were `Running` are remembered, and a `Failed` one
//! whose restart on crash waits (D39), because it is meant to be up. A
//! service that was `Starting` never reached a steady state and another
//! `Failed` or `Stopped` one was not meant to be up, so neither is started
//! behind the user's back. A check never passes on a service that crashed
//! and was restarted meanwhile (`restarts` above 0): restart on crash must
//! not mask a change that breaks it.
//!
//! A preflight reads every store the new supervisor will read *before*
//! anything stops, so a broken store is refused while every service still
//! runs; with [`Live::with_ca_check`] that includes the CA the start would
//! refuse. A stop that fails while the supervisor still answers puts back
//! what went down; one that outlived the client's wait is waited for
//! (bounded, never killed), then a new supervisor brings the services back.
//! Any failure after the stop began carries the remembered list
//! ([`Error::RestartInterrupted`]), and services still down after that are
//! named in its source, so the caller can say exactly what to retry.

use std::fs;
use std::future::Future;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

use crate::error::{Error, ErrorCode, Result};
use crate::install::InstalledRuntime;
use crate::ipc::protocol::ServiceStatus;
use crate::paths::Paths;
use crate::php_settings::{self, PhpCheckTarget, PhpSettings};
use crate::runtime::{self, PendingUpdate, RuntimeService};
use crate::service::adapters;
use crate::service::desired;
use crate::service::process::INHERITED_VARS;
use crate::service::spec::ServiceId;
use crate::service::state::ServiceState;
use crate::service_settings::{self, ServiceSettings};
use crate::site::{self, Rewrite, Site, startup};
use crate::supervisor::lock::InstanceLock;
use crate::supervisor::registry::{self, CaValidator};
use crate::{branding, client, client::Client, config, install, layout, logs};

/// What a restart did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestartReport {
    /// Whether a supervisor was running before the restart.
    pub supervisor_was_running: bool,
    /// The services that were running, in status order, each started again.
    /// One the new supervisor no longer registers (its runtime was
    /// uninstalled) is left out.
    pub restarted: Vec<String>,
    /// The services that were running and did not come back.
    pub failed: Vec<ServiceFailure>,
    /// The new supervisor's status after the restart.
    pub services: Vec<ServiceStatus>,
}

impl RestartReport {
    /// The error for the services that did not come back, or `None` when
    /// every one did. Its code is `start_failed`.
    pub fn problem(&self) -> Option<Error> {
        if self.failed.is_empty() {
            return None;
        }
        Some(Error::StartFailed {
            service: self
                .failed
                .iter()
                .map(|failure| failure.service.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            reason: format!(
                "did not come back after the restart ({})",
                self.failed
                    .iter()
                    .map(|failure| format!("{}: {}", failure.service, failure.reason))
                    .collect::<Vec<_>>()
                    .join("; ")
            ),
        })
    }
}

/// One service that was running before the restart and is not running after
/// it, with the reason its start gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceFailure {
    pub service: String,
    pub reason: String,
}

/// What [`around`], [`update_in_place`] and [`recover_pending`] return once
/// the supervisor was stopped: the change's own result, and what happened to
/// the engine after it. An `Err` from those functions instead means the
/// change never ran (a status error, a refused preflight, or a stop that
/// failed; [`restore`] then put back what it could, through a new
/// supervisor when the old one was still shutting down, and the error
/// names what stayed down).
#[derive(Debug)]
pub struct Around<T> {
    /// The change's result.
    pub work: Result<T>,
    /// The engine after the change. `Ok(None)` when no supervisor ran before
    /// and none was asked for: it stays stopped.
    pub restart: Result<Option<RestartReport>>,
}

/// The updates [`recover_pending`] resolved.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Recovered {
    /// Kept: the slot's service ran `next`, so `previous` was removed.
    pub finished: Vec<PendingUpdate>,
    /// Undone: `previous` is selected again.
    pub rolled_back: Vec<PendingUpdate>,
}

/// `error`, with the engine's own trouble after it appended when there was
/// any, for a caller that reports one message.
pub fn with_restart_problem(error: Error, restart: &Result<Option<RestartReport>>) -> Error {
    let problem = match restart {
        Ok(Some(report)) => report.problem().map(|problem| problem.to_string()),
        Ok(None) => None,
        Err(restart) => Some(restart.to_string()),
    };
    match problem {
        None => error,
        Some(problem) => Error::Internal(format!("{error}; then the engine: {problem}")),
    }
}

/// The supervisor operations a restart needs. [`Live`] is the real one;
/// tests use an in-memory fake.
pub trait Session {
    /// The running supervisor's services, or `None` when none is running.
    /// This never starts one.
    fn status(&mut self) -> impl Future<Output = Result<Option<Vec<ServiceStatus>>>> + Send;

    /// Reads the stores a supervisor start reads, writing nothing; an error
    /// refuses the restart before anything stops.
    fn preflight(&mut self) -> impl Future<Output = Result<()>> + Send;

    /// Stops every service and the supervisor; `Ok(false)` when none ran.
    fn stop_supervisor(&mut self) -> impl Future<Output = Result<bool>> + Send;

    /// Waits, bounded, for a supervisor that is still shutting down (its
    /// stop outlived [`Session::stop_supervisor`]'s wait) to exit. `true`
    /// once none runs; never stops or kills anything itself.
    fn wait_until_stopped(&mut self) -> impl Future<Output = bool> + Send;

    /// Starts a supervisor. It reads the service registry and the stores
    /// itself, which is the point of the restart.
    fn start_supervisor(&mut self) -> impl Future<Output = Result<()>> + Send;

    /// Starts one registered service and returns its state once the start
    /// finished (`Running` when it became ready).
    fn start_service(
        &mut self,
        service: &str,
    ) -> impl Future<Output = Result<ServiceStatus>> + Send;

    /// Stops one registered service and returns its state after the stop.
    fn stop_service(&mut self, service: &str)
    -> impl Future<Output = Result<ServiceStatus>> + Send;
}

/// Reads the running set, checks the stores, stops the supervisor, starts
/// it again, then starts each remembered service and reports the new
/// status: [`around`] with no change and a forced start.
///
/// A supervisor that was not running is started (that is what "apply"
/// means), with nothing to put back. A service that fails to come back is
/// reported in [`RestartReport::failed`] and the other services still
/// start. A store the new supervisor would refuse is an error before
/// anything stops. A failure to stop or start the supervisor itself is an
/// [`Error::RestartInterrupted`] naming what was running; when the stop
/// failed, the services it took down are started again first ([`restore`]:
/// on the old supervisor when it still runs, or on a new one once a
/// shutdown that outlived its wait finished), and any still down are named.
pub async fn apply<S: Session + ?Sized>(session: &mut S) -> Result<RestartReport> {
    around(session, true, || Ok(()))
        .await?
        .restart?
        .ok_or_else(|| {
            Error::Internal("the restart finished without starting the supervisor".to_owned())
        })
}

/// Runs `work` with the supervisor stopped, then puts the engine back.
///
/// 1. Remembers the `Running` services.
/// 2. When a supervisor will be started afterwards (one runs now, or
///    `force_start`), checks the stores first; a refusal stops nothing.
/// 3. Stops the supervisor, then runs `work`.
/// 4. Starts the supervisor again when one ran before or `force_start`
///    asks for it, and starts each remembered service; otherwise it stays
///    stopped.
///
/// A failed `work` still gets step 4: [`Around::work`] carries its error
/// and [`Around::restart`] the engine's state.
pub async fn around<S, T, F>(session: &mut S, force_start: bool, work: F) -> Result<Around<T>>
where
    S: Session + ?Sized,
    F: FnOnce() -> Result<T>,
{
    let running = remember(session).await?;
    let start_after = force_start || running.is_some();
    let running = running.unwrap_or_default();
    if start_after {
        session.preflight().await?;
    }
    let stopped = stop(session, &running).await?;
    let work = work();
    let restart = leave(session, running, start_after || stopped, stopped).await;
    Ok(Around { work, restart })
}

/// Restarts one service: stop, then start (`ck restart <service>`, the
/// runtime dialog's Restart). The supervisor records the stop as the
/// user's, so a start that then fails would drop the service from the ones
/// to bring back at the next launch; in that case only this service's
/// entry is put back as it was ([`desired::put_back`]), so a change
/// another client made meanwhile is kept. A restart that runs keeps the
/// supervisor's record.
pub async fn restart_service<S>(
    session: &mut S,
    paths: &Paths,
    service: &str,
) -> Result<ServiceStatus>
where
    S: Session + ?Sized,
{
    // Read now, judged only if the restart fails: an unreadable list never
    // stops a restart that runs.
    let before = desired::load(paths);
    let outcome = match session.stop_service(service).await {
        Ok(_) => session.start_service(service).await,
        Err(error) => Err(error),
    };
    if matches!(&outcome, Ok(status) if status.state == ServiceState::Running) {
        return outcome;
    }
    // An id the supervisor cannot know has no entry; the outcome already
    // says why.
    let Ok(id) = ServiceId::new(service) else {
        return outcome;
    };
    let put_back = before.and_then(|before| desired::put_back(paths, &id, before.as_deref()));
    match put_back {
        Ok(()) => outcome,
        Err(error) => {
            let problem = format!(
                "the services to bring back at the next launch could not be put back: {error}"
            );
            Err(Error::Internal(match outcome {
                Ok(_) => problem,
                Err(work) => format!("{work}; {problem}"),
            }))
        }
    }
}

/// Takes a removed site's start-up command `id` out of the engine. A
/// running supervisor still registers it until its next start, and restart
/// on crash would keep it going, so it is stopped there; the supervisor
/// then drops it from the services to bring back. With no engine, or a
/// supervisor that no longer knows it, only that list's entry goes, so a
/// later site of the same slug does not start it at launch. This never
/// starts a supervisor. An error is the reason the command may still run
/// until Stop all. A stop refused as busy (its start or another stop is
/// still running) is tried again for up to [`BUSY_WAIT`].
pub async fn stop_removed<S>(session: &mut S, paths: &Paths, id: &ServiceId) -> Result<()>
where
    S: Session + ?Sized,
{
    stop_removed_within(session, paths, id, BUSY_WAIT, BUSY_POLL).await
}

/// How long [`stop_removed`] tries again a stop refused as busy.
const BUSY_WAIT: Duration = Duration::from_secs(5);

/// How long it waits between those tries.
const BUSY_POLL: Duration = Duration::from_millis(250);

async fn stop_removed_within<S>(
    session: &mut S,
    paths: &Paths,
    id: &ServiceId,
    wait: Duration,
    poll: Duration,
) -> Result<()>
where
    S: Session + ?Sized,
{
    let stopped = match session.status().await {
        Ok(None) => Ok(()),
        Ok(Some(_)) => match stop_unless_busy(session, id, wait, poll).await {
            // The supervisor records the stop itself; the entry is still
            // taken out here, so a failed write there cannot bring it back.
            Ok(_) => Ok(()),
            Err(error)
                if matches!(
                    error.code(),
                    ErrorCode::UnknownService | ErrorCode::SupervisorUnavailable
                ) =>
            {
                Ok(())
            }
            Err(error) => Err(error),
        },
        Err(error) => Err(error),
    };
    // Unlisted, as it was before the site had a command. A missing file
    // stays missing: a first run is not "the user stopped everything".
    let forgotten = desired::put_back(paths, id, Some(&[]));
    match (stopped, forgotten) {
        (Ok(()), forgotten) => forgotten,
        (Err(error), Ok(())) => Err(error),
        (Err(error), Err(problem)) => Err(Error::Internal(format!(
            "{error}; the services to bring back at the next launch could not be updated: \
             {problem}"
        ))),
    }
}

/// Stops `id`, trying again every `poll` while the supervisor answers busy,
/// until `wait` has passed; then the busy error is the answer.
async fn stop_unless_busy<S>(
    session: &mut S,
    id: &ServiceId,
    wait: Duration,
    poll: Duration,
) -> Result<ServiceStatus>
where
    S: Session + ?Sized,
{
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        match session.stop_service(id.as_str()).await {
            Err(error)
                if error.code() == ErrorCode::Busy && tokio::time::Instant::now() < deadline =>
            {
                tokio::time::sleep(poll).await;
            }
            reply => return reply,
        }
    }
}

/// Updates `name` to `version` in place, keeping the new version only when
/// the slot's service reaches `Running` on it.
///
/// 1. Remembers the `Running` services, checks the stores, stops the
///    supervisor.
/// 2. [`RuntimeService::begin_update`] installs and selects `version`,
///    recording the pending update. `Ok(None)` (already current) and a
///    refusal just put the engine back.
/// 3. Starts the supervisor and the slot's service (`nginx`, `mysql` or
///    `php-<line>`); reaching `Running` through its readiness probe is the
///    check. A service that was not running before is stopped again.
/// 4. Passed: [`runtime::finish`] removes the old version, and the
///    remembered services come back.
/// 5. Failed: stops the supervisor, [`runtime::rollback`] selects the old
///    version again and removes the new one when this update installed it
///    (a version already on disk, as [`keep_newest`] switches to, stays),
///    and the engine is put back.
///    [`Around::work`] is an error saying the old version was kept and why;
///    a port another program holds is named as such.
///
/// A supervisor that was not running before is stopped again at the end.
/// `work` is `Ok(Some(update))` for a kept update, `Ok(None)` when
/// `version` was already selected.
///
/// The services to bring back at the next launch
/// (`state/desired-services.json`): the entries of the services this
/// update stopped and started (the running ones and the slot's) are put
/// back as they were at the end ([`put_back_desired`]), because the check's
/// start and stop are not the user's; any other entry is left as it is.
pub async fn update_in_place<S, F>(
    session: &mut S,
    paths: &Paths,
    service: &RuntimeService<'_>,
    name: &str,
    version: &str,
    clock: F,
) -> Result<Around<Option<PendingUpdate>>>
where
    S: Session + ?Sized,
    F: Fn() -> SystemTime,
{
    in_place(session, paths, name, version, || {
        service.begin_update(name, version, clock)
    })
    .await
}

/// [`update_in_place`] around any first half: `begin` installs or just
/// selects the new version (`begin_update` or `runtime::begin_switch`).
async fn in_place<S, B>(
    session: &mut S,
    paths: &Paths,
    name: &str,
    version: &str,
    begin: B,
) -> Result<Around<Option<PendingUpdate>>>
where
    S: Session + ?Sized,
    B: FnOnce() -> Result<Option<PendingUpdate>>,
{
    let desired_before = desired::load(paths).ok();
    let mut touched = Vec::new();
    let outcome = replace(session, paths, begin, &mut touched).await;
    let restored = put_back_desired(paths, desired_before.as_ref(), &touched);
    match (outcome, restored) {
        (Ok(mut outcome), Err(error)) => {
            let problem = format!(
                "the services to bring back at the next launch could not be put back: {error}"
            );
            outcome.work = match outcome.work {
                Ok(_) => Err(Error::Internal(format!(
                    "{name} {version} runs, but {problem}"
                ))),
                Err(work) => Err(Error::Internal(format!("{work}; {problem}"))),
            };
            Ok(outcome)
        }
        (outcome, _) => outcome,
    }
}

/// [`in_place`] without the desired-services put-back; `touched` gets the
/// services it may start or stop.
async fn replace<S, B>(
    session: &mut S,
    paths: &Paths,
    begin: B,
    touched: &mut Vec<String>,
) -> Result<Around<Option<PendingUpdate>>>
where
    S: Session + ?Sized,
    B: FnOnce() -> Result<Option<PendingUpdate>>,
{
    let running = remember(session).await?;
    let had_supervisor = running.is_some();
    let running = running.unwrap_or_default();
    touched.clone_from(&running);
    session.preflight().await?;
    let stopped = stop(session, &running).await?;
    let was_running = had_supervisor || stopped;

    let update = match begin() {
        Ok(Some(update)) => {
            // An id that does not parse fails the check before any start.
            if let Ok(id) = update.service_id() {
                touched.push(id.to_string());
            }
            update
        }
        Ok(None) => {
            let restart = leave(session, running, was_running, stopped).await;
            return Ok(Around {
                work: Ok(None),
                restart,
            });
        }
        Err(error) => {
            let restart = leave(session, running, was_running, stopped).await;
            return Ok(Around {
                work: Err(error),
                restart,
            });
        }
    };

    if let Err(reason) = check(session, &update, &running).await {
        return Ok(undo(
            session,
            paths,
            update,
            &reason,
            running,
            was_running,
            stopped,
        )
        .await);
    }
    let work = match runtime::finish(paths, &update) {
        Ok(()) => Ok(Some(update)),
        Err(error) => Err(Error::Internal(format!(
            "{name} {} runs, but {name} {} could not be removed: {error}",
            update.next,
            update.previous,
            name = update.name
        ))),
    };
    let restart = if was_running {
        bring_back(session, running, stopped).await.map(Some)
    } else {
        // The check started a supervisor that was not running before.
        session
            .stop_supervisor()
            .await
            .map(|_| None)
            .map_err(|error| interrupted(Vec::new(), error))
    };
    Ok(Around { work, restart })
}

/// Resolves the updates an interrupted run left (`state/<slot>.pending`),
/// for the app's start.
///
/// An update whose slot service is `Running` with `next` selected passed
/// its check: [`runtime::finish`] keeps it, with nothing stopped. So is
/// one that can only go forward ([`PendingUpdate::only_next_remains`]:
/// `previous` is gone, `next` installed and selected), whatever runs.
/// Every other one is rolled back, all of them inside one [`around`] (the
/// supervisor stops once and comes back with the services that were
/// running). With no pending update nothing is touched. A finish or
/// rollback that fails, or a marker whose state cannot be read, leaves its
/// marker for the next start; the first such error is [`Around::work`]'s,
/// and the other markers are still resolved. An `Err` (a refused preflight
/// or a failed stop) comes after the finishes but before any rollback.
pub async fn recover_pending<S: Session + ?Sized>(
    session: &mut S,
    paths: &Paths,
) -> Result<Around<Recovered>> {
    let pending = runtime::pending(paths)?;
    if pending.is_empty() {
        return Ok(Around {
            work: Ok(Recovered::default()),
            restart: Ok(None),
        });
    }
    let services = session.status().await?.unwrap_or_default();
    let mut recovered = Recovered::default();
    let mut first_error = None;
    let mut to_roll_back = Vec::new();
    for update in pending {
        let keep = update.service_id().and_then(|id| {
            let runs = services
                .iter()
                .any(|status| status.id == id && status.state == ServiceState::Running);
            Ok((runs && update.next_selected(paths)?) || update.only_next_remains(paths)?)
        });
        match keep {
            Ok(true) => match runtime::finish(paths, &update) {
                Ok(()) => recovered.finished.push(update),
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            },
            Ok(false) => to_roll_back.push(update),
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
    }
    let restart = if to_roll_back.is_empty() {
        Ok(None)
    } else {
        let outcome = around(session, false, || {
            for update in to_roll_back {
                match runtime::rollback(paths, &update) {
                    Ok(()) => recovered.rolled_back.push(update),
                    Err(error) => {
                        first_error.get_or_insert(error);
                    }
                }
            }
            Ok(())
        })
        .await?;
        outcome.restart
    };
    Ok(Around {
        work: first_error.map_or(Ok(recovered), Err),
        restart,
    })
}

/// What [`keep_newest`] did at launch.
#[derive(Debug, Default)]
pub struct Newest {
    /// The slots switched to a newer version already on disk; the older
    /// version is removed.
    pub switched: Vec<PendingUpdate>,
    /// The older versions of each slot removed afterwards.
    pub removed: Vec<crate::install::InstalledRuntime>,
    /// One error per failure: a switch that did not happen or did not
    /// pass its check (that slot keeps every version), or a status read or
    /// removal that failed.
    pub problems: Vec<Error>,
}

/// The launch's rule for every single slot (`runtime::SINGLE_SLOTS`): each
/// keeps its newest installed version, through the same check the Update
/// action runs.
///
/// 1. Reads which services are up (starting, running or stopping); a slot
///    whose service is up is left whole, for the Update action.
/// 2. For each other slot with a newer installed version its update rule
///    allows ([`runtime::switch_targets`]), switches to it with
///    [`runtime::begin_switch`] (no catalog, no network) inside
///    [`update_in_place`]'s check: the service must reach `Running` on it.
///    Passed: the old version is removed. Failed: the old selection comes
///    back and both versions stay on disk.
/// 3. Removes the versions older than each slot's selection
///    ([`runtime::prune_extras`]), which never removes a newer one.
///
/// Every failure is one entry in [`Newest::problems`] and the other slots
/// still run. Nothing at all happens on Windows (D26), and a first launch
/// with nothing installed only reads the status.
pub async fn keep_newest<S: Session + ?Sized>(session: &mut S, paths: &Paths) -> Newest {
    let mut newest = Newest::default();
    let mut active = match active_services(session).await {
        Ok(active) => active,
        Err(error) => {
            newest.problems.push(error);
            return newest;
        }
    };
    let targets = match runtime::switch_targets(paths, &active) {
        Ok(targets) => targets,
        Err(error) => {
            newest.problems.push(error);
            return newest;
        }
    };
    for target in &targets {
        let (name, version) = (target.name.as_str(), target.version.as_str());
        let switched = in_place(session, paths, name, version, || {
            runtime::begin_switch(paths, name, version)
        })
        .await;
        match switched {
            Ok(Around { work, restart }) => match work {
                Ok(update) => {
                    newest.switched.extend(update);
                    let problem = match restart {
                        Ok(Some(report)) => report.problem(),
                        Ok(None) => None,
                        Err(error) => Some(error),
                    };
                    newest.problems.extend(problem.map(|problem| {
                        Error::Internal(format!(
                            "{name} {version} is in use, but the engine did not fully come \
                             back: {problem}"
                        ))
                    }));
                }
                Err(error) => newest.problems.push(with_restart_problem(error, &restart)),
            },
            Err(error) => newest.problems.push(error),
        }
    }
    if !targets.is_empty() {
        // The switches stopped and started the engine.
        active = match active_services(session).await {
            Ok(active) => active,
            Err(error) => {
                newest.problems.push(error);
                return newest;
            }
        };
    }
    match runtime::prune_extras(paths, &active) {
        Ok(removed) => newest.removed = removed,
        Err(error) => newest.problems.push(error),
    }
    newest
}

/// The services a running engine has up (starting, running or stopping);
/// empty when none answers. Never starts one.
async fn active_services<S: Session + ?Sized>(session: &mut S) -> Result<Vec<ServiceId>> {
    Ok(session
        .status()
        .await?
        .unwrap_or_default()
        .into_iter()
        .filter(|service| !matches!(service.state, ServiceState::Stopped | ServiceState::Failed))
        .map(|service| service.id)
        .collect())
}

/// The `Running` services and those waiting to restart after a crash, or
/// `None` when no supervisor answers.
async fn remember<S: Session + ?Sized>(session: &mut S) -> Result<Option<Vec<String>>> {
    Ok(session.status().await?.map(|services| {
        services
            .into_iter()
            .filter(|service| {
                service.state == ServiceState::Running
                    || (service.state == ServiceState::Failed && service.restart_at.is_some())
            })
            .map(|service| service.id.to_string())
            .collect()
    }))
}

/// Stops the supervisor; `Ok(false)` when none ran. A failed stop puts
/// back what went down ([`restore`]) and names what was running, and what
/// stayed down ([`left_down`]).
async fn stop<S: Session + ?Sized>(session: &mut S, running: &[String]) -> Result<bool> {
    match session.stop_supervisor().await {
        Ok(was_running) => Ok(was_running),
        Err(error) => {
            let down = restore(session, running).await;
            Err(interrupted(running.to_vec(), left_down(error, &down)))
        }
    }
}

/// After a change made with the supervisor stopped: starts it again and
/// puts back `running` when `start` says so; otherwise it stays stopped.
async fn leave<S: Session + ?Sized>(
    session: &mut S,
    running: Vec<String>,
    start: bool,
    supervisor_was_running: bool,
) -> Result<Option<RestartReport>> {
    if !start {
        return Ok(None);
    }
    if let Err(error) = session.start_supervisor().await {
        return Err(interrupted(running, error));
    }
    bring_back(session, running, supervisor_was_running)
        .await
        .map(Some)
}

/// Whether a start of `service` that ended in `outcome` leaves the engine
/// short of a service: the one rule for the launch's boot, Start all,
/// Apply and every put-back. A service the engine no longer registers (its
/// runtime is gone) is not missed. Neither is a site's start-up command the
/// engine answered for: it is the user's own program, whose failure shows
/// on its site, never as the engine's. An engine that went away misses
/// every service.
pub fn engine_short_of(service: &str, outcome: std::result::Result<ServiceState, &Error>) -> bool {
    let site_command = ServiceId::new(service).is_ok_and(|id| startup::is_service(&id));
    match outcome {
        Ok(state) => state != ServiceState::Running && !site_command,
        Err(error) => match error.code() {
            ErrorCode::UnknownService => false,
            ErrorCode::SupervisorUnavailable => true,
            _ => !site_command,
        },
    }
}

/// With the supervisor up: starts each remembered service and reports the
/// new status. A failure is reported and the others still start; one that
/// leaves the engine whole ([`engine_short_of`]) is left out.
async fn bring_back<S: Session + ?Sized>(
    session: &mut S,
    running: Vec<String>,
    supervisor_was_running: bool,
) -> Result<RestartReport> {
    let mut restarted = Vec::new();
    let mut failed = Vec::new();
    for service in &running {
        match session.start_service(service).await {
            Ok(_) => restarted.push(service.clone()),
            Err(error) if !engine_short_of(service, Err(&error)) => {}
            Err(error) => {
                restarted.push(service.clone());
                failed.push(ServiceFailure {
                    service: service.clone(),
                    reason: error.to_string(),
                });
            }
        }
    }

    let services = match session.status().await {
        Ok(Some(services)) => services,
        Ok(None) => {
            let error = Error::SupervisorUnavailable {
                detail: "it did not answer after the restart".to_owned(),
            };
            return Err(interrupted(running, error));
        }
        Err(error) => return Err(interrupted(running, error)),
    };
    Ok(RestartReport {
        supervisor_was_running,
        restarted,
        failed,
        services,
    })
}

/// The update's check: the supervisor starts with `next` selected and the
/// slot's service reaches `Running`. A service that was not running before
/// is stopped again.
async fn check<S: Session + ?Sized>(
    session: &mut S,
    update: &PendingUpdate,
    running: &[String],
) -> Result<()> {
    session.start_supervisor().await?;
    let id = update.service_id()?;
    let status = session.start_service(id.as_str()).await?;
    if status.state != ServiceState::Running {
        return Err(Error::StartFailed {
            service: id.to_string(),
            reason: format!("it is {:?} instead of running", status.state).to_lowercase(),
        });
    }
    if status.restarts > 0 {
        return Err(Error::StartFailed {
            service: id.to_string(),
            reason: restarted_reason(status.restarts),
        });
    }
    if !running.iter().any(|service| service == id.as_str()) {
        // Best effort: left running, it still runs `next`, which is kept.
        let _ = session.stop_service(id.as_str()).await;
    }
    Ok(())
}

/// A failed check: stops the supervisor, selects `previous` again, removes
/// `next` when the update installed it, and puts the engine back as it was.
async fn undo<S: Session + ?Sized>(
    session: &mut S,
    paths: &Paths,
    update: PendingUpdate,
    reason: &Error,
    running: Vec<String>,
    was_running: bool,
    stopped: bool,
) -> Around<Option<PendingUpdate>> {
    let PendingUpdate {
        name,
        previous,
        next,
        ..
    } = &update;
    if let Err(error) = session.stop_supervisor().await {
        let down = restore(session, &running).await;
        return Around {
            work: Err(Error::Internal(format!(
                "{name} {next} did not start ({reason}), and the engine could not stop to go \
                 back to {previous} ({error}); the next launch goes back"
            ))),
            restart: Err(interrupted(running, left_down(error, &down))),
        };
    }
    let work = match runtime::rollback(paths, &update) {
        Ok(()) => {
            let conflict = if reason.code() == ErrorCode::PortInUse
                || reason.to_string().contains("already in use")
            {
                " It looks like a port conflict: another program is using a port it needs."
            } else {
                ""
            };
            Err(Error::Internal(format!(
                "{name} {next} did not start, so {name} {previous} was kept: {reason}.{conflict}"
            )))
        }
        Err(error) => Err(Error::Internal(format!(
            "{name} {next} did not start ({reason}), and going back to {previous} failed: \
             {error}; the next launch tries again"
        ))),
    };
    let restart = leave(session, running, was_running, stopped).await;
    Around { work, restart }
}

/// One settings change the runtime dialog or `ck php` saves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsChange {
    /// One PHP line's whole settings.
    Php { line: String, settings: PhpSettings },
    /// The Nginx or MySQL basics.
    Service(ServiceSettings),
}

impl SettingsChange {
    fn store_path(&self, paths: &Paths) -> PathBuf {
        match self {
            Self::Php { .. } => php_settings::store_path(paths),
            Self::Service(settings) => settings.service().store_path(paths),
        }
    }

    /// The store's own rules, and for PHP an installed line, whose build
    /// the extension names are checked against and the save is checked on.
    fn check(&self, paths: &Paths) -> Result<()> {
        match self {
            Self::Php { line, settings } => {
                php_settings::check(paths, line, settings)?;
                php_settings::require_installed(paths, line)
            }
            Self::Service(settings) => settings.validate().map_err(Error::from),
        }
    }

    fn save(&self, paths: &Paths) -> Result<()> {
        match self {
            Self::Php { line, settings } => php_settings::save(paths, line, settings),
            Self::Service(settings) => service_settings::save(paths, settings),
        }
    }

    /// The services that must be `Running` again when they were before:
    /// the line's FPM and Nginx for PHP, whose ini fields also set each
    /// site's body size and FastCGI timeout; the service itself otherwise.
    fn services(&self) -> Result<Vec<ServiceId>> {
        Ok(match self {
            Self::Php { line, .. } => vec![config::fpm_service_id(line), ServiceId::new("nginx")?],
            Self::Service(settings) => vec![ServiceId::new(settings.service().as_str())?],
        })
    }
}

/// The most log lines a failed settings check quotes.
const LOG_TAIL_LINES: usize = 20;

/// How far back that tail reads.
const LOG_TAIL_BYTES: u64 = 8 * 1024;

/// Saves `change` and keeps it only when its check passes; a save restarts
/// the engine, because the supervisor renders every config at its start.
///
/// 1. Checks the settings against the store's rules, and that a PHP line is
///    installed; a refusal stops nothing.
/// 2. Remembers the `Running` services, checks the current stores
///    ([`Session::preflight`]) and stops the supervisor.
/// 3. With it stopped, and holding its instance lock so no engine starts
///    meanwhile, snapshots the store's exact bytes (or that it is absent)
///    and writes the new store atomically. A write that fails puts the
///    engine back with the store unchanged.
/// 4. Starts the supervisor, which renders every config from the stores,
///    and brings back the remembered services.
/// 5. The check:
///    - PHP: `php -n -c <ini> -m` on the line's generated ini through
///      `php_check`, with the names that ini loads
///      ([`php_settings::check_target`]).
///    - Each of [`SettingsChange::services`] that was `Running` before is
///      `Running` again, read from the status, not from the start's reply.
/// 6. Failed: stops the supervisor, puts the store's bytes back (or removes
///    the file) under the instance lock, unless another save changed the
///    store meanwhile ([`restore_settings`]), and brings back the same
///    remembered services. The error names the check's failure first, then
///    up to [`LOG_TAIL_LINES`] lines of the failed service's log.
///
/// A supervisor that was not running is started for the check and stopped
/// again. In the services to bring back at the next launch
/// (`state/desired-services.json`), the entries of the remembered services,
/// the ones this save stopped and started, are put back as they were
/// ([`put_back_desired`]), so a stopped service stays stopped and another
/// client's change to any other entry is kept. `Ok` carries the report of the restart
/// that kept the change, `None` when no supervisor ran; another service
/// that did not come back is in its [`RestartReport::problem`] and does not
/// undo the change. `php_check` is [`PhpCheckTarget::run`] outside tests.
pub async fn apply_settings<S, P>(
    session: &mut S,
    paths: &Paths,
    change: &SettingsChange,
    php_check: P,
) -> Result<Option<RestartReport>>
where
    S: Session + ?Sized,
    P: Fn(&PhpCheckTarget) -> Result<()>,
{
    change.check(paths)?;
    let desired_before = desired::load(paths).ok();
    let mut touched = Vec::new();
    let outcome = settings_in_place(session, paths, change, php_check, &mut touched).await;
    match (
        outcome,
        put_back_desired(paths, desired_before.as_ref(), &touched),
    ) {
        (outcome, Ok(())) => outcome,
        (outcome, Err(error)) => {
            let problem = format!(
                "the services to bring back at the next launch could not be put back: {error}"
            );
            Err(Error::Internal(match outcome {
                Ok(_) => format!("the settings are applied, but {problem}"),
                Err(work) => format!("{work}; {problem}"),
            }))
        }
    }
}

/// [`apply_settings`] without the desired-services put-back; `touched`
/// gets the services it may start.
async fn settings_in_place<S, P>(
    session: &mut S,
    paths: &Paths,
    change: &SettingsChange,
    php_check: P,
    touched: &mut Vec<String>,
) -> Result<Option<RestartReport>>
where
    S: Session + ?Sized,
    P: Fn(&PhpCheckTarget) -> Result<()>,
{
    let running = remember(session).await?;
    let had_supervisor = running.is_some();
    let running = running.unwrap_or_default();
    touched.clone_from(&running);
    session.preflight().await?;
    let stopped = stop(session, &running).await?;
    let was_running = had_supervisor || stopped;

    let saved = match write_settings(paths, change) {
        Ok(saved) => saved,
        Err(error) => {
            let restart = leave(session, running, was_running, stopped).await;
            return Err(with_restart_problem(error, &restart));
        }
    };
    match settings_check(session, paths, change, &running, stopped, &php_check).await {
        Ok(report) if was_running => Ok(Some(report)),
        // The check started a supervisor that was not running before.
        Ok(_) => session
            .stop_supervisor()
            .await
            .map(|_| None)
            .map_err(|error| {
                Error::Internal(format!(
                    "the settings are applied, but the engine started to check them did not \
                 stop: {error}"
                ))
            }),
        Err(failure) => Err(undo_settings(
            session,
            paths,
            change,
            saved,
            failure,
            running,
            was_running,
            stopped,
        )
        .await),
    }
}

/// A settings store's exact bytes before and after a save; `None` for no
/// file.
struct Saved {
    before: Option<Vec<u8>>,
    written: Option<Vec<u8>>,
}

/// Snapshots the store and writes the new one, holding the supervisor's
/// instance lock so no engine starts between the two, then reads back what
/// was written for [`restore_settings`].
fn write_settings(paths: &Paths, change: &SettingsChange) -> Result<Saved> {
    layout::ensure(paths)?;
    let _engine = InstanceLock::try_acquire(paths)?.ok_or_else(|| {
        Error::Internal(format!(
            "the {} engine started again before the settings were saved, so nothing was \
             changed; try again",
            branding::DISPLAY_NAME
        ))
    })?;
    let path = change.store_path(paths);
    let before = service_settings::snapshot_store(&path)?;
    change.save(paths)?;
    match service_settings::snapshot_store(&path) {
        Ok(written) => Ok(Saved { before, written }),
        Err(error) => {
            // Best effort, still under the lock: the read's error is the
            // one to report.
            let _ = service_settings::restore_store(&path, before);
            Err(error)
        }
    }
}

/// What [`restore_settings`] did.
enum Restored {
    /// The previous bytes are back.
    Back,
    /// Another save changed the store meanwhile; it was left as it is.
    ChangedMeanwhile,
}

/// Puts back the store [`write_settings`] replaced, only while it still
/// holds exactly the bytes that save wrote: a store changed meanwhile is
/// another save's, and is left. Every save writes under the instance lock,
/// and so does this when it can take it, so no save writes between the
/// comparison and the restore. After a stop that worked the lock must be
/// free (an engine started meanwhile refuses the restore); after a failed
/// stop the engine that still runs may hold it, which keeps every other
/// save out as well.
fn restore_settings(
    paths: &Paths,
    change: &SettingsChange,
    saved: Saved,
    engine_stopped: bool,
) -> Result<Restored> {
    let engine = InstanceLock::try_acquire(paths)?;
    if engine.is_none() && engine_stopped {
        return Err(Error::Internal(format!(
            "the {} engine started again before the previous settings could be put back",
            branding::DISPLAY_NAME
        )));
    }
    let path = change.store_path(paths);
    if service_settings::snapshot_store(&path)? != saved.written {
        return Ok(Restored::ChangedMeanwhile);
    }
    service_settings::restore_store(&path, saved.before)?;
    Ok(Restored::Back)
}

/// Puts back, in the services to bring back at the next launch, the entry
/// of each `touched` service as `before` (a [`desired::load`]) had it,
/// leaving every other entry as it is now ([`desired::put_back`]). With no
/// readable list before, nothing is put back: the supervisor's own writes
/// read the list first, so they could not have changed it either.
fn put_back_desired(
    paths: &Paths,
    before: Option<&Option<Vec<ServiceId>>>,
    touched: &[String],
) -> Result<()> {
    let Some(before) = before else {
        return Ok(());
    };
    for service in touched {
        let id = ServiceId::new(service.as_str())?;
        desired::put_back(paths, &id, before.as_deref())?;
    }
    Ok(())
}

/// Why a settings check failed, and the log of the service that did not
/// come back, read before the rollback restarts it.
struct CheckFailure {
    reason: Error,
    log: Option<String>,
}

impl From<Error> for CheckFailure {
    fn from(reason: Error) -> Self {
        Self { reason, log: None }
    }
}

/// [`apply_settings`]'s steps 4 and 5.
async fn settings_check<S, P>(
    session: &mut S,
    paths: &Paths,
    change: &SettingsChange,
    running: &[String],
    stopped: bool,
    php_check: &P,
) -> std::result::Result<RestartReport, CheckFailure>
where
    S: Session + ?Sized,
    P: Fn(&PhpCheckTarget) -> Result<()>,
{
    session.start_supervisor().await?;
    let report = bring_back(session, running.to_vec(), stopped).await?;
    if let SettingsChange::Php { line, .. } = change
        && let Some(target) = php_settings::check_target(paths, line)?
    {
        php_check(&target)?;
    }
    for id in change.services()? {
        if !running.iter().any(|service| service == id.as_str()) {
            continue;
        }
        let status = report.services.iter().find(|status| status.id == id);
        let state = status.map(|status| status.state);
        let restarts = status.map_or(0, |status| status.restarts);
        if state == Some(ServiceState::Running) && restarts == 0 {
            continue;
        }
        let reason = report
            .failed
            .iter()
            .find(|failure| failure.service == id.as_str())
            .map_or_else(
                || match state {
                    Some(ServiceState::Running) => restarted_reason(restarts),
                    Some(state) => format!("it is {state:?} instead of running").to_lowercase(),
                    None => "it is no longer registered".to_owned(),
                },
                |failure| failure.reason.clone(),
            );
        return Err(CheckFailure {
            reason: Error::StartFailed {
                service: id.to_string(),
                reason,
            },
            log: log_tail(paths, &id),
        });
    }
    Ok(report)
}

/// Why a check fails on a service that runs only because restart on crash
/// started it again.
fn restarted_reason(restarts: u32) -> String {
    match restarts {
        1 => "it crashed and was restarted once".to_owned(),
        n => format!("it crashed and was restarted {n} times"),
    }
}

/// A failed settings check: stops the supervisor, puts the store's bytes
/// back ([`restore_settings`]) and brings back the remembered services on
/// them.
#[allow(clippy::too_many_arguments)] // the shape of `undo`, plus the store's snapshot
async fn undo_settings<S: Session + ?Sized>(
    session: &mut S,
    paths: &Paths,
    change: &SettingsChange,
    saved: Saved,
    failure: CheckFailure,
    running: Vec<String>,
    was_running: bool,
    stopped: bool,
) -> Error {
    let CheckFailure { reason, log } = failure;
    let stop = session.stop_supervisor().await;
    // Tried whatever the stop did: a running supervisor read its stores at
    // its start, so the previous bytes take effect at the next one.
    let restored = restore_settings(paths, change, saved, stop.is_ok());
    let error = match (stop, restored) {
        (Ok(_), Ok(Restored::Back)) => {
            let restart = leave(session, running, was_running, stopped).await;
            with_restart_problem(
                Error::Internal(format!(
                    "The settings were not kept, so the previous ones are back: {reason}"
                )),
                &restart,
            )
        }
        (Ok(_), Ok(Restored::ChangedMeanwhile)) => {
            let restart = leave(session, running, was_running, stopped).await;
            with_restart_problem(
                Error::Internal(format!(
                    "The settings did not pass ({reason}), and the settings were changed \
                     meanwhile; not restored"
                )),
                &restart,
            )
        }
        (Ok(_), Err(error)) => {
            let restart = leave(session, running, was_running, stopped).await;
            with_restart_problem(
                Error::Internal(format!(
                    "The settings did not pass ({reason}), and the previous ones could not be \
                     put back: {error}"
                )),
                &restart,
            )
        }
        (Err(error), restored) => {
            let down = restore(session, &running).await;
            let saved = match restored {
                Ok(Restored::Back) => "the previous ones are saved again".to_owned(),
                Ok(Restored::ChangedMeanwhile) => {
                    "the settings were changed meanwhile; not restored".to_owned()
                }
                Err(error) => format!("the previous ones could not be put back ({error})"),
            };
            Error::Internal(format!(
                "The settings were not kept: {reason}; {saved}, but the engine could not stop \
                 to use them: {}",
                interrupted(running, left_down(error, &down))
            ))
        }
    };
    match log {
        // A full stop before the tail, so a one-line summary ends there.
        Some(log) => {
            let error = error.to_string();
            let stop = if error.ends_with('.') { "" } else { "." };
            Error::Internal(format!("{error}{stop}\n{log}"))
        }
        None => error,
    }
}

/// The last [`LOG_TAIL_LINES`] lines of `id`'s log, headed by its name;
/// `None` when it has none or cannot be read.
pub(crate) fn log_tail(paths: &Paths, id: &ServiceId) -> Option<String> {
    let chunk = logs::tail(paths, &format!("service:{id}"), LOG_TAIL_BYTES).ok()?;
    let skip = chunk.lines.len().saturating_sub(LOG_TAIL_LINES);
    let lines: Vec<&str> = chunk.lines[skip..]
        .iter()
        .map(|line| line.text.as_str())
        .collect();
    if lines.is_empty() {
        return None;
    }
    Some(format!(
        "The last lines of the {id} log:\n{}",
        lines.join("\n")
    ))
}

/// The error for a restart that stopped partway, with what was running.
fn interrupted(running: Vec<String>, error: Error) -> Error {
    Error::RestartInterrupted {
        running,
        source: Box::new(error),
    }
}

/// `error`, or, when remembered services are still down after
/// [`restore`], a `start_failed` naming every one of them with `error` as
/// the reason, so the caller can say exactly what to retry.
fn left_down(error: Error, down: &[String]) -> Error {
    if down.is_empty() {
        return error;
    }
    Error::StartFailed {
        service: down.join(", "),
        reason: format!("did not come back after the engine's stop failed ({error})"),
    }
}

/// After a failed stop: puts back each remembered service, and returns
/// those still down.
///
/// - The supervisor still answers and runs (a protected service refused to
///   stop): each remembered service it no longer runs is started there.
/// - It is still shutting down (the stop outlived the client's wait, so it
///   refuses starts as unavailable), or it is gone, or it cannot be read:
///   this waits, bounded, for it to exit ([`Session::wait_until_stopped`]),
///   then starts a supervisor and every remembered service. Nothing is
///   ever killed; if it still runs after the wait, every remembered
///   service counts as down.
async fn restore<S: Session + ?Sized>(session: &mut S, running: &[String]) -> Vec<String> {
    if running.is_empty() {
        return Vec::new();
    }
    if let Ok(Some(services)) = session.status().await
        && let Some(down) = restart_in_place(session, running, &services).await
    {
        return down;
    }
    if !session.wait_until_stopped().await || session.start_supervisor().await.is_err() {
        return running.to_vec();
    }
    let mut down = Vec::new();
    for service in running {
        let outcome = session.start_service(service).await;
        if engine_short_of(service, outcome.as_ref().map(|status| status.state)) {
            down.push(service.clone());
        }
    }
    down
}

/// [`restore`] on a supervisor that answers: starts the remembered services
/// `services` does not show running. `None` when it refuses a start as
/// unavailable (it is shutting down, or just went away), so the caller
/// waits for it instead.
async fn restart_in_place<S: Session + ?Sized>(
    session: &mut S,
    running: &[String],
    services: &[ServiceStatus],
) -> Option<Vec<String>> {
    let mut down = Vec::new();
    for service in running {
        let still_running = services.iter().any(|status| {
            status.id.as_str() == service.as_str() && status.state == ServiceState::Running
        });
        if still_running {
            continue;
        }
        let outcome = session.start_service(service).await;
        if let Err(error) = &outcome
            && error.code() == ErrorCode::SupervisorUnavailable
        {
            return None;
        }
        if engine_short_of(service, outcome.as_ref().map(|status| status.state)) {
            down.push(service.clone());
        }
    }
    Some(down)
}

/// Waits up to two seconds for a stopped supervisor's instance lock. It
/// removes its socket just before it releases the lock, so `shutdown` can
/// see it gone a moment early; the change that runs next takes the lock.
/// A lock still held then is left to that change, which refuses.
async fn lock_released(paths: &Paths) {
    for _ in 0..100 {
        match InstanceLock::try_acquire(paths) {
            Ok(None) => tokio::time::sleep(std::time::Duration::from_millis(20)).await,
            Ok(Some(_)) | Err(_) => return,
        }
    }
}

/// How long [`restore`] waits for a supervisor that is still shutting
/// down: as long as a whole shutdown may take.
pub(crate) const RESTORE_WAIT: Duration = crate::service::adapters::SHUTDOWN_BUDGET;

/// How often that wait looks at the instance lock.
const RESTORE_POLL: Duration = Duration::from_millis(100);

/// How long `nginx -t` may take.
const NGINX_CHECK_TIMEOUT: Duration = Duration::from_secs(15);

/// One `nginx -t` of a config that is not the live one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NginxCheck {
    /// The installed Nginx.
    pub program: PathBuf,
    /// Its `-p` prefix, as the service starts it.
    pub prefix: PathBuf,
    /// The config to check.
    pub conf: PathBuf,
}

impl NginxCheck {
    /// Runs the check as the user, with a service's cleared environment.
    /// `-t` tolerates ports the running Nginx holds and writes no pid. The
    /// error carries Nginx's own error line.
    pub fn run(&self) -> Result<()> {
        let mut command = Command::new(&self.program);
        command
            .arg("-t")
            .arg("-p")
            .arg(&self.prefix)
            .arg("-c")
            .arg(&self.conf)
            .env_clear()
            .envs(
                INHERITED_VARS
                    .iter()
                    .filter_map(|name| std::env::var_os(name).map(|value| (name, value))),
            )
            .current_dir(&self.prefix)
            .stdin(Stdio::null());
        let output =
            config::run_bounded_within(command, "run", &self.program, NGINX_CHECK_TIMEOUT)?;
        if output.status.success() {
            return Ok(());
        }
        // The last line only says that the test failed.
        let stderr = String::from_utf8_lossy(&output.stderr);
        let line = stderr
            .lines()
            .find(|line| line.contains("[emerg]"))
            .or_else(|| stderr.lines().rfind(|line| !line.trim().is_empty()))
            .map_or_else(
                || output.status.to_string(),
                |line| {
                    line.strip_prefix("nginx: ")
                        .unwrap_or(line)
                        .replace(char::is_control, " ")
                },
            );
        Err(Error::Internal(format!("Nginx refused the config: {line}")))
    }
}

/// What [`apply_site_rewrite`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewriteApplied {
    /// The site as saved.
    pub site: Site,
    /// Whether the running Nginx serves the rules now; otherwise they apply
    /// at the next start.
    pub applied: bool,
}

/// Why [`apply_site_rewrite`] failed.
#[derive(Debug, thiserror::Error)]
#[error("{error}")]
pub struct RewriteError {
    pub error: Error,
    /// It was refused before any write, so the site list and Nginx are as
    /// they were. Otherwise the error says what is left.
    pub unchanged: bool,
}

/// Saves a site's URL rewrite and puts it into Nginx's config.
///
/// 1. Checks that the site exists and that custom rules pass
///    [`site::rewrite::check`].
/// 2. With no supervisor running or no Nginx installed, saves and stops
///    there: the next engine start renders the config.
/// 3. Renders the whole `nginx.conf` with the new rules into a private
///    folder under `run/` and runs `nginx_check` on it; a refusal changes
///    nothing, and one that names a line of the site's custom rules says
///    which.
/// 4. Saves and writes the checked text over `nginx.conf` alone, so a site
///    changed during the check waits for the next start. A stopped Nginx is
///    left stopped and reads it then.
/// 5. A running Nginx is restarted alone ([`restart_service`]).
/// 6. When it is not `Running` after that, puts the site list's previous
///    bytes back, rewrites `nginx.conf` and restarts Nginx again, also when
///    the put-back failed. The error says what happened.
///
/// `nginx_check` is [`NginxCheck::run`] outside tests.
pub async fn apply_site_rewrite<S, C>(
    session: &mut S,
    paths: &Paths,
    slug: &str,
    rewrite: Rewrite,
    nginx_check: C,
) -> Result<RewriteApplied, RewriteError>
where
    S: Session + ?Sized,
    C: Fn(&NginxCheck) -> Result<()>,
{
    let nginx = check_rewrite(session, paths, slug, &rewrite, nginx_check)
        .await
        .map_err(|error| RewriteError {
            error,
            unchanged: true,
        })?;
    save_rewrite(session, paths, slug, rewrite, nginx)
        .await
        .map_err(|error| RewriteError {
            error,
            unchanged: false,
        })
}

/// The Nginx a checked rewrite goes into, under a running supervisor.
struct CheckedNginx {
    installed: Vec<InstalledRuntime>,
    /// The `nginx.conf` that passed the check.
    conf: String,
    running: bool,
}

/// Everything [`apply_site_rewrite`] does before it writes: `None` when
/// there is no config to render now.
async fn check_rewrite<S, C>(
    session: &mut S,
    paths: &Paths,
    slug: &str,
    rewrite: &Rewrite,
    nginx_check: C,
) -> Result<Option<CheckedNginx>>
where
    S: Session + ?Sized,
    C: Fn(&NginxCheck) -> Result<()>,
{
    // The site exists and the rules pass, before anything is run.
    let (proposed, _) = site::rewritten(paths, slug, rewrite.clone())?;
    let Some(services) = session.status().await? else {
        return Ok(None);
    };
    let installed = install::installed(paths)?;
    let Some(nginx) = registry::selected(paths, &installed, "nginx")? else {
        return Ok(None);
    };
    let root = paths.runtime_dir(&nginx.name, &nginx.version);
    let conf = config::render_nginx_marked(paths, &installed, &proposed)?;
    let candidate = NginxCandidate::write(paths, &conf.text)?;
    nginx_check(&NginxCheck {
        program: adapters::nginx(paths, &root)?.program,
        prefix: paths.data.clone(),
        conf: candidate.conf(),
    })
    .map_err(|error| {
        let rules = conf.custom_rules.iter().filter(|(owner, _)| owner == slug);
        in_rules(error, &candidate.conf(), rules.map(|(_, lines)| lines))
    })?;
    let running = services
        .iter()
        .any(|status| status.id.as_str() == "nginx" && status.state == ServiceState::Running);
    Ok(Some(CheckedNginx {
        installed,
        conf: conf.text,
        running,
    }))
}

/// Nginx names a line of the whole config; one inside `rules` is told as a
/// line of the user's own text. Anything else is returned as it is.
fn in_rules<'a>(
    error: Error,
    conf: &Path,
    mut rules: impl Iterator<Item = &'a Range<usize>>,
) -> Error {
    let Error::Internal(message) = &error else {
        return error;
    };
    let Some((what, line)) = message.rsplit_once(&format!(" in {}:", conf.display())) else {
        return error;
    };
    let Ok(line) = line.parse::<usize>() else {
        return error;
    };
    match rules.find(|lines| lines.contains(&line)) {
        Some(lines) => Error::Internal(format!(
            "{what} on line {} of your rules",
            line - lines.start + 1
        )),
        None => error,
    }
}

/// [`apply_site_rewrite`] from the save on.
async fn save_rewrite<S: Session + ?Sized>(
    session: &mut S,
    paths: &Paths,
    slug: &str,
    rewrite: Rewrite,
    nginx: Option<CheckedNginx>,
) -> Result<RewriteApplied> {
    let Some(CheckedNginx {
        installed,
        conf,
        running,
    }) = nginx
    else {
        let site = site::set_rewrite(paths, slug, rewrite)?;
        return Ok(RewriteApplied {
            site,
            applied: false,
        });
    };
    let store = site::store_path(paths);
    let read = || fs::read(&store).map_err(|e| Error::io("read", &store, e));
    let before = read()?;
    // Read again by the save, so a site changed during the check stays.
    let site = site::set_rewrite(paths, slug, rewrite)?;
    let written = read()?;
    if let Err(error) = config::write_nginx_conf(paths, &conf) {
        // Nginx was not touched: it still serves the previous rules.
        layout::write_atomic(&store, &before)?;
        return Err(error);
    }
    if !running {
        return Ok(RewriteApplied {
            site,
            applied: false,
        });
    }
    let failure = match restart_nginx(session, paths).await {
        Ok(()) => {
            return Ok(RewriteApplied {
                site,
                applied: true,
            });
        }
        Err(failure) => failure,
    };

    // Read before the rollback's restart adds to it.
    let log = log_tail(paths, &ServiceId::new("nginx")?);
    // As with the settings, a list changed meanwhile is another save's.
    let put_back = read().and_then(|now| {
        if now != written {
            return Err(Error::Internal(
                "the site list was changed meanwhile and was left as it is".to_owned(),
            ));
        }
        layout::write_atomic(&store, &before)?;
        let previous = config::render_nginx_conf(paths, &installed, &site::load(paths)?)?;
        config::write_nginx_conf(paths, &previous)
    });
    // Also after a failed put-back, so Nginx is not left down.
    let restarted = restart_nginx(session, paths).await;
    let undone = match (put_back, restarted) {
        (Ok(()), Ok(())) => "the previous ones are back".to_owned(),
        (Ok(()), Err(error)) => {
            format!("the previous ones are back, but Nginx did not start on them: {error}")
        }
        (Err(problem), Ok(())) => {
            format!("the previous ones could not be put back: {problem}; Nginx was started again")
        }
        (Err(problem), Err(error)) => format!(
            "the previous ones could not be put back: {problem}; Nginx did not start again: {error}"
        ),
    };
    let mut message =
        format!("Nginx did not come back with the new rewrite rules, so {undone} ({failure})");
    if let Some(log) = log {
        message.push('\n');
        message.push_str(&log);
    }
    Err(Error::Internal(message))
}

/// Puts PostgreSQL's login mode, as it applies now
/// ([`config::postgresql_password`]), into Adminer's server block in the
/// `nginx.conf` Nginx runs, and restarts a running Nginx alone.
///
/// Only that one line of the live file changes
/// ([`config::with_adminer_pg_mode`]): sites, rewrites and settings saved
/// since the last start wait for the next one. Nothing is written when the
/// file serves no Adminer offering PostgreSQL or already says the mode.
/// The new text passes `nginx_check` before it replaces the file, so a
/// refusal changes nothing, and a file written again meanwhile is left
/// with an error; when a running Nginx does not come back on it,
/// the previous bytes are put back and Nginx restarted again. The password
/// change calls it after its own check passed; the next engine start
/// renders the same mode anyway.
///
/// `nginx_check` is [`NginxCheck::run`] outside tests.
pub async fn refresh_adminer<S, C>(session: &mut S, paths: &Paths, nginx_check: C) -> Result<()>
where
    S: Session + ?Sized,
    C: Fn(&NginxCheck) -> Result<()>,
{
    let installed = install::installed(paths)?;
    let Some(nginx) = registry::selected(paths, &installed, "nginx")? else {
        return Ok(());
    };
    let path = config::nginx_conf_path(paths);
    let before = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(Error::io("read", path, e)),
    };
    let Ok(live) = std::str::from_utf8(&before) else {
        return Ok(());
    };
    let password = config::postgresql_password(
        paths,
        &installed,
        &service_settings::load_postgresql(paths)?,
    )?;
    let Some(conf) = config::with_adminer_pg_mode(live, password) else {
        return Ok(());
    };
    {
        let candidate = NginxCandidate::write(paths, &conf)?;
        nginx_check(&NginxCheck {
            program: adapters::nginx(paths, &paths.runtime_dir(&nginx.name, &nginx.version))?
                .program,
            prefix: paths.data.clone(),
            conf: candidate.conf(),
        })?;
    }
    // A start that wrote its own config while the check ran wins: it
    // rendered the login mode as it applies now. One that wrote these same
    // bytes changes nothing.
    match fs::read(&path) {
        Ok(now) if now == before || now == conf.as_bytes() => {}
        Ok(_) => {
            return Err(Error::Internal(
                "nginx.conf was written again while Adminer's new login mode was checked, \
                 so it was left as it is"
                    .to_owned(),
            ));
        }
        Err(e) => return Err(Error::io("read", path, e)),
    }
    config::write_nginx_conf(paths, &conf)?;
    let running = session
        .status()
        .await?
        .unwrap_or_default()
        .iter()
        .any(|status| status.id.as_str() == "nginx" && status.state == ServiceState::Running);
    if !running {
        return Ok(());
    }
    let failure = match restart_nginx(session, paths).await {
        Ok(()) => return Ok(()),
        Err(failure) => failure,
    };
    let log = log_tail(paths, &ServiceId::new("nginx")?);
    // Only this change's bytes give way: a start meanwhile wrote its own.
    let put_back = match fs::read(&path) {
        Ok(now) if now == conf.as_bytes() => layout::write_atomic(&path, &before),
        Ok(_) => Err(Error::Internal(
            "nginx.conf was written again meanwhile and was left as it is".to_owned(),
        )),
        Err(e) => Err(Error::io("read", &path, e)),
    };
    // Also after a failed put-back, so Nginx is not left down.
    let restarted = restart_nginx(session, paths).await;
    let undone = match (put_back, restarted) {
        (Ok(()), Ok(())) => "the previous config is back".to_owned(),
        (Ok(()), Err(error)) => {
            format!("the previous config is back, but Nginx did not start on it: {error}")
        }
        (Err(problem), Ok(())) => {
            format!("the previous config could not be put back: {problem}; Nginx was started again")
        }
        (Err(problem), Err(error)) => format!(
            "the previous config could not be put back: {problem}; Nginx did not start again: {error}"
        ),
    };
    let mut message =
        format!("Nginx did not come back with Adminer's new login mode, so {undone} ({failure})");
    if let Some(log) = log {
        message.push('\n');
        message.push_str(&log);
    }
    Err(Error::Internal(message))
}

/// Restarts Nginx alone and checks that it stayed up.
async fn restart_nginx<S: Session + ?Sized>(session: &mut S, paths: &Paths) -> Result<()> {
    restart_service(session, paths, "nginx").await?;
    let status = session
        .status()
        .await?
        .unwrap_or_default()
        .into_iter()
        .find(|status| status.id.as_str() == "nginx");
    let reason = match status {
        Some(status) if status.state == ServiceState::Running => match status.restarts {
            0 => return Ok(()),
            restarts => restarted_reason(restarts),
        },
        Some(status) => format!("it is {:?} instead of running", status.state).to_lowercase(),
        None => "it is no longer registered".to_owned(),
    };
    Err(Error::StartFailed {
        service: "nginx".to_owned(),
        reason,
    })
}

/// A candidate `nginx.conf` in a private folder under `run/`, removed with
/// its folder when dropped.
struct NginxCandidate(PathBuf);

impl NginxCandidate {
    fn write(paths: &Paths, contents: &str) -> Result<Self> {
        layout::ensure_private_dir(&paths.run_dir())?;
        let candidate = Self(
            paths
                .run_dir()
                .join(format!("nginx-check-{}", std::process::id())),
        );
        layout::ensure_private_dir(&candidate.0)?;
        layout::write_atomic(&candidate.conf(), contents.as_bytes())?;
        Ok(candidate)
    }

    fn conf(&self) -> PathBuf {
        self.0.join("nginx.conf")
    }
}

impl Drop for NginxCandidate {
    fn drop(&mut self) {
        // Best effort: a leftover holds no secret and the next check
        // replaces it.
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The real session: one IPC connection at a time to the profile's
/// supervisor.
pub struct Live<'a> {
    paths: &'a Paths,
    client: Option<Client>,
    validate_ca: Option<CaValidator>,
}

impl<'a> Live<'a> {
    pub fn new(paths: &'a Paths) -> Self {
        Self {
            paths,
            client: None,
            validate_ca: None,
        }
    }

    /// Makes the preflight check an existing CA's profile too, as the
    /// supervisor start does: a binary that links ck-certs passes
    /// `ck_certs::validate_ca_profile`.
    pub fn with_ca_check(mut self, validate: CaValidator) -> Self {
        self.validate_ca = Some(validate);
        self
    }

    /// The open connection, starting a supervisor only when called from a
    /// path that means to (`start_supervisor` or a start after it).
    async fn connected(&mut self) -> Result<&mut Client> {
        if self.client.is_none() {
            self.client = Some(client::ensure(self.paths).await?);
        }
        self.client.as_mut().ok_or_else(|| {
            Error::Internal("the supervisor connection closed while it was opened".to_owned())
        })
    }

    /// Keeps the connection after a reply, even an error reply (the
    /// supervisor answered, so it is still in step); drops it otherwise.
    fn settle(&mut self, reply: Result<ServiceStatus>) -> Result<ServiceStatus> {
        match reply {
            Ok(status) => Ok(status),
            Err(error @ Error::Remote { .. }) => Err(error),
            Err(error) => {
                self.client = None;
                Err(error)
            }
        }
    }
}

impl Session for Live<'_> {
    async fn status(&mut self) -> Result<Option<Vec<ServiceStatus>>> {
        if let Some(client) = self.client.as_mut() {
            let reply = client.status().await;
            return match reply {
                Ok(reply) => Ok(Some(reply.services)),
                Err(error) => {
                    self.client = None;
                    Err(error)
                }
            };
        }
        match client::connect(self.paths).await {
            Ok(mut client) => {
                let services = client.status().await?.services;
                self.client = Some(client);
                Ok(Some(services))
            }
            Err(Error::SupervisorUnavailable { .. }) => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn preflight(&mut self) -> Result<()> {
        registry::preflight_with_ca(self.paths, self.validate_ca)
    }

    async fn stop_supervisor(&mut self) -> Result<bool> {
        // `shutdown` waits for the caller's connection to close first.
        self.client = None;
        let stopped = client::shutdown(self.paths).await?;
        if stopped {
            lock_released(self.paths).await;
        }
        Ok(stopped)
    }

    async fn wait_until_stopped(&mut self) -> bool {
        // A held connection would keep the shutdown waiting for it.
        self.client = None;
        let deadline = tokio::time::Instant::now() + RESTORE_WAIT;
        loop {
            match InstanceLock::try_acquire(self.paths) {
                // Taken and dropped at once: no supervisor holds it.
                Ok(Some(_)) => return true,
                Ok(None) => {}
                Err(_) => return false,
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(RESTORE_POLL).await;
        }
    }

    async fn start_supervisor(&mut self) -> Result<()> {
        self.client = Some(client::ensure(self.paths).await?);
        Ok(())
    }

    async fn start_service(&mut self, service: &str) -> Result<ServiceStatus> {
        let reply = self.connected().await?.start(service).await;
        self.settle(reply)
    }

    async fn stop_service(&mut self, service: &str) -> Result<ServiceStatus> {
        let reply = self.connected().await?.stop(service).await;
        self.settle(reply)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::service::ServiceId;

    /// An in-memory supervisor: a registry, a running set, and the calls it
    /// received.
    #[derive(Debug)]
    struct Fake {
        supervisor: bool,
        registry: Vec<String>,
        running: HashSet<String>,
        /// A registry that replaces the current one at the next supervisor
        /// start, as a store change would.
        next_registry: Option<Vec<String>>,
        failing: HashSet<String>,
        /// A stop of these services fails with the process still running.
        stuck: HashSet<String>,
        /// The next this many service stops are refused as busy.
        busy: usize,
        /// The stores are broken: the preflight refuses.
        refuse_preflight: bool,
        /// The shutdown stops these services, then fails with the supervisor
        /// still answering (a protected service that would not stop).
        stop_fails_after: Option<Vec<String>>,
        /// The next start of this service fails with this error.
        refuse_once: Option<(String, Error)>,
        /// The shutdown outlives the client's wait: the stop fails with a
        /// timeout while the supervisor, its services down, still answers
        /// and refuses starts until it exits.
        stop_times_out: bool,
        /// A supervisor in that state that never exits within the wait.
        never_exits: bool,
        shutting_down: bool,
        /// The profile whose instance lock the supervisor holds while it
        /// runs, as the real one does.
        lock_paths: Option<Paths>,
        lock: Option<InstanceLock>,
        /// The profile whose `desired-services.json` a service start or
        /// stop records, as the real supervisor does.
        desired_paths: Option<Paths>,
        /// A service another client starts while the next service stop
        /// runs, recorded in the desired list.
        meanwhile: Option<String>,
        /// The next start of this service runs, then it crashes and restart
        /// on crash starts it again, as the status then says.
        restart_once: Option<String>,
        /// The services restart on crash restarted under this supervisor.
        restarted: HashSet<String>,
        /// Bytes another save writes to this file when the refused start
        /// fires.
        saved_meanwhile: Option<(PathBuf, Vec<u8>)>,
        calls: Vec<String>,
    }

    impl Fake {
        fn new(registry: &[&str]) -> Self {
            Self {
                supervisor: true,
                registry: registry.iter().map(|id| (*id).to_owned()).collect(),
                running: HashSet::new(),
                next_registry: None,
                failing: HashSet::new(),
                stuck: HashSet::new(),
                busy: 0,
                refuse_preflight: false,
                stop_fails_after: None,
                refuse_once: None,
                stop_times_out: false,
                never_exits: false,
                shutting_down: false,
                lock_paths: None,
                lock: None,
                desired_paths: None,
                meanwhile: None,
                restart_once: None,
                restarted: HashSet::new(),
                saved_meanwhile: None,
                calls: Vec::new(),
            }
        }

        /// Records each service start and stop in `paths`' desired list.
        #[cfg(unix)]
        fn recording(mut self, paths: &Paths) -> Self {
            self.desired_paths = Some(paths.clone());
            self
        }

        fn remember(&self, service: &str, running: bool) {
            if let Some(paths) = &self.desired_paths {
                let id = ServiceId::new(service).unwrap();
                if running {
                    crate::service::desired::add(paths, &id).unwrap();
                } else {
                    crate::service::desired::remove(paths, &id).unwrap();
                }
            }
        }

        /// Holds `paths`' instance lock while the supervisor runs.
        #[cfg(unix)]
        fn locking(mut self, paths: &Paths) -> Self {
            self.lock_paths = Some(paths.clone());
            if self.supervisor {
                self.take_lock();
            }
            self
        }

        fn take_lock(&mut self) {
            if let Some(paths) = &self.lock_paths {
                let lock = InstanceLock::try_acquire(paths).unwrap();
                self.lock = Some(lock.expect("the lock is free when a supervisor starts"));
            }
        }

        fn running(mut self, services: &[&str]) -> Self {
            self.running
                .extend(services.iter().map(|id| (*id).to_owned()));
            self
        }

        fn failing(mut self, services: &[&str]) -> Self {
            self.failing
                .extend(services.iter().map(|id| (*id).to_owned()));
            self
        }

        fn status_of(&self, service: &str) -> ServiceStatus {
            ServiceStatus {
                id: ServiceId::new(service).unwrap(),
                state: if self.running.contains(service) {
                    ServiceState::Running
                } else {
                    ServiceState::Stopped
                },
                pid: self.running.contains(service).then_some(4242),
                port: 8900,
                since: None,
                adopted: false,
                protected: false,
                last_error: None,
                restarts: u32::from(self.restarted.contains(service)),
                restart_at: None,
            }
        }
    }

    impl Session for Fake {
        async fn status(&mut self) -> Result<Option<Vec<ServiceStatus>>> {
            self.calls.push("status".to_owned());
            if !self.supervisor {
                return Ok(None);
            }
            let statuses = self.registry.iter().map(|id| self.status_of(id)).collect();
            Ok(Some(statuses))
        }

        async fn preflight(&mut self) -> Result<()> {
            self.calls.push("preflight".to_owned());
            if self.refuse_preflight {
                return Err(Error::SiteStoreInvalid {
                    path: "sites.json".to_owned(),
                    reason: "it is not the site list schema".to_owned(),
                });
            }
            Ok(())
        }

        async fn stop_supervisor(&mut self) -> Result<bool> {
            self.calls.push("stop".to_owned());
            if let Some(stopped) = self.stop_fails_after.take() {
                for service in &stopped {
                    self.running.remove(service);
                }
                return Err(Error::StopFailed {
                    service: "mysql".to_owned(),
                    reason: "it is protected and still running".to_owned(),
                });
            }
            if self.stop_times_out {
                self.running.clear();
                self.shutting_down = true;
                return Err(Error::Timeout("the supervisor to stop its services"));
            }
            let was_running = self.supervisor;
            self.supervisor = false;
            self.running.clear();
            self.lock = None;
            Ok(was_running)
        }

        async fn wait_until_stopped(&mut self) -> bool {
            self.calls.push("wait".to_owned());
            if self.shutting_down && !self.never_exits {
                self.shutting_down = false;
                self.supervisor = false;
                self.lock = None;
            }
            !self.supervisor
        }

        async fn start_supervisor(&mut self) -> Result<()> {
            self.calls.push("start".to_owned());
            if let Some(registry) = self.next_registry.take() {
                self.registry = registry;
            }
            if !self.supervisor {
                self.take_lock();
            }
            self.supervisor = true;
            self.running.clear();
            self.restarted.clear();
            Ok(())
        }

        async fn start_service(&mut self, service: &str) -> Result<ServiceStatus> {
            self.calls.push(format!("start {service}"));
            if !self.supervisor {
                return Err(Error::SupervisorUnavailable {
                    detail: "it is not running".to_owned(),
                });
            }
            if self.shutting_down {
                // As the IPC carries the supervisor's refusal.
                return Err(Error::Remote {
                    code: ErrorCode::SupervisorUnavailable,
                    message: "no supervisor is available: it is shutting down".to_owned(),
                });
            }
            if !self.registry.iter().any(|known| known == service) {
                return Err(Error::UnknownService(service.to_owned()));
            }
            if self.failing.contains(service) {
                return Err(Error::StartFailed {
                    service: service.to_owned(),
                    reason: "it exited while starting".to_owned(),
                });
            }
            if self
                .refuse_once
                .as_ref()
                .is_some_and(|(refused, _)| refused == service)
                && let Some((_, error)) = self.refuse_once.take()
            {
                if let Some((path, bytes)) = self.saved_meanwhile.take() {
                    std::fs::write(path, bytes).unwrap();
                }
                return Err(error);
            }
            self.running.insert(service.to_owned());
            self.remember(service, true);
            if self.restart_once.as_deref() == Some(service) {
                self.restart_once = None;
                self.restarted.insert(service.to_owned());
            }
            Ok(self.status_of(service))
        }

        async fn stop_service(&mut self, service: &str) -> Result<ServiceStatus> {
            self.calls.push(format!("stop {service}"));
            if !self.supervisor {
                return Err(Error::SupervisorUnavailable {
                    detail: "it is not running".to_owned(),
                });
            }
            if self.busy > 0 {
                self.busy -= 1;
                return Err(Error::Busy {
                    service: service.to_owned(),
                });
            }
            if self.stuck.contains(service) {
                return Err(Error::StopFailed {
                    service: service.to_owned(),
                    reason: "it is still running".to_owned(),
                });
            }
            if !self.registry.iter().any(|known| known == service) {
                return Err(Error::UnknownService(service.to_owned()));
            }
            self.running.remove(service);
            self.remember(service, false);
            if let Some(other) = self.meanwhile.take() {
                self.remember(&other, true);
            }
            Ok(self.status_of(service))
        }
    }

    fn states(services: &[ServiceStatus]) -> Vec<(&str, ServiceState)> {
        services
            .iter()
            .map(|service| (service.id.as_str(), service.state))
            .collect()
    }

    #[tokio::test]
    async fn only_the_running_services_come_back() {
        let mut fake = Fake::new(&["nginx", "php-8-5", "mysql"]).running(&["nginx", "php-8-5"]);

        let report = apply(&mut fake).await.unwrap();

        assert!(report.supervisor_was_running);
        assert_eq!(report.restarted, ["nginx", "php-8-5"]);
        assert!(report.failed.is_empty());
        assert_eq!(
            fake.calls,
            [
                "status",
                "preflight",
                "stop",
                "start",
                "start nginx",
                "start php-8-5",
                "status",
            ]
        );
        assert_eq!(
            states(&report.services),
            [
                ("nginx", ServiceState::Running),
                ("php-8-5", ServiceState::Running),
                ("mysql", ServiceState::Stopped),
            ]
        );
    }

    #[tokio::test]
    async fn a_service_that_does_not_come_back_is_reported_not_hidden() {
        let mut fake = Fake::new(&["nginx", "php-8-5"])
            .running(&["nginx", "php-8-5"])
            .failing(&["php-8-5"]);

        let report = apply(&mut fake).await.unwrap();

        assert_eq!(report.restarted, ["nginx", "php-8-5"]);
        assert_eq!(
            report.failed,
            [ServiceFailure {
                service: "php-8-5".to_owned(),
                reason: "php-8-5 failed to start: it exited while starting".to_owned(),
            }]
        );
        // The failure did not stop the other service, and the final status
        // shows the truth.
        assert_eq!(
            states(&report.services),
            [
                ("nginx", ServiceState::Running),
                ("php-8-5", ServiceState::Stopped),
            ]
        );
    }

    /// A site's start-up command that does not come back is its site's
    /// news (its status says so), never a failure of the engine's.
    #[tokio::test]
    async fn a_failed_site_command_is_not_an_engine_failure() {
        let command = startup::service_id("teamwear").unwrap().to_string();
        let mut fake = Fake::new(&["nginx", &command])
            .running(&["nginx", &command])
            .failing(&[&command]);

        let report = apply(&mut fake).await.unwrap();

        assert_eq!(report.restarted, ["nginx"]);
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        assert!(report.problem().is_none());
        assert!(fake.calls.contains(&format!("start {command}")));
    }

    #[tokio::test]
    async fn the_supervisor_start_re_reads_the_service_store() {
        let mut fake = Fake::new(&["nginx"]).running(&["nginx"]);
        // The store gained a PHP line before the restart, which the new
        // supervisor registers; the old one never knew it.
        fake.next_registry = Some(vec!["nginx".to_owned(), "php-8-5".to_owned()]);

        let report = apply(&mut fake).await.unwrap();

        assert_eq!(report.restarted, ["nginx"]);
        assert_eq!(
            states(&report.services),
            [
                ("nginx", ServiceState::Running),
                ("php-8-5", ServiceState::Stopped),
            ]
        );
        assert!(!fake.calls.iter().any(|call| call == "start php-8-5"));
    }

    #[tokio::test]
    async fn applying_with_no_supervisor_starts_one_with_nothing_to_put_back() {
        let mut fake = Fake::new(&["nginx"]);
        fake.supervisor = false;

        let report = apply(&mut fake).await.unwrap();

        assert!(!report.supervisor_was_running);
        assert!(report.restarted.is_empty());
        assert!(report.failed.is_empty());
        assert_eq!(states(&report.services), [("nginx", ServiceState::Stopped)]);
        assert_eq!(
            fake.calls,
            ["status", "preflight", "stop", "start", "status"]
        );
    }

    #[tokio::test]
    async fn a_service_that_fails_after_the_restart_never_blocks_the_others() {
        // The first start fails, the second succeeds: the loop keeps going.
        let mut fake = Fake::new(&["nginx", "mysql"])
            .running(&["nginx", "mysql"])
            .failing(&["nginx"]);

        let report = apply(&mut fake).await.unwrap();

        assert_eq!(report.failed.len(), 1);
        assert_eq!(report.failed[0].service, "nginx");
        assert_eq!(
            states(&report.services)[1],
            ("mysql", ServiceState::Running)
        );
    }

    #[tokio::test]
    async fn a_broken_store_is_refused_before_anything_stops() {
        let mut fake = Fake::new(&["nginx", "php-8-5"]).running(&["nginx", "php-8-5"]);
        fake.refuse_preflight = true;

        let error = apply(&mut fake).await.unwrap_err();

        assert!(matches!(error, Error::SiteStoreInvalid { .. }), "{error:?}");
        assert_eq!(fake.calls, ["status", "preflight"]);
        assert!(fake.supervisor, "the supervisor still runs");
        assert_eq!(
            fake.running,
            HashSet::from(["nginx".to_owned(), "php-8-5".to_owned()]),
            "every service still runs"
        );
    }

    #[tokio::test]
    async fn a_failed_stop_puts_back_what_went_down_and_names_what_ran() {
        let mut fake = Fake::new(&["mysql", "nginx"]).running(&["mysql", "nginx"]);
        // The shutdown took nginx down, then the protected mysql refused.
        fake.stop_fails_after = Some(vec!["nginx".to_owned()]);

        let error = apply(&mut fake).await.unwrap_err();

        match &error {
            Error::RestartInterrupted { running, source } => {
                assert_eq!(running, &["mysql", "nginx"]);
                assert!(matches!(**source, Error::StopFailed { .. }), "{source:?}");
            }
            other => panic!("expected RestartInterrupted, got {other:?}"),
        }
        assert!(
            error
                .to_string()
                .contains("running before it: mysql, nginx")
        );
        assert_eq!(error.code(), crate::error::ErrorCode::StopFailed);
        assert_eq!(
            fake.calls,
            ["status", "preflight", "stop", "status", "start nginx"]
        );
        assert_eq!(
            fake.running,
            HashSet::from(["mysql".to_owned(), "nginx".to_owned()]),
            "nginx is back"
        );
    }

    /// The stop outlived the client's wait: restore lets the old supervisor
    /// finish, then starts a new one and puts the services back, instead
    /// of having its starts refused as "shutting down".
    #[tokio::test]
    async fn after_a_stop_that_timed_out_restore_waits_for_the_exit_then_starts() {
        let mut fake = Fake::new(&["mysql", "nginx"]).running(&["mysql", "nginx"]);
        fake.stop_times_out = true;

        let error = apply(&mut fake).await.unwrap_err();

        // Nothing is left down, so the stop's own error is the one reported.
        match &error {
            Error::RestartInterrupted { running, source } => {
                assert_eq!(running, &["mysql", "nginx"]);
                assert!(matches!(**source, Error::Timeout(_)), "{source:?}");
            }
            other => panic!("expected RestartInterrupted, got {other:?}"),
        }
        assert_eq!(
            fake.calls,
            [
                "status",
                "preflight",
                "stop",
                "status",
                "start mysql",
                "wait",
                "start",
                "start mysql",
                "start nginx",
            ]
        );
        assert!(fake.supervisor);
        assert_eq!(fake.running, set(&["mysql", "nginx"]));
    }

    /// An old supervisor that never exits is never killed: every service
    /// left down is named, so the window can offer Retry.
    #[tokio::test]
    async fn a_supervisor_that_never_exits_leaves_an_error_naming_every_service_down() {
        let mut fake = Fake::new(&["mysql", "nginx"]).running(&["mysql", "nginx"]);
        fake.stop_times_out = true;
        fake.never_exits = true;

        let error = apply(&mut fake).await.unwrap_err();

        match &error {
            Error::RestartInterrupted { running, source } => {
                assert_eq!(running, &["mysql", "nginx"]);
                match &**source {
                    Error::StartFailed { service, reason } => {
                        assert_eq!(service, "mysql, nginx");
                        assert!(reason.contains("timed out"), "{reason}");
                    }
                    other => panic!("expected StartFailed, got {other:?}"),
                }
            }
            other => panic!("expected RestartInterrupted, got {other:?}"),
        }
        assert_eq!(
            fake.calls,
            [
                "status",
                "preflight",
                "stop",
                "status",
                "start mysql",
                "wait"
            ]
        );
        assert!(fake.running.is_empty());
    }

    fn set(services: &[&str]) -> HashSet<String> {
        services.iter().map(|id| (*id).to_owned()).collect()
    }

    #[tokio::test]
    async fn failed_work_still_restarts_and_restores() {
        let mut fake = Fake::new(&["nginx", "php-8-5", "mysql"]).running(&["nginx", "php-8-5"]);

        let outcome = around(&mut fake, false, || -> Result<()> {
            Err(Error::Internal("the install failed".to_owned()))
        })
        .await
        .unwrap();

        assert_eq!(outcome.work.unwrap_err().to_string(), "the install failed");
        let report = outcome.restart.unwrap().expect("the supervisor ran before");
        assert_eq!(report.restarted, ["nginx", "php-8-5"]);
        assert!(report.failed.is_empty());
        assert_eq!(fake.running, set(&["nginx", "php-8-5"]));
        assert_eq!(
            fake.calls,
            [
                "status",
                "preflight",
                "stop",
                "start",
                "start nginx",
                "start php-8-5",
                "status",
            ]
        );
    }

    #[tokio::test]
    async fn a_stopped_supervisor_stays_stopped_unless_a_start_is_forced() {
        let mut fake = Fake::new(&["nginx"]);
        fake.supervisor = false;

        let mut ran = false;
        let outcome = around(&mut fake, false, || {
            ran = true;
            Ok(())
        })
        .await
        .unwrap();

        assert!(ran);
        assert!(outcome.work.is_ok());
        assert_eq!(outcome.restart.unwrap(), None);
        assert!(!fake.supervisor);
        // No preflight: nothing will read the stores, so a broken one must
        // not block a change made offline.
        assert_eq!(fake.calls, ["status", "stop"]);

        let outcome = around(&mut fake, true, || Ok(())).await.unwrap();
        let report = outcome.restart.unwrap().expect("the start was forced");
        assert!(!report.supervisor_was_running);
        assert!(fake.supervisor);
    }

    /// An uninstall removes a running slot: the new supervisor does not
    /// register it, which is not a service that failed to come back.
    #[tokio::test]
    async fn a_service_whose_runtime_is_gone_is_not_a_failure() {
        let mut fake = Fake::new(&["nginx", "php-8-5"]).running(&["nginx", "php-8-5"]);
        fake.next_registry = Some(vec!["nginx".to_owned()]);

        let outcome = around(&mut fake, false, || Ok(())).await.unwrap();

        let report = outcome.restart.unwrap().unwrap();
        assert_eq!(report.restarted, ["nginx"]);
        assert!(report.failed.is_empty());
        assert!(report.problem().is_none());
    }

    /// The futures the window's async commands await must be `Send`.
    #[test]
    fn the_engine_futures_are_send() {
        fn send<T: Send>(_: T) {}
        let root = crate::test_support::TempDir::new("restart-send");
        let paths = Paths {
            home: root.path().to_path_buf(),
            data: root.path().join("data"),
            profile: crate::paths::Profile::Isolated,
        };
        let fixture = Runtimes::empty(&paths);
        let service = fixture.service(&paths);
        send(around(&mut Live::new(&paths), false, || Ok(())));
        send(update_in_place(
            &mut Live::new(&paths),
            &paths,
            &service,
            "nginx",
            "1.30.8-ck2",
            SystemTime::now,
        ));
        send(recover_pending(&mut Live::new(&paths), &paths));
        send(keep_newest(&mut Live::new(&paths), &paths));
        let change = SettingsChange::Service(ServiceSettings::Nginx(Default::default()));
        send(apply_settings(
            &mut Live::new(&paths),
            &paths,
            &change,
            PhpCheckTarget::run,
        ));
        send(apply_site_rewrite(
            &mut Live::new(&paths),
            &paths,
            "myapp",
            Rewrite::None,
            NginxCheck::run,
        ));
        send(refresh_adminer(
            &mut Live::new(&paths),
            &paths,
            NginxCheck::run,
        ));
    }

    /// A signed catalog of Nginx versions served by a fake transport.
    struct Runtimes {
        trust: crate::catalog::trust::Trust,
        transport: crate::download::transport::FakeTransport,
    }

    const NOW: u64 = 1_800_000_000;
    const CATALOG_URL: &str =
        "https://github.com/example/runtimes/releases/download/v1/catalog-v1.json";

    #[cfg(unix)]
    fn at(seconds: u64) -> SystemTime {
        std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds)
    }

    impl Runtimes {
        fn empty(paths: &Paths) -> Self {
            Self::nginx(paths, &[])
        }

        fn nginx(paths: &Paths, versions: &[&str]) -> Self {
            use crate::catalog::schema::Platform;
            use crate::catalog::trust::test_signing::{self, TestKey};
            use crate::catalog::trust::{SIGNING_CONTEXT, Trust};
            use crate::download::transport::{FakeReply, FakeTransport};

            crate::layout::ensure(paths).unwrap();
            let platform = Platform::current().expect("a v1 computer");
            let transport = FakeTransport::new();
            let runtimes = versions
                .iter()
                .map(|version| {
                    let url = format!(
                        "https://github.com/example/runtimes/releases/download/v1/nginx-{version}.tar.gz"
                    );
                    let bytes = archive(version);
                    transport.reply(&url, FakeReply::ok(bytes.clone()));
                    test_signing::runtime(
                        "nginx",
                        version,
                        serde_json::json!([test_signing::artifact(
                            platform.os.as_str(),
                            platform.arch.as_str(),
                            &url,
                            "tar.gz",
                            &bytes,
                        )]),
                    )
                })
                .collect();
            let key = TestKey::generate();
            let payload =
                test_signing::payload(1, NOW + 86_400, serde_json::Value::Array(runtimes));
            transport.reply(
                CATALOG_URL,
                FakeReply::ok(key.sign(SIGNING_CONTEXT, &payload).to_bytes()),
            );
            Self {
                trust: Trust::new(vec![key.verifying_key()], 0).unwrap(),
                transport,
            }
        }

        fn service<'a>(&'a self, paths: &'a Paths) -> RuntimeService<'a> {
            RuntimeService::new(paths, &self.trust, &self.transport, CATALOG_URL).unwrap()
        }
    }

    /// A tar.gz holding `bin/tool`.
    fn archive(text: &str) -> Vec<u8> {
        use flate2::Compression;
        use flate2::write::GzEncoder;

        let mut header = tar::Header::new_ustar();
        header.set_entry_type(tar::EntryType::Regular);
        header.set_mode(0o755);
        header.set_size(text.len() as u64);
        let mut builder = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::default()));
        builder
            .append_data(&mut header, "bin/tool", text.as_bytes())
            .unwrap();
        builder.into_inner().unwrap().finish().unwrap()
    }

    /// An isolated profile for one update test.
    #[cfg(unix)]
    struct Profile {
        _root: crate::test_support::TempDir,
        paths: Paths,
    }

    #[cfg(unix)]
    impl Profile {
        fn new() -> Self {
            let root = crate::test_support::TempDir::new("restart-update");
            let paths = Paths {
                home: root.path().to_path_buf(),
                data: root.path().join("data"),
                profile: crate::paths::Profile::Isolated,
            };
            Self { _root: root, paths }
        }

        fn has(&self, version: &str) -> bool {
            let name = crate::catalog::schema::RuntimeName::new("nginx").unwrap();
            let version = crate::catalog::schema::RuntimeVersion::new(version).unwrap();
            self.paths.runtime_dir(&name, &version).is_dir()
        }

        fn selected(&self) -> String {
            std::fs::read_to_string(crate::supervisor::registry::selection_path(
                &self.paths,
                "nginx",
            ))
            .unwrap()
            .trim()
            .to_owned()
        }

        /// Writes the Nginx selection file.
        fn select(&self, version: &str) {
            std::fs::write(
                crate::supervisor::registry::selection_path(&self.paths, "nginx"),
                format!("{version}\n"),
            )
            .unwrap();
        }

        /// Puts an empty Nginx version folder on disk beside the selected
        /// one; the slot rules read only the names.
        fn plant(&self, version: &str) {
            let name = crate::catalog::schema::RuntimeName::new("nginx").unwrap();
            let version = crate::catalog::schema::RuntimeVersion::new(version).unwrap();
            crate::layout::ensure(&self.paths).unwrap();
            crate::layout::create_private_dir(&self.paths.runtime_versions_dir(&name)).unwrap();
            crate::layout::create_private_dir(&self.paths.runtime_dir(&name, &version)).unwrap();
        }
    }

    /// Runs `future` on its own runtime, so a test holds the spawn guard
    /// outside it.
    #[cfg(unix)]
    fn block_on<F: Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    #[cfg(unix)]
    const OLDER: &str = "1.30.7-ck1";
    #[cfg(unix)]
    const OLD: &str = "1.30.8-ck1";
    #[cfg(unix)]
    const NEW: &str = "1.30.8-ck2";
    #[cfg(unix)]
    const NEWER: &str = "1.30.8-ck3";

    /// The check passes: the old version goes, and nginx, which was not
    /// running before, is stopped again while the running set comes back.
    /// The check's own start and stop leave no trace in the services to
    /// bring back: a profile without that file still has none.
    #[cfg(unix)]
    #[test]
    fn a_passed_update_removes_the_old_version() {
        let _spawns = crate::test_support::spawn_guard();
        block_on(async {
            let profile = Profile::new();
            let runtimes = Runtimes::nginx(&profile.paths, &[OLD, NEW]);
            let service = runtimes.service(&profile.paths);
            service.install("nginx", OLD, || at(NOW)).unwrap();
            let mut fake = Fake::new(&["php-8-5", "nginx"])
                .running(&["php-8-5"])
                .locking(&profile.paths)
                .recording(&profile.paths);

            let outcome =
                update_in_place(&mut fake, &profile.paths, &service, "nginx", NEW, || {
                    at(NOW)
                })
                .await
                .unwrap();

            let update = outcome.work.unwrap().expect("an update");
            assert_eq!((update.previous.as_str(), update.next.as_str()), (OLD, NEW));
            assert!(!profile.has(OLD), "finish removed the old version");
            assert!(profile.has(NEW));
            assert_eq!(profile.selected(), NEW);
            assert!(runtime::pending(&profile.paths).unwrap().is_empty());
            let report = outcome.restart.unwrap().unwrap();
            assert_eq!(report.restarted, ["php-8-5"]);
            assert_eq!(fake.running, set(&["php-8-5"]));
            assert_eq!(
                fake.calls,
                [
                    "status",
                    "preflight",
                    "stop",
                    "start",
                    "start nginx",
                    "stop nginx",
                    "start php-8-5",
                    "status",
                ]
            );
            assert!(!profile.paths.desired_services_file().exists());
        });
    }

    /// The check fails on a port conflict: the old version is selected
    /// again, the new one removed, the engine comes back with the old one,
    /// and the error says so.
    #[cfg(unix)]
    #[test]
    fn a_failed_check_rolls_back_and_keeps_the_old_version() {
        let _spawns = crate::test_support::spawn_guard();
        block_on(async {
            let profile = Profile::new();
            let runtimes = Runtimes::nginx(&profile.paths, &[OLD, NEW]);
            let service = runtimes.service(&profile.paths);
            service.install("nginx", OLD, || at(NOW)).unwrap();
            let mut fake = Fake::new(&["php-8-5", "nginx"])
                .running(&["php-8-5", "nginx"])
                .locking(&profile.paths)
                .recording(&profile.paths);
            let desired = b"{\"version\":1,\"running\":[\"php-8-5\"]}\n";
            std::fs::write(profile.paths.desired_services_file(), desired).unwrap();
            fake.refuse_once = Some((
                "nginx".to_owned(),
                Error::PortInUse {
                    service: "nginx".to_owned(),
                    port: 8443,
                },
            ));

            let outcome =
                update_in_place(&mut fake, &profile.paths, &service, "nginx", NEW, || {
                    at(NOW)
                })
                .await
                .unwrap();

            let message = outcome.work.unwrap_err().to_string();
            assert!(
                message.contains("nginx 1.30.8-ck2 did not start, so nginx 1.30.8-ck1 was kept"),
                "{message}"
            );
            assert!(message.contains("port conflict"), "{message}");
            assert_eq!(profile.selected(), OLD);
            assert!(profile.has(OLD));
            assert!(!profile.has(NEW), "the rollback removed the new version");
            assert!(runtime::pending(&profile.paths).unwrap().is_empty());
            let report = outcome.restart.unwrap().unwrap();
            assert!(report.failed.is_empty());
            assert_eq!(fake.running, set(&["php-8-5", "nginx"]));
            assert_eq!(
                fake.calls,
                [
                    "status",
                    "preflight",
                    "stop",
                    "start",
                    "start nginx",
                    "stop",
                    "start",
                    "start php-8-5",
                    "start nginx",
                    "status",
                ]
            );
            assert_eq!(
                std::fs::read(profile.paths.desired_services_file()).unwrap(),
                desired,
                "the update put the services to bring back back exactly"
            );
        });
    }

    /// A service that crashed and was restarted during a check fails it,
    /// both an update's and a settings save's: restart on crash never masks
    /// a change that breaks the service.
    #[cfg(unix)]
    #[test]
    fn a_service_restarted_after_a_crash_fails_the_checks() {
        let _spawns = crate::test_support::spawn_guard();
        block_on(async {
            let profile = Profile::new();
            let runtimes = Runtimes::nginx(&profile.paths, &[OLD, NEW]);
            let service = runtimes.service(&profile.paths);
            service.install("nginx", OLD, || at(NOW)).unwrap();
            let mut fake = Fake::new(&["nginx"])
                .running(&["nginx"])
                .locking(&profile.paths)
                .recording(&profile.paths);
            fake.restart_once = Some("nginx".to_owned());

            let outcome =
                update_in_place(&mut fake, &profile.paths, &service, "nginx", NEW, || {
                    at(NOW)
                })
                .await
                .unwrap();

            let message = outcome.work.unwrap_err().to_string();
            assert!(
                message.contains("crashed and was restarted once"),
                "{message}"
            );
            assert_eq!(profile.selected(), OLD);
            assert!(!profile.has(NEW), "the rollback removed the new version");

            let profile = Profile::new();
            crate::layout::ensure(&profile.paths).unwrap();
            let store = crate::service_settings::Service::Nginx.store_path(&profile.paths);
            let mut fake = Fake::new(&["nginx"])
                .running(&["nginx"])
                .locking(&profile.paths);
            fake.restart_once = Some("nginx".to_owned());

            let error = apply_settings(&mut fake, &profile.paths, &nginx_body(256), no_php)
                .await
                .unwrap_err()
                .to_string();

            assert!(error.contains("crashed and was restarted once"), "{error}");
            assert!(!store.exists(), "the store was absent and is again");
            assert_eq!(fake.running, set(&["nginx"]));
        });
    }

    /// A restart whose start fails keeps the service in the list to bring
    /// back at the next launch, and keeps another client's change made
    /// meanwhile; a restart that runs leaves the list as the supervisor
    /// wrote it.
    #[cfg(unix)]
    #[test]
    fn a_failed_restart_keeps_the_service_to_bring_back() {
        block_on(async {
            let profile = Profile::new();
            crate::layout::ensure(&profile.paths).unwrap();
            let desired = b"{\"version\":1,\"running\":[\"nginx\"]}\n";
            std::fs::write(profile.paths.desired_services_file(), desired).unwrap();
            let mut fake = Fake::new(&["nginx", "php-8-5"])
                .running(&["nginx"])
                .failing(&["nginx"])
                .recording(&profile.paths);

            let err = restart_service(&mut fake, &profile.paths, "nginx")
                .await
                .unwrap_err();
            assert!(matches!(err, Error::StartFailed { .. }), "{err:?}");
            assert_eq!(
                std::fs::read(profile.paths.desired_services_file()).unwrap(),
                desired
            );

            // Another client starts MySQL while the restart runs: its entry
            // stays, and nginx's comes back.
            fake.meanwhile = Some("mysql".to_owned());
            restart_service(&mut fake, &profile.paths, "nginx")
                .await
                .unwrap_err();
            assert_eq!(
                desired::load(&profile.paths).unwrap().unwrap(),
                [
                    ServiceId::new("mysql").unwrap(),
                    ServiceId::new("nginx").unwrap()
                ]
            );
            std::fs::write(profile.paths.desired_services_file(), desired).unwrap();

            let status = restart_service(&mut fake, &profile.paths, "php-8-5")
                .await
                .unwrap();
            assert_eq!(status.state, ServiceState::Running);
            assert_eq!(
                desired::load(&profile.paths).unwrap().unwrap(),
                [
                    ServiceId::new("nginx").unwrap(),
                    ServiceId::new("php-8-5").unwrap()
                ]
            );
        });
    }

    /// The engine is short of a service it failed to start, but not of a
    /// gone runtime or of a site's start-up command it answered for; an
    /// engine that went away is short of everything.
    #[test]
    fn a_site_command_never_counts_against_the_engine() {
        let command = startup::service_id("teamwear").unwrap().to_string();
        let failed = |service: &str| Error::StartFailed {
            service: service.to_owned(),
            reason: "it exited".to_owned(),
        };
        let gone = Error::SupervisorUnavailable {
            detail: "it is not running".to_owned(),
        };
        let unknown = Error::UnknownService("php-8-1".to_owned());
        for (service, outcome, short) in [
            ("mysql", Ok(ServiceState::Running), false),
            ("mysql", Ok(ServiceState::Failed), true),
            ("mysql", Err(&failed("mysql")), true),
            ("mysql", Err(&gone), true),
            ("php-8-1", Err(&unknown), false),
            (command.as_str(), Ok(ServiceState::Failed), false),
            (command.as_str(), Err(&failed(&command)), false),
            (command.as_str(), Err(&gone), true),
        ] {
            assert_eq!(
                engine_short_of(service, outcome),
                short,
                "{service} {outcome:?}"
            );
        }
    }

    /// A removed site's start-up command: stopped on a running engine, which
    /// drops it from the list to bring back; with no engine nothing starts
    /// one and only a listed entry goes (no list stays no list); a failed
    /// stop is reported and the entry still goes.
    #[cfg(unix)]
    #[test]
    fn a_removed_sites_command_is_stopped_and_forgotten() {
        block_on(async {
            let profile = Profile::new();
            crate::layout::ensure(&profile.paths).unwrap();
            let command = "site-teamwear-0badc0de";
            let id = ServiceId::new(command).unwrap();
            let file = profile.paths.desired_services_file();
            let listed = |ids: &[&str]| {
                let running: Vec<String> = ids.iter().map(|id| format!("\"{id}\"")).collect();
                std::fs::write(
                    &file,
                    format!("{{\"version\":1,\"running\":[{}]}}\n", running.join(",")),
                )
                .unwrap();
            };
            let left = || desired::load(&profile.paths).unwrap().unwrap();

            listed(&["nginx", command]);
            let mut fake = Fake::new(&["nginx", command])
                .running(&["nginx", command])
                .recording(&profile.paths);
            stop_removed(&mut fake, &profile.paths, &id).await.unwrap();
            assert_eq!(fake.calls, ["status", &format!("stop {command}")]);
            assert_eq!(fake.running, set(&["nginx"]));
            assert_eq!(left(), [ServiceId::new("nginx").unwrap()]);

            // The supervisor started after the removal: it never knew it.
            listed(&["nginx", command]);
            let mut fake = Fake::new(&["nginx"]).recording(&profile.paths);
            stop_removed(&mut fake, &profile.paths, &id).await.unwrap();
            assert_eq!(left(), [ServiceId::new("nginx").unwrap()]);

            listed(&[command]);
            let mut fake = Fake::new(&["nginx", command]);
            fake.supervisor = false;
            stop_removed(&mut fake, &profile.paths, &id).await.unwrap();
            assert_eq!(fake.calls, ["status"]);
            assert!(left().is_empty());

            std::fs::remove_file(&file).unwrap();
            stop_removed(&mut fake, &profile.paths, &id).await.unwrap();
            assert!(!file.exists(), "a first run stays a first run");

            listed(&["nginx", command]);
            let mut fake = Fake::new(&["nginx", command]).running(&[command]);
            fake.stuck.insert(command.to_owned());
            let err = stop_removed(&mut fake, &profile.paths, &id)
                .await
                .unwrap_err();
            assert!(matches!(err, Error::StopFailed { .. }), "{err:?}");
            assert_eq!(left(), [ServiceId::new("nginx").unwrap()]);

            // The supervisor stopped it but kept the entry: it still goes.
            listed(&["nginx", command]);
            let mut fake = Fake::new(&["nginx", command]).running(&["nginx", command]);
            stop_removed(&mut fake, &profile.paths, &id).await.unwrap();
            assert_eq!(fake.calls, ["status", &format!("stop {command}")]);
            assert_eq!(left(), [ServiceId::new("nginx").unwrap()]);

            // A stop refused as busy while its start runs is tried again;
            // one still busy after the wait is reported.
            let stop = format!("stop {command}");
            let (wait, poll) = (Duration::from_secs(5), Duration::from_millis(1));
            listed(&["nginx", command]);
            let mut fake = Fake::new(&["nginx", command]).running(&["nginx", command]);
            fake.busy = 2;
            stop_removed_within(&mut fake, &profile.paths, &id, wait, poll)
                .await
                .unwrap();
            assert_eq!(fake.calls, ["status", &stop, &stop, &stop]);
            assert_eq!(fake.running, set(&["nginx"]));
            assert_eq!(left(), [ServiceId::new("nginx").unwrap()]);

            listed(&["nginx", command]);
            let mut fake = Fake::new(&["nginx", command]).running(&["nginx", command]);
            fake.busy = usize::MAX;
            let err = stop_removed_within(&mut fake, &profile.paths, &id, Duration::ZERO, poll)
                .await
                .unwrap_err();
            assert_eq!(err.code(), ErrorCode::Busy, "{err:?}");
            assert_eq!(fake.calls, ["status", &stop]);
            assert_eq!(left(), [ServiceId::new("nginx").unwrap()]);
        });
    }

    /// At launch: no marker touches nothing; a marker whose service runs
    /// the new version is finished in place; one whose service does not
    /// run is rolled back with the supervisor stopped.
    #[cfg(unix)]
    #[test]
    fn recovery_finishes_a_running_update_and_rolls_back_the_rest() {
        let _spawns = crate::test_support::spawn_guard();
        block_on(async {
            let profile = Profile::new();
            let runtimes = Runtimes::nginx(&profile.paths, &[OLD, NEW, NEWER]);
            let service = runtimes.service(&profile.paths);
            service.install("nginx", OLD, || at(NOW)).unwrap();

            let mut fake = Fake::new(&["nginx"]).running(&["nginx"]);
            let outcome = recover_pending(&mut fake, &profile.paths).await.unwrap();
            assert_eq!(outcome.work.unwrap(), Recovered::default());
            assert!(fake.calls.is_empty());

            // An update that passed its check before the app went away.
            let passed = service
                .begin_update("nginx", NEW, || at(NOW))
                .unwrap()
                .unwrap();
            let mut fake = Fake::new(&["nginx"])
                .running(&["nginx"])
                .locking(&profile.paths);
            let outcome = recover_pending(&mut fake, &profile.paths).await.unwrap();
            assert_eq!(outcome.work.unwrap().finished, [passed]);
            assert_eq!(outcome.restart.unwrap(), None);
            assert_eq!(fake.calls, ["status"]);
            assert!(!profile.has(OLD));
            assert_eq!(profile.selected(), NEW);
            drop(fake);

            // An update whose service is not running at the next launch.
            let unchecked = service
                .begin_update("nginx", NEWER, || at(NOW))
                .unwrap()
                .unwrap();
            let mut fake = Fake::new(&["nginx", "php-8-5"])
                .running(&["php-8-5"])
                .locking(&profile.paths);
            let outcome = recover_pending(&mut fake, &profile.paths).await.unwrap();
            assert_eq!(outcome.work.unwrap().rolled_back, [unchecked]);
            assert_eq!(profile.selected(), NEW);
            assert!(!profile.has(NEWER));
            assert!(runtime::pending(&profile.paths).unwrap().is_empty());
            assert_eq!(fake.running, set(&["php-8-5"]));
            assert_eq!(
                fake.calls,
                [
                    "status",
                    "status",
                    "preflight",
                    "stop",
                    "start",
                    "start php-8-5",
                    "status",
                ]
            );
        });
    }

    /// A marker whose old version is gone while the new one is installed
    /// and selected can only go forward: it is finished at launch, with no
    /// supervisor running and nothing started, instead of a rollback that
    /// refuses at every launch.
    #[cfg(unix)]
    #[test]
    fn recovery_rolls_forward_when_only_the_new_version_remains() {
        let _spawns = crate::test_support::spawn_guard();
        block_on(async {
            let profile = Profile::new();
            let runtimes = Runtimes::nginx(&profile.paths, &[OLD, NEW]);
            let service = runtimes.service(&profile.paths);
            service.install("nginx", OLD, || at(NOW)).unwrap();
            let update = service
                .begin_update("nginx", NEW, || at(NOW))
                .unwrap()
                .unwrap();
            let name = crate::catalog::schema::RuntimeName::new("nginx").unwrap();
            let old = crate::catalog::schema::RuntimeVersion::new(OLD).unwrap();
            std::fs::remove_dir_all(profile.paths.runtime_dir(&name, &old)).unwrap();

            let mut fake = Fake::new(&["nginx"]);
            fake.supervisor = false;
            let outcome = recover_pending(&mut fake, &profile.paths).await.unwrap();

            assert_eq!(outcome.work.unwrap().finished, [update]);
            assert_eq!(outcome.restart.unwrap(), None);
            assert_eq!(fake.calls, ["status"]);
            assert_eq!(profile.selected(), NEW);
            assert!(profile.has(NEW));
            assert!(runtime::pending(&profile.paths).unwrap().is_empty());
        });
    }

    /// The Update button when the newer version is already on disk: `ck1`
    /// selected and running, `ck2` beside it. The update switches without
    /// asking the catalog, keeps `ck2` and removes `ck1`.
    #[cfg(unix)]
    #[test]
    fn an_update_to_a_version_already_on_disk_needs_no_catalog() {
        let _spawns = crate::test_support::spawn_guard();
        block_on(async {
            let profile = Profile::new();
            let runtimes = Runtimes::nginx(&profile.paths, &[OLD, NEW]);
            let service = runtimes.service(&profile.paths);
            service.install("nginx", OLD, || at(NOW)).unwrap();
            profile.plant(NEW);
            profile.select(OLD);
            let requests = runtimes.transport.requests().len();
            let mut fake = Fake::new(&["nginx"])
                .running(&["nginx"])
                .locking(&profile.paths)
                .recording(&profile.paths);

            let outcome =
                update_in_place(&mut fake, &profile.paths, &service, "nginx", NEW, || {
                    at(NOW)
                })
                .await
                .unwrap();

            let update = outcome.work.unwrap().expect("an update");
            assert_eq!((update.previous.as_str(), update.next.as_str()), (OLD, NEW));
            assert!(!update.installed_next);
            assert_eq!(runtimes.transport.requests().len(), requests, "no catalog");
            assert_eq!(profile.selected(), NEW);
            assert!(profile.has(NEW));
            assert!(!profile.has(OLD), "finish removed the old version");
            assert!(runtime::pending(&profile.paths).unwrap().is_empty());
            assert_eq!(fake.running, set(&["nginx"]));
        });
    }

    /// At launch with an older build selected: `ck1` selected, `ck2` and
    /// an older build on disk, no engine running. The launch runs the update's check on
    /// `ck2` (no catalog: it takes no transport), keeps it, removes every
    /// older build, leaves the engine stopped, and leaves the services to
    /// bring back exactly as they were.
    #[cfg(unix)]
    #[test]
    fn the_launch_switches_to_the_newest_version_on_disk() {
        let _spawns = crate::test_support::spawn_guard();
        block_on(async {
            let profile = Profile::new();
            for version in [OLDER, OLD, NEW] {
                profile.plant(version);
            }
            profile.select(OLD);
            let desired = b"{\"version\":1,\"running\":[\"nginx\"]}\n";
            std::fs::write(profile.paths.desired_services_file(), desired).unwrap();
            let mut fake = Fake::new(&["nginx"]);
            fake.supervisor = false;
            let mut fake = fake.locking(&profile.paths).recording(&profile.paths);

            let newest = keep_newest(&mut fake, &profile.paths).await;

            assert!(newest.problems.is_empty(), "{:?}", newest.problems);
            let switched: Vec<_> = newest
                .switched
                .iter()
                .map(|update| (update.previous.as_str(), update.next.as_str()))
                .collect();
            assert_eq!(switched, [(OLD, NEW)]);
            let removed: Vec<_> = newest
                .removed
                .iter()
                .map(|runtime| runtime.version.as_str())
                .collect();
            assert_eq!(removed, [OLDER]);
            assert_eq!(profile.selected(), NEW);
            assert!(profile.has(NEW));
            assert!(!profile.has(OLD));
            assert!(!profile.has(OLDER));
            assert!(runtime::pending(&profile.paths).unwrap().is_empty());
            assert!(!fake.supervisor, "the engine stays stopped for the boot");
            assert_eq!(
                std::fs::read(profile.paths.desired_services_file()).unwrap(),
                desired
            );
            assert_eq!(
                fake.calls,
                [
                    "status",
                    "status",
                    "preflight",
                    "stop",
                    "start",
                    "start nginx",
                    "stop nginx",
                    "stop",
                    "status",
                ]
            );
        });
    }

    /// A newer version that fails its check at launch: the old selection
    /// stays, the newer folder stays on disk (it was there before), nothing
    /// in the slot is removed, and the boot gets the reason. A slot whose
    /// service is up is left alone entirely.
    #[cfg(unix)]
    #[test]
    fn the_launch_keeps_both_versions_when_the_newer_fails_or_the_slot_runs() {
        let _spawns = crate::test_support::spawn_guard();
        block_on(async {
            let profile = Profile::new();
            for version in [OLDER, OLD, NEW] {
                profile.plant(version);
            }
            profile.select(OLD);
            let mut fake = Fake::new(&["nginx"]);
            fake.supervisor = false;
            let mut fake = fake
                .failing(&["nginx"])
                .locking(&profile.paths)
                .recording(&profile.paths);

            let newest = keep_newest(&mut fake, &profile.paths).await;

            assert!(newest.switched.is_empty());
            assert!(newest.removed.is_empty());
            let problems: Vec<_> = newest.problems.iter().map(Error::to_string).collect();
            assert_eq!(problems.len(), 1, "{problems:?}");
            assert!(
                problems[0]
                    .contains("nginx 1.30.8-ck2 did not start, so nginx 1.30.8-ck1 was kept"),
                "{problems:?}"
            );
            assert_eq!(profile.selected(), OLD);
            for version in [OLDER, OLD, NEW] {
                assert!(profile.has(version), "{version} was removed");
            }
            assert!(runtime::pending(&profile.paths).unwrap().is_empty());
            assert!(!fake.supervisor);
            assert!(!profile.paths.desired_services_file().exists());
            drop(fake);

            // Nginx runs (the engine was left running): no switch, no prune.
            let mut fake = Fake::new(&["nginx"])
                .running(&["nginx"])
                .locking(&profile.paths);
            let newest = keep_newest(&mut fake, &profile.paths).await;
            assert!(newest.switched.is_empty());
            assert!(newest.removed.is_empty());
            assert!(newest.problems.is_empty());
            assert_eq!(profile.selected(), OLD);
            for version in [OLDER, OLD, NEW] {
                assert!(profile.has(version), "{version} was removed");
            }
            assert_eq!(fake.calls, ["status"]);
        });
    }

    /// The Nginx basics with only `client_max_body_size_mb` set.
    #[cfg(unix)]
    fn nginx_body(mb: u32) -> SettingsChange {
        SettingsChange::Service(ServiceSettings::Nginx(
            crate::service_settings::NginxSettings {
                client_max_body_size_mb: Some(mb),
                ..Default::default()
            },
        ))
    }

    /// The PHP probe of a change that is not PHP's: never called.
    #[cfg(unix)]
    fn no_php(_: &PhpCheckTarget) -> Result<()> {
        panic!("only a PHP change runs php -m")
    }

    /// A PHP 8.5 build in `paths`: `curl` and `opcache` by default (opcache
    /// as the Zend one), `sodium` by default but not shipped, `soap` and
    /// `xsl` optional, `pdo` built in.
    #[cfg(unix)]
    fn php_build(paths: &Paths) -> std::path::PathBuf {
        crate::layout::ensure(paths).unwrap();
        let root = paths.runtime_dir(
            &crate::catalog::schema::RuntimeName::new("php").unwrap(),
            &crate::catalog::schema::RuntimeVersion::new("8.5.13-ck1").unwrap(),
        );
        std::fs::create_dir_all(root.join("ext")).unwrap();
        std::fs::write(
            root.join("ck-runtime.json"),
            br#"{"schema":1,"extensions":{"builtin":["pdo"],
                "default":["curl","opcache","sodium"],"optional":["soap","xsl"]}}"#,
        )
        .unwrap();
        for name in ["curl", "opcache", "soap", "xsl"] {
            std::fs::write(root.join("ext").join(format!("{name}.so")), b"inert").unwrap();
        }
        root
    }

    #[cfg(unix)]
    fn php_change(f: fn(&mut PhpSettings)) -> SettingsChange {
        let mut settings = PhpSettings::default();
        f(&mut settings);
        SettingsChange::Php {
            line: "8.5".to_owned(),
            settings,
        }
    }

    /// The check passes: the new store stays, and the engine comes back
    /// with exactly what ran, through one restart.
    #[cfg(unix)]
    #[test]
    fn settings_that_pass_their_check_are_kept() {
        // The fake supervisor drops and retakes the engine lock.
        let _spawns = crate::test_support::spawn_guard();
        block_on(async {
            let profile = Profile::new();
            crate::layout::ensure(&profile.paths).unwrap();
            let mut fake = Fake::new(&["mysql", "nginx"])
                .running(&["mysql", "nginx"])
                .locking(&profile.paths);

            let report = apply_settings(&mut fake, &profile.paths, &nginx_body(256), no_php)
                .await
                .unwrap()
                .expect("the engine ran before");

            assert!(report.problem().is_none());
            assert_eq!(
                std::fs::read_to_string(
                    crate::service_settings::Service::Nginx.store_path(&profile.paths)
                )
                .unwrap(),
                "{\"client_max_body_size_mb\":256}\n"
            );
            assert_eq!(fake.running, set(&["mysql", "nginx"]));
            assert_eq!(
                fake.calls,
                [
                    "status",
                    "preflight",
                    "stop",
                    "start",
                    "start mysql",
                    "start nginx",
                    "status"
                ]
            );
        });
    }

    /// The check fails: the store's previous bytes come back exactly (as
    /// hand-written, not as a save would write them), or the store is
    /// removed when there was none, and the engine comes back on them. A
    /// service that did not come back is named with its log's last lines.
    #[cfg(unix)]
    #[test]
    fn a_failed_check_puts_back_the_exact_store_or_none() {
        // The rollback takes the engine lock the save dropped.
        let _spawns = crate::test_support::spawn_guard();
        block_on(async {
            let profile = Profile::new();
            let paths = &profile.paths;
            crate::layout::ensure(paths).unwrap();
            let store = crate::service_settings::Service::Nginx.store_path(paths);
            let before = b"{ \"keepalive_timeout\" : 10 }\n";
            std::fs::write(&store, before).unwrap();
            let log = paths.service_log(&ServiceId::new("nginx").unwrap());
            std::fs::create_dir_all(log.parent().unwrap()).unwrap();
            let lines: String = (1..=25).map(|n| format!("log line {n}\n")).collect();
            std::fs::write(&log, lines).unwrap();
            let mut fake = Fake::new(&["nginx"]).running(&["nginx"]);
            // Only the start on the new settings fails.
            fake.refuse_once = Some((
                "nginx".to_owned(),
                Error::StartFailed {
                    service: "nginx".to_owned(),
                    reason: "it exited while starting".to_owned(),
                },
            ));

            let error = apply_settings(&mut fake, paths, &nginx_body(256), no_php)
                .await
                .unwrap_err()
                .to_string();

            assert_eq!(std::fs::read(&store).unwrap(), before, "{error}");
            assert!(
                error.starts_with("The settings were not kept, so the previous ones are back"),
                "{error}"
            );
            assert!(error.contains("it exited while starting"), "{error}");
            assert!(error.contains("log line 6\n") && error.ends_with("log line 25"));
            assert!(!error.contains("log line 5\n"), "{error}");
            assert_eq!(fake.running, set(&["nginx"]));
            assert_eq!(
                fake.calls,
                [
                    "status",
                    "preflight",
                    "stop",
                    "start",
                    "start nginx",
                    "status",
                    "stop",
                    "start",
                    "start nginx",
                    "status"
                ]
            );

            // No store before: PHP refuses the new ini, so it is removed.
            php_build(paths);
            let store = php_settings::store_path(paths);
            assert!(!store.exists());
            let mut fake = Fake::new(&["php-8-5", "nginx"]).running(&["php-8-5", "nginx"]);
            let error = apply_settings(
                &mut fake,
                paths,
                &php_change(|s| s.directives = "memory_limit = lots".to_owned()),
                |_| {
                    Err(Error::Internal(
                        "PHP refused the settings: PHP Warning: Failed to set memory limit"
                            .to_owned(),
                    ))
                },
            )
            .await
            .unwrap_err();
            assert!(
                !store.exists(),
                "the store was absent and is again: {error}"
            );
            assert!(error.to_string().contains("PHP refused"), "{error}");
            assert_eq!(fake.running, set(&["php-8-5", "nginx"]));
        });
    }

    /// A stopped service is not started by the save, and the services to
    /// bring back at the next launch are left exactly as they were. With no
    /// supervisor, one is started for the check and stopped again.
    #[cfg(unix)]
    #[test]
    fn a_stopped_service_stays_stopped() {
        // The second save takes the engine lock the first one dropped.
        let _spawns = crate::test_support::spawn_guard();
        block_on(async {
            let profile = Profile::new();
            let paths = &profile.paths;
            crate::layout::ensure(paths).unwrap();
            let desired = b"{\"version\":1,\"running\":[\"nginx\"]}\n";
            std::fs::write(paths.desired_services_file(), desired).unwrap();
            let change = SettingsChange::Service(ServiceSettings::Mysql(
                crate::service_settings::MysqlSettings {
                    max_connections: Some(300),
                    ..Default::default()
                },
            ));
            let mut fake = Fake::new(&["mysql", "nginx"])
                .running(&["nginx"])
                .recording(paths);

            let report = apply_settings(&mut fake, paths, &change, no_php)
                .await
                .unwrap()
                .unwrap();

            assert!(report.problem().is_none());
            assert_eq!(fake.running, set(&["nginx"]));
            assert!(!fake.calls.iter().any(|call| call == "start mysql"));
            assert_eq!(
                std::fs::read(paths.desired_services_file()).unwrap(),
                desired
            );

            let mut fake = Fake::new(&["mysql", "nginx"]);
            fake.supervisor = false;
            let report = apply_settings(&mut fake, paths, &change, no_php)
                .await
                .unwrap();
            assert_eq!(report, None);
            assert!(!fake.supervisor, "the engine is stopped again");
            assert_eq!(
                fake.calls,
                ["status", "preflight", "stop", "start", "status", "stop"]
            );
        });
    }

    /// A line that is not installed is refused before anything stops or
    /// is written: there is no build to check its settings on.
    #[cfg(unix)]
    #[test]
    fn settings_for_a_line_that_is_not_installed_are_refused() {
        block_on(async {
            let profile = Profile::new();
            let paths = &profile.paths;
            crate::layout::ensure(paths).unwrap();
            let mut fake = Fake::new(&["nginx"]).running(&["nginx"]);

            let error = apply_settings(
                &mut fake,
                paths,
                &php_change(|s| s.ini.memory_limit_mb = Some(256)),
                |_| panic!("nothing is installed to check"),
            )
            .await
            .unwrap_err();

            assert!(
                error.to_string().contains("PHP 8.5 is not installed"),
                "{error}"
            );
            assert!(fake.calls.is_empty(), "{:?}", fake.calls);
            assert!(!php_settings::store_path(paths).exists());
        });
    }

    /// A failed check puts the previous store back only while the store
    /// still holds what this save wrote, under the instance lock (released
    /// again before the engine restarts); a store another save changed
    /// meanwhile is left as it is, and the error says so.
    #[cfg(unix)]
    #[test]
    fn a_rollback_leaves_a_store_changed_meanwhile() {
        // The fake supervisor drops and retakes the engine lock.
        let _spawns = crate::test_support::spawn_guard();
        block_on(async {
            let profile = Profile::new();
            let paths = &profile.paths;
            php_build(paths);
            let store = php_settings::store_path(paths);
            let theirs = b"{\"8.5\":{\"ini\":{\"memory_limit_mb\":512}}}\n";
            let mut fake = Fake::new(&["php-8-5", "nginx"])
                .running(&["php-8-5", "nginx"])
                .locking(paths);

            let error = apply_settings(
                &mut fake,
                paths,
                &php_change(|s| s.ini.memory_limit_mb = Some(256)),
                |_| {
                    std::fs::write(&store, theirs).unwrap();
                    Err(Error::Internal("PHP refused the settings".to_owned()))
                },
            )
            .await
            .unwrap_err()
            .to_string();

            assert_eq!(std::fs::read(&store).unwrap(), theirs);
            assert!(error.contains("PHP refused the settings"), "{error}");
            assert!(
                error.contains("the settings were changed meanwhile; not restored"),
                "{error}"
            );
            assert_eq!(fake.running, set(&["php-8-5", "nginx"]));
        });
    }

    /// The services to bring back at the next launch: only the entries of
    /// the services this save stopped and started are put back as they
    /// were; another client's change to any other entry meanwhile is kept.
    #[cfg(unix)]
    #[test]
    fn a_save_puts_back_only_its_own_entries_to_bring_back() {
        block_on(async {
            let profile = Profile::new();
            let paths = &profile.paths;
            php_build(paths);
            let id = |name: &str| ServiceId::new(name).unwrap();
            std::fs::write(
                paths.desired_services_file(),
                b"{\"version\":1,\"running\":[\"php-8-5\",\"mysql\"]}\n",
            )
            .unwrap();
            let mut fake = Fake::new(&["php-8-5", "nginx", "mysql"])
                .running(&["php-8-5", "nginx"])
                .recording(paths);

            apply_settings(
                &mut fake,
                paths,
                &php_change(|s| s.ini.memory_limit_mb = Some(256)),
                |_| {
                    // Another client stops MySQL while the save runs.
                    desired::remove(paths, &id("mysql")).unwrap();
                    Ok(())
                },
            )
            .await
            .unwrap();

            // Nginx ran but was not listed: its start is not the user's.
            assert_eq!(desired::load(paths).unwrap().unwrap(), [id("php-8-5")]);
        });
    }

    /// A PostgreSQL login change reaches Adminer's server block: the live
    /// file with only the mode changed, never a store saved since the start,
    /// checked first, and a running Nginx alone restarts. With no Adminer,
    /// or nothing to change, nothing is written or restarted; a stopped
    /// Nginx is not started. A refused check changes nothing; an Nginx that
    /// does not come back gets the previous bytes and is started again.
    #[cfg(unix)]
    #[test]
    fn a_login_change_reaches_adminers_block_and_restarts_nginx_alone() {
        block_on(async {
            let profile = Profile::new();
            let paths = &profile.paths;
            rewrite_site(&profile);
            let plant = |name: &str, version: &str| {
                std::fs::create_dir_all(paths.runtime_dir(
                    &crate::catalog::schema::RuntimeName::new(name).unwrap(),
                    &crate::catalog::schema::RuntimeVersion::new(version).unwrap(),
                ))
                .unwrap();
            };
            plant("postgresql", "18.7-20261230-01");
            // A built cluster, so its flag counts.
            std::fs::create_dir_all(paths.postgresql_data_dir("18")).unwrap();
            std::fs::write(paths.postgresql_data_dir("18").join("PG_VERSION"), "18\n").unwrap();
            layout::ensure_private_dir(&paths.state_dir()).unwrap();
            std::fs::write(
                config::postgresql_initialized_path(paths, "18"),
                "initialized\n",
            )
            .unwrap();
            let conf = config::nginx_conf_path(paths);
            let changes = |fake: &Fake| -> Vec<String> {
                fake.calls
                    .iter()
                    .filter(|call| call.starts_with("start ") || call.starts_with("stop "))
                    .cloned()
                    .collect()
            };
            let services = ["postgresql", "php-8-5", "nginx"];
            let passes = |_: &NginxCheck| Ok(());

            let mut fake = Fake::new(&services).running(&services);
            refresh_adminer(&mut fake, paths, passes).await.unwrap();
            assert!(!conf.exists());
            assert!(fake.calls.is_empty(), "{:?}", fake.calls);

            plant("adminer", "6.3.4-20261231-01");
            let save = |password: bool| {
                service_settings::save_postgresql(
                    paths,
                    service_settings::PostgresqlSettings {
                        password,
                        major: password.then(|| "18".to_owned()),
                    },
                )
                .unwrap();
            };
            let sites = site::load(paths).unwrap();
            config::generate(paths, &install::installed(paths).unwrap(), &sites).unwrap();
            let started = std::fs::read_to_string(&conf).unwrap();
            assert!(started.contains("CK_ADMINER_PG_PASSWORD off;"), "{started}");
            // Saved after the start: it waits for the next one.
            site::set_rewrite(paths, "myapp", ping()).unwrap();
            assert!(!started.contains("location = /ping"), "{started}");
            let with = |mode: &str| {
                started.replace(
                    "CK_ADMINER_PG_PASSWORD off;",
                    &format!("CK_ADMINER_PG_PASSWORD {mode};"),
                )
            };

            // A refused check: nothing written, nothing restarted.
            save(true);
            let mut fake = Fake::new(&services).running(&services);
            let checked = std::cell::RefCell::new(None);
            let error = refresh_adminer(&mut fake, paths, |check| {
                *checked.borrow_mut() = Some(std::fs::read_to_string(&check.conf).unwrap());
                Err(Error::Internal("Nginx refused the config: boom".to_owned()))
            })
            .await
            .unwrap_err();
            assert!(error.to_string().contains("boom"), "{error}");
            assert_eq!(checked.into_inner().unwrap(), with("on"));
            assert_eq!(std::fs::read_to_string(&conf).unwrap(), started);
            assert!(changes(&fake).is_empty(), "{:?}", fake.calls);

            // A start writes nginx.conf while the check runs: its bytes stay.
            let mut fake = Fake::new(&services).running(&services);
            let error = refresh_adminer(&mut fake, paths, |_| {
                std::fs::write(&conf, "# a start's own\n").unwrap();
                Ok(())
            })
            .await
            .unwrap_err();
            assert!(error.to_string().contains("written again"), "{error}");
            assert_eq!(std::fs::read_to_string(&conf).unwrap(), "# a start's own\n");
            assert!(changes(&fake).is_empty(), "{:?}", fake.calls);
            std::fs::write(&conf, &started).unwrap();

            for (password, mode) in [(true, "on"), (false, "off")] {
                save(password);
                let mut fake = Fake::new(&services).running(&services);
                refresh_adminer(&mut fake, paths, passes).await.unwrap();
                assert_eq!(std::fs::read_to_string(&conf).unwrap(), with(mode));
                assert_eq!(changes(&fake), ["stop nginx", "start nginx"]);
                // Again: the file already says it.
                let mut fake = Fake::new(&services).running(&services);
                refresh_adminer(&mut fake, paths, passes).await.unwrap();
                assert!(changes(&fake).is_empty(), "{:?}", fake.calls);
            }

            // Another major's flag does not count.
            service_settings::save_postgresql(
                paths,
                service_settings::PostgresqlSettings {
                    password: true,
                    major: Some("17".to_owned()),
                },
            )
            .unwrap();
            let mut fake = Fake::new(&services).running(&services);
            refresh_adminer(&mut fake, paths, passes).await.unwrap();
            assert_eq!(std::fs::read_to_string(&conf).unwrap(), started);
            assert!(changes(&fake).is_empty(), "{:?}", fake.calls);

            // Nginx does not come back: the previous bytes, started again.
            save(true);
            let mut fake = Fake::new(&services).running(&services);
            fake.refuse_once = Some((
                "nginx".to_owned(),
                Error::StartFailed {
                    service: "nginx".to_owned(),
                    reason: "it exited while starting".to_owned(),
                },
            ));
            let error = refresh_adminer(&mut fake, paths, passes)
                .await
                .unwrap_err()
                .to_string();
            assert!(error.contains("the previous config is back"), "{error}");
            assert!(error.contains("it exited while starting"), "{error}");
            assert_eq!(std::fs::read_to_string(&conf).unwrap(), started);
            assert_eq!(
                changes(&fake),
                ["stop nginx", "start nginx", "stop nginx", "start nginx"]
            );

            // A stopped Nginx gets the file and stays stopped.
            let mut fake = Fake::new(&services).running(&["postgresql"]);
            refresh_adminer(&mut fake, paths, passes).await.unwrap();
            assert_eq!(std::fs::read_to_string(&conf).unwrap(), with("on"));
            assert!(changes(&fake).is_empty(), "{:?}", fake.calls);
        });
    }

    /// An installed Nginx and PHP 8.5 and one site with the front
    /// controller, its store hand-written in the old form. Returns the
    /// store's bytes.
    #[cfg(unix)]
    fn rewrite_site(profile: &Profile) -> Vec<u8> {
        let paths = &profile.paths;
        php_build(paths);
        profile.plant(NEW);
        let root = paths.home.join("project");
        std::fs::create_dir_all(&root).unwrap();
        let bytes = format!(
            "[ {{\"slug\":\"myapp\",\"root\":{},\"php_line\":\"8.5\",\"front_controller\":true}} ]\n",
            serde_json::to_string(&root).unwrap()
        )
        .into_bytes();
        crate::layout::ensure_private_dir(&paths.state_dir()).unwrap();
        std::fs::write(site::store_path(paths), &bytes).unwrap();
        bytes
    }

    #[cfg(unix)]
    fn ping() -> Rewrite {
        Rewrite::Custom {
            rules: "location = /ping {\n    return 204;\n}\n".to_owned(),
        }
    }

    /// A refused candidate leaves the store and every service as they were,
    /// whether Nginx runs or not. A stopped Nginx gets the checked rules in
    /// its config and is not started; with no engine they are only saved.
    #[cfg(unix)]
    #[test]
    fn a_rewrite_is_checked_first_and_never_starts_a_stopped_nginx() {
        block_on(async {
            let profile = Profile::new();
            let paths = &profile.paths;
            let old = rewrite_site(&profile);
            let store = site::store_path(paths);
            let conf = config::nginx_conf_path(paths);
            let candidate = std::cell::RefCell::new(PathBuf::new());

            for running in [&["mysql", "nginx"][..], &["mysql"]] {
                let mut fake = Fake::new(&["mysql", "nginx"]).running(running);
                let error = apply_site_rewrite(&mut fake, paths, "myapp", ping(), |check| {
                    assert!(check.conf.starts_with(paths.run_dir()));
                    let contents = std::fs::read_to_string(&check.conf).unwrap();
                    assert!(contents.contains("return 204;"), "{contents}");
                    candidate.replace(check.conf.clone());
                    Err(Error::Internal("Nginx refused the config".to_owned()))
                })
                .await
                .unwrap_err();

                assert!(error.unchanged);
                assert_eq!(error.to_string(), "Nginx refused the config");
                assert_eq!(std::fs::read(&store).unwrap(), old);
                assert!(!conf.exists());
                assert_eq!(fake.calls, ["status"]);
                assert!(!candidate.borrow().parent().unwrap().exists());
            }

            // Nginx names a line of the whole candidate: one inside the
            // custom rules is told as a line of them, any other as it is.
            for (marker, told) in [
                ("return 204;", Some("on line 2 of your rules")),
                ("worker_processes", None),
            ] {
                let named = std::cell::RefCell::new(String::new());
                let mut fake = Fake::new(&["mysql", "nginx"]).running(&["mysql"]);
                let error = apply_site_rewrite(&mut fake, paths, "myapp", ping(), |check| {
                    let contents = std::fs::read_to_string(&check.conf).unwrap();
                    let line = contents
                        .lines()
                        .position(|line| line.contains(marker))
                        .unwrap();
                    let message = format!(
                        "Nginx refused the config: [emerg] no in {}:{}",
                        check.conf.display(),
                        line + 1
                    );
                    named.replace(message.clone());
                    Err(Error::Internal(message))
                })
                .await
                .unwrap_err()
                .to_string();

                match told {
                    Some(told) => assert_eq!(
                        error,
                        format!("Nginx refused the config: [emerg] no {told}")
                    ),
                    None => assert_eq!(error, *named.borrow()),
                }
            }

            // What is written is what was checked, although a site changed
            // during the check; that change stays saved for the next start.
            let checked = std::cell::RefCell::new(String::new());
            let mut fake = Fake::new(&["mysql", "nginx"]).running(&["mysql"]);
            let done = apply_site_rewrite(&mut fake, paths, "myapp", ping(), |check| {
                checked.replace(std::fs::read_to_string(&check.conf).unwrap());
                site::set_line(paths, "myapp", "8.4").unwrap();
                Ok(())
            })
            .await
            .unwrap();

            assert!(!done.applied);
            assert_eq!(done.site.php_line, "8.4");
            assert_eq!(site::load(paths).unwrap()[0].rewrite, ping());
            assert_eq!(std::fs::read_to_string(&conf).unwrap(), *checked.borrow());
            assert_eq!(fake.calls, ["status"]);

            rewrite_site(&profile);
            let mut fake = Fake::new(&["mysql", "nginx"]).running(&["mysql"]);
            let done = apply_site_rewrite(&mut fake, paths, "myapp", ping(), |_| Ok(()))
                .await
                .unwrap();

            assert!(!done.applied);
            assert_eq!(site::load(paths).unwrap()[0].rewrite, ping());
            assert!(
                std::fs::read_to_string(&conf)
                    .unwrap()
                    .contains("return 204;")
            );
            assert_eq!(fake.calls, ["status"]);

            std::fs::remove_file(&conf).unwrap();
            rewrite_site(&profile);
            let mut fake = Fake::new(&["mysql", "nginx"]);
            fake.supervisor = false;
            let done = apply_site_rewrite(&mut fake, paths, "myapp", ping(), |_| {
                panic!("nothing is checked while the engine is stopped")
            })
            .await
            .unwrap();

            assert!(!done.applied);
            assert_eq!(site::load(paths).unwrap()[0].rewrite, ping());
            assert!(!conf.exists());
            assert_eq!(fake.calls, ["status"]);
        });
    }

    /// Only Nginx restarts; when it does not come back, the store's exact
    /// previous bytes and their rules do.
    #[cfg(unix)]
    #[test]
    fn a_rewrite_restarts_only_nginx_and_comes_back_when_that_fails() {
        block_on(async {
            let profile = Profile::new();
            let paths = &profile.paths;
            rewrite_site(&profile);
            let conf = config::nginx_conf_path(paths);
            let mut fake = Fake::new(&["mysql", "nginx"]).running(&["mysql", "nginx"]);

            let done = apply_site_rewrite(&mut fake, paths, "myapp", ping(), |_| Ok(()))
                .await
                .unwrap();

            assert!(done.applied);
            assert_eq!(done.site.rewrite, ping());
            assert!(
                std::fs::read_to_string(&conf)
                    .unwrap()
                    .contains("return 204;")
            );
            assert_eq!(
                fake.calls,
                ["status", "stop nginx", "start nginx", "status"]
            );

            let old = rewrite_site(&profile);
            let mut fake = Fake::new(&["mysql", "nginx"]).running(&["mysql", "nginx"]);
            fake.refuse_once = Some((
                "nginx".to_owned(),
                Error::StartFailed {
                    service: "nginx".to_owned(),
                    reason: "it exited while starting".to_owned(),
                },
            ));

            let failed = apply_site_rewrite(&mut fake, paths, "myapp", ping(), |_| Ok(()))
                .await
                .unwrap_err();

            assert!(!failed.unchanged);
            let error = failed.to_string();
            assert!(error.contains("the previous ones are back"), "{error}");
            assert!(error.contains("it exited while starting"), "{error}");
            assert_eq!(std::fs::read(site::store_path(paths)).unwrap(), old);
            let restored = std::fs::read_to_string(&conf).unwrap();
            assert!(
                restored.contains("try_files $uri $uri/ /index.php?$query_string;"),
                "{restored}"
            );
            assert!(!restored.contains("return 204;"), "{restored}");
            assert_eq!(fake.running, set(&["mysql", "nginx"]));
            assert_eq!(
                fake.calls,
                [
                    "status",
                    "stop nginx",
                    "start nginx",
                    "stop nginx",
                    "start nginx",
                    "status"
                ]
            );

            // Another save lands while Nginx fails: it stays, and Nginx is
            // still started again.
            rewrite_site(&profile);
            let mut fake = Fake::new(&["mysql", "nginx"]).running(&["mysql", "nginx"]);
            fake.refuse_once = Some((
                "nginx".to_owned(),
                Error::StartFailed {
                    service: "nginx".to_owned(),
                    reason: "it exited while starting".to_owned(),
                },
            ));
            fake.saved_meanwhile = Some((site::store_path(paths), b"[]".to_vec()));

            let error = apply_site_rewrite(&mut fake, paths, "myapp", ping(), |_| Ok(()))
                .await
                .unwrap_err()
                .to_string();

            assert!(error.contains("changed meanwhile"), "{error}");
            assert!(!error.contains("the previous ones are back"), "{error}");
            assert!(error.contains("it exited while starting"), "{error}");
            assert_eq!(std::fs::read(site::store_path(paths)).unwrap(), b"[]");
            assert_eq!(fake.running, set(&["mysql", "nginx"]));
        });
    }

    /// The PHP check runs on the line's generated ini and `bin/php`, and
    /// expects the extensions that ini loads: the default ones the build
    /// ships, opcache by its `php -m` name, and the one turned on; never
    /// the default one the build does not ship.
    #[cfg(unix)]
    #[test]
    fn the_php_check_expects_the_extensions_the_ini_loads() {
        block_on(async {
            let profile = Profile::new();
            let paths = &profile.paths;
            let root = php_build(paths);
            let mut fake = Fake::new(&["php-8-5", "nginx"]).running(&["php-8-5", "nginx"]);
            let seen = std::cell::RefCell::new(Vec::new());

            apply_settings(
                &mut fake,
                paths,
                &php_change(|s| {
                    s.ini.memory_limit_mb = Some(256);
                    s.extensions.enable.insert("soap".to_owned());
                }),
                |target| {
                    seen.borrow_mut().push(target.clone());
                    Ok(())
                },
            )
            .await
            .unwrap();

            assert_eq!(
                seen.into_inner(),
                [PhpCheckTarget {
                    ini: config::php_ini_path(paths, "8.5"),
                    php: root.join("bin").join("php"),
                    extensions: vec!["curl".into(), "opcache".into(), "soap".into()],
                }]
            );
            assert_eq!(fake.running, set(&["php-8-5", "nginx"]));
        });
    }
}
