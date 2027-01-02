//! The supervisor and `ck status`/`start`/`stop` with the dummy service. Debug only: release
//! builds ignore the test profile and would reach real data.
#![cfg(debug_assertions)]

mod support;

use std::fs;
use std::net::{Ipv4Addr, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

use ck_core::ErrorCode;
use ck_core::service::{ServiceId, ServiceState, desired};
use ck_core::supervisor::registry::DevRestart;

use support::{Proc, Program, TestProfile, dummy, free_ports, hold_port, wait_until};

const EXIT_WAIT: Duration = Duration::from_secs(10);

/// Restart on crash in seconds.
fn fast_restarts(min_uptime_ms: u64, first_delay_ms: u64, max_in_window: u32) -> DevRestart {
    DevRestart {
        min_uptime_ms,
        first_delay_ms,
        max_in_window,
        window_ms: 60_000,
    }
}

#[test]
fn start_spawns_one_supervisor_and_supervisor_stop_ends_everything() {
    let [port_one, port_two] = free_ports();
    let profile = TestProfile::new(vec![dummy("one", port_one), dummy("two", port_two)]);

    assert_eq!(
        profile.status().supervisor,
        None,
        "status never starts the supervisor"
    );

    // Both race to start the supervisor; two services, since a second start may be `busy`.
    let (one, two) = thread::scope(|scope| {
        let one = scope.spawn(|| profile.start("one"));
        let two = scope.spawn(|| profile.start("two"));
        (one.join(), two.join())
    });
    let (one, two) = (one.expect("start one"), two.expect("start two"));
    assert_eq!(one.state, ServiceState::Running, "{one:?}");
    assert_eq!(two.state, ServiceState::Running, "{two:?}");

    // Only its own services are reported, so both means one supervisor.
    let status = profile.status();
    let supervisor = status.supervisor.expect("a supervisor runs");
    for started in [&one, &two] {
        let now = status.service(started.id.as_str());
        assert_eq!((now.state, now.pid), (ServiceState::Running, started.pid));
    }
    let supervisor = profile.process(supervisor, Program::Ck);
    let two_service = profile.process(
        two.pid.expect("a running service has a pid"),
        Program::TestService,
    );

    // Records what was left running.
    let mut wanted = desired::load(profile.paths()).unwrap().expect("written");
    wanted.sort();
    assert_eq!(wanted, [one.id.clone(), two.id.clone()]);

    let stopped = profile.stop("one");
    assert_eq!((stopped.state, stopped.pid), (ServiceState::Stopped, None));
    let left_running = vec![two.id.clone()];
    assert_eq!(
        desired::load(profile.paths()).unwrap(),
        Some(left_running.clone())
    );

    // Before `supervisor stop`, which would start it again.
    profile.fails(&["start", "unknown", "--json"], ErrorCode::UnknownService);

    let stopped = profile.ok(&["supervisor", "stop", "--json"]);
    assert_eq!(stopped["was_running"].as_bool(), Some(true), "{stopped}");
    wait_until(EXIT_WAIT, "the supervisor and its service to exit", || {
        !supervisor.is_alive() && !two_service.is_alive()
    });
    assert_eq!(profile.status().supervisor, None);
    // Shutdown keeps the list.
    assert_eq!(desired::load(profile.paths()).unwrap(), Some(left_running));
}

#[test]
fn supervisor_stop_completes_when_a_replacement_answers_hello() {
    use ck_core::ipc::endpoint::Endpoint;
    use ck_core::ipc::protocol::{Empty, HelloReply, PROTOCOL, Request, Response};
    use ck_core::ipc::transport::Listener;
    use ck_core::ipc::{MAX_REQUEST_BYTES, MAX_RESPONSE_BYTES};
    use ck_core::paths::BuildKind;
    use ck_core::supervisor::lock::InstanceLock;

    let profile = TestProfile::new(vec![]);
    let endpoint = Endpoint::locate(&profile.paths().data).unwrap().unwrap();
    let lock = InstanceLock::try_acquire(profile.paths()).unwrap().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    thread::scope(|scope| {
        // One real listener; only the pid changes, so there is no gap.
        let _runtime = runtime.enter();
        let mut listener = support::with_spawn_guard(|| Listener::bind(&endpoint, &lock)).unwrap();
        let stop = scope.spawn(|| profile.ok(&["supervisor", "stop", "--json"]));
        runtime
            .block_on(tokio::time::timeout(EXIT_WAIT, async {
                let mut hello = HelloReply {
                    protocol: PROTOCOL + 1,
                    version: "0.1.0".to_owned(),
                    pid: 42,
                    build: BuildKind::Debug,
                    data_dir: endpoint.data.clone(),
                };
                for exchange in ["shutdown", "same-pid probe", "replacement probe"] {
                    let mut connection = listener.accept().await.unwrap();
                    let request = connection.recv::<Request>(MAX_REQUEST_BYTES).await.unwrap();
                    assert!(
                        matches!(request, Some(Request::Hello { .. })),
                        "{exchange}: {request:?}"
                    );
                    connection
                        .send(&Response::Ok(&hello), MAX_RESPONSE_BYTES)
                        .await
                        .unwrap();
                    if exchange == "shutdown" {
                        assert_eq!(
                            connection.recv::<Request>(MAX_REQUEST_BYTES).await.unwrap(),
                            Some(Request::Shutdown {})
                        );
                        connection
                            .send(&Response::Ok(Empty {}), MAX_RESPONSE_BYTES)
                            .await
                            .unwrap();
                    }
                    assert_eq!(
                        connection.recv::<Request>(MAX_REQUEST_BYTES).await.unwrap(),
                        None
                    );
                    if exchange == "same-pid probe" {
                        hello.pid += 1;
                    }
                }
            }))
            .expect("ck completes all three exchanges");
        // Keep listening until stop returns.
        let stopped = stop.join().unwrap();
        assert_eq!(stopped["was_running"].as_bool(), Some(true), "{stopped}");
        listener.close().unwrap();
    });
}

#[tokio::test]
async fn supervisor_serves_fresh_clients_during_a_protected_shutdown() {
    use ck_core::client;
    use ck_core::ipc::endpoint::Endpoint;
    use ck_core::ipc::protocol::{Empty, Request, Response};
    use ck_core::ipc::transport::{Connection, handshake};
    use ck_core::ipc::{MAX_REQUEST_BYTES, MAX_RESPONSE_BYTES};
    use tokio::time::{sleep, timeout};

    let [guarded_port, other_port] = free_ports();
    let mut guarded = dummy("guarded", guarded_port);
    guarded.protected = true;
    guarded.stop_timeout_ms = 8_000;
    guarded.args.push("--ignore-stop".to_owned());
    let mut profile = TestProfile::new(vec![dummy("other", other_port), guarded]);
    profile.run_supervisor();
    let running = profile.start("guarded");
    let guarded = profile.process(running.pid.unwrap(), Program::TestService);
    let log_path = profile.paths().service_log(&running.id);
    let endpoint = Endpoint::locate(&profile.paths().data).unwrap().unwrap();

    let (mut first, original_pid) = timeout(Duration::from_secs(3), async {
        let mut first = Connection::open(&endpoint).await.unwrap();
        let hello = handshake(&mut first, &endpoint).await.unwrap();
        first
            .send(&Request::Shutdown {}, MAX_REQUEST_BYTES)
            .await
            .unwrap();
        (first, hello.pid)
    })
    .await
    .expect("the first client sends shutdown");

    timeout(Duration::from_secs(4), async {
        // The graceful stop reached the service.
        while !fs::read_to_string(&log_path).is_ok_and(|log| log.contains("ignored stop")) {
            sleep(Duration::from_millis(20)).await;
        }
        let mut fresh = client::connect(profile.paths()).await.expect("fresh hello");
        assert_eq!(fresh.hello().pid, original_pid);
        let status = fresh.status().await.expect("fresh status");
        assert!(status.services.iter().any(|service| {
            service.id == running.id && service.state == ServiceState::Stopping
        }));
        let error = fresh.start("other").await.expect_err("start is refused");
        assert_eq!(error.code(), ErrorCode::SupervisorUnavailable);
        assert!(error.to_string().contains("it is shutting down"), "{error}");
        let error = client::shutdown(profile.paths())
            .await
            .expect_err("the second shutdown is refused");
        assert_eq!(error.code(), ErrorCode::SupervisorUnavailable);
        assert!(
            error
                .to_string()
                .contains("a shutdown is already in progress"),
            "{error}"
        );
    })
    .await
    .expect("fresh requests finish while the protected stop is pending");

    let error = timeout(EXIT_WAIT, first.recv::<Response<Empty>>(MAX_RESPONSE_BYTES))
        .await
        .expect("the first shutdown finishes")
        .unwrap()
        .expect("the first requester gets a reply")
        .into_result()
        .expect_err("the protected service did not stop");
    drop(first);
    assert_eq!(error.code, ErrorCode::StopFailed);
    assert!(guarded.is_alive(), "shutdown killed a protected service");

    timeout(Duration::from_secs(3), async {
        let mut fresh = client::connect(profile.paths())
            .await
            .expect("hello after failure");
        assert_eq!(fresh.hello().pid, original_pid);
        fresh.status().await.expect("status after failure");
        assert_eq!(
            fresh
                .start("other")
                .await
                .expect("start after failure")
                .state,
            ServiceState::Running
        );
    })
    .await
    .expect("the supervisor resumes serving after a failed shutdown");

    // Test-owned only.
    guarded.kill();
    wait_until(EXIT_WAIT, "the protected service to exit", || {
        !guarded.is_alive()
    });
}

/// Data folder as cwd, no `PATH`, only the spec's environment.
#[test]
fn services_get_the_data_folder_and_no_inherited_path() {
    const SENTINEL: &str = "ck-test-inherited-path-sentinel";
    let [port] = free_ports();
    let mut service = dummy("env", port);
    service.args.push("--report-env".to_owned());
    service.env = vec![("CK_TEST_EXTRA".to_owned(), "from-spec".to_owned())];
    #[cfg(windows)]
    {
        use ck_core::supervisor::registry::{DevStop, DevStopCommand};
        service.stop = DevStop::Command(DevStopCommand {
            program: service.program.clone(),
            args: vec![
                "--stop".to_owned(),
                "--port".to_owned(),
                port.to_string(),
                "--report-env".to_owned(),
            ],
        });
    }
    let mut profile = TestProfile::new(vec![service]);
    let supervisor_cwd = profile.paths().home.clone();
    profile.run_supervisor_with(|command| {
        command.current_dir(&supervisor_cwd).env("PATH", SENTINEL);
    });
    profile.start("env");

    let id = ServiceId::new("env").expect("a valid id");
    // macOS temp is `/private/var`.
    #[cfg(target_os = "macos")]
    let expected_data = profile
        .paths()
        .data
        .canonicalize()
        .unwrap_or_else(|error| panic!("cannot resolve the data folder: {error}"));
    #[cfg(not(target_os = "macos"))]
    let expected_data = profile.paths().data.clone();
    let log_path = profile.paths().service_log(&id);
    let read_log = || {
        fs::read_to_string(&log_path)
            .unwrap_or_else(|error| panic!("cannot read {}: {error}", log_path.display()))
    };
    let log = read_log();
    assert!(
        log.contains(&format!("cwd={}", expected_data.display())),
        "the service runs in the data folder: {log}"
    );
    assert!(log.contains("path=<unset>"), "PATH is not inherited: {log}");
    assert!(
        !log.contains(SENTINEL),
        "the supervisor PATH did not leak: {log}"
    );
    assert!(
        log.contains("extra=from-spec"),
        "spec.env still applies: {log}"
    );

    #[cfg(windows)]
    {
        profile.stop("env");
        wait_until(Duration::from_secs(5), "the stop command's report", || {
            let log = read_log();
            log.contains("stop-cwd=") && log.contains("stop-path=")
        });
        let log = read_log();
        assert!(
            log.contains(&format!("stop-cwd={}", expected_data.display())),
            "the stop command runs in the data folder: {log}"
        );
        assert!(
            log.contains("stop-path=<unset>"),
            "the stop command does not inherit PATH: {log}"
        );
    }
}

#[test]
fn a_busy_port_fails_the_start_and_is_never_reassigned() {
    let listener = hold_port();
    let port = listener.local_addr().expect("read the held port").port();
    let mut profile = TestProfile::new(vec![dummy("svc", port)]);
    profile.run_supervisor();

    let error = profile.fails(&["start", "svc", "--json"], ErrorCode::PortInUse);
    assert!(
        error.message.contains(&port.to_string()),
        "the message names the port: {error:?}"
    );
    let service = profile.status().service("svc");
    assert_eq!(
        (service.state, service.pid, service.port),
        (ServiceState::Stopped, None, port)
    );

    // Our listener still holds the port.
    let _client =
        TcpStream::connect((Ipv4Addr::LOCALHOST, port)).expect("connect to the test's listener");
    listener
        .accept()
        .expect("the test's listener still accepts");
}

fn crash_supervisor_with_a_running_service(protected: bool) -> (TestProfile, Proc) {
    let [port] = free_ports();
    let mut service = dummy("svc", port);
    service.protected = protected;
    let mut profile = TestProfile::new(vec![service]);
    profile.run_supervisor();
    let started = profile.start("svc");
    assert_eq!(started.state, ServiceState::Running, "{started:?}");
    let service = profile.process(
        started.pid.expect("a running service has a pid"),
        Program::TestService,
    );
    profile.kill_supervisor();
    (profile, service)
}

#[cfg(unix)]
#[test]
fn a_new_supervisor_adopts_a_surviving_service_even_with_a_stale_executable_path() {
    use std::path::PathBuf;

    use ck_core::service::record::{self, ServiceRecord};

    let (mut profile, service) = crash_supervisor_with_a_running_service(false);
    assert!(
        service.is_alive(),
        "the service must outlive the supervisor"
    );

    let file = profile
        .paths()
        .record_file(&ServiceId::new("svc").expect("a valid id"));
    let mut record: ServiceRecord =
        serde_json::from_slice(&fs::read(file).expect("read the surviving record"))
            .expect("decode the surviving record");
    record.identity.as_mut().expect("a Unix identity").exe =
        Some(PathBuf::from("/not/the/same/executable"));
    record::write(profile.paths(), &record).expect("write the stale executable path");

    profile.run_supervisor();
    let adopted = profile.status().service("svc");
    assert_eq!(
        (adopted.state, adopted.pid, adopted.adopted),
        (ServiceState::Running, Some(service.pid()), true)
    );

    let stopped = profile.stop("svc");
    assert_eq!(stopped.state, ServiceState::Stopped, "{stopped:?}");
    wait_until(EXIT_WAIT, "the adopted service to exit", || {
        !service.is_alive()
    });
}

#[cfg(windows)]
#[test]
fn services_end_with_a_crashed_supervisor_and_their_records_are_deleted() {
    let (mut profile, service) = crash_supervisor_with_a_running_service(false);
    wait_until(EXIT_WAIT, "the service to end with its Job", || {
        !service.is_alive()
    });
    let record = profile
        .paths()
        .record_file(&ServiceId::new("svc").expect("a valid id"));
    assert!(record.exists(), "the crashed supervisor left its record");

    profile.run_supervisor();
    assert!(
        !record.exists(),
        "the new supervisor deletes the stale record"
    );
    let service = profile.status().service("svc");
    assert_eq!(
        (service.state, service.pid, service.adopted),
        (ServiceState::Stopped, None, false)
    );
}

/// Ends a protected test service the supervisor no longer tracks, only when the test fails
/// (Windows reuses pids, so a passing test checks its exit instead).
#[cfg(windows)]
struct EndIfFailed(Proc);

#[cfg(windows)]
impl Drop for EndIfFailed {
    fn drop(&mut self) {
        if thread::panicking() {
            self.0.kill();
        }
    }
}

/// D20 on Windows: a protected service outlives a crashed supervisor in its named Job; the next
/// supervisor adopts it and stops it with its stop command.
#[cfg(windows)]
#[test]
fn a_new_supervisor_adopts_a_surviving_protected_service() {
    let (mut profile, service) = crash_supervisor_with_a_running_service(true);
    let service = EndIfFailed(service);
    assert!(
        service.0.is_alive(),
        "a protected service must outlive the supervisor"
    );

    profile.run_supervisor();
    let adopted = profile.status().service("svc");
    assert_eq!(
        (adopted.state, adopted.pid, adopted.adopted),
        (ServiceState::Running, Some(service.0.pid()), true)
    );
    assert!(
        profile.supervisor_log().contains("adopted svc"),
        "{}",
        profile.supervisor_log()
    );

    let stopped = profile.stop("svc");
    assert_eq!(
        (stopped.state, stopped.pid, stopped.adopted),
        (ServiceState::Stopped, None, false),
        "{stopped:?}"
    );
    wait_until(EXIT_WAIT, "the adopted service to exit", || {
        !service.0.is_alive()
    });

    // Nothing the supervisor held keeps the Job's name, so a new Job of that name can be made.
    let started = profile.start("svc");
    assert_eq!(
        (started.state, started.adopted),
        (ServiceState::Running, false),
        "{started:?}"
    );
    assert_eq!(profile.stop("svc").state, ServiceState::Stopped);
}

/// D20 on Windows: the stop event, which sign-out and shutdown reach through the same shutdown,
/// stops every service through its stop command (never ending it) and ends the supervisor, whose
/// event and Jobs go with it.
#[cfg(windows)]
#[test]
fn the_stop_event_stops_every_service_gracefully_and_ends_the_supervisor() {
    use ck_core::ipc::endpoint::{self, Endpoint};

    let [protected_port, plain_port] = free_ports();
    let mut protected = dummy("protected", protected_port);
    protected.protected = true;
    let mut profile = TestProfile::new(vec![protected, dummy("plain", plain_port)]);
    profile.run_supervisor();
    let mut services = Vec::new();
    for id in ["protected", "plain"] {
        let started = profile.start(id);
        assert_eq!(started.state, ServiceState::Running, "{started:?}");
        let pid = started.pid.expect("a running service has a pid");
        services.push((
            EndIfFailed(profile.process(pid, Program::TestService)),
            profile.paths().service_log(&started.id),
        ));
    }

    let endpoint = Endpoint::locate(&profile.paths().data).unwrap().unwrap();
    let sid = ck_sys::windows::current_user_sid().expect("read the current user's SID");
    let name = endpoint::stop_event_name(&endpoint.data, &sid);
    assert!(
        ck_sys::windows::signal_event(&name).expect("signal the stop event"),
        "the supervisor made no stop event named {name}"
    );

    let exit = profile.wait_for_supervisor_exit(EXIT_WAIT);
    assert!(exit.success(), "{exit}\n{}", profile.supervisor_log());
    assert!(
        profile
            .supervisor_log()
            .contains("shutting down: the stop event received"),
        "{}",
        profile.supervisor_log()
    );
    for (service, log) in &services {
        wait_until(EXIT_WAIT, "the service to exit", || !service.0.is_alive());
        let log = fs::read_to_string(log).expect("read the service log");
        assert!(
            log.contains("stopping (stop message)"),
            "stopped by its stop command, not ended: {log}"
        );
    }
    assert!(
        !ck_sys::windows::signal_event(&name).expect("look for the stop event"),
        "the stop event ends with the supervisor"
    );
    let mut wanted = desired::load(profile.paths()).unwrap().expect("written");
    wanted.sort();
    assert_eq!(
        wanted,
        ["plain", "protected"].map(|id| ServiceId::new(id).expect("a valid id")),
        "the next launch brings both back"
    );

    // Nothing keeps the protected Job's name: a new supervisor starts it in a Job of that name.
    profile.run_supervisor();
    let started = profile.start("protected");
    assert_eq!(
        (started.state, started.adopted),
        (ServiceState::Running, false),
        "{started:?}"
    );
    assert_eq!(profile.stop("protected").state, ServiceState::Stopped);
}

/// A record that does not match is deleted as stale and nothing is adopted or ended: first the
/// surviving service's pid with another creation time, then a live process of ours outside the
/// service's Job.
#[cfg(windows)]
#[test]
fn a_forged_record_is_refused_and_no_process_is_touched_on_windows() {
    use std::process::{Child, Command, Stdio};

    use ck_core::service::identity;
    use ck_core::service::record::{self, ServiceRecord};

    struct OwnChild(Child);

    impl Drop for OwnChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let (mut profile, service) = crash_supervisor_with_a_running_service(true);
    let service = EndIfFailed(service);
    let id = ServiceId::new("svc").expect("a valid id");
    let file = profile.paths().record_file(&id);
    let real: ServiceRecord =
        serde_json::from_slice(&fs::read(&file).expect("read the surviving record"))
            .expect("decode the surviving record");
    let refused = |profile: &mut TestProfile, reason: &str| {
        profile.run_supervisor();
        assert!(!file.exists(), "the forged record is deleted");
        let status = profile.status().service("svc");
        assert_eq!(
            (status.state, status.pid, status.adopted),
            (ServiceState::Stopped, None, false)
        );
        let log = profile.supervisor_log();
        assert!(log.contains(reason), "{log}");
        profile.kill_supervisor();
    };

    let mut forged = real.clone();
    let recorded = forged.identity.as_mut().expect("a Windows identity");
    recorded.start_time = recorded.start_time.wrapping_add(1);
    record::write(profile.paths(), &forged).expect("write the forged record");
    refused(&mut profile, "it started at a different time");
    assert!(service.0.is_alive(), "the surviving service was ended");

    let [other_port] = free_ports();
    let mut stranger = OwnChild(
        support::spawn(
            Command::new(Program::TestService.path())
                .args(["--port", &other_port.to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null()),
        )
        .expect("run a process outside the Job"),
    );
    let pid = stranger.0.id();
    let outside = ServiceRecord {
        pid,
        identity: Some(
            identity::read(pid)
                .expect("read the process's identity")
                .expect("the process runs"),
        ),
        ..real
    };
    record::write(profile.paths(), &outside).expect("write the forged record");
    refused(&mut profile, "it is not in its Job");
    assert!(
        stranger.0.try_wait().expect("check the process").is_none(),
        "a process outside the Job was ended"
    );
    assert!(service.0.is_alive(), "the surviving service was ended");

    // Test-owned only.
    service.0.kill();
    wait_until(EXIT_WAIT, "the surviving service to exit", || {
        !service.0.is_alive()
    });
}

#[cfg(unix)]
#[test]
fn a_forged_record_is_discarded_and_its_process_never_signalled() {
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command};

    use ck_core::service::identity::{self, ProcessIdentity};
    use ck_core::service::record::{self, RECORD_SCHEMA, ServiceRecord};
    use ck_sys::unix::Pid;

    /// Reaped even when an assertion fails.
    struct OwnChild(Child);

    impl Drop for OwnChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let [port] = free_ports();
    let mut profile = TestProfile::new(vec![dummy("svc", port)]);
    let mut sleeper = OwnChild(
        support::spawn(Command::new("sleep").arg("300").process_group(0)).expect("run sleep"),
    );
    let pid = Pid::new(sleeper.0.id()).expect("a child's pid");
    let real = identity::read(pid)
        .expect("read the child's identity")
        .expect("the child runs");

    // Same id and port; only the start time differs.
    let id = ServiceId::new("svc").expect("a valid id");
    let forged = ServiceRecord {
        schema: RECORD_SCHEMA,
        service: id.clone(),
        port,
        pid: pid.get(),
        identity: Some(ProcessIdentity {
            start_time: real.start_time.wrapping_add(1),
            ..real
        }),
    };
    record::write(profile.paths(), &forged).expect("write the forged record");

    profile.run_supervisor();

    assert!(
        !profile.paths().record_file(&id).exists(),
        "the forged record is deleted"
    );
    let service = profile.status().service("svc");
    assert_eq!(
        (service.state, service.pid, service.adopted),
        (ServiceState::Stopped, None, false)
    );
    assert!(
        sleeper.0.try_wait().expect("check the child").is_none(),
        "the test's own child was signalled"
    );
}

#[test]
fn a_service_that_ignores_stop_is_killed_unless_it_is_protected() {
    // Long enough for the Windows stop command within the grace time.
    const GRACE_MS: u64 = 2_000;
    let [plain_port, guarded_port] = free_ports();
    let mut plain = dummy("plain", plain_port);
    let mut guarded = dummy("guarded", guarded_port);
    for service in [&mut plain, &mut guarded] {
        service.args.push("--ignore-stop".to_owned());
        service.stop_timeout_ms = GRACE_MS;
    }
    guarded.protected = true;
    let mut profile = TestProfile::new(vec![plain, guarded]);
    profile.run_supervisor();

    // Killed after the grace time.
    let started = profile.start("plain");
    let plain = profile.process(
        started.pid.expect("a running service has a pid"),
        Program::TestService,
    );
    let asked = Instant::now();
    let stopped = profile.stop("plain");
    assert!(
        asked.elapsed() >= Duration::from_millis(GRACE_MS),
        "it was killed before the grace time"
    );
    assert_eq!(stopped.state, ServiceState::Stopped, "{stopped:?}");
    wait_until(EXIT_WAIT, "the killed service to exit", || {
        !plain.is_alive()
    });
    // The graceful step was reached and ignored.
    let log_file = profile
        .paths()
        .service_log(&ServiceId::new("plain").expect("a valid id"));
    let log = fs::read_to_string(log_file).expect("read the service log");
    assert!(log.contains("ignored stop"), "{log}");

    // Protected: never killed.
    let started = profile.start("guarded");
    let guarded = profile.process(
        started.pid.expect("a running service has a pid"),
        Program::TestService,
    );
    let error = profile.fails(&["stop", "guarded", "--json"], ErrorCode::StopFailed);
    assert!(
        guarded.is_alive(),
        "a protected service was killed: {error:?}"
    );
    let service = profile.status().service("guarded");
    assert_eq!(
        (service.state, service.pid),
        (ServiceState::Stopping, Some(guarded.pid()))
    );

    // So the drop guard can finish.
    guarded.kill();
    wait_until(EXIT_WAIT, "the protected service to exit", || {
        !guarded.is_alive()
    });
}

#[cfg(unix)]
#[test]
fn an_unexpected_leader_exit_kills_its_worker() {
    use std::io::{ErrorKind, Read};

    use ck_sys::unix::{Pid, process_group};

    // Held so the worker cleans up on failure.
    let callback = hold_port();
    callback.set_nonblocking(true).unwrap();
    let worker_port = callback.local_addr().unwrap().port();
    let [port] = free_ports();
    let mut spec = dummy("svc", port);
    spec.args
        .extend(["--spawn-worker-on-port".to_owned(), worker_port.to_string()]);
    let mut profile = TestProfile::new(vec![spec]);
    profile.run_supervisor();
    let started = profile.start("svc");
    let leader = profile.process(started.pid.unwrap(), Program::TestService);

    let mut worker = None;
    wait_until(EXIT_WAIT, "the worker to connect", || {
        match callback.accept() {
            Ok((stream, _)) => {
                worker = Some(stream);
                true
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => false,
            Err(error) => panic!("cannot accept the worker: {error}"),
        }
    });
    let mut worker = worker.unwrap();
    worker.set_nonblocking(false).unwrap();
    worker.set_read_timeout(Some(EXIT_WAIT)).unwrap();
    let mut pid = [0; size_of::<u32>()];
    worker.read_exact(&mut pid).expect("read the worker's pid");
    let pid = Pid::new(u32::from_ne_bytes(pid)).unwrap();
    assert_ne!(pid.get(), leader.pid());
    assert_eq!(process_group(pid).unwrap().get(), leader.pid());

    // Only the leader; the supervisor must clean up the group.
    leader.kill();
    wait_until(EXIT_WAIT, "the supervisor to publish the exit", || {
        profile.status().service("svc").state == ServiceState::Failed
    });
    assert_eq!(worker.read(&mut [0]).expect("worker socket to close"), 0);
    assert!(!profile.paths().record_file(&started.id).exists());
}

/// Unix coverage of the stop-command shape Nginx and MySQL use.
#[cfg(unix)]
#[test]
fn a_stop_command_service_starts_ready_and_stops() {
    use ck_core::supervisor::registry::{DevStop, DevStopCommand};

    let [port] = free_ports();
    let mut service = dummy("commanded", port);
    service.stop = DevStop::Command(DevStopCommand {
        program: service.program.clone(),
        args: vec!["--stop".to_owned(), "--port".to_owned(), port.to_string()],
    });
    let profile = TestProfile::new(vec![service]);
    let started = profile.start("commanded");
    assert_eq!(started.state, ServiceState::Running, "{started:?}");
    let process = profile.process(
        started.pid.expect("a running service has a pid"),
        Program::TestService,
    );

    let stopped = profile.stop("commanded");
    assert_eq!(stopped.state, ServiceState::Stopped, "{stopped:?}");
    wait_until(EXIT_WAIT, "the stopped service to exit", || {
        !process.is_alive()
    });
}

#[test]
fn a_service_that_exits_while_starting_fails_the_start() {
    let [port] = free_ports();
    let mut service = dummy("svc", port);
    // Exits before listening.
    service
        .args
        .extend(["--ready-delay-ms", "5000", "--exit-after-ms", "100"].map(str::to_owned));
    let mut profile = TestProfile::new(vec![service]);
    profile.run_supervisor();

    profile.fails(&["start", "svc", "--json"], ErrorCode::StartFailed);
    let service = profile.status().service("svc");
    assert_eq!((service.state, service.pid), (ServiceState::Failed, None));
}

/// D39: back on a new process, counted; the user's stop clears it.
#[test]
fn a_crash_after_the_minimum_uptime_is_restarted() {
    let [port] = free_ports();
    let mut service = dummy("svc", port);
    service.restart = Some(fast_restarts(300, 200, 5));
    let mut profile = TestProfile::new(vec![service]);
    profile.run_supervisor();
    let started = profile.start("svc");
    let first = profile.process(
        started.pid.expect("a running service has a pid"),
        Program::TestService,
    );
    thread::sleep(Duration::from_millis(600));

    first.kill();

    wait_until(EXIT_WAIT, "the service to come back", || {
        let service = profile.status().service("svc");
        service.state == ServiceState::Running && service.pid.is_some_and(|pid| pid != first.pid())
    });
    let service = profile.status().service("svc");
    assert_eq!(
        (service.restarts, service.restart_at.as_deref()),
        (1, None),
        "{service:?}"
    );
    let log = profile.supervisor_log();
    assert!(log.contains("svc exited unexpectedly ("), "{log}");
    assert!(log.contains("; restart 1 of 5 in 0.2 s"), "{log}");
    let stopped = profile.stop("svc");
    assert_eq!(
        (stopped.state, stopped.restarts),
        (ServiceState::Stopped, 0)
    );
}

/// After the cap it reads as crashed.
#[test]
fn a_crash_loop_gives_up_after_the_cap() {
    let [port] = free_ports();
    let mut service = dummy("svc", port);
    // Runs past the minimum uptime, then exits 3.
    service
        .args
        .extend(["--exit-after-ms", "2000"].map(str::to_owned));
    service.restart = Some(fast_restarts(300, 100, 2));
    let mut profile = TestProfile::new(vec![service]);
    profile.run_supervisor();
    profile.start("svc");

    wait_until(
        Duration::from_secs(20),
        "restart on crash to give up",
        || {
            let service = profile.status().service("svc");
            service.state == ServiceState::Failed
                && service
                    .last_error
                    .as_deref()
                    .is_some_and(|error| error.contains("was not restarted again"))
        },
    );
    let service = profile.status().service("svc");
    assert_eq!(
        (service.restarts, service.restart_at.as_deref(), service.pid),
        (2, None, None),
        "{service:?}"
    );
    let error = service.last_error.unwrap_or_default();
    assert!(
        error.starts_with(
            "it crashed 3 times in 1 minute and was not restarted again (last: exited unexpectedly ("
        ),
        "{error}"
    );
}

#[test]
fn a_stop_while_a_restart_waits_keeps_the_service_stopped() {
    let [port] = free_ports();
    let mut service = dummy("svc", port);
    service.restart = Some(fast_restarts(300, 3_000, 5));
    let mut profile = TestProfile::new(vec![service]);
    profile.run_supervisor();
    let started = profile.start("svc");
    let first = profile.process(
        started.pid.expect("a running service has a pid"),
        Program::TestService,
    );
    thread::sleep(Duration::from_millis(600));
    first.kill();
    wait_until(EXIT_WAIT, "the restart to wait", || {
        profile.status().service("svc").restart_at.is_some()
    });
    let waiting = profile.status().service("svc");
    assert_eq!((waiting.state, waiting.restarts), (ServiceState::Failed, 1));

    let stopped = profile.stop("svc");

    assert_eq!(
        (
            stopped.state,
            stopped.restarts,
            stopped.restart_at.as_deref()
        ),
        (ServiceState::Stopped, 0, None)
    );
    thread::sleep(Duration::from_secs(4));
    let service = profile.status().service("svc");
    assert_eq!((service.state, service.pid), (ServiceState::Stopped, None));
    let id = ServiceId::new("svc").unwrap();
    assert!(
        !desired::load(profile.paths())
            .unwrap()
            .unwrap_or_default()
            .contains(&id)
    );
}

/// Neither counts as a crash.
#[test]
fn an_early_exit_and_a_clean_exit_are_not_restarted() {
    use std::io::Write as _;

    let [early_port, clean_port] = free_ports();
    let mut early = dummy("early", early_port);
    early
        .args
        .extend(["--exit-after-ms", "1000"].map(str::to_owned));
    early.restart = Some(fast_restarts(5_000, 100, 5));
    let mut clean = dummy("clean", clean_port);
    clean.restart = Some(fast_restarts(300, 100, 5));
    let mut profile = TestProfile::new(vec![early, clean]);
    profile.run_supervisor();
    profile.start("early");
    profile.start("clean");
    thread::sleep(Duration::from_millis(600));

    let mut stop = TcpStream::connect((Ipv4Addr::LOCALHOST, clean_port)).expect("connect to clean");
    stop.write_all(b"stop\n").expect("ask clean to stop");
    drop(stop);

    wait_until(EXIT_WAIT, "both services to exit", || {
        let status = profile.status();
        ["early", "clean"]
            .iter()
            .all(|id| status.service(id).state == ServiceState::Failed)
    });
    // Well past a 100 ms restart.
    thread::sleep(Duration::from_millis(800));
    let status = profile.status();
    for id in ["early", "clean"] {
        let service = status.service(id);
        assert_eq!(
            (
                service.state,
                service.pid,
                service.restarts,
                service.restart_at.as_deref()
            ),
            (ServiceState::Failed, None, 0, None),
            "{service:?}"
        );
    }
    let clean = status.service("clean");
    let reason = clean.last_error.as_deref().unwrap_or_default();
    assert!(reason.contains("ended on its own"), "{clean:?}");
}

/// `ck use` restarts the engine and restores what ran.
#[cfg(unix)]
#[test]
fn a_runtime_change_stops_the_engine_around_it_and_brings_back_what_ran() {
    use ck_core::catalog::schema::{RuntimeName, RuntimeVersion};

    let [port] = free_ports();
    let profile = TestProfile::new(vec![dummy("one", port)]);
    let one = profile.start("one");
    assert_eq!(one.state, ServiceState::Running, "{one:?}");
    let before = profile.status().supervisor.expect("a supervisor runs");
    let php = RuntimeName::new("php").unwrap();
    let version = RuntimeVersion::new("8.5.12-ck1").unwrap();
    fs::create_dir_all(profile.paths().runtime_dir(&php, &version)).unwrap();

    let changed = profile.ok(&["use", "php", "8.5.12-ck1", "--json"]);

    assert_eq!(changed["outcome"].as_str(), Some("selected"), "{changed}");
    assert_eq!(
        fs::read_to_string(profile.paths().state_dir().join("php-8.5.active")).unwrap(),
        "8.5.12-ck1\n"
    );
    let after = profile.status();
    let supervisor = after.supervisor.expect("the supervisor is back");
    assert_ne!(supervisor, before, "a new supervisor read the change");
    assert_eq!(after.service("one").state, ServiceState::Running);
}
