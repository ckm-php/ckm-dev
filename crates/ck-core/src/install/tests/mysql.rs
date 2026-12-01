use std::net::Ipv4Addr;
use std::path::Path;
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::time::timeout;

use super::*;
use crate::catalog::schema::Sha256Digest;
use crate::runtime;
use crate::service::{Manager, ServiceId, ServiceState};
use crate::supervisor::registry;

/// Runs the real MySQL candidate end to end through the supervisor, in an
/// isolated profile on the fixed loopback port: the registry initializes
/// the empty datadir once with `--initialize-insecure` (a one-time
/// `root@localhost` with no password), the manager starts `mysqld`, the
/// server answers on its port, the protected stop shuts down through the
/// generated `[client]` socket with no credentials, a restart proves the
/// datadir persisted without re-initializing, and an uninstall keeps the
/// databases.
///
/// `#[ignore]` unless `CK_MYSQL_ARCHIVE` and `CK_MYSQL_DESCRIPTOR` name the
/// candidate the build packed; CI runs it after the MySQL build.
#[test]
#[cfg(unix)]
#[ignore = "requires a locally built or CI-built MySQL candidate and its descriptor"]
fn mysql_candidate_runs_through_the_service_manager() {
    let _spawns = test_support::spawn_guard();
    let archive =
        PathBuf::from(std::env::var_os("CK_MYSQL_ARCHIVE").expect("set CK_MYSQL_ARCHIVE"));
    let descriptor = std::env::var_os("CK_MYSQL_DESCRIPTOR").expect("set CK_MYSQL_DESCRIPTOR");
    let descriptor: serde_json::Value =
        serde_json::from_slice(&fs::read(descriptor).unwrap()).unwrap();
    let bytes = fs::read(&archive).unwrap();
    assert_eq!(descriptor["name"], "mysql");
    assert_eq!(
        descriptor["sha256"].as_str().unwrap(),
        Sha256Digest::of(&bytes).to_string()
    );
    let version = descriptor["version"].as_str().unwrap().to_owned();

    let setup = Setup::for_runtime_short("mysql", &[(&version, bytes.clone())]);
    let standard = Paths {
        profile: Profile::Standard,
        ..setup.paths.clone()
    };
    let name = RuntimeName::new("mysql").unwrap();
    let dir = standard.runtime_dir(&name, &ver(&version));
    let datadir = standard.mysql_data_dir();

    let outcome = setup
        .runtime_service()
        .install("mysql", &version, || at(NOW));
    assert_eq!(outcome.unwrap(), InstallOutcome::Installed(dir.clone()));
    assert!(
        dir.join("bin/mysqld").is_file(),
        "the official wrapper must have unpacked as the root"
    );

    let run = || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(one_cycle(&standard))
    };

    // First cycle: the registry initializes the empty datadir, then the
    // manager runs the server and stops it gracefully.
    let specs = registry::load(&standard).unwrap();
    assert!(
        specs
            .iter()
            .any(|spec| spec.id.as_str() == "mysql" && spec.protected),
        "the mysql service registers as protected: {specs:?}"
    );
    assert!(datadir.join("mysql").is_dir(), "the datadir is initialized");
    run();

    // The datadir persisted: the second cycle starts from it without
    // re-initializing, and the schema folder is untouched.
    let before = names_of(&datadir.join("mysql"));
    run();
    assert_eq!(names_of(&datadir.join("mysql")), before);

    // The datadir lives outside runtimes/, so an uninstall keeps it.
    runtime::uninstall(&standard, "mysql", &version).unwrap();
    assert!(
        datadir.join("mysql").is_dir(),
        "the databases survive an uninstall"
    );
    assert!(!dir.exists());
    assert!(registry::load(&standard).unwrap().is_empty());

    // A corrupt datadir is never ours to touch: the registry refuses the
    // start outright — a half-initialized server must never run, because
    // it would come up healthy and leave the fixed port answering apps
    // nothing but refusal 1130 — and the file that is not ours is still
    // there afterwards.
    let corrupt = Setup::for_runtime_short("mysql", &[(&version, bytes)]);
    let corrupt_standard = Paths {
        profile: Profile::Standard,
        ..corrupt.paths.clone()
    };
    corrupt
        .runtime_service()
        .install("mysql", &version, || at(NOW))
        .unwrap();
    let junk = corrupt_standard.mysql_data_dir().join("not-a-schema");
    fs::write(&junk, b"someone's data").unwrap();
    let refusal = registry::load(&corrupt_standard)
        .expect_err("a datadir CK Dev never initialized must refuse the start");
    assert!(
        refusal.to_string().contains("never finished initializing"),
        "{refusal}"
    );
    assert!(
        refusal.to_string().contains("remove the folder"),
        "the refusal names the way out: {refusal}"
    );
    assert_eq!(
        fs::read(&junk).unwrap(),
        b"someone's data",
        "the datadir's contents are untouched"
    );
    assert!(
        !corrupt_standard.run_dir().join("mysql.sock").exists(),
        "no server was ever spawned over it"
    );
}

/// One manager cycle: start on the fixed port, the server answers, the
/// protected stop ends it.
async fn one_cycle(standard: &Paths) {
    let specs = registry::load(standard).unwrap();
    let spec = specs
        .into_iter()
        .find(|spec| spec.id.as_str() == "mysql")
        .expect("the mysql service registers")
        .clone();
    // The runtime's own client, for the real query below: mysqld's bin/.
    let client = spec
        .program
        .parent()
        .expect("mysqld sits in bin/")
        .join("mysql");
    let manager = Manager::new(standard.clone(), vec![spec]).unwrap();

    let status = manager
        .start("mysql")
        .await
        .unwrap_or_else(|error| panic!("{error}\n{}", log_tail(standard)));
    assert_eq!(status.state, ServiceState::Running);

    // The MySQL greeting header: the server is real and answering on its
    // fixed loopback port. Early connections during startup can be reset
    // before the greeting is written, so each attempt is retried until the
    // header arrives or the timeout passes.
    let greeting = timeout(Duration::from_secs(20), async {
        loop {
            match TcpStream::connect((Ipv4Addr::LOCALHOST, crate::ports::MYSQL)).await {
                Ok(mut stream) => {
                    let mut header = [0u8; 5];
                    match stream.read_exact(&mut header).await {
                        Ok(_) => break header,
                        Err(_) => tokio::time::sleep(Duration::from_millis(200)).await,
                    }
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(200)).await,
            }
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "the server never answered on its port\n{}",
            log_tail(standard)
        )
    });
    // The MySQL v10 protocol header: three length bytes then version 10.
    // With no root@127.0.0.1 the port answers refusal 1130 before the
    // greeting instead, so this also proves the loopback root the one-time
    // initialization granted.
    assert_eq!(greeting[4], 10, "not a MySQL greeting: {greeting:?}");

    // The app contract: a real client over loopback TCP, the empty root
    // the initialization created, exactly how a dev machine's app
    // connects.
    let query = std::process::Command::new(&client)
        .arg("-h")
        .arg("127.0.0.1")
        .arg("-P")
        .arg(crate::ports::MYSQL.to_string())
        .arg("-u")
        .arg("root")
        .arg("-e")
        .arg("SELECT 1 AS one;")
        .output()
        .unwrap_or_else(|e| panic!("run the client at {}: {e}", client.display()));
    assert!(
        query.status.success(),
        "the loopback root refused a real query: {}",
        String::from_utf8_lossy(&query.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&query.stdout).trim(),
        "one\n1",
        "the query answered"
    );

    let stopped = manager.stop("mysql").await.unwrap();
    assert_eq!(stopped.state, ServiceState::Stopped);
    assert!(
        !standard.run_dir().join("mysql.pid").exists(),
        "a graceful shutdown removes the pidfile"
    );
}

/// The tail of the mysql service log, for failure messages.
fn log_tail(standard: &Paths) -> String {
    let path = standard.service_log(&ServiceId::new("mysql").unwrap());
    match fs::read_to_string(&path) {
        Ok(log) => log.lines().rev().take(6).collect::<Vec<_>>().join("\n"),
        Err(_) => format!("(no log at {})", path.display()),
    }
}

/// The names in `dir`, sorted, to compare a datadir across cycles.
fn names_of(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}
