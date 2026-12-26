use std::process::Command;

use super::*;
use crate::config;
use crate::runtime;
use crate::service::spec::ServiceSpec;
use crate::service::{Manager, ServiceId, ServiceState};
use crate::supervisor::registry;

/// Runs the real Valkey candidate end to end through the supervisor's
/// registry and manager, in an isolated profile whose data folder has a
/// space in it, on a free loopback port: the generated `valkey.conf` loads,
/// the server answers PING, SET and a Lua EVAL, works in `db/valkey`, saves
/// its snapshot on the SIGTERM stop, keeps the key across a restart, and an
/// uninstall keeps the data.
///
/// `#[ignore]` unless `CK_VALKEY_ARCHIVE` names the candidate the build
/// packed (its descriptor beside it, or `CK_VALKEY_DESCRIPTOR`).
#[test]
#[ignore = "requires a locally built or CI-built Valkey candidate"]
fn valkey_candidate_runs_through_the_service_manager() {
    let _spawns = test_support::spawn_guard();
    let (version, bytes) = candidate("valkey");
    let setup = Setup::for_runtime_short("valkey", &[(&version, bytes)]);
    let standard = setup.standard();
    let _reaper = Reaper::new(&standard, "valkey");
    let name = RuntimeName::new("valkey").unwrap();
    let dir = standard.runtime_dir(&name, &ver(&version));

    let outcome = setup
        .runtime_service()
        .install("valkey", &version, || at(NOW));
    assert_eq!(outcome.unwrap(), InstallOutcome::Installed(dir.clone()));
    let cli = dir.join("bin").join("valkey-cli");
    assert!(cli.is_file());

    let specs = registry::load(&standard).unwrap();
    let spec = specs
        .into_iter()
        .find(|spec| spec.id.as_str() == "valkey")
        .expect("the valkey service registers");
    assert!(spec.protected, "a data store is never killed");
    // The registry wrote the conf on the fixed port; the test runs the
    // same file on a free one.
    let port = free_port();
    layout::write_atomic(
        &config::valkey_conf_path(&standard),
        config::render_valkey(&standard, port).unwrap().as_bytes(),
    )
    .unwrap();
    let spec = ServiceSpec { port, ..spec };
    let valkey = |args: &[&str]| {
        let output = Command::new(&cli)
            .env_clear()
            .args(["-h", "127.0.0.1", "-p", &port.to_string()])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    let snapshot = standard.valkey_data_dir().join("dump.rdb");
    let run = |check: &dyn Fn()| {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let manager = Manager::new(standard.clone(), vec![spec.clone()]).unwrap();
            let status = manager
                .start("valkey")
                .await
                .unwrap_or_else(|error| panic!("{error}\n{}", log_tail(&standard)));
            assert_eq!(status.state, ServiceState::Running);
            check();
            let stopped = manager.stop("valkey").await.unwrap();
            assert_eq!(stopped.state, ServiceState::Stopped);
        });
    };

    run(&|| {
        assert_eq!(valkey(&["PING"]), "PONG");
        assert_eq!(valkey(&["SET", "k", "v"]), "OK");
        assert_eq!(valkey(&["EVAL", "return 1", "0"]), "1");
        // It works in the profile's own folder, spaces and all.
        assert_eq!(
            valkey(&["CONFIG", "GET", "dir"]),
            format!("dir\n{}", standard.valkey_data_dir().display())
        );
        assert_eq!(
            valkey(&["CONFIG", "GET", "save"]),
            "save\n3600 1 300 100 60 10000"
        );
        assert!(!snapshot.exists(), "nothing is saved before the stop");
    });
    assert!(snapshot.is_file(), "the SIGTERM stop saves the snapshot");

    run(&|| assert_eq!(valkey(&["GET", "k"]), "v"));

    // The data lives outside runtimes/, so an uninstall keeps it.
    runtime::uninstall(&standard, "valkey", &version).unwrap();
    assert!(!dir.exists());
    assert!(snapshot.is_file(), "the data survives an uninstall");
    assert!(registry::load(&standard).unwrap().is_empty());
}

/// The tail of the valkey service log, for failure messages.
fn log_tail(standard: &Paths) -> String {
    let path = standard.service_log(&ServiceId::new("valkey").unwrap());
    match fs::read_to_string(&path) {
        Ok(log) => log.lines().rev().take(10).collect::<Vec<_>>().join("\n"),
        Err(_) => format!("(no log at {})", path.display()),
    }
}
