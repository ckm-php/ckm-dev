//! How an installed runtime becomes a service: program, generated config, fixed port (D15), stop
//! method and timeouts. MySQL, PostgreSQL and Valkey are protected (D20); a site's start-up command
//! runs under `/bin/sh`.

#[cfg(unix)]
use std::ffi::OsStr;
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
use crate::service::spec::{DEFAULT_READY_TIMEOUT, StopSignal};
use crate::service::spec::{ReadyCheck, ServiceId, ServiceSpec, StopMethod};
use crate::service::supervise::RestartPolicy;
#[cfg(unix)]
use crate::site::{Site, Startup, startup};

/// The master answers and quits at once.
const NGINX_TIMEOUT: Duration = Duration::from_secs(10);

/// A first start builds the datadir and a shutdown flushes it.
const MYSQL_TIMEOUT: Duration = Duration::from_secs(30);

/// The master forks a pool before it listens.
#[cfg(unix)]
const PHP_FPM_READY_TIMEOUT: Duration = Duration::from_secs(15);

/// Unprotected: killed after this.
#[cfg(unix)]
const PHP_FPM_STOP_TIMEOUT: Duration = Duration::from_secs(10);

/// A start after a crash replays its log; a fast stop writes a checkpoint.
const POSTGRESQL_TIMEOUT: Duration = Duration::from_secs(60);

/// The stop writes the snapshot first.
const VALKEY_TIMEOUT: Duration = Duration::from_secs(30);

/// Protected services are never killed and stop one after another.
const PROTECTED_STOP_LIMITS: [Duration; 3] = [MYSQL_TIMEOUT, POSTGRESQL_TIMEOUT, VALKEY_TIMEOUT];

/// Room for the unprotected services.
const SHUTDOWN_MARGIN: Duration = Duration::from_secs(60);

/// The longest an engine shutdown may take; every wait for one uses it.
pub const SHUTDOWN_BUDGET: Duration = shutdown_budget();

const fn shutdown_budget() -> Duration {
    let mut seconds = SHUTDOWN_MARGIN.as_secs();
    let mut index = 0;
    while index < PROTECTED_STOP_LIMITS.len() {
        seconds += PROTECTED_STOP_LIMITS[index].as_secs();
        index += 1;
    }
    Duration::from_secs(seconds)
}

#[cfg(unix)]
const MAILPIT_TIMEOUT: Duration = Duration::from_secs(15);

/// The Nginx service; every path in the config is absolute.
pub fn nginx(paths: &Paths, root: &Path) -> Result<ServiceSpec> {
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
        ready: ReadyCheck::Port,
        working_dir: None,
        inherit_env: Vec::new(),
        stop,
        protected: false,
        ready_timeout: NGINX_TIMEOUT,
        stop_timeout: NGINX_TIMEOUT,
        restart: RestartPolicy::PRODUCTION,
    })
}

/// The MySQL service; its datadir is outside `runtimes/`. The stop uses the private socket as
/// `root@localhost`, so no credentials on the command line. Protected (D20).
pub fn mysql(paths: &Paths, root: &Path) -> Result<ServiceSpec> {
    mysql_on(paths, root, ports::MYSQL)
}

/// [`mysql`] on `port`, for contract tests.
pub(crate) fn mysql_on(paths: &Paths, root: &Path, port: u16) -> Result<ServiceSpec> {
    let mut defaults = OsString::from("--defaults-file=");
    defaults.push(config::mysql_cnf_path(paths));
    Ok(ServiceSpec {
        id: ServiceId::new("mysql")?,
        program: bin(root, "mysqld"),
        args: vec![defaults.clone()],
        env: Vec::new(),
        port,
        extra_ports: Vec::new(),
        ready: ReadyCheck::Port,
        working_dir: None,
        inherit_env: Vec::new(),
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

/// The PHP-FPM service of a line (Unix only), foreground (D24). `SIGQUIT` drains its workers.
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
        ready: ReadyCheck::Port,
        working_dir: None,
        inherit_env: Vec::new(),
        stop: StopMethod::Signal(StopSignal::Quit),
        protected: false,
        ready_timeout: PHP_FPM_READY_TIMEOUT,
        stop_timeout: PHP_FPM_STOP_TIMEOUT,
        restart: RestartPolicy::PRODUCTION,
    })
}

/// The PostgreSQL service for `major` on the fixed port (D15).
#[cfg(unix)]
pub fn postgresql(paths: &Paths, root: &Path, major: &str) -> Result<ServiceSpec> {
    postgresql_on(paths, root, major, ports::POSTGRESQL)
}

/// [`postgresql`] on `port`. Loopback settings go on the command line, where nothing in the data
/// folder can override them. Protected (D20); `SIGINT` is its fast shutdown.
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
        ready: ReadyCheck::Port,
        working_dir: None,
        inherit_env: Vec::new(),
        stop: StopMethod::Signal(StopSignal::Int),
        protected: true,
        ready_timeout: POSTGRESQL_TIMEOUT,
        stop_timeout: POSTGRESQL_TIMEOUT,
        restart: RestartPolicy::PRODUCTION,
    })
}

/// The Valkey service. Protected (D20); `SIGTERM` saves the snapshot.
#[cfg(unix)]
pub fn valkey(paths: &Paths, root: &Path) -> Result<ServiceSpec> {
    Ok(ServiceSpec {
        id: ServiceId::new("valkey")?,
        program: bin(root, "valkey-server"),
        args: vec![config::valkey_conf_path(paths).into_os_string()],
        env: Vec::new(),
        port: ports::VALKEY,
        extra_ports: Vec::new(),
        ready: ReadyCheck::Port,
        working_dir: None,
        inherit_env: Vec::new(),
        stop: StopMethod::Signal(StopSignal::Term),
        protected: true,
        ready_timeout: VALKEY_TIMEOUT,
        stop_timeout: VALKEY_TIMEOUT,
        restart: RestartPolicy::PRODUCTION,
    })
}

/// The Mailpit service of the runtime at `root`, on the fixed ports (D15).
#[cfg(unix)]
pub fn mailpit(paths: &Paths, root: &Path) -> Result<ServiceSpec> {
    mailpit_on(paths, root, ports::MAIL_SMTP, ports::MAIL_UI)
}

/// [`mailpit`] on given ports. Loopback only (D20). `--allowed-hosts` blocks DNS rebinding; an
/// empty list would allow any host.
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
            "--allowed-hosts".into(),
            format!("127.0.0.1:{ui},localhost:{ui}").into(),
        ],
        env: Vec::new(),
        port: smtp,
        extra_ports: vec![ui],
        ready: ReadyCheck::Port,
        working_dir: None,
        inherit_env: Vec::new(),
        stop: StopMethod::Signal(StopSignal::Term),
        protected: false,
        ready_timeout: MAILPIT_TIMEOUT,
        stop_timeout: MAILPIT_TIMEOUT,
        restart: RestartPolicy::PRODUCTION,
    })
}

#[cfg(unix)]
const SITE_COMMAND_PORT_TIMEOUT: Duration = Duration::from_secs(30);

#[cfg(unix)]
const SITE_COMMAND_ALIVE: Duration = Duration::from_secs(2);

#[cfg(unix)]
const SITE_COMMAND_STOP_TIMEOUT: Duration = Duration::from_secs(10);

/// POSIX `sh` at its fixed path.
#[cfg(unix)]
const SITE_COMMAND_SHELL: &str = "/bin/sh";

/// What a start-up command inherits from the engine; `PATH` is set separately.
#[cfg(unix)]
const SITE_COMMAND_INHERITED: [&str; 19] = [
    "USER",
    "LOGNAME",
    "LANG",
    "LANGUAGE",
    "LC_ALL",
    "LC_ADDRESS",
    "LC_COLLATE",
    "LC_CTYPE",
    "LC_IDENTIFICATION",
    "LC_MEASUREMENT",
    "LC_MESSAGES",
    "LC_MONETARY",
    "LC_NAME",
    "LC_NUMERIC",
    "LC_PAPER",
    "LC_TELEPHONE",
    "LC_TIME",
    "SSH_AUTH_SOCK",
    "XDG_RUNTIME_DIR",
];

/// A site's start-up command: `/bin/sh <script>` in the site directory, with CK Dev's commands
/// first on `PATH` and `SITE_*` variables. Never protected: it holds no data of ours.
#[cfg(unix)]
pub fn site_command(
    paths: &Paths,
    site: &Site,
    startup: &Startup,
    script: &Path,
    engine_path: Option<&OsStr>,
) -> Result<ServiceSpec> {
    let (port, ready, ready_timeout) = match startup.port {
        Some(port) => (port, ReadyCheck::Port, SITE_COMMAND_PORT_TIMEOUT),
        None => (
            0,
            ReadyCheck::AliveFor(SITE_COMMAND_ALIVE),
            DEFAULT_READY_TIMEOUT,
        ),
    };
    let url = if site.https {
        format!("https://{}:{}/", site.domain(), ports::HTTPS)
    } else {
        format!("http://{}:{}/", site.domain(), ports::WEB)
    };
    Ok(ServiceSpec {
        id: startup::service_id(&site.slug)?,
        program: PathBuf::from(SITE_COMMAND_SHELL),
        args: vec![script.as_os_str().to_owned()],
        env: vec![
            ("PATH".into(), site_command_path_var(paths, engine_path)),
            ("SITE_NAME".into(), site.slug.clone().into()),
            ("SITE_DOMAIN".into(), site.domain().into()),
            ("SITE_DIR".into(), site.root.clone().into_os_string()),
            ("SITE_URL".into(), url.into()),
        ],
        port,
        extra_ports: Vec::new(),
        ready,
        working_dir: Some(site.root.clone()),
        inherit_env: SITE_COMMAND_INHERITED.iter().map(OsString::from).collect(),
        stop: StopMethod::Signal(StopSignal::Term),
        protected: false,
        ready_timeout,
        stop_timeout: SITE_COMMAND_STOP_TIMEOUT,
        restart: RestartPolicy::PRODUCTION,
    })
}

/// CK Dev's commands then absolute engine `PATH` entries. Empty or relative ones would search the
/// site directory. A `:` in the data path leaves ours out.
#[cfg(unix)]
fn site_command_path_var(paths: &Paths, engine_path: Option<&OsStr>) -> OsString {
    let mut engine: Vec<PathBuf> = engine_path
        .map(|path| {
            std::env::split_paths(path)
                .filter(|folder| folder.is_absolute())
                .collect()
        })
        .unwrap_or_default();
    if engine.is_empty() {
        engine = vec![PathBuf::from("/usr/bin"), PathBuf::from("/bin")];
    }
    let ours = crate::launchers::commands_dir(paths);
    std::env::join_paths(std::iter::once(ours).chain(engine.iter().cloned()))
        .or_else(|_| std::env::join_paths(&engine))
        .unwrap_or_else(|_| "/usr/bin:/bin".into())
}

fn nginx_args(paths: &Paths) -> Vec<OsString> {
    vec![
        "-p".into(),
        paths.data.as_os_str().to_owned(),
        "-c".into(),
        config::nginx_conf_path(paths).into_os_string(),
    ]
}

/// Never looked up on `PATH`.
fn bin(root: &Path, name: &str) -> PathBuf {
    root.join("bin").join(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::Profile;
    #[cfg(unix)]
    use crate::service::spec::StopSignal;
    fn fixture() -> Paths {
        let base = std::env::temp_dir().join("ck-adapters");
        Paths {
            home: base.join("home"),
            data: base.join("data"),
            profile: Profile::Standard,
        }
    }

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
        // `-u root`: without it mysqladmin would use the OS user name.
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

    /// A new protected service must raise the budget or fail here.
    #[cfg(unix)]
    #[test]
    fn the_shutdown_waits_cover_every_protected_stop_in_a_row() {
        let paths = fixture();
        let runtimes = paths.data.join("runtimes");
        let specs = [
            nginx(&paths, &runtimes.join("nginx")).unwrap(),
            mysql(&paths, &runtimes.join("mysql")).unwrap(),
            php_fpm(&paths, "8.5", &runtimes.join("php")).unwrap(),
            postgresql(&paths, &runtimes.join("postgresql"), "18").unwrap(),
            valkey(&paths, &runtimes.join("valkey")).unwrap(),
            mailpit(&paths, &runtimes.join("mailpit")).unwrap(),
        ];
        let protected: Vec<Duration> = specs
            .iter()
            .filter(|spec| spec.protected)
            .map(|spec| spec.stop_timeout)
            .collect();
        assert_eq!(protected, PROTECTED_STOP_LIMITS);
        let in_a_row: Duration = protected.iter().sum();
        for (name, wait) in [
            ("SHUTDOWN_BUDGET", SHUTDOWN_BUDGET),
            (
                "client::SHUTDOWN_DEADLINE",
                crate::client::SHUTDOWN_DEADLINE,
            ),
            (
                "restart::RESTORE_WAIT",
                crate::service::restart::RESTORE_WAIT,
            ),
            (
                "uninstall::SUPERVISOR_STOP_WAIT",
                crate::uninstall::SUPERVISOR_STOP_WAIT,
            ),
        ] {
            assert!(
                wait >= in_a_row + Duration::from_secs(30),
                "{name} is {wait:?}, the protected stops take {in_a_row:?}"
            );
            assert!(wait >= Duration::from_secs(150), "{name} is {wait:?}");
        }
    }

    /// The fixed settings are on the command line, where `ALTER SYSTEM` cannot reach.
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
        let hosts = format!("{ui},localhost:{}", ports::MAIL_UI);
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
            "--allowed-hosts",
            &hosts,
        ];
        assert_eq!(spec.args.len(), want.len());
        for (index, want) in want.into_iter().enumerate() {
            assert_eq!(arg(&spec, index), want);
        }
        // SMTP is the primary port.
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

    #[cfg(unix)]
    #[test]
    fn a_site_command_runs_its_script_in_the_site_directory() {
        use std::ffi::OsStr;

        let paths = fixture();
        let site = Site {
            slug: "teamwear".to_owned(),
            root: PathBuf::from("/srv/teamwear"),
            php_line: "8.5".to_owned(),
            rewrite: crate::site::Rewrite::CleanUrls,
            web_dir: "public".to_owned(),
            https: true,
            node: None,
            startup: None,
        };
        let script = paths.config_dir().join("site-commands").join("x.sh");
        let tunnel = |port| Startup {
            script: "exec ssh -N tunnel".to_owned(),
            port,
        };
        let spec = site_command(
            &paths,
            &site,
            &tunnel(None),
            &script,
            Some(OsStr::new("/usr/local/bin:/usr/bin")),
        )
        .unwrap();
        assert_eq!(spec.id, startup::service_id("teamwear").unwrap());
        assert_eq!(spec.program, PathBuf::from("/bin/sh"));
        assert_eq!(spec.args, [script.as_os_str()]);
        assert_eq!(spec.working_dir.as_deref(), Some(site.root.as_path()));
        assert_eq!(
            (spec.port, spec.ready),
            (0, ReadyCheck::AliveFor(SITE_COMMAND_ALIVE))
        );
        assert!(!spec.protected);
        assert_eq!(spec.stop, StopMethod::Signal(StopSignal::Term));
        for name in [
            "USER",
            "LOGNAME",
            "LANG",
            "LC_ALL",
            "LC_CTYPE",
            "SSH_AUTH_SOCK",
            "XDG_RUNTIME_DIR",
        ] {
            assert!(spec.inherit_env.iter().any(|kept| kept == name), "{name}");
        }
        let ours = crate::launchers::commands_dir(&paths);
        assert_eq!(
            env_of(&spec, "PATH"),
            format!("{}:/usr/local/bin:/usr/bin", ours.display())
        );
        assert_eq!(env_of(&spec, "SITE_NAME"), "teamwear");
        assert_eq!(env_of(&spec, "SITE_DOMAIN"), "teamwear.test");
        assert_eq!(env_of(&spec, "SITE_DIR"), "/srv/teamwear");
        assert_eq!(env_of(&spec, "SITE_URL"), "https://teamwear.test:8443/");
        spec.validate().unwrap();

        let spec = site_command(&paths, &site, &tunnel(Some(25432)), &script, None).unwrap();
        assert_eq!((spec.port, spec.ready), (25432, ReadyCheck::Port));
        assert_eq!(spec.ready_timeout, SITE_COMMAND_PORT_TIMEOUT);
        assert_eq!(
            env_of(&spec, "PATH"),
            format!("{}:/usr/bin:/bin", ours.display())
        );
        spec.validate().unwrap();

        // Empty and relative entries would search the site directory.
        let spec = site_command(
            &paths,
            &site,
            &tunnel(None),
            &script,
            Some(OsStr::new(
                ":bin:/usr/local/bin::./node_modules/.bin:/usr/bin:",
            )),
        )
        .unwrap();
        assert_eq!(
            env_of(&spec, "PATH"),
            format!("{}:/usr/local/bin:/usr/bin", ours.display())
        );
        let spec = site_command(
            &paths,
            &site,
            &tunnel(None),
            &script,
            Some(OsStr::new(".:bin")),
        )
        .unwrap();
        assert_eq!(
            env_of(&spec, "PATH"),
            format!("{}:/usr/bin:/bin", ours.display())
        );
    }

    #[cfg(unix)]
    fn env_of(spec: &ServiceSpec, name: &str) -> String {
        spec.env
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
}
