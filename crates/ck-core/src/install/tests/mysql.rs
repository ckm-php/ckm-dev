use std::net::Ipv4Addr;
use std::path::Path;
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::time::timeout;

use super::*;
use crate::catalog::schema::Sha256Digest;
use crate::config;
use crate::mysql_auth::{self, Client, Server};
use crate::password::{Change, Login, Password};
use crate::runtime;
use crate::service::adapters;
use crate::service::{Manager, ServiceId, ServiceState};
use crate::service_settings::MysqlSettings;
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

/// MySQL's optional password, on the real server in an isolated profile on
/// a free port: a new datadir clears a stored flag; a server started with
/// the X protocol on (its own free port and a socket in the profile)
/// refuses a set and changes nothing; with it off, a set makes 127.0.0.1
/// ask for the password (a wrong or empty one is refused) while the
/// socket's `root@localhost` stays passwordless; a check that fails puts
/// the previous hash back byte for byte; the stop through `mysqladmin`
/// works with the password set; the password survives a restart, and a
/// clear takes it away. Neither the service log nor the binary log holds
/// the statement.
///
/// `#[ignore]` unless `CK_MYSQL_ARCHIVE` names the archive (its descriptor
/// beside it, or `CK_MYSQL_DESCRIPTOR`).
#[test]
#[ignore = "requires a published or CI-built MySQL archive"]
fn a_mysql_password_is_asked_on_tcp_only_and_rolls_back() {
    let _spawns = test_support::spawn_guard();
    let (version, bytes) = candidate("mysql");
    let setup = Setup::for_runtime_short("mysql", &[(&version, bytes)]);
    let standard = setup.standard();
    let _reaper = Reaper::new(&standard, "mysql");
    let dir = standard.runtime_dir(&RuntimeName::new("mysql").unwrap(), &ver(&version));
    setup
        .runtime_service()
        .install("mysql", &version, || at(NOW))
        .unwrap();
    let port = free_port();
    let cnf = config::render_mysql_on(&standard, &MysqlSettings::default(), port).unwrap();
    layout::write_atomic(&config::mysql_cnf_path(&standard), cnf.as_bytes()).unwrap();

    // A flag left from an earlier datadir: the build clears it.
    let store = mysql_auth::store_path(&standard);
    fs::write(&store, "{\"password\":true,\"datadir\":\"x\"}\n").unwrap();
    let installed = installed(&standard).unwrap();
    let runtime = installed.iter().find(|r| r.name.as_str() == "mysql");
    config::ensure_mysql_initialized(&standard, runtime)
        .unwrap_or_else(|error| panic!("{error}\n{}", log_tail(&standard)));
    assert!(!store.exists(), "a new datadir has no password");
    assert!(
        standard.mysql_data_dir().join("auto.cnf").is_file(),
        "the datadir's identity exists once it is built"
    );

    let spec = adapters::mysql_on(&standard, &dir, port).unwrap();
    let client = dir.join("bin").join("mysql");
    let password = r#"pa'ss"w0rd;#x\"#;
    let tcp = |password: Option<&str>| {
        let mut command = std::process::Command::new(&client);
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &standard.home)
            .args(["--no-defaults", "--protocol=TCP", "--get-server-public-key"])
            .args(["-h", "127.0.0.1", "-P", &port.to_string(), "-u", "root"])
            .args([
                "--batch",
                "--skip-column-names",
                "-e",
                "SELECT CURRENT_USER()",
            ]);
        if let Some(password) = password {
            command.arg(format!("--password={password}"));
        }
        command.output().unwrap()
    };
    let accepted = |password: Option<&str>| {
        let output = tcp(password);
        if output.status.success() {
            assert_eq!(
                String::from_utf8_lossy(&output.stdout).trim(),
                "root@127.0.0.1"
            );
            return true;
        }
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("ERROR 1045"),
            "{output:?}"
        );
        false
    };
    let socket = |sql: &str| {
        let output = std::process::Command::new(&client)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &standard.home)
            .arg(format!(
                "--defaults-file={}",
                config::mysql_cnf_path(&standard).display()
            ))
            .args(["-u", "root", "--batch", "--skip-column-names", "-e", sql])
            .output()
            .unwrap();
        assert!(output.status.success(), "{sql}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    let hash = || {
        socket(
            "SELECT HEX(authentication_string) FROM mysql.user \
             WHERE user = 'root' AND host = '127.0.0.1'",
        )
    };
    let server = Client::on(&standard, &dir, port);
    let set = |text: &str| Change::Set(Password::new(text.to_owned()).unwrap());
    let run = |check: &dyn Fn()| {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let manager = Manager::new(standard.clone(), vec![spec.clone()]).unwrap();
            let status = manager
                .start("mysql")
                .await
                .unwrap_or_else(|error| panic!("{error}\n{}", log_tail(&standard)));
            assert_eq!(status.state, ServiceState::Running);
            check();
            // mysqladmin's stop goes through the socket, so a password on
            // 127.0.0.1 never blocks it.
            let stopped = manager.stop("mysql").await.unwrap();
            assert_eq!(stopped.state, ServiceState::Stopped);
        });
    };
    let wait_for_tcp = || {
        for _ in 0..50 {
            if tcp(None).status.success() {
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    };

    // A server started with the X protocol on (on its own free port and a
    // socket in the profile, never the defaults) refuses a set and changes
    // nothing.
    let mut x_port = free_port();
    while x_port == port {
        x_port = free_port();
    }
    let x_on = cnf.replace(
        "\nmysqlx = OFF\n",
        &format!(
            "\nmysqlx = ON\nmysqlx_bind_address = 127.0.0.1\nmysqlx_port = {x_port}\n\
             mysqlx_socket = {}\n",
            standard.run_dir().join("mysqlx.sock").display()
        ),
    );
    assert_ne!(x_on, cnf);
    layout::write_atomic(&config::mysql_cnf_path(&standard), x_on.as_bytes()).unwrap();
    run(&|| {
        wait_for_tcp();
        assert!(server.x_protocol_active().unwrap(), "the X plugin is on");
        let error = mysql_auth::apply(&standard, &server, &set(password))
            .unwrap_err()
            .to_string();
        assert_eq!(
            error,
            "MySQL is still running with its X protocol on. Restart MySQL \
             (Apply changes & restart), then set the password."
        );
        assert_eq!(hash(), "");
        assert!(!store.exists());
        assert!(accepted(None));
    });
    layout::write_atomic(&config::mysql_cnf_path(&standard), cnf.as_bytes()).unwrap();

    run(&|| {
        wait_for_tcp();
        assert!(accepted(None));
        // The X protocol is off: the server's own sockets are its port and
        // its private socket, never an X port or a mysqlx socket.
        #[cfg(target_os = "linux")]
        {
            let pid = fs::read_to_string(standard.run_dir().join("mysql.pid")).unwrap();
            let (ports, paths) = listening(pid.trim().parse().unwrap());
            assert_eq!(ports, [port], "{paths:?}");
            assert_eq!(
                paths,
                [standard.run_dir().join("mysql.sock").display().to_string()]
            );
        }
        assert!(!server.x_protocol_active().unwrap(), "the X plugin is off");
        assert!(!mysql_auth::status(&standard).unwrap().password);
        // A first set whose check fails puts the empty password back.
        mysql_auth::apply(&standard, &Broken(&server), &set(password)).unwrap_err();
        assert_eq!(hash(), "");
        assert!(accepted(None));
        assert!(!store.exists());
        mysql_auth::apply(&standard, &server, &set(password))
            .unwrap_or_else(|error| panic!("{error}\n{}", log_tail(&standard)));
        assert!(mysql_auth::status(&standard).unwrap().password);
        assert!(accepted(Some(password)));
        assert!(!accepted(None));
        assert!(!accepted(Some("wrong-password")));
        assert_eq!(socket("SELECT CURRENT_USER()"), "root@localhost");

        // A check that fails: the previous hash and store bytes come back.
        let before = hash();
        let stored = fs::read(&store).unwrap();
        let error = mysql_auth::apply(&standard, &Broken(&server), &set("another-password"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("the previous login is back"), "{error}");
        assert!(!error.contains("another-password"), "{error}");
        assert_eq!(hash(), before, "the salted hash is the same bytes");
        assert_eq!(fs::read(&store).unwrap(), stored);
        assert!(accepted(Some(password)));
    });

    run(&|| {
        for _ in 0..50 {
            if tcp(Some(password)).status.success() {
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        assert!(accepted(Some(password)), "the password survives a restart");
        mysql_auth::apply(&standard, &server, &Change::Clear)
            .unwrap_or_else(|error| panic!("{error}\n{}", log_tail(&standard)));
        assert!(!mysql_auth::status(&standard).unwrap().password);
        assert!(accepted(None));
        assert_eq!(hash(), "");
    });

    // No check file is left, and no log holds the statement or password.
    let leftovers: Vec<_> = fs::read_dir(standard.run_dir())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("mysql-check-"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
    let log = fs::read(standard.service_log(&ServiceId::new("mysql").unwrap())).unwrap();
    let mut logs = vec![("mysql.log".to_owned(), log)];
    for entry in fs::read_dir(standard.mysql_data_dir()).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if name.starts_with("binlog.") && name != "binlog.index" {
            logs.push((name, fs::read(&path).unwrap()));
        }
    }
    assert!(logs.len() > 1, "the binary log is on by default");
    // The initialization's grant is logged; a password change never is.
    for (name, bytes) in &logs {
        let text = String::from_utf8_lossy(bytes);
        for secret in ["pa'ss", "another-password", "ALTER USER"] {
            assert!(!text.contains(secret), "{name} holds {secret}");
        }
    }
}

/// The real client whose login check always fails, to force a rollback.
struct Broken<'a>(&'a Client);

impl Server for Broken<'_> {
    fn auth(&self) -> crate::Result<mysql_auth::Auth> {
        self.0.auth()
    }
    fn restore(&self, auth: &mysql_auth::Auth) -> crate::Result<()> {
        self.0.restore(auth)
    }
    fn set_password(&self, password: Option<&Password>) -> crate::Result<()> {
        self.0.set_password(password)
    }
    fn tcp_login(&self, _: Option<&Password>) -> crate::Result<Login> {
        Ok(Login::Refused)
    }
    fn x_protocol_active(&self) -> crate::Result<bool> {
        self.0.x_protocol_active()
    }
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
/// The TCP ports `pid` listens on and the paths of its listening Unix
/// sockets, read from its own descriptors in `/proc`.
#[cfg(target_os = "linux")]
fn listening(pid: u32) -> (Vec<u16>, Vec<String>) {
    let inodes: std::collections::HashSet<String> = fs::read_dir(format!("/proc/{pid}/fd"))
        .unwrap()
        .filter_map(|entry| fs::read_link(entry.unwrap().path()).ok())
        .filter_map(|target| {
            let target = target.to_string_lossy().into_owned();
            Some(
                target
                    .strip_prefix("socket:[")?
                    .strip_suffix(']')?
                    .to_owned(),
            )
        })
        .collect();
    let mut ports = Vec::new();
    for table in ["/proc/net/tcp", "/proc/net/tcp6"] {
        for line in fs::read_to_string(table).unwrap().lines().skip(1) {
            let fields: Vec<&str> = line.split_whitespace().collect();
            // `st` 0A is LISTEN.
            if fields[3] == "0A" && inodes.contains(fields[9]) {
                let (_, port) = fields[1].rsplit_once(':').unwrap();
                ports.push(u16::from_str_radix(port, 16).unwrap());
            }
        }
    }
    ports.sort_unstable();
    ports.dedup();
    let mut paths = Vec::new();
    for line in fs::read_to_string("/proc/net/unix")
        .unwrap()
        .lines()
        .skip(1)
    {
        let fields: Vec<&str> = line.split_whitespace().collect();
        // `Flags` 00010000 is a socket that accepts: a listening one.
        if fields.len() > 7 && fields[3] == "00010000" && inodes.contains(fields[6]) {
            paths.push(fields[7..].join(" "));
        }
    }
    (ports, paths)
}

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
