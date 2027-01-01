use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use std::time::Duration;

use super::*;
use crate::config;
use crate::launchers;
use crate::password::{Change, Password};
use crate::postgresql_auth::{self, Psql};
use crate::runtime;
use crate::service::adapters;
use crate::service::{Manager, ServiceId, ServiceState, StopMethod, StopSignal};
use crate::supervisor::registry;

/// Runs the real PostgreSQL candidate end to end in an isolated profile
/// whose data folder has a space in it, on a free loopback port: the
/// registry's one-time `initdb` builds `db/postgresql/18` (UTF-8, the
/// built-in `C.UTF-8` locale), the manager starts the server with the
/// generated configs, `SELECT 1` answers through the `psql` launcher (our
/// private socket, port and user, nothing typed), loopback TCP answers too, a
/// row survives the SIGINT stop and a restart, `ALTER SYSTEM` cannot move
/// the server off loopback, a password set through `postgresql_auth` is
/// asked for on 127.0.0.1 only (also after a restart) and a clear takes it
/// away, the service log holds neither the password nor its statement, a
/// second start runs no `initdb`, and an uninstall keeps the data.
///
/// `#[ignore]` unless `CK_POSTGRESQL_ARCHIVE` names the candidate the build
/// packed (its descriptor beside it, or `CK_POSTGRESQL_DESCRIPTOR`).
#[test]
#[ignore = "requires a locally built or CI-built PostgreSQL candidate"]
fn postgresql_candidate_runs_through_the_service_manager() {
    let _spawns = test_support::spawn_guard();
    let (version, bytes) = candidate("postgresql");
    let setup = Setup::for_runtime_short("postgresql", &[(&version, bytes)]);
    let standard = setup.standard();
    let _reaper = Reaper::new(&standard, "postgresql");
    let name = RuntimeName::new("postgresql").unwrap();
    let dir = standard.runtime_dir(&name, &ver(&version));

    let outcome = setup
        .runtime_service()
        .install("postgresql", &version, || at(NOW));
    assert_eq!(outcome.unwrap(), InstallOutcome::Installed(dir.clone()));

    // The registry initializes the data folder once and registers the
    // protected service; the launchers it writes name the fixed port.
    let specs = registry::load(&standard).unwrap();
    let spec = specs
        .into_iter()
        .find(|spec| spec.id.as_str() == "postgresql")
        .expect("the postgresql service registers");
    assert!(spec.protected, "a database is never killed");
    assert_eq!(spec.stop, StopMethod::Signal(StopSignal::Int));
    let major = version.split('.').next().unwrap();
    let data = standard.postgresql_data_dir(major);
    let marker = config::postgresql_initialized_path(&standard, major);
    assert!(data.join("PG_VERSION").is_file());
    assert!(marker.is_file());
    let generated = standard.launchers_dir().join("bin").join("psql");
    assert!(
        fs::read_to_string(&generated)
            .unwrap()
            .contains(&format!("\n_l_port={}\n", crate::ports::POSTGRESQL))
    );
    // createdb reads --version only as its first argument, so the launcher
    // adds nothing before it.
    let version_out = Command::new(standard.launchers_dir().join("bin").join("createdb"))
        .arg("--version")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .output()
        .unwrap();
    assert!(version_out.status.success(), "{version_out:?}");
    assert!(
        String::from_utf8_lossy(&version_out.stdout).starts_with("createdb (PostgreSQL) 18."),
        "{version_out:?}"
    );

    // The same configs and launcher, on a free port.
    let port = free_port();
    layout::write_atomic(
        &config::postgresql_conf_path(&standard),
        config::render_postgresql(&standard, port)
            .unwrap()
            .as_bytes(),
    )
    .unwrap();
    let spec = adapters::postgresql_on(&standard, &dir, major, port).unwrap();
    let client = dir.join("bin").join("psql");
    let psql = standard.home.join("psql");
    fs::write(
        &psql,
        launchers::postgresql_script(&standard, "psql", &client, port).unwrap(),
    )
    .unwrap();
    fs::set_permissions(&psql, fs::Permissions::from_mode(0o755)).unwrap();
    let query = |program: &Path, args: &[&str], sql: &str| {
        Command::new(program)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &standard.home)
            .args(["-X", "-v", "ON_ERROR_STOP=1", "-At"])
            .args(args)
            .args(["-c", sql])
            .output()
            .unwrap()
    };
    let sql = |text: &str| {
        let output = query(&psql, &[], text);
        assert!(output.status.success(), "{text}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    // Ready means the port accepts; the server may still be finishing its
    // start, so the first query is retried.
    let first = |text: &str| {
        for _ in 0..50 {
            let output = query(&psql, &[], text);
            if output.status.success() {
                return String::from_utf8(output.stdout).unwrap().trim().to_owned();
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        panic!("{text} never answered\n{}", log_tail(&standard));
    };
    let run = |check: &dyn Fn()| {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let manager = Manager::new(standard.clone(), vec![spec.clone()]).unwrap();
            let status = manager
                .start("postgresql")
                .await
                .unwrap_or_else(|error| panic!("{error}\n{}", log_tail(&standard)));
            assert_eq!(status.state, ServiceState::Running);
            check();
            let stopped = manager.stop("postgresql").await.unwrap();
            assert_eq!(stopped.state, ServiceState::Stopped);
        });
    };

    run(&|| {
        assert_eq!(first("SELECT 1"), "1");
        assert_eq!(sql("SELECT current_user"), "postgres");
        // The launcher goes through the private socket, which has no
        // server address.
        assert_eq!(sql("SELECT inet_server_addr() IS NULL"), "t");
        assert_eq!(sql("SHOW server_encoding"), "UTF8");
        assert_eq!(
            sql(
                "SELECT datlocprovider::text || ' ' || datlocale || ' ' || datcollate \
                 || ' ' || datctype FROM pg_database WHERE datname = 'postgres'"
            ),
            "b C.UTF-8 C C"
        );
        assert_eq!(sql("SHOW data_directory"), data.display().to_string());
        assert_eq!(sql("SHOW listen_addresses"), "127.0.0.1");
        // The generated files are the ones in force, not initdb's.
        assert_eq!(
            sql("SHOW config_file"),
            config::postgresql_conf_path(&standard)
                .display()
                .to_string()
        );
        assert_eq!(
            sql("SHOW hba_file"),
            config::postgresql_hba_path(&standard).display().to_string()
        );
        assert_eq!(
            sql(
                "SELECT string_agg(concat_ws(' ', type, array_to_string(database, ','), \
                 array_to_string(user_name, ','), address, netmask, auth_method), '|' \
                 ORDER BY rule_number) FROM pg_hba_file_rules WHERE error IS NULL"
            ),
            "local all all trust|host all all 127.0.0.1 255.255.255.255 trust"
        );
        assert_eq!(
            sql("SELECT count(*) FROM pg_hba_file_rules WHERE error IS NOT NULL"),
            "0"
        );
        sql("CREATE TABLE kept (v text)");
        sql("INSERT INTO kept VALUES ('survives')");
        sql("ALTER SYSTEM SET listen_addresses = '*'");
        // Every statement is logged from the next start, so the password
        // check below proves its own session keeps out of the log.
        sql("ALTER SYSTEM SET log_statement = 'all'");
    });
    // The stop was SIGINT, PostgreSQL's fast shutdown, and clean: no pid
    // file is left.
    assert!(
        fs::read_to_string(standard.service_log(&ServiceId::new("postgresql").unwrap()))
            .unwrap()
            .contains("received fast shutdown request"),
        "{}",
        log_tail(&standard)
    );
    assert!(!data.join("postmaster.pid").exists());

    run(&|| {
        assert_eq!(first("SELECT v FROM kept"), "survives");
        // The command line outranks ALTER SYSTEM.
        assert_eq!(sql("SHOW listen_addresses"), "127.0.0.1");
        // Loopback TCP answers too, with no password.
        let output = query(
            &client,
            &["-h", "127.0.0.1", "-p", &port.to_string(), "-U", "postgres"],
            "SELECT inet_server_addr()",
        );
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            String::from_utf8(output.stdout).unwrap().trim(),
            "127.0.0.1"
        );
    });

    // A password: 127.0.0.1 asks for it after a reload, the socket still
    // needs none, a restart keeps it, and a clear takes it away.
    let server = Psql::on(&standard, &dir, port).unwrap();
    let password = "pencil-Pencil-42";
    let set = || Change::Set(Password::new(password.to_owned()).unwrap());
    let wait = Duration::from_secs(10);
    let tcp = |password: Option<&str>| {
        let mut command = Command::new(&client);
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &standard.home)
            .args([
                "-X",
                "-w",
                "-At",
                "-h",
                "127.0.0.1",
                "-p",
                &port.to_string(),
            ])
            .args(["-U", "postgres", "-c", "SELECT 1"]);
        if let Some(password) = password {
            command.env("PGPASSWORD", password);
        }
        command.output().unwrap()
    };
    let asked = |password: Option<&str>| {
        let output = tcp(password);
        if output.status.success() {
            return false;
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("no password supplied")
                || stderr.contains("password authentication failed"),
            "{output:?}"
        );
        true
    };
    run(&|| {
        assert_eq!(first("SELECT 1"), "1");
        assert!(!asked(None));
        postgresql_auth::apply(&standard, &server, major, &set(), wait)
            .unwrap_or_else(|error| panic!("{error}\n{}", log_tail(&standard)));
        assert!(asked(None));
        assert!(asked(Some("wrong-password")));
        assert!(!asked(Some(password)));
        assert_eq!(
            sql("SELECT current_user"),
            "postgres",
            "the socket asks nothing"
        );
    });
    // The next start renders the same logins from the stored flag.
    registry::load(&standard).unwrap();
    assert_eq!(
        fs::read_to_string(config::postgresql_hba_path(&standard)).unwrap(),
        config::render_postgresql_hba(true)
    );
    run(&|| {
        assert_eq!(first("SELECT 1"), "1");
        assert!(asked(None));
        assert!(!asked(Some(password)));
        postgresql_auth::apply(&standard, &server, major, &Change::Clear, wait)
            .unwrap_or_else(|error| panic!("{error}\n{}", log_tail(&standard)));
        assert!(!asked(None));
        assert_eq!(
            sql("SELECT rolpassword IS NULL FROM pg_authid WHERE rolname = 'postgres'"),
            "t"
        );
    });
    let log =
        fs::read_to_string(standard.service_log(&ServiceId::new("postgresql").unwrap())).unwrap();
    assert!(
        log.contains("SET log_statement = 'none'"),
        "statements were not logged:\n{log}"
    );
    for secret in [password, "ALTER ROLE", "SCRAM-SHA-256"] {
        assert!(!log.contains(secret), "the log holds {secret}:\n{log}");
    }

    // A second start runs no initdb: one that cannot run changes nothing.
    let initdb = dir.join("bin").join("initdb");
    fs::set_permissions(&initdb, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(
        registry::load(&standard)
            .unwrap()
            .iter()
            .any(|spec| spec.id.as_str() == "postgresql")
    );

    // The data lives outside runtimes/, so an uninstall keeps it.
    runtime::uninstall(&standard, "postgresql", &version).unwrap();
    assert!(!dir.exists());
    assert!(data.join("PG_VERSION").is_file(), "the data survives");
    assert!(marker.is_file());
    assert!(registry::load(&standard).unwrap().is_empty());
}

/// The tail of the postgresql service log, for failure messages.
fn log_tail(standard: &Paths) -> String {
    let path = standard.service_log(&ServiceId::new("postgresql").unwrap());
    match fs::read_to_string(&path) {
        Ok(log) => log.lines().rev().take(10).collect::<Vec<_>>().join("\n"),
        Err(_) => format!("(no log at {})", path.display()),
    }
}
