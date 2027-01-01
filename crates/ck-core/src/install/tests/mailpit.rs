use std::io::{Read as _, Write as _};
use std::net::TcpStream;
use std::process::{Command, Stdio};

use super::*;
use crate::config;
use crate::runtime;
use crate::service::{Manager, ServiceId, ServiceState, adapters};
use crate::supervisor::registry;

/// Runs the real Mailpit candidate end to end through the supervisor's
/// registry and manager, in an isolated profile whose data folder has a
/// space in it, on two free loopback ports: both ports come up, the exact
/// shell command PHP's `sendmail_path` runs delivers a message the HTTP API
/// lists, the inbox answers 403 to a foreign `Host` name and 200 to
/// `localhost`, the SIGTERM stop ends it, and the message is still there
/// after a restart.
///
/// `#[ignore]` unless `CK_MAILPIT_ARCHIVE` names the candidate the build
/// packed (its descriptor beside it, or `CK_MAILPIT_DESCRIPTOR`).
#[test]
#[ignore = "requires a locally built or CI-built Mailpit candidate"]
fn mailpit_candidate_runs_through_the_service_manager() {
    let _spawns = test_support::spawn_guard();
    let (version, bytes) = candidate("mailpit");
    let setup = Setup::for_runtime_short("mailpit", &[(&version, bytes)]);
    let standard = setup.standard();
    let _reaper = Reaper::new(&standard, "mailpit");
    let name = RuntimeName::new("mailpit").unwrap();
    let dir = standard.runtime_dir(&name, &ver(&version));

    let outcome = setup
        .runtime_service()
        .install("mailpit", &version, || at(NOW));
    assert_eq!(outcome.unwrap(), InstallOutcome::Installed(dir.clone()));

    let registered = registry::load(&standard)
        .unwrap()
        .into_iter()
        .find(|spec| spec.id.as_str() == "mailpit")
        .expect("the mailpit service registers");
    assert!(!registered.protected);
    assert_eq!(registered, adapters::mailpit(&standard, &dir).unwrap());
    // The registered service on free ports instead of the fixed ones.
    let (smtp, ui) = loop {
        let (smtp, ui) = (free_port(), free_port());
        if smtp != ui {
            break (smtp, ui);
        }
    };
    let spec = adapters::mailpit_on(&standard, &dir, smtp, ui).unwrap();
    let sendmail = config::sendmail_command(&config::mailpit_program(&dir), smtp).unwrap();

    let run = |check: &dyn Fn()| {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let manager = Manager::new(standard.clone(), vec![spec.clone()]).unwrap();
            let status = manager
                .start("mailpit")
                .await
                .unwrap_or_else(|error| panic!("{error}\n{}", log_tail(&standard)));
            assert_eq!(status.state, ServiceState::Running);
            // Readiness waited for both ports.
            TcpStream::connect(("127.0.0.1", smtp)).unwrap();
            TcpStream::connect(("127.0.0.1", ui)).unwrap();
            check();
            let stopped = manager.stop("mailpit").await.unwrap();
            assert_eq!(stopped.state, ServiceState::Stopped);
        });
    };

    run(&|| {
        assert_eq!(messages(ui), 0);
        // A name, not an address: Mailpit always admits an IP literal.
        let foreign = get(ui, &format!("evil.example:{ui}"));
        assert!(foreign.starts_with("HTTP/1.0 403 "), "{foreign}");
        let named = get(ui, &format!("localhost:{ui}"));
        assert!(named.starts_with("HTTP/1.0 200 "), "{named}");
        // What PHP's mail() does: the sendmail_path value through /bin/sh,
        // the recipients only in the headers, the message on stdin, and the
        // cleared environment PHP-FPM's workers have.
        let mut child = Command::new("/bin/sh")
            .env_clear()
            .arg("-c")
            .arg(&sendmail)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(
                // Only the headers a bare mail($to, $subject, $body) writes.
                b"To: someone@example.test\r\nSubject: ck contract\r\n\r\n\
                  Hello from the contract test.\r\n",
            )
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{sendmail}: {output:?}");
        assert_eq!(wait_for_messages(ui, 1), 1);
    });
    assert!(standard.mailpit_data_dir().join("mailpit.db").is_file());

    run(&|| assert_eq!(messages(ui), 1, "the message survives a restart"));

    runtime::uninstall(&standard, "mailpit", &version).unwrap();
    assert!(!dir.exists());
    assert!(standard.mailpit_data_dir().join("mailpit.db").is_file());
}

/// The reply to `GET /api/v1/messages` on the inbox port with this `Host`.
/// HTTP/1.0, so the reply is never chunked and the server closes the
/// connection.
fn get(ui: u16, host: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", ui)).unwrap();
    write!(
        stream,
        "GET /api/v1/messages HTTP/1.0\r\nHost: {host}\r\n\r\n"
    )
    .unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    reply
}

/// `total` from the inbox's message list.
fn messages(ui: u16) -> u64 {
    let reply = get(ui, &format!("127.0.0.1:{ui}"));
    assert!(reply.starts_with("HTTP/1.0 200 "), "{reply}");
    let (_, body) = reply.split_once("\r\n\r\n").unwrap();
    let body: Value = serde_json::from_str(body).unwrap_or_else(|e| panic!("{e}: {body}"));
    body["total"]
        .as_u64()
        .unwrap_or_else(|| panic!("no total: {body}"))
}

/// [`messages`] once it reaches `want`, or after 10 seconds.
fn wait_for_messages(ui: u16, want: u64) -> u64 {
    for _ in 0..50 {
        let total = messages(ui);
        if total >= want {
            return total;
        }
        thread::sleep(Duration::from_millis(200));
    }
    messages(ui)
}

/// The tail of the mailpit service log, for failure messages.
fn log_tail(standard: &Paths) -> String {
    let path = standard.service_log(&ServiceId::new("mailpit").unwrap());
    match fs::read_to_string(&path) {
        Ok(log) => log.lines().rev().take(10).collect::<Vec<_>>().join("\n"),
        Err(_) => format!("(no log at {})", path.display()),
    }
}
