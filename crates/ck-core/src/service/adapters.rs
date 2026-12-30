//! How an installed web-stack runtime becomes a service (M3a).
//!
//! One function per runtime name, each building the [`ServiceSpec`] the
//! supervisor registers: the program under `runtimes/<name>/<version>/bin`,
//! the generated config under `<data>/config/` (the config module owns
//! every file name), the fixed port (D15), the stop method and the
//! timeouts. Nothing here reads the catalog or the network, and no IPC
//! message ever carries what these functions build: a request names a
//! registered service id only.
//!
//! - **Nginx** stops with `SIGQUIT` on Unix, sent to the verified master.
//!   Windows retains the `nginx -s quit` adapter for its future runtime.
//! - **MySQL** stops through `mysqladmin shutdown` and is protected
//!   (D20): a stop that times out returns `stop_failed` and leaves the
//!   database running, so the manager never kills it.
//! - **PHP-FPM** stops with `SIGQUIT` and is Unix only: PHP-FPM is not
//!   built on Windows, so there is no Windows stop command to invent.
//! - **PostgreSQL** stops with `SIGINT` (its fast shutdown) to the
//!   postmaster alone and is protected like MySQL. Unix only.
//! - **Valkey** stops with `SIGTERM`, which saves its snapshot first, and
//!   is protected like MySQL because it holds data. Unix only.
//! - **Mailpit** stops with `SIGTERM` and is not protected. It listens on
//!   two ports: SMTP is the primary one, the web inbox an extra one. Unix
//!   only.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::config;
#[cfg(unix)]
use crate::error::Error;
use crate::error::Result;
use crate::paths::Paths;
use crate::ports;
#[cfg(unix)]
use crate::service::spec::StopSignal;
use crate::service::spec::{ServiceId, ServiceSpec, StopMethod};
use crate::service::supervise::RestartPolicy;

/// How long Nginx may take to accept connections, and to stop after
/// `nginx -s quit`. The master answers and quits at once.
const NGINX_TIMEOUT: Duration = Duration::from_secs(10);

/// How long MySQL may take to accept connections, and to stop after
/// `mysqladmin shutdown`. A first start builds its datadir and a shutdown
/// flushes it, so both ends of its life are the slow ones.
const MYSQL_TIMEOUT: Duration = Duration::from_secs(30);

/// How long PHP-FPM may take to accept connections: the master forks its
/// first pool before it listens.
#[cfg(unix)]
const PHP_FPM_READY_TIMEOUT: Duration = Duration::from_secs(15);

/// How long PHP-FPM may take to stop after `SIGQUIT`. Unprotected, so the
/// manager kills a pool that ignores the signal after this.
#[cfg(unix)]
const PHP_FPM_STOP_TIMEOUT: Duration = Duration::from_secs(10);

/// How long PostgreSQL may take to accept connections (a start after a
/// crash replays its log first), and to stop after `SIGINT` (a fast
/// shutdown ends the sessions, then writes a checkpoint).
#[cfg(unix)]
const POSTGRESQL_TIMEOUT: Duration = Duration::from_secs(60);

/// How long Valkey may take to accept connections, and to stop after
/// `SIGTERM`: the stop writes the whole snapshot to disk first.
#[cfg(unix)]
const VALKEY_TIMEOUT: Duration = Duration::from_secs(30);

/// How long Mailpit may take to accept connections on both ports, and to
/// stop after `SIGTERM`.
#[cfg(unix)]
const MAILPIT_TIMEOUT: Duration = Duration::from_secs(15);

/// The Nginx service of the runtime at `root` (`runtimes/nginx/<version>`):
/// the master reads the generated `nginx.conf` and listens on the web port
/// (D15). `-p <data>` is its prefix; every path the config names is
/// absolute, so the prefix changes nothing it says.
pub fn nginx(paths: &Paths, root: &Path) -> Result<ServiceSpec> {
    // Nginx compiles variables in `root` after parsing the quoted token.
    if paths.data.to_string_lossy().contains('$') {
        return Err(crate::error::Error::Internal(
            "the Nginx web root cannot contain '$' because Nginx treats it as variable syntax"
                .to_owned(),
        ));
    }
    let program = bin(root, "nginx");
    let args = nginx_args(paths);
    #[cfg(unix)]
    let stop = StopMethod::Signal(StopSignal::Quit);
    #[cfg(unix)]
    let args = {
        let mut args = args;
        args.extend(["-g".into(), "daemon off;".into()]);
        args
    };
    #[cfg(windows)]
    let stop = {
        let mut stop_args = args.clone();
        stop_args.extend(["-s".into(), "quit".into()]);
        StopMethod::Command {
            program: program.clone(),
            args: stop_args,
        }
    };
    Ok(ServiceSpec {
        id: ServiceId::new("nginx")?,
        program,
        args,
        env: Vec::new(),
        port: ports::WEB,
        extra_ports: Vec::new(),
        stop,
        protected: false,
        ready_timeout: NGINX_TIMEOUT,
        stop_timeout: NGINX_TIMEOUT,
        restart: RestartPolicy::PRODUCTION,
    })
}

/// The MySQL service of the runtime at `root` (`runtimes/mysql/<version>`):
/// `mysqld` starts with the generated `mysql.cnf` as its defaults file and
/// listens on the fixed MySQL port (D15). Its datadir sits outside
/// `runtimes/`, so upgrades and uninstalls never touch the databases (see
/// the generated file).
///
/// `mysqladmin shutdown`, the stop helper, connects through the same
/// defaults file — the `[client]` socket, no host — as `root@localhost`,
/// the account the one-time initialization creates with no password, so
/// no credentials travel on the command line. Protected (D20): the
/// manager never kills it.
pub fn mysql(paths: &Paths, root: &Path) -> Result<ServiceSpec> {
    let mut defaults = OsString::from("--defaults-file=");
    defaults.push(config::mysql_cnf_path(paths));
    Ok(ServiceSpec {
        id: ServiceId::new("mysql")?,
        program: bin(root, "mysqld"),
        args: vec![defaults.clone()],
        env: Vec::new(),
        port: ports::MYSQL,
        extra_ports: Vec::new(),
        stop: StopMethod::Command {
            program: bin(root, "mysqladmin"),
            args: vec![defaults, "-u".into(), "root".into(), "shutdown".into()],
        },
        protected: true,
        ready_timeout: MYSQL_TIMEOUT,
        stop_timeout: MYSQL_TIMEOUT,
        restart: RestartPolicy::PRODUCTION,
    })
}

/// The PHP-FPM service of one installed PHP line (Unix only: PHP-FPM is
/// not built on Windows). `line` is the minor line ("8.5") and `root` the
/// folder of the line's selected installed patch, exactly what the config
/// module rendered for that line.
///
/// FPM runs in the foreground (D24) with the line's pool and ini, on the
/// line's fixed port. `SIGQUIT` is FPM's own graceful stop: the master
/// drains its workers before it exits.
#[cfg(unix)]
pub fn php_fpm(paths: &Paths, line: &str, root: &Path) -> Result<ServiceSpec> {
    let port = ports::php_fpm(line).ok_or_else(|| {
        Error::Internal(format!(
            "PHP {line} has no fixed PHP-FPM port; ports are never assigned silently (D15)"
        ))
    })?;
    Ok(ServiceSpec {
        id: config::fpm_service_id(line),
        program: bin(root, "php-fpm"),
        args: vec![
            "-p".into(),
            paths.data.as_os_str().to_owned(),
            "-y".into(),
            config::php_fpm_conf_path(paths, line).into_os_string(),
            "-c".into(),
            config::php_ini_path(paths, line).into_os_string(),
            "-F".into(),
        ],
        env: Vec::new(),
        port,
        extra_ports: Vec::new(),
        stop: StopMethod::Signal(StopSignal::Quit),
        protected: false,
        ready_timeout: PHP_FPM_READY_TIMEOUT,
        stop_timeout: PHP_FPM_STOP_TIMEOUT,
        restart: RestartPolicy::PRODUCTION,
    })
}

/// The PostgreSQL service of the runtime at `root`
/// (`runtimes/postgresql/<version>`), whose major is `major`, on the fixed
/// port (D15).
#[cfg(unix)]
pub fn postgresql(paths: &Paths, root: &Path, major: &str) -> Result<ServiceSpec> {
    postgresql_on(paths, root, major, ports::POSTGRESQL)
}

/// [`postgresql`] on `port`, which a test picks free. `postgres` runs in
/// the foreground on the major's data folder (`<data>/db/postgresql/<major>`,
/// outside `runtimes/`) with the generated `postgresql.conf`, and with the
/// fixed settings ([`config::postgresql_fixed`]: loopback, the port, the
/// socket folder, the logins file) on its command line too, where nothing
/// in the data folder can override them.
///
/// Protected (D20): it holds data, so the manager never kills it. `SIGINT`
/// to the postmaster alone is PostgreSQL's fast shutdown: it ends the
/// sessions, writes a checkpoint and exits; its own children are its to
/// stop.
#[cfg(unix)]
pub(crate) fn postgresql_on(
    paths: &Paths,
    root: &Path,
    major: &str,
    port: u16,
) -> Result<ServiceSpec> {
    let mut config_file = OsString::from("config_file=");
    config_file.push(config::postgresql_conf_path(paths));
    let mut args = vec![
        "-D".into(),
        paths.postgresql_data_dir(major).into_os_string(),
        "-c".into(),
        config_file,
    ];
    for (name, value) in config::postgresql_fixed(paths, port)? {
        args.push("-c".into());
        args.push(format!("{name}={value}").into());
    }
    Ok(ServiceSpec {
        id: ServiceId::new("postgresql")?,
        program: bin(root, "postgres"),
        args,
        env: Vec::new(),
        port,
        extra_ports: Vec::new(),
        stop: StopMethod::Signal(StopSignal::Int),
        protected: true,
        ready_timeout: POSTGRESQL_TIMEOUT,
        stop_timeout: POSTGRESQL_TIMEOUT,
        restart: RestartPolicy::PRODUCTION,
    })
}

/// The Valkey service of the runtime at `root` (`runtimes/valkey/<version>`):
/// `valkey-server` reads the generated `valkey.conf`, which holds the
/// loopback address, the fixed port (D15) and the data folder outside
/// `runtimes/`. Protected (D20): it holds data, so the manager never kills
/// it; `SIGTERM` saves the snapshot before it exits.
#[cfg(unix)]
pub fn valkey(paths: &Paths, root: &Path) -> Result<ServiceSpec> {
    Ok(ServiceSpec {
        id: ServiceId::new("valkey")?,
        program: bin(root, "valkey-server"),
        args: vec![config::valkey_conf_path(paths).into_os_string()],
        env: Vec::new(),
        port: ports::VALKEY,
        extra_ports: Vec::new(),
        stop: StopMethod::Signal(StopSignal::Term),
        protected: true,
        ready_timeout: VALKEY_TIMEOUT,
        stop_timeout: VALKEY_TIMEOUT,
        restart: RestartPolicy::PRODUCTION,
    })
}

/// The Mailpit service of the runtime at `root` (`runtimes/mailpit/<version>`)
/// on the fixed SMTP and inbox ports (D15).
#[cfg(unix)]
pub fn mailpit(paths: &Paths, root: &Path) -> Result<ServiceSpec> {
    mailpit_on(paths, root, ports::MAIL_SMTP, ports::MAIL_UI)
}

/// [`mailpit`] on the given ports, which a test picks free. Mailpit has no
/// config file: everything is an argument, both addresses loopback only
/// (D20), the message store in `<data>/db/mailpit`. It accepts any SMTP
/// login, so an app configured with a user and password still delivers,
/// and it makes no version check.
#[cfg(unix)]
pub(crate) fn mailpit_on(paths: &Paths, root: &Path, smtp: u16, ui: u16) -> Result<ServiceSpec> {
    let address = |port: u16| OsString::from(format!("127.0.0.1:{port}"));
    Ok(ServiceSpec {
        id: ServiceId::new("mailpit")?,
        program: config::mailpit_program(root),
        args: vec![
            "--listen".into(),
            address(ui),
            "--smtp".into(),
            address(smtp),
            "--database".into(),
            paths.mailpit_data_dir().join("mailpit.db").into_os_string(),
            "--smtp-auth-accept-any".into(),
            "--smtp-auth-allow-insecure".into(),
            "--smtp-disable-rdns".into(),
            "--disable-version-check".into(),
        ],
        env: Vec::new(),
        port: smtp,
        extra_ports: vec![ui],
        stop: StopMethod::Signal(StopSignal::Term),
        protected: false,
        ready_timeout: MAILPIT_TIMEOUT,
        stop_timeout: MAILPIT_TIMEOUT,
        restart: RestartPolicy::PRODUCTION,
    })
}

/// The shared prefix and config arguments for Nginx.
fn nginx_args(paths: &Paths) -> Vec<OsString> {
    vec![
        "-p".into(),
        paths.data.as_os_str().to_owned(),
        "-c".into(),
        config::nginx_conf_path(paths).into_os_string(),
    ]
}

/// `<root>/bin/<name>`: a service program always sits in its own runtime's
/// `bin/`, never on `PATH` (a spec's environment carries none).
fn bin(root: &Path, name: &str) -> PathBuf {
    root.join("bin").join(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::Profile;
    #[cfg(unix)]
    use crate::service::spec::StopSignal;
    /// A standard profile whose paths are absolute on every OS.
    fn fixture() -> Paths {
        let base = std::env::temp_dir().join("ck-adapters");
        Paths {
            home: base.join("home"),
            data: base.join("data"),
            profile: Profile::Standard,
        }
    }

    /// `spec.args[i]` as text, for assertions.
    fn arg(spec: &ServiceSpec, index: usize) -> String {
        spec.args[index].to_string_lossy().into_owned()
    }

    #[test]
    fn nginx_runs_the_generated_conf_and_stops_by_platform() {
        let paths = fixture();
        let root = paths.data.join("runtimes").join("nginx").join("1.27.3");
        let spec = nginx(&paths, &root).unwrap();

        assert_eq!(spec.id.as_str(), "nginx");
        assert_eq!(spec.program, root.join("bin").join("nginx"));
        assert_eq!(spec.port, ports::WEB);
        assert!(!spec.protected);
        assert_eq!(spec.ready_timeout, NGINX_TIMEOUT);
        assert_eq!(spec.stop_timeout, NGINX_TIMEOUT);
        let conf = config::nginx_conf_path(&paths)
            .to_string_lossy()
            .into_owned();
        let data = paths.data.to_string_lossy().into_owned();
        for (index, want) in ["-p", &data, "-c", &conf].into_iter().enumerate() {
            assert_eq!(arg(&spec, index), want);
        }
        #[cfg(unix)]
        {
            assert_eq!(arg(&spec, 4), "-g");
            assert_eq!(arg(&spec, 5), "daemon off;");
            assert_eq!(spec.stop, StopMethod::Signal(StopSignal::Quit));
        }
        #[cfg(windows)]
        {
            let StopMethod::Command { program, args } = &spec.stop else {
                panic!("nginx stops through a command: {:?}", spec.stop);
            };
            assert_eq!(*program, spec.program);
            assert_eq!(args.len(), spec.args.len() + 2);
            for (index, want) in ["-p", &data, "-c", &conf, "-s", "quit"]
                .into_iter()
                .enumerate()
            {
                assert_eq!(args[index].to_string_lossy(), want);
            }
        }
        spec.validate().unwrap();
    }

    #[test]
    fn mysql_starts_and_stops_through_one_defaults_file() {
        let paths = fixture();
        let root = paths.data.join("runtimes").join("mysql").join("8.4.3");
        let spec = mysql(&paths, &root).unwrap();

        assert_eq!(spec.id.as_str(), "mysql");
        assert_eq!(spec.program, root.join("bin").join("mysqld"));
        assert_eq!(spec.port, ports::MYSQL);
        assert!(spec.protected, "the manager must never kill a database");
        assert_eq!(spec.ready_timeout, MYSQL_TIMEOUT);
        assert_eq!(spec.stop_timeout, MYSQL_TIMEOUT);
        let defaults = format!(
            "--defaults-file={}",
            config::mysql_cnf_path(&paths).display()
        );
        assert_eq!(arg(&spec, 0), defaults);
        let StopMethod::Command { program, args } = &spec.stop else {
            panic!("mysql stops through a command: {:?}", spec.stop);
        };
        assert_eq!(*program, root.join("bin").join("mysqladmin"));
        // `-u root`: the [client] socket carries the instance, and the
        // one-time initialization creates root@localhost with no password —
        // without the flag mysqladmin would try the OS username.
        assert_eq!(args.len(), 4);
        assert_eq!(args[0].to_string_lossy(), defaults);
        assert_eq!(args[1].to_string_lossy(), "-u");
        assert_eq!(args[2].to_string_lossy(), "root");
        assert_eq!(args[3].to_string_lossy(), "shutdown");
        spec.validate().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn php_fpm_runs_the_lines_pool_in_the_foreground_on_its_fixed_port() {
        let paths = fixture();
        let root = paths.data.join("runtimes").join("php").join("8.5.13-ck1");
        let spec = php_fpm(&paths, "8.5", &root).unwrap();

        assert_eq!(spec.id.as_str(), "php-8-5");
        assert_eq!(spec.program, root.join("bin").join("php-fpm"));
        assert_eq!(spec.port, ports::php_fpm("8.5").unwrap());
        assert!(!spec.protected);
        assert_eq!(spec.ready_timeout, PHP_FPM_READY_TIMEOUT);
        assert_eq!(spec.stop_timeout, PHP_FPM_STOP_TIMEOUT);
        let data = paths.data.to_string_lossy().into_owned();
        let pool = config::php_fpm_conf_path(&paths, "8.5")
            .to_string_lossy()
            .into_owned();
        let ini = config::php_ini_path(&paths, "8.5")
            .to_string_lossy()
            .into_owned();
        for (index, want) in ["-p", &data, "-y", &pool, "-c", &ini, "-F"]
            .into_iter()
            .enumerate()
        {
            assert_eq!(arg(&spec, index), want);
        }
        assert_eq!(spec.stop, StopMethod::Signal(StopSignal::Quit));
        spec.validate().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn valkey_runs_the_generated_conf_protected_and_stops_by_sigterm() {
        let paths = fixture();
        let root = paths.data.join("runtimes").join("valkey").join("9.2.2-ck1");
        let spec = valkey(&paths, &root).unwrap();

        assert_eq!(spec.id.as_str(), "valkey");
        assert_eq!(spec.program, root.join("bin").join("valkey-server"));
        assert_eq!(
            spec.args,
            [config::valkey_conf_path(&paths).into_os_string()]
        );
        assert_eq!(spec.port, ports::VALKEY);
        assert!(spec.extra_ports.is_empty());
        assert!(spec.protected, "the manager must never kill a data store");
        assert_eq!(spec.stop, StopMethod::Signal(StopSignal::Term));
        assert_eq!(spec.stop_timeout, Duration::from_secs(30));
        spec.validate().unwrap();
    }

    /// Protected, stopped by `SIGINT` (fast shutdown), with the fixed
    /// settings on the command line, where `ALTER SYSTEM` cannot reach.
    #[cfg(unix)]
    #[test]
    fn postgresql_runs_protected_on_its_major_and_stops_by_sigint() {
        let paths = fixture();
        let root = paths
            .data
            .join("runtimes")
            .join("postgresql")
            .join("18.7-20261230-01");
        let spec = postgresql(&paths, &root, "18").unwrap();

        assert_eq!(spec.id.as_str(), "postgresql");
        assert_eq!(spec.program, root.join("bin").join("postgres"));
        assert_eq!(spec.port, ports::POSTGRESQL);
        assert!(spec.protected, "the manager must never kill a database");
        assert_eq!(spec.stop, StopMethod::Signal(StopSignal::Int));
        assert_eq!(spec.stop_timeout, Duration::from_secs(60));
        let data = paths.data.join("db").join("postgresql").join("18");
        let conf = config::postgresql_conf_path(&paths);
        let hba = config::postgresql_hba_path(&paths);
        let run = paths.run_dir();
        let want = [
            "-D".to_owned(),
            data.display().to_string(),
            "-c".to_owned(),
            format!("config_file={}", conf.display()),
            "-c".to_owned(),
            "listen_addresses=127.0.0.1".to_owned(),
            "-c".to_owned(),
            format!("port={}", ports::POSTGRESQL),
            "-c".to_owned(),
            format!("unix_socket_directories=\"{}\"", run.display()),
            "-c".to_owned(),
            "unix_socket_permissions=0700".to_owned(),
            "-c".to_owned(),
            format!("hba_file={}", hba.display()),
        ];
        assert_eq!(spec.args.len(), want.len());
        for (index, want) in want.iter().enumerate() {
            assert_eq!(&arg(&spec, index), want);
        }
        spec.validate().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn mailpit_takes_loopback_addresses_and_its_store_as_arguments() {
        let paths = fixture();
        let root = paths
            .data
            .join("runtimes")
            .join("mailpit")
            .join("1.35.1-ck1");
        let spec = mailpit(&paths, &root).unwrap();

        assert_eq!(spec.id.as_str(), "mailpit");
        assert_eq!(spec.program, root.join("bin").join("mailpit"));
        let database = paths
            .data
            .join("db")
            .join("mailpit")
            .join("mailpit.db")
            .to_string_lossy()
            .into_owned();
        let ui = format!("127.0.0.1:{}", ports::MAIL_UI);
        let smtp = format!("127.0.0.1:{}", ports::MAIL_SMTP);
        let want = [
            "--listen",
            &ui,
            "--smtp",
            &smtp,
            "--database",
            &database,
            "--smtp-auth-accept-any",
            "--smtp-auth-allow-insecure",
            "--smtp-disable-rdns",
            "--disable-version-check",
        ];
        assert_eq!(spec.args.len(), want.len());
        for (index, want) in want.into_iter().enumerate() {
            assert_eq!(arg(&spec, index), want);
        }
        // SMTP is the primary port; readiness waits for the inbox too.
        assert_eq!(spec.port, ports::MAIL_SMTP);
        assert_eq!(spec.extra_ports, [ports::MAIL_UI]);
        assert!(!spec.protected);
        assert_eq!(spec.stop, StopMethod::Signal(StopSignal::Term));
        spec.validate().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn php_fpm_refuses_a_line_without_a_fixed_port() {
        let paths = fixture();
        let root = paths.data.join("runtimes").join("php");
        let result = php_fpm(&paths, "8.6", &root);
        assert!(
            matches!(result, Err(Error::Internal(ref message)) if message.contains("PHP 8.6")),
            "{result:?}"
        );
    }
}
