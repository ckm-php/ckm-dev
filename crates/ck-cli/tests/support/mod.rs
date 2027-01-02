//! Shared helpers for `ck`'s integration tests. Every `ck` runs with its own `CK_DEV_HOME`,
//! checked to be a debug build in an isolated profile before anything starts.

mod process;
mod temp;

use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read};
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use ck_core::ipc::endpoint::Endpoint;
use ck_core::ipc::protocol::ServiceStatus;
use ck_core::layout;
use ck_core::paths::{DATA_VAR, HOME_VAR, Profile};
use ck_core::service::{ServiceId, StopSignal};
use ck_core::supervisor::registry::{DevService, DevServicesFile, DevStop, DevStopCommand};
use ck_core::{ErrorBody, ErrorCode, Paths};
use serde::de::DeserializeOwned;
use serde_json::Value;

pub use self::process::Proc;
use self::temp::{TempRoot, is_inside};

const CK_DEADLINE: Duration = Duration::from_secs(30);

const PIPE_WAIT: Duration = Duration::from_secs(5);

const SUPERVISOR_WAIT: Duration = Duration::from_secs(15);

const POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Held across spawns and binds: macOS lacks atomic close-on-exec, so children could inherit
/// another test's pipes.
static SPAWN_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Program {
    Ck,
    TestService,
}

impl Program {
    pub fn path(self) -> &'static Path {
        Path::new(match self {
            Self::Ck => env!("CARGO_BIN_EXE_ck"),
            Self::TestService => env!("CARGO_BIN_EXE_ck-test-service"),
        })
    }
}

pub fn spawn(command: &mut Command) -> io::Result<Child> {
    with_spawn_guard(|| command.spawn())
}

pub fn hold_port() -> TcpListener {
    with_spawn_guard(|| {
        TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind a free loopback port")
    })
}

pub fn with_spawn_guard<T>(operation: impl FnOnce() -> T) -> T {
    let _guard = SPAWN_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    operation()
}

/// Held together so no port is handed out twice.
pub fn free_ports<const N: usize>() -> [u16; N] {
    let listeners: [TcpListener; N] = std::array::from_fn(|_| hold_port());
    listeners.map(|listener| listener.local_addr().expect("read a free port").port())
}

/// Stopped by SIGTERM on Unix, `--stop` on Windows.
pub fn dummy(id: &str, port: u16) -> DevService {
    let program = Program::TestService.path().to_path_buf();
    let port_arg = port.to_string();
    let stop = if cfg!(windows) {
        DevStop::Command(DevStopCommand {
            program: program.clone(),
            args: vec!["--stop".to_owned(), "--port".to_owned(), port_arg.clone()],
        })
    } else {
        DevStop::Signal(StopSignal::Term)
    };
    DevService {
        id: ServiceId::new(id).unwrap_or_else(|error| panic!("{error}")),
        program,
        args: vec!["--port".to_owned(), port_arg],
        env: Vec::new(),
        port,
        stop,
        protected: false,
        ready_timeout_ms: 10_000,
        stop_timeout_ms: 5_000,
        restart: None,
    }
}

pub fn wait_until(limit: Duration, what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + limit;
    while !done() {
        assert!(
            Instant::now() < deadline,
            "gave up after {limit:?} waiting for {what}"
        );
        thread::sleep(POLL_INTERVAL);
    }
}

pub struct CkOutput {
    args: String,
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl fmt::Display for CkOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "`ck {}` exited with {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            self.args, self.code, self.stdout, self.stderr
        )
    }
}

impl CkOutput {
    fn document(&self) -> Result<Value, String> {
        let document: Value = serde_json::from_str(&self.stdout)
            .map_err(|error| format!("expected one JSON document ({error}) from {self}"))?;
        if document["schema"].as_u64() != Some(1) {
            return Err(format!("expected schema 1 from {self}"));
        }
        Ok(document)
    }

    fn success(&self) -> Result<Value, String> {
        let document = self.document()?;
        if self.code != Some(0) || document["ok"].as_bool() != Some(true) {
            return Err(format!("expected success from {self}"));
        }
        Ok(document)
    }
}

#[derive(Debug)]
pub struct Status {
    pub supervisor: Option<u32>,
    pub services: Vec<ServiceStatus>,
}

impl Status {
    pub fn service(&self, id: &str) -> ServiceStatus {
        self.services
            .iter()
            .find(|service| service.id.as_str() == id)
            .cloned()
            .unwrap_or_else(|| panic!("no service {id} in {self:?}"))
    }
}

/// Drop stops the supervisor and services, checks identity, then removes the folders.
pub struct TestProfile {
    paths: Paths,
    /// Private `/tmp` socket folder when the data path is too long.
    fallback_dir: Option<PathBuf>,
    supervisor: Option<Child>,
    supervisor_outputs: Vec<PathBuf>,
    /// Identities for the drop guard; Windows reuses pids, so it asks the supervisor instead.
    #[cfg(unix)]
    seen: Mutex<Vec<Proc>>,
    /// Last, so it is removed after everything else.
    root: TempRoot,
}

impl TestProfile {
    pub fn new(services: Vec<DevService>) -> Self {
        if !cfg!(debug_assertions) {
            panic!("a test profile needs a debug build: a release build ignores CK_DEV_HOME");
        }
        let root = TempRoot::create();

        // Check debug build and isolated profile before creating anything.
        let output =
            run_ck(root.path(), &["paths", "--json"]).unwrap_or_else(|error| panic!("{error}"));
        let document = output.success().unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(document["build"].as_str(), Some("debug"), "{output}");
        assert_eq!(document["profile"].as_str(), Some("isolated"), "{output}");
        let path_of = |field: &str| {
            PathBuf::from(
                document[field]
                    .as_str()
                    .unwrap_or_else(|| panic!("no {field} path from {output}")),
            )
        };
        let (home, data) = (path_of("home"), path_of("data"));
        assert_eq!(home, root.path(), "{output}");
        assert!(
            is_inside(&data, root.path()),
            "the data folder must be inside {}: {output}",
            root.path().display()
        );

        let paths = Paths {
            home,
            data,
            profile: Profile::Isolated,
        };
        // Includes the Windows DACL.
        layout::ensure(&paths).unwrap_or_else(|error| panic!("cannot create the profile: {error}"));
        let file = serde_json::to_vec_pretty(&DevServicesFile { services })
            .expect("encode dev-services.json");
        layout::write_atomic(&paths.dev_services_file(), &file)
            .unwrap_or_else(|error| panic!("cannot write dev-services.json: {error}"));
        let fallback_dir = Endpoint::locate(&paths.data)
            .unwrap_or_else(|error| panic!("cannot locate the endpoint: {error}"))
            .and_then(|endpoint| endpoint.fallback_dir);

        Self {
            paths,
            fallback_dir,
            supervisor: None,
            supervisor_outputs: Vec::new(),
            #[cfg(unix)]
            seen: Mutex::new(Vec::new()),
            root,
        }
    }

    pub fn paths(&self) -> &Paths {
        &self.paths
    }

    pub fn ck(&self, args: &[&str]) -> CkOutput {
        run_ck(self.root.path(), args).unwrap_or_else(|error| panic!("{error}"))
    }

    pub fn ok(&self, args: &[&str]) -> Value {
        self.ck(args)
            .success()
            .unwrap_or_else(|error| panic!("{error}"))
    }

    pub fn fails(&self, args: &[&str], code: ErrorCode) -> ErrorBody {
        let output = self.ck(args);
        assert_eq!(output.code, Some(i32::from(code.exit_code())), "{output}");
        let document = output.document().unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(document["ok"].as_bool(), Some(false), "{output}");
        let error: ErrorBody =
            parse(&document["error"]).unwrap_or_else(|error| panic!("{error}: {output}"));
        assert_eq!(error.code, code, "{output}");
        error
    }

    /// Never starts a supervisor.
    pub fn status(&self) -> Status {
        let status = self.read_status().unwrap_or_else(|error| panic!("{error}"));
        self.remember(&status);
        status
    }

    pub fn start(&self, id: &str) -> ServiceStatus {
        self.service_command("start", id)
    }

    pub fn stop(&self, id: &str) -> ServiceStatus {
        self.service_command("stop", id)
    }

    pub fn process(&self, pid: u32, program: Program) -> Proc {
        Proc::observe(pid, program).unwrap_or_else(|| panic!("process {pid} is not running"))
    }

    pub fn run_supervisor(&mut self) {
        self.run_supervisor_with(|_| {});
    }

    /// Lets tests prove what a service does not inherit.
    pub fn run_supervisor_with(&mut self, configure: impl FnOnce(&mut Command)) {
        assert!(self.supervisor.is_none(), "a supervisor child already runs");
        let output = self
            .root
            .path()
            .join(format!("supervisor-{}.out", self.supervisor_outputs.len()));
        let file = File::create(&output)
            .unwrap_or_else(|error| panic!("cannot create {}: {error}", output.display()));
        let file_for_errors = file.try_clone().expect("share the output file");
        self.supervisor_outputs.push(output);
        let mut command = ck_command(self.root.path(), &["supervisor", "run"]);
        command
            .stdin(Stdio::null())
            .stdout(file)
            .stderr(file_for_errors);
        configure(&mut command);
        let child = spawn(&mut command)
            .unwrap_or_else(|error| panic!("cannot run the supervisor: {error}"));
        let pid = child.id();
        self.supervisor = Some(child);

        let deadline = Instant::now() + SUPERVISOR_WAIT;
        while self.status().supervisor != Some(pid) {
            let exited = self
                .supervisor
                .as_mut()
                .and_then(|child| child.try_wait().ok().flatten());
            if let Some(exit) = exited {
                panic!("the supervisor exited ({exit}) before it answered");
            }
            assert!(
                Instant::now() < deadline,
                "the supervisor did not answer within {SUPERVISOR_WAIT:?}"
            );
            thread::sleep(POLL_INTERVAL);
        }
    }

    pub fn supervisor_log(&self) -> String {
        self.supervisor_outputs
            .iter()
            .map(|output| fs::read_to_string(output).unwrap_or_default())
            .collect()
    }

    /// The test's own supervisor's exit, within `limit`.
    #[cfg(windows)]
    pub fn wait_for_supervisor_exit(&mut self, limit: Duration) -> std::process::ExitStatus {
        let child = self
            .supervisor
            .as_mut()
            .expect("the test runs a supervisor");
        let mut exit = None;
        wait_until(limit, "the supervisor to exit", || {
            exit = child.try_wait().expect("check the supervisor");
            exit.is_some()
        });
        self.supervisor = None;
        exit.expect("the supervisor exited")
    }

    /// As a crash would; services are not asked to stop.
    pub fn kill_supervisor(&mut self) {
        let mut child = self.supervisor.take().expect("the test runs a supervisor");
        child.kill().expect("kill the supervisor");
        child.wait().expect("reap the supervisor");
    }

    fn service_command(&self, command: &str, id: &str) -> ServiceStatus {
        let document = self.ok(&[command, id, "--json"]);
        let service: ServiceStatus =
            parse(&document["service"]).unwrap_or_else(|error| panic!("{error}"));
        if let Some(pid) = service.pid {
            self.remember_pid(pid, Program::TestService);
        }
        service
    }

    fn read_status(&self) -> Result<Status, String> {
        let document = run_ck(self.root.path(), &["status", "--json"])?.success()?;
        let supervisor = match &document["supervisor"] {
            Value::Null => None,
            supervisor => Some(parse(&supervisor["pid"])?),
        };
        let services = parse(&document["services"])?;
        Ok(Status {
            supervisor,
            services,
        })
    }

    fn remember(&self, status: &Status) {
        if let Some(pid) = status.supervisor {
            self.remember_pid(pid, Program::Ck);
        }
        for pid in status.services.iter().filter_map(|service| service.pid) {
            self.remember_pid(pid, Program::TestService);
        }
    }

    #[cfg(unix)]
    fn remember_pid(&self, pid: u32, program: Program) {
        let Some(process) = Proc::observe(pid, program) else {
            return;
        };
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        if !seen.contains(&process) {
            seen.push(process);
        }
    }

    #[cfg(windows)]
    fn remember_pid(&self, _pid: u32, _program: Program) {}

    /// Only while the pid still shows the seen identity.
    #[cfg(unix)]
    fn kill_leftovers(&mut self) {
        use ck_core::service::record;

        let recorded = record::scan(&self.paths)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|scanned| scanned.record)
            .filter_map(|record| Proc::from_record(&record));
        let seen = self.seen.get_mut().unwrap_or_else(PoisonError::into_inner);
        for process in seen.iter().cloned().chain(recorded) {
            process.kill();
        }
    }

    /// Windows reuses pids, so kill only what a supervisor reports, after an image check.
    #[cfg(windows)]
    fn kill_leftovers(&mut self) {
        let Ok(status) = self.read_status() else {
            return;
        };
        let services = status
            .services
            .iter()
            .filter_map(|service| service.pid)
            .map(|pid| (pid, Program::TestService));
        let supervisor = status.supervisor.map(|pid| (pid, Program::Ck));
        for (pid, program) in services.chain(supervisor) {
            if let Some(process) = Proc::observe(pid, program) {
                process.kill();
            }
        }
    }

    fn print_logs(&self) {
        let mut files = vec![self.paths.supervisor_log()];
        files.extend(self.supervisor_outputs.iter().cloned());
        if let Ok(entries) = fs::read_dir(self.paths.logs_dir().join("services")) {
            files.extend(entries.flatten().map(|entry| entry.path()));
        }
        for file in files {
            if let Ok(text) = fs::read_to_string(&file) {
                eprintln!("--- {} ---\n{text}", file.display());
            }
        }
    }
}

impl Drop for TestProfile {
    fn drop(&mut self) {
        if thread::panicking() {
            self.print_logs();
        }
        // Errors ignored: no supervisor may be running.
        if let Ok(status) = self.read_status() {
            self.remember(&status);
        }
        // 1. Services, then the supervisor.
        let _ = run_ck(self.root.path(), &["supervisor", "stop"]);
        // 2. The test's own supervisor.
        if let Some(mut child) = self.supervisor.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        // 3. Leftover services.
        self.kill_leftovers();
        // 4. The `/tmp` socket folder.
        if let Some(dir) = &self.fallback_dir {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

/// Without any `CK_DEV_DATA` from our environment.
fn ck_command(home: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(Program::Ck.path());
    command.args(args).env(HOME_VAR, home).env_remove(DATA_VAR);
    command
}

/// Fails on timeout, or if a child keeps the pipes open.
fn run_ck(home: &Path, args: &[&str]) -> Result<CkOutput, String> {
    let shown = args.join(" ");
    let mut command = ck_command(home, args);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child =
        spawn(&mut command).map_err(|error| format!("cannot run `ck {shown}`: {error}"))?;
    let stdout = read_in_background(child.stdout.take());
    let stderr = read_in_background(child.stderr.take());

    let deadline = Instant::now() + CK_DEADLINE;
    let timed_out = loop {
        match child.try_wait() {
            Ok(None) if Instant::now() < deadline => thread::sleep(POLL_INTERVAL),
            Ok(None) => break true,
            Ok(Some(_)) | Err(_) => break false,
        }
    };
    if timed_out {
        let _ = child.kill();
    }
    let status = child
        .wait()
        .map_err(|error| format!("cannot wait for `ck {shown}`: {error}"))?;
    if timed_out {
        return Err(format!(
            "`ck {shown}` did not finish within {CK_DEADLINE:?}"
        ));
    }

    let still_open = || {
        format!(
            "`ck {shown}` exited ({status}), but its output stayed open: a process it started \
             inherited it"
        )
    };
    let stdout = stdout.recv_timeout(PIPE_WAIT).map_err(|_| still_open())?;
    let stderr = stderr.recv_timeout(PIPE_WAIT).map_err(|_| still_open())?;
    Ok(CkOutput {
        args: shown,
        code: status.code(),
        stdout,
        stderr,
    })
}

fn read_in_background(pipe: Option<impl Read + Send + 'static>) -> mpsc::Receiver<String> {
    let (sender, receiver) = mpsc::channel();
    if let Some(mut pipe) = pipe {
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes);
            let _ = sender.send(String::from_utf8_lossy(&bytes).into_owned());
        });
    }
    receiver
}

fn parse<T: DeserializeOwned>(value: &Value) -> Result<T, String> {
    serde_json::from_value(value.clone())
        .map_err(|error| format!("unexpected JSON {value}: {error}"))
}
