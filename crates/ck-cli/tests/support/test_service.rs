//! `ck-test-service`: a dummy service for `ck`'s integration tests.
//!
//! Debug builds only: a release build exits 2 before reading its arguments.
//! It is never shipped.
//!
//! - `--port N`: listen on `127.0.0.1:N` until stopped. A connection that
//!   sends `stop\n` stops it with code 0; a connection that sends nothing (a
//!   readiness probe) is ignored. `SIGTERM` and `SIGINT` stop it too (Unix).
//! - `--ready-delay-ms N`: wait before listening, to test readiness.
//! - `--exit-after-ms N`: exit with code 3 after N ms from its start, unasked.
//! - `--ignore-stop`: ignore `stop\n`, `SIGTERM` and `SIGINT`, printing
//!   `ignored stop (<how>)` on stdout, which is the service log.
//! - `--stop --port N`: send `stop\n` to the service on port N, then exit. This
//!   is the stop command on Windows, which has no signals.
//! - `--report-env`: print the child's working folder, `PATH` and
//!   `CK_TEST_EXTRA` to stdout, which the supervisor sends to the service log.
//!   `--stop` prefixes each line with `stop-`.
//! - `--spawn-worker-on-port N` (Unix): spawn a worker in the same group that
//!   reports its pid to the test on port N and lives until that socket closes.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr};
use std::process::ExitCode;
use std::time::Duration;

use clap::Parser;
use tokio::io::AsyncReadExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::{self, UnboundedSender};
use tokio::time;

/// What a connection sends to ask for a stop.
const STOP_MESSAGE: &[u8] = b"stop\n";

/// The exit code of `--exit-after-ms`.
const EXIT_UNASKED: u8 = 3;

/// How long `--stop` may take to connect and to see the connection closed,
/// and how long a connection may take to send its message.
const IO_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Parser)]
#[command(name = "ck-test-service")]
struct Args {
    /// Port on 127.0.0.1 to listen on, or with --stop, to send `stop` to.
    #[arg(long)]
    port: u16,
    /// Wait this long before listening.
    #[arg(long, default_value_t = 0)]
    ready_delay_ms: u64,
    /// Exit with code 3 this long after starting, unasked.
    #[arg(long)]
    exit_after_ms: Option<u64>,
    /// Ignore the stop message, SIGTERM and SIGINT.
    #[arg(long)]
    ignore_stop: bool,
    /// Send `stop` to the service on --port, then exit.
    #[arg(long)]
    stop: bool,
    /// Print the working folder, PATH and CK_TEST_EXTRA to the service log.
    #[arg(long)]
    report_env: bool,
    #[cfg(unix)]
    #[arg(long)]
    spawn_worker_on_port: Option<u16>,
    #[cfg(unix)]
    #[arg(long, hide = true)]
    worker: bool,
}

/// Prints what the supervisor gave this child. `PATH` must be absent, the
/// working folder must be the profile's data folder, and `CK_TEST_EXTRA` must
/// come from the service spec.
fn print_child_env(prefix: &str) {
    let cwd = std::env::current_dir()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|error| format!("<unreadable: {error}>"));
    let shown = |name: &str| {
        std::env::var_os(name)
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_else(|| "<unset>".to_owned())
    };
    println!("{prefix}cwd={cwd}");
    println!("{prefix}path={}", shown("PATH"));
    println!("{prefix}extra={}", shown("CK_TEST_EXTRA"));
}

fn main() -> ExitCode {
    if !cfg!(debug_assertions) {
        eprintln!("ck-test-service: a test tool for debug builds only");
        return ExitCode::from(2);
    }

    let Args {
        port,
        ready_delay_ms,
        exit_after_ms,
        ignore_stop,
        stop,
        report_env,
        #[cfg(unix)]
        spawn_worker_on_port,
        #[cfg(unix)]
        worker,
    } = Args::parse();
    #[cfg(unix)]
    {
        if worker {
            return worker_connection(port).map_or(ExitCode::FAILURE, |()| ExitCode::SUCCESS);
        }
        if let Some(port) = spawn_worker_on_port
            && let Err(error) = spawn_worker(port)
        {
            eprintln!("ck-test-service: cannot spawn a worker: {error}");
            return ExitCode::FAILURE;
        }
    }
    if report_env {
        print_child_env(if stop { "stop-" } else { "" });
    }
    if stop {
        send_stop(port)
    } else {
        serve(port, ready_delay_ms, exit_after_ms, ignore_stop)
    }
}

#[cfg(unix)]
fn spawn_worker(port: u16) -> io::Result<()> {
    // No new process group: this worker follows the leader's group. The test's
    // socket owns its fallback lifetime even if the leader dies first.
    let _worker = std::process::Command::new(std::env::current_exe()?)
        .args(["--worker", "--port", &port.to_string()])
        .spawn()?;
    Ok(())
}

#[cfg(unix)]
fn worker_connection(port: u16) -> io::Result<()> {
    let mut stream = std::net::TcpStream::connect_timeout(&loopback(port), IO_TIMEOUT)?;
    stream.write_all(&std::process::id().to_ne_bytes())?;
    // No data is expected. EOF also cleans up the worker if the test fails
    // before the supervisor can signal it.
    if stream.read(&mut [0])? == 0 {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected worker control message",
        ))
    }
}

/// `--stop --port N`.
fn send_stop(port: u16) -> ExitCode {
    match request_stop(port) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("ck-test-service: cannot send stop to port {port}: {error}");
            ExitCode::FAILURE
        }
    }
}

fn request_stop(port: u16) -> io::Result<()> {
    let mut stream = std::net::TcpStream::connect_timeout(&loopback(port), IO_TIMEOUT)?;
    stream.write_all(STOP_MESSAGE)?;
    stream.shutdown(Shutdown::Write)?;
    // Wait until the service has read the message and closed the connection,
    // so the message is not lost when this process exits. How the connection
    // ends does not matter.
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    let _ = stream.read_to_end(&mut Vec::new());
    Ok(())
}

/// Listens until stopped.
fn serve(
    port: u16,
    ready_delay_ms: u64,
    exit_after_ms: Option<u64>,
    ignore_stop: bool,
) -> ExitCode {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("ck-test-service: cannot start: {error}");
            return ExitCode::FAILURE;
        }
    };
    runtime.block_on(run(
        port,
        Duration::from_millis(ready_delay_ms),
        exit_after_ms.map(Duration::from_millis),
        ignore_stop,
    ))
}

async fn run(
    port: u16,
    ready_delay: Duration,
    exit_after: Option<Duration>,
    ignore_stop: bool,
) -> ExitCode {
    let (stop_sender, mut stop_requests) = mpsc::unbounded_channel();
    // First, so that a stop signal never meets its default action, which
    // would end the process at once.
    if let Err(error) = watch_signals(&stop_sender) {
        eprintln!("ck-test-service: cannot watch signals: {error}");
        return ExitCode::FAILURE;
    }
    // Counted from the start, through the ready delay.
    let unasked_exit = exit_timer(exit_after);
    tokio::pin!(unasked_exit);

    let ready = time::sleep(ready_delay);
    tokio::pin!(ready);
    loop {
        tokio::select! {
            () = &mut unasked_exit => return exit_unasked(),
            Some(source) = stop_requests.recv() => {
                if let Some(code) = on_stop(source, ignore_stop) {
                    return code;
                }
            }
            () = &mut ready => break,
        }
    }

    let listener = match TcpListener::bind(loopback(port)).await {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("ck-test-service: cannot listen on port {port}: {error}");
            return ExitCode::FAILURE;
        }
    };
    println!("listening on 127.0.0.1:{port}");
    loop {
        tokio::select! {
            () = &mut unasked_exit => return exit_unasked(),
            Some(source) = stop_requests.recv() => {
                if let Some(code) = on_stop(source, ignore_stop) {
                    return code;
                }
            }
            accepted = listener.accept() => {
                if let Ok((stream, _)) = accepted {
                    tokio::spawn(read_message(stream, stop_sender.clone()));
                }
            }
        }
    }
}

/// Completes after `after`, or never.
async fn exit_timer(after: Option<Duration>) {
    match after {
        Some(after) => time::sleep(after).await,
        None => std::future::pending().await,
    }
}

fn exit_unasked() -> ExitCode {
    println!("exiting unasked");
    ExitCode::from(EXIT_UNASKED)
}

/// The exit code for a stop request, or `None` when `--ignore-stop` ignores it.
fn on_stop(source: &str, ignore_stop: bool) -> Option<ExitCode> {
    if ignore_stop {
        println!("ignored stop ({source})");
        None
    } else {
        println!("stopping ({source})");
        Some(ExitCode::SUCCESS)
    }
}

/// Reads what one connection sends. `stop\n` asks for a stop; anything else,
/// including nothing at all (a readiness probe), is ignored.
async fn read_message(stream: TcpStream, stop: UnboundedSender<&'static str>) {
    let mut message = Vec::new();
    let mut reader = stream.take(STOP_MESSAGE.len() as u64);
    let read = reader.read_to_end(&mut message);
    if matches!(time::timeout(IO_TIMEOUT, read).await, Ok(Ok(_))) && message == STOP_MESSAGE {
        let _ = stop.send("stop message");
    }
}

/// Turns `SIGTERM` and `SIGINT` into stop requests. Registering a signal
/// replaces its default action for the life of the process.
#[cfg(unix)]
fn watch_signals(stop: &UnboundedSender<&'static str>) -> io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};

    for (kind, name) in [
        (SignalKind::terminate(), "SIGTERM"),
        (SignalKind::interrupt(), "SIGINT"),
    ] {
        let mut signals = signal(kind)?;
        let stop = stop.clone();
        tokio::spawn(async move {
            while signals.recv().await.is_some() {
                if stop.send(name).is_err() {
                    break;
                }
            }
        });
    }
    Ok(())
}

/// Windows has no signals: the stop message is its graceful stop.
#[cfg(windows)]
fn watch_signals(_stop: &UnboundedSender<&'static str>) -> io::Result<()> {
    Ok(())
}

fn loopback(port: u16) -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, port))
}
