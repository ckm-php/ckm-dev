//! Runs a child with a deadline on both exit and output.

use std::io::{self, Read, Write as _};
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use crate::error::{Error, Result};

const OUTPUT_CAP: usize = 256 * 1024;

const POLL: Duration = Duration::from_millis(200);

/// For a child exiting just before its deadline.
const DRAIN_GRACE: Duration = Duration::from_secs(1);

pub(crate) enum Stopped {
    TimedOut,
    Wait(io::Error),
    Read(io::Error),
}

/// Waits for `child`, killing it at `deadline`; pipes are drained on threads so it never blocks,
/// and a grandchild holding a pipe does not delay this.
pub(crate) fn wait_bounded(
    mut child: Child,
    deadline: Instant,
    poll: Duration,
    cap: usize,
) -> std::result::Result<Output, Stopped> {
    let stdout = Drain::start(child.stdout.take(), cap);
    let stderr = Drain::start(child.stderr.take(), cap);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Stopped::TimedOut);
            }
            Ok(None) => thread::sleep(poll),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Stopped::Wait(e));
            }
        }
    };
    let until = deadline.max(Instant::now() + DRAIN_GRACE);
    Ok(Output {
        status,
        stdout: stdout.finish(until).map_err(Stopped::Read)?,
        stderr: stderr.finish(until).map_err(Stopped::Read)?,
    })
}

struct Drain {
    kept: Arc<Mutex<Vec<u8>>>,
    done: mpsc::Receiver<io::Result<()>>,
}

impl Drain {
    fn start<R: Read + Send + 'static>(pipe: Option<R>, cap: usize) -> Self {
        let kept = Arc::new(Mutex::new(Vec::new()));
        let (send, done) = mpsc::channel();
        let buffer = Arc::clone(&kept);
        thread::spawn(move || {
            let read = pipe.map_or(Ok(()), |pipe| read_capped(pipe, &buffer, cap));
            let _ = send.send(read);
        });
        Self { kept, done }
    }

    /// Waits until `until`.
    fn finish(self, until: Instant) -> io::Result<Vec<u8>> {
        match self
            .done
            .recv_timeout(until.saturating_duration_since(Instant::now()))
        {
            Ok(read) => read?,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(io::Error::other("the output reader panicked"));
            }
        }
        Ok(std::mem::take(
            &mut *self.kept.lock().unwrap_or_else(PoisonError::into_inner),
        ))
    }
}

fn read_capped(mut pipe: impl Read, kept: &Mutex<Vec<u8>>, cap: usize) -> io::Result<()> {
    let mut chunk = [0_u8; 16 * 1024];
    loop {
        match pipe.read(&mut chunk) {
            Ok(0) => return Ok(()),
            Ok(read) => {
                let mut kept = kept.lock().unwrap_or_else(PoisonError::into_inner);
                let room = cap.saturating_sub(kept.len());
                kept.extend_from_slice(&chunk[..read.min(room)]);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

pub(crate) fn run_bounded_within(
    command: Command,
    what: &'static str,
    root: &Path,
    timeout: Duration,
) -> Result<Output> {
    run_bounded_feeding(command, None, what, root, timeout)
}

/// Writes `input` to stdin, so a secret never needs an argument.
pub(crate) fn run_bounded_with_input(
    command: Command,
    input: Vec<u8>,
    what: &'static str,
    root: &Path,
    timeout: Duration,
) -> Result<Output> {
    run_bounded_feeding(command, Some(input), what, root, timeout)
}

fn run_bounded_feeding(
    mut command: Command,
    input: Option<Vec<u8>>,
    what: &'static str,
    root: &Path,
    timeout: Duration,
) -> Result<Output> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    if input.is_some() {
        command.stdin(Stdio::piped());
    }
    let mut child = command.spawn().map_err(|e| Error::io(what, root, e))?;
    if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
    }
    wait_bounded(child, Instant::now() + timeout, POLL, OUTPUT_CAP).map_err(|stopped| match stopped
    {
        Stopped::TimedOut => Error::Internal(format!(
            "{what} did not finish within {} s",
            timeout.as_secs()
        )),
        Stopped::Wait(e) | Stopped::Read(e) => Error::io(what, root, e),
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_child_that_prints_more_than_a_pipe_holds_finishes() {
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg("yes stdout | head -c 8000000; yes stderr | head -c 8000000 >&2");
        let output = run_bounded_within(
            command,
            "run the chatty child",
            Path::new("/"),
            Duration::from_secs(10),
        )
        .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout.len(), OUTPUT_CAP);
        assert_eq!(output.stderr.len(), OUTPUT_CAP);
        assert!(output.stdout.starts_with(b"stdout\n"));
        assert!(output.stderr.starts_with(b"stderr\n"));
    }

    #[test]
    fn a_grandchild_holding_the_pipe_does_not_hang_the_caller() {
        let _spawns = crate::test_support::spawn_guard();
        let mut command = Command::new("sh");
        command.arg("-c").arg("sleep 5 & echo done");
        let started = Instant::now();
        let output = run_bounded_within(
            command,
            "run the lingering child",
            Path::new("/"),
            Duration::from_secs(1),
        )
        .unwrap();
        assert!(started.elapsed() < Duration::from_secs(4));
        assert!(output.status.success());
        assert_eq!(output.stdout, b"done\n");
    }
}
